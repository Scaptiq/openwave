// Serialized, incarnation-scoped USB owners. Callers must hold the installation
// and vendor-control leases before starting discovery or opening a raw device.
use crate::process::CommandRunner;
use openwave_core::{
    calibration::{InputReference, Mk2DynamicsReference, Mk2DynamicsSettings},
    model::{
        DeviceSetting, ErrorCode, Observation, OperationError, OperationIssue, Result, UnitId,
        UnitSnapshot,
    },
    profiles::ProfileId,
    protocol::{
        self, AlsaCardIdentity, AlsaControl, AlsaControls, ConfigBuffer, DeviceInfo, DeviceState,
        MeterLevels,
    },
};
use rusb::UsbContext;
use std::{
    collections::{HashMap, HashSet, VecDeque},
    fs,
    path::{Path, PathBuf},
    sync::{
        Arc, Condvar, Mutex,
        atomic::{AtomicBool, AtomicU64, Ordering},
        mpsc,
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

const POLL: Duration = Duration::from_millis(100);
const SCAN: Duration = Duration::from_secs(2);
const ALSA_POLL: Duration = Duration::from_millis(500);
const COMMAND_TIMEOUT: Duration = Duration::from_secs(3);
static INCARNATION: AtomicU64 = AtomicU64::new(1);

#[derive(Debug)]
pub enum DeviceEvent {
    Connected(UnitSnapshot),
    Observed(UnitSnapshot),
    Retired(UnitId),
    Completed {
        job: u64,
        unit: UnitId,
        result: Result<DeviceState>,
    },
    Error {
        unit: Option<UnitId>,
        error: OperationError,
    },
}

trait Transport: Send {
    fn read(&mut self, selector: u16, bytes: &mut [u8]) -> Result<usize>;
    fn write(&mut self, selector: u16, bytes: &[u8]) -> Result<usize>;
    fn unresponsive(&self) -> bool;
}
struct UsbTransport {
    handle: rusb::DeviceHandle<rusb::Context>,
    profile: ProfileId,
    windex: u16,
    timed_out: bool,
}

/// The setup packet used by the real libusb calls. Both vendor-block models
/// use request 1 in either direction; request 5 belongs to the legacy class
/// protocol and must never be used for MK.2 writes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct ControlSetup {
    request_type: u8,
    request: u8,
    value: u16,
    index: u16,
}

fn control_setup(
    profile: ProfileId,
    direction: rusb::Direction,
    selector: u16,
    windex: u16,
) -> ControlSetup {
    let (request_type, request) = match (profile, direction) {
        (ProfileId::WaveXlrMk2 | ProfileId::XlrDockMk2, rusb::Direction::In) => (0xc1, 1),
        (ProfileId::WaveXlrMk2 | ProfileId::XlrDockMk2, rusb::Direction::Out) => (0x41, 1),
        (ProfileId::WaveXlr | ProfileId::Wave3, rusb::Direction::In) => {
            (protocol::RT_CLASS_IN, protocol::BREQUEST_READ)
        }
        (ProfileId::WaveXlr | ProfileId::Wave3, rusb::Direction::Out) => {
            (protocol::RT_CLASS_OUT, protocol::BREQUEST_WRITE)
        }
    };
    ControlSetup {
        request_type,
        request,
        value: selector,
        index: windex,
    }
}

impl UsbTransport {
    fn error(&mut self, error: rusb::Error) -> OperationError {
        self.timed_out = error == rusb::Error::Timeout;
        OperationError::unavailable(format!("USB control transfer: {error}"))
    }
}
impl Transport for UsbTransport {
    fn read(&mut self, selector: u16, bytes: &mut [u8]) -> Result<usize> {
        let vendor_blocks = matches!(self.profile, ProfileId::WaveXlrMk2 | ProfileId::XlrDockMk2);
        let setup = control_setup(self.profile, rusb::Direction::In, selector, self.windex);
        let mut read = || {
            self.handle.read_control(
                setup.request_type,
                setup.request,
                setup.value,
                setup.index,
                bytes,
                protocol::TRANSFER_TIMEOUT,
            )
        };
        let count = if vendor_blocks {
            dock_read(&mut read)
        } else {
            read()
        }
        .map_err(|e| self.error(e))?;
        self.timed_out = false;
        Ok(count)
    }
    fn write(&mut self, selector: u16, bytes: &[u8]) -> Result<usize> {
        let setup = control_setup(self.profile, rusb::Direction::Out, selector, self.windex);
        let count = self
            .handle
            .write_control(
                setup.request_type,
                setup.request,
                setup.value,
                setup.index,
                bytes,
                protocol::TRANSFER_TIMEOUT,
            )
            .map_err(|e| self.error(e))?;
        self.timed_out = false;
        Ok(count)
    }
    fn unresponsive(&self) -> bool {
        self.timed_out
    }
}

// Upstream hardware reports transient I/O errors while streaming. Retry reads
// once on the same bank; never replay a write with potentially real side effects.
fn dock_read(mut read: impl FnMut() -> rusb::Result<usize>) -> rusb::Result<usize> {
    match read() {
        Err(rusb::Error::Io) => read(),
        result => result,
    }
}

// Only known Dock banks and blocks are inspected; connection never writes.
fn detect_dock_bank(
    mut read: impl FnMut(u16, u16, &mut [u8]) -> std::result::Result<usize, rusb::Error>,
) -> Result<u16> {
    let mut bytes = [0; protocol::MAX_CONFIG_LEN];
    'bank: for bank in [0x0103, 0x0203] {
        for (_, selector, length) in protocol::DOCK_BLOCKS {
            match dock_read(|| read(bank, selector, &mut bytes[..length])) {
                Ok(count) if count == length => {}
                Ok(count) if count < length => continue 'bank,
                Err(rusb::Error::Pipe) => continue 'bank,
                Ok(_) => return Err(OperationError::invalid("Dock bank read exceeded buffer")),
                Err(error) => {
                    return Err(OperationError::unavailable(format!(
                        "Dock bank 0x{bank:04x}, block 0x{selector:04x}: {error}"
                    )));
                }
            }
        }
        return Ok(bank);
    }
    Err(OperationError::unavailable(
        "Dock control banks 0x0103 and 0x0203 did not return the complete settings, headphone and monitor blocks; no writes enabled",
    ))
}

/// Raw, known-profile transport for explicitly authorized probing/diagnostics.
/// None of these reads synchronize ALSA or write USB. Dock access claims only
/// vendor interface 3; no driver detach, reset or alternate-setting changes.
/// A raw write requires separate caller consent.
pub struct VendorDevice {
    pub unit: UnitId,
    transport: Box<dyn Transport>,
    usb_info: Option<DeviceInfo>,
}
impl VendorDevice {
    pub fn scan() -> Result<Vec<(ProfileId, u8, u8)>> {
        let context = rusb::Context::new().map_err(usb_error)?;
        let devices = context.devices().map_err(usb_error)?;
        let mut identities = Vec::new();
        for device in devices.iter() {
            // An unreadable descriptor is unknown discovery, not an unplug.
            let descriptor = device.device_descriptor().map_err(usb_error)?;
            identities.push(protocol::UsbIdentity {
                vid: descriptor.vendor_id(),
                pid: descriptor.product_id(),
                bus: device.bus_number(),
                address: device.address(),
            });
        }
        Ok(protocol::supported_devices(identities))
    }
    pub fn open(unit: UnitId) -> Result<Self> {
        let context = rusb::Context::new().map_err(usb_error)?;
        let devices = context.devices().map_err(usb_error)?;
        let p = unit.profile.profile();
        for device in devices.iter() {
            if device.bus_number() != unit.bus || device.address() != unit.address {
                continue;
            }
            let descriptor = device.device_descriptor().map_err(usb_error)?;
            if descriptor.vendor_id() != p.vid || descriptor.product_id() != p.pid {
                return Err(OperationError::new(
                    ErrorCode::Identity,
                    "USB address now belongs to another device",
                ));
            }
            let handle = device.open().map_err(usb_error)?;
            let (windex, usb_info) = if let Some(legacy) = p.legacy {
                (legacy.windex, None)
            } else {
                // rusb releases this claim when the captured handle is dropped.
                handle.claim_interface(3).map_err(usb_error)?;
                if unit.profile == ProfileId::XlrDockMk2 {
                    let bank = detect_dock_bank(|bank, selector, bytes| {
                        handle.read_control(
                            0xc1,
                            1,
                            selector,
                            bank,
                            bytes,
                            protocol::TRANSFER_TIMEOUT,
                        )
                    })?;
                    let serial = if descriptor.serial_number_string_index().is_some() {
                        handle
                            .read_serial_number_string_ascii(&descriptor)
                            .map_err(usb_error)?
                    } else {
                        String::new()
                    };
                    let info = DeviceInfo {
                        api: "Unavailable".into(),
                        firmware: "Unavailable".into(),
                        serial,
                    };
                    (bank, Some(info))
                } else {
                    // The Wave XLR MK.2 supplies its serial in vendor identity block 0.
                    (0x0203, None)
                }
            };
            return Ok(Self {
                unit,
                usb_info,
                transport: Box::new(UsbTransport {
                    handle,
                    profile: unit.profile,
                    windex,
                    timed_out: false,
                }),
            });
        }
        Err(OperationError::unavailable("Captured USB device is absent"))
    }
    /// Returns the actual transfer length, including valid short diagnostic dumps.
    pub fn read_raw(&mut self, selector: u16, bytes: &mut [u8]) -> Result<usize> {
        if bytes.is_empty() || bytes.len() > u16::MAX as usize {
            return Err(OperationError::invalid(
                "USB read length must be in 1..65535",
            ));
        }
        let length = if self.unit.profile == ProfileId::WaveXlrMk2
            && matches!(
                selector,
                openwave_core::hardware_status::BLOCK
                    | openwave_core::hardware_meters::BLOCK
                    | openwave_core::hardware_led::BLOCK
            ) {
            let firmware = self.read_info()?.firmware;
            if !openwave_core::hardware_status::supported(self.unit.profile, &firmware) {
                return Err(OperationError::new(
                    ErrorCode::Unsupported,
                    "Extended blocks require MK.2 firmware 1.0.15 or newer in the 1.x family",
                ));
            }
            bytes.len().min(match selector {
                openwave_core::hardware_status::BLOCK => openwave_core::hardware_status::LENGTH,
                openwave_core::hardware_meters::BLOCK => openwave_core::hardware_meters::LENGTH,
                _ => openwave_core::hardware_led::LENGTH,
            })
        } else if matches!(
            self.unit.profile,
            ProfileId::WaveXlrMk2 | ProfileId::XlrDockMk2
        ) {
            let blocks = if self.unit.profile == ProfileId::WaveXlrMk2 {
                protocol::WAVE_XLR_MK2_BLOCKS.as_slice()
            } else {
                protocol::DOCK_BLOCKS.as_slice()
            };
            let (_, _, length) = blocks
                .iter()
                .find(|(_, block, _)| *block == selector)
                .ok_or_else(|| {
                    OperationError::new(
                        ErrorCode::Unsupported,
                        "Unknown vendor block; only documented profile blocks are enabled",
                    )
                })?;
            bytes.len().min(*length)
        } else {
            bytes.len()
        };
        let count = self.transport.read(selector, &mut bytes[..length])?;
        if count > length {
            return Err(OperationError::invalid("USB transfer exceeded buffer"));
        }
        Ok(count)
    }
    fn read_capture_block(&mut self) -> Result<[u8; openwave_core::capture_tap::LENGTH]> {
        use openwave_core::{capture_tap, hardware_status};
        if self.unit.profile != ProfileId::WaveXlrMk2
            || !hardware_status::supported(self.unit.profile, &self.read_info()?.firmware)
        {
            return Err(OperationError::new(
                ErrorCode::Unsupported,
                "Raw capture requires MK.2 firmware 1.0.15 or newer in the 1.x family",
            ));
        }
        let mut bytes = [0; capture_tap::LENGTH];
        let count = self.read_raw(capture_tap::BLOCK, &mut bytes)?;
        if count != bytes.len() {
            return Err(short_transfer(count, bytes.len()));
        }
        Ok(bytes)
    }

    fn write_capture_block(
        &mut self,
        bytes: &[u8; openwave_core::capture_tap::LENGTH],
    ) -> Result<()> {
        let count = self
            .transport
            .write(openwave_core::capture_tap::BLOCK, bytes)?;
        if count != bytes.len() {
            return Err(short_transfer(count, bytes.len()));
        }
        if self.read_capture_block()? != *bytes {
            return Err(OperationError::unavailable(
                "MK.2 capture tap readback mismatch",
            ));
        }
        Ok(())
    }

    /// Run under the serialized device owner, including the capture callback.
    /// The callback must honor cancellation; no other USB owner may run meanwhile.
    /// Used by the calibration worker through the incarnation-scoped capture queue.
    pub fn with_raw_capture<T>(&mut self, capture: impl FnOnce() -> Result<T>) -> Result<T> {
        self.with_raw_capture_reference(None, capture)
    }
    fn with_raw_capture_reference<T>(
        &mut self,
        reference: Option<InputReference>,
        capture: impl FnOnce() -> Result<T>,
    ) -> Result<T> {
        use openwave_core::capture_tap::{self, CaptureTap};
        let before = self.read_capture_block()?;
        match capture_tap::decode(&before)? {
            CaptureTap::Unknown => {
                return Err(OperationError::new(
                    ErrorCode::Unsupported,
                    "Unknown MK.2 capture tap; raw capture refused",
                ));
            }
            CaptureTap::BeforeDsp | CaptureTap::AfterDsp { .. } => {}
        }
        let original = before[4] & 3;
        let input = self.read_config()?.state();
        if reference.is_some_and(|expected| expected != InputReference::from_state(&input)) {
            return Err(OperationError::invalid(
                "Microphone input no longer matches the calibration session",
            ));
        }
        if input.muted {
            return Err(OperationError::invalid(
                "Unmute the microphone before calibration",
            ));
        }
        let mut raw = before;
        raw[4] &= !3;
        // Even a failed acknowledgement may have changed the device. Restore
        // from a fresh read on every exit after attempting the first write.
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            if original != 0 {
                self.write_capture_block(&raw)?;
            }
            let result = capture()?;
            let after = self.read_config()?.state();
            if (input.gain_raw, input.muted, input.phantom)
                != (after.gain_raw, after.muted, after.phantom)
            {
                return Err(OperationError::invalid(
                    "Microphone gain, mute or phantom power changed during capture; repeat calibration",
                ));
            }
            Ok(result)
        }));
        let restoration = (|| {
            if original == 0 {
                return Ok(());
            }
            let mut current = self.read_capture_block()?;
            match current[4] & 3 {
                tap if tap == original => return Ok(()),
                0 => {}
                _ => {
                    return Err(OperationError::unavailable(
                        "MK.2 capture tap changed externally; restoration refused",
                    ));
                }
            }
            current[4] = (current[4] & !3) | original;
            self.write_capture_block(&current)
        })();
        match result {
            Ok(result) => match restoration {
                Ok(()) => result,
                Err(error) => Err(OperationError::unavailable(format!(
                    "MK.2 capture tap restoration failed: {error}; capture: {}",
                    result
                        .as_ref()
                        .map(|_| "completed".to_owned())
                        .unwrap_or_else(|e| e.to_string())
                ))),
            },
            Err(panic) => {
                if let Err(error) = restoration {
                    eprintln!("MK.2 capture tap restoration failed during panic: {error}");
                }
                std::panic::resume_unwind(panic)
            }
        }
    }

    /// Apply an explicitly accepted calibration gain while holding this owner.
    /// A failed acknowledgement/readback is reported, never retried or rolled back.
    pub fn apply_calibration_gain(
        &mut self,
        reference: InputReference,
        gain_db: u16,
    ) -> Result<DeviceState> {
        if gain_db > 80 || reference.gain_raw > 80 || reference.muted {
            return Err(OperationError::invalid(
                "Calibration requires an unmuted MK.2 input and gain in 0..80 dB",
            ));
        }
        if self.unit.profile != ProfileId::WaveXlrMk2
            || !openwave_core::hardware_status::supported(
                self.unit.profile,
                &self.read_info()?.firmware,
            )
        {
            return Err(OperationError::new(
                ErrorCode::Unsupported,
                "Calibration gain requires supported Wave XLR MK.2 firmware",
            ));
        }
        let before = self.read_config()?;
        let state = before.state();
        if InputReference::from_state(&state) != reference {
            return Err(OperationError::invalid(
                "Microphone input changed since calibration; repeat the measurements",
            ));
        }
        if state.hardware_gain_lock != Some(false) {
            return Err(OperationError::invalid(
                "Disable the device gain lock before applying calibration gain",
            ));
        }
        let mut desired = before.clone();
        desired.apply(DeviceSetting::GainRaw(gain_db))?;
        if desired.as_bytes() == before.as_bytes() {
            return Ok(state);
        }
        self.write_changes(&before, &desired)?;
        let observed = self.read_config()?;
        if observed.as_bytes() != desired.as_bytes() {
            return Err(OperationError::unavailable(
                "Calibration gain readback differs from the accepted settings",
            ));
        }
        Ok(observed.state())
    }

    /// Apply an explicitly reviewed onboard dynamics proposal under this owner.
    /// Reject changes to measured input or reviewed dynamics; preserve all other
    /// fresh device settings. Uncertain writes are neither retried nor reversed.
    pub fn apply_calibration_dynamics(
        &mut self,
        reference: Mk2DynamicsReference,
        settings: Mk2DynamicsSettings,
    ) -> Result<DeviceState> {
        reference.validate()?;
        settings.validate()?;
        if self.unit.profile != ProfileId::WaveXlrMk2
            || !openwave_core::hardware_status::supported(
                self.unit.profile,
                &self.read_info()?.firmware,
            )
        {
            return Err(OperationError::new(
                ErrorCode::Unsupported,
                "Calibration dynamics requires supported Wave XLR MK.2 firmware",
            ));
        }
        let before = self.read_config()?;
        let state = before.state();
        if Mk2DynamicsReference::from_state(&state)? != reference {
            return Err(OperationError::invalid(
                "Microphone input or dynamics changed since review; repeat calibration",
            ));
        }
        let mut desired = before.clone();
        for (parameter, value) in settings.dynamics() {
            desired.apply(DeviceSetting::HardwareDsp(parameter, value))?;
        }
        desired.apply(DeviceSetting::Expander(true))?;
        desired.apply(DeviceSetting::Compressor(true))?;
        if desired.as_bytes() == before.as_bytes() {
            return Ok(state);
        }
        self.write_changes(&before, &desired)?;
        let observed = self.read_config()?;
        if observed.as_bytes() != desired.as_bytes() {
            return Err(OperationError::unavailable(
                "Calibration dynamics readback differs from the accepted settings",
            ));
        }
        Ok(observed.state())
    }

    /// One verified settings-block transaction for explicitly reviewed EQ.
    pub fn apply_calibration_eq(
        &mut self,
        reference: openwave_core::calibration::Mk2EqReference,
        equalizer: openwave_core::hardware_eq::Equalizer,
        low_cut: bool,
    ) -> Result<DeviceState> {
        use openwave_core::calibration::Mk2EqReference;
        reference.validate()?;
        equalizer.validate_exact()?;
        if self.unit.profile != ProfileId::WaveXlrMk2
            || !openwave_core::hardware_status::supported(
                self.unit.profile,
                &self.read_info()?.firmware,
            )
        {
            return Err(OperationError::new(
                ErrorCode::Unsupported,
                "Calibration EQ requires supported Wave XLR MK.2 firmware",
            ));
        }
        let before = self.read_config()?;
        let state = before.state();
        if Mk2EqReference::from_state(&state)? != reference {
            return Err(OperationError::invalid(
                "Microphone input or EQ changed since review; repeat calibration",
            ));
        }
        let mut desired = before.clone();
        for (index, band) in equalizer.bands.into_iter().enumerate() {
            desired.apply(DeviceSetting::HardwareEqBand(index as u8, band))?;
        }
        desired.apply(DeviceSetting::HardwareEqEnabled(equalizer.enabled))?;
        desired.apply(DeviceSetting::LowCut(low_cut))?;
        if desired.as_bytes() == before.as_bytes() {
            return Ok(state);
        }
        self.write_changes(&before, &desired)?;
        let observed = self.read_config()?;
        if observed.as_bytes() != desired.as_bytes() {
            return Err(OperationError::unavailable(
                "Calibration EQ readback differs from the accepted settings",
            ));
        }
        Ok(observed.state())
    }

    /// Exact-length LED observation, restricted to the measured model/firmware.
    pub fn read_led(&mut self) -> Result<openwave_core::hardware_led::LedBlock> {
        use openwave_core::{hardware_led, hardware_status};
        if self.unit.profile != ProfileId::WaveXlrMk2
            || !hardware_status::supported(self.unit.profile, &self.read_info()?.firmware)
        {
            return Err(OperationError::new(
                ErrorCode::Unsupported,
                "LED controls require MK.2 firmware 1.0.15 or newer in the 1.x family",
            ));
        }
        let mut bytes = [0; hardware_led::LENGTH];
        let count = self.read_raw(hardware_led::BLOCK, &mut bytes)?;
        hardware_led::LedBlock::decode(&bytes[..count])
    }

    /// Caller holds the device owner. Validate, read, preserve, write, verify.
    pub fn apply_led(
        &mut self,
        changes: &[openwave_core::hardware_led::Change],
    ) -> Result<openwave_core::hardware_led::LedBlock> {
        use openwave_core::hardware_led;
        for change in changes {
            change.validate()?;
        }
        let before = self.read_led()?;
        let mut desired = before.clone();
        desired.apply(changes)?;
        if desired == before {
            return Ok(before);
        }
        let count = self
            .transport
            .write(hardware_led::BLOCK, desired.as_bytes())?;
        if count != hardware_led::LENGTH {
            return Err(short_transfer(count, hardware_led::LENGTH));
        }
        let observed = self.read_led()?;
        if observed != desired {
            return Err(OperationError::unavailable(
                "MK.2 LED readback differs from requested settings",
            ));
        }
        Ok(observed)
    }

    /// Writes a real unchanged or patched profile config, never an arbitrary block.
    pub fn write_config_raw(&mut self, bytes: &[u8]) -> Result<()> {
        let (selector, length) = self
            .unit
            .profile
            .profile()
            .legacy
            .map_or((4, 38), |legacy| (legacy.wvalue_config, legacy.config_len));
        if bytes.len() != length {
            return Err(OperationError::invalid(
                "Invalid primary config block length",
            ));
        }
        let count = self.transport.write(selector, bytes)?;
        if count != bytes.len() {
            return Err(short_transfer(count, bytes.len()));
        }
        Ok(())
    }
    pub fn read_config(&mut self) -> Result<ConfigBuffer> {
        if matches!(
            self.unit.profile,
            ProfileId::WaveXlrMk2 | ProfileId::XlrDockMk2
        ) {
            let (mut settings, mut headphones, mut monitor) = ([0; 38], [0; 2], [0; 6]);
            let s = self.read_raw(4, &mut settings)?;
            let h = self.read_raw(5, &mut headphones)?;
            let m = self.read_raw(1, &mut monitor)?;
            let config = ConfigBuffer::decode_vendor(
                self.unit.profile,
                &settings[..s],
                &headphones[..h],
                &monitor[..m],
            )?;
            return Ok(if self.unit.profile == ProfileId::WaveXlrMk2 {
                config.with_firmware(&self.read_info()?.firmware)
            } else {
                config
            });
        }
        let mut bytes = [0; protocol::MAX_CONFIG_LEN];
        let p = self.unit.profile.profile().legacy.expect("legacy profile");
        let count = self.read_raw(p.wvalue_config, &mut bytes[..p.config_len])?;
        ConfigBuffer::decode(self.unit.profile, &bytes[..count])
    }
    pub fn read_info(&mut self) -> Result<DeviceInfo> {
        if let Some(info) = &self.usb_info {
            return Ok(info.clone());
        }
        let mut bytes = [0; protocol::MAX_INFO_LEN];
        if self.unit.profile == ProfileId::WaveXlrMk2 {
            let count = self.transport.read(0, &mut bytes)?;
            let info = protocol::decode_wave_xlr_mk2_info(&bytes[..count])?;
            self.usb_info = Some(info.clone());
            return Ok(info);
        }
        let p = self.unit.profile.profile().legacy.ok_or_else(|| {
            OperationError::new(
                ErrorCode::Unsupported,
                "Dock metadata requires USB descriptors",
            )
        })?;
        let count = self.read_raw(p.wvalue_devinfo, &mut bytes[..p.devinfo_len])?;
        protocol::decode_device_info(self.unit.profile, &bytes[..count])
    }
    fn read_mk2_meters(&mut self) -> Result<Option<openwave_core::hardware_meters::Meters>> {
        use openwave_core::{hardware_meters, hardware_status};
        if self.unit.profile != ProfileId::WaveXlrMk2
            || !hardware_status::supported(self.unit.profile, &self.read_info()?.firmware)
        {
            return Ok(None);
        }
        let mut bytes = [0; hardware_meters::LENGTH];
        let count = self.read_raw(hardware_meters::BLOCK, &mut bytes)?;
        hardware_meters::decode(&bytes[..count]).map(Some)
    }

    fn read_status(&mut self) -> Result<Option<openwave_core::hardware_status::Status>> {
        use openwave_core::hardware_status;
        if self.unit.profile != ProfileId::WaveXlrMk2 {
            return Ok(None);
        }
        if !hardware_status::supported(self.unit.profile, &self.read_info()?.firmware) {
            return Ok(None);
        }
        let mut bytes = [0; hardware_status::LENGTH];
        let count = self.read_raw(hardware_status::BLOCK, &mut bytes)?;
        hardware_status::decode(&bytes[..count]).map(Some)
    }
    pub fn read_meters(&mut self) -> Result<MeterLevels> {
        let mut bytes = [0; protocol::MAX_METER_LEN];
        let p = self.unit.profile.profile().legacy.ok_or_else(|| {
            OperationError::new(
                ErrorCode::Unsupported,
                "Dock vendor meters are not mapped; use PCM meters",
            )
        })?;
        let count = self.read_raw(p.wvalue_meter, &mut bytes[..p.meter_len])?;
        protocol::decode_meters(self.unit.profile, &bytes[..count])
    }
    fn write_changes(&mut self, before: &ConfigBuffer, after: &ConfigBuffer) -> Result<bool> {
        if before.profile() != self.unit.profile || after.profile() != self.unit.profile {
            return Err(OperationError::new(
                ErrorCode::Identity,
                "Config belongs to another profile",
            ));
        }
        let mut wrote = false;
        for ((_, previous), (selector, bytes)) in before.blocks().zip(after.blocks()) {
            // Vendor controls must not rewrite unrelated blocks.
            if previous != bytes {
                let count = self.transport.write(selector, bytes)?;
                if count != bytes.len() {
                    return Err(short_transfer(count, bytes.len()));
                }
                wrote = true;
            }
        }
        Ok(wrote)
    }
}
fn usb_error(error: rusb::Error) -> OperationError {
    OperationError::unavailable(format!("USB discovery/open: {error}"))
}
fn short_transfer(actual: usize, expected: usize) -> OperationError {
    OperationError::unavailable(format!("Incomplete USB write ({actual}/{expected} bytes)"))
}

fn card_identities(root: &Path, unit: UnitId) -> Result<Vec<AlsaCardIdentity>> {
    let mut cards = Vec::new();
    let profile = unit.profile.profile();
    for entry in fs::read_dir(root)? {
        let entry = entry?;
        let name = entry.file_name();
        let Some(card) = name
            .to_str()
            .and_then(|s| s.strip_prefix("card"))
            .and_then(|s| s.parse::<u32>().ok())
        else {
            continue;
        };
        let id_path = entry.path().join("usbid");
        let id = match fs::read_to_string(id_path) {
            Ok(id) => id,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
            Err(e) => return Err(e.into()),
        };
        // Only proven unrelated products may omit bus metadata. A malformed
        // possible target must still prevent authority from being established.
        if AlsaCardIdentity::parse_usb_id(&id)? != (profile.vid, profile.pid) {
            continue;
        }
        let bus = fs::read_to_string(entry.path().join("usbbus"))?;
        cards.push(AlsaCardIdentity::parse(card, &id, &bus)?);
    }
    Ok(cards)
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Field {
    Mute,
    Headphone,
    Gain,
}
impl Field {
    const ALL: [Self; 3] = [Self::Mute, Self::Headphone, Self::Gain];
    fn index(self) -> usize {
        match self {
            Self::Mute => 0,
            Self::Headphone => 1,
            Self::Gain => 2,
        }
    }
    fn enabled(self, profile: ProfileId) -> bool {
        let p = profile.profile();
        match self {
            Self::Mute => p.sync_alsa_mute,
            Self::Headphone => p.sync_alsa_hp,
            Self::Gain => p.sync_alsa_gain,
        }
    }
    fn firmware(self, state: &DeviceState, profile: ProfileId) -> i32 {
        match self {
            Self::Mute => i32::from(state.muted),
            Self::Headphone => (state.hp_volume_db * f64::from(profile.profile().hp_scale)) as i32,
            Self::Gain => i32::from(state.gain_raw),
        }
    }
    fn alsa(self, firmware: i32, profile: ProfileId) -> i32 {
        match self {
            Self::Mute => firmware,
            Self::Headphone => protocol::fw_hp_to_alsa(profile, firmware as i16),
            Self::Gain => protocol::fw_gain_to_alsa(profile, firmware as u16),
        }
    }
    fn setting(self, alsa: i32, profile: ProfileId) -> DeviceSetting {
        match self {
            Self::Mute => DeviceSetting::Mute(alsa != 0),
            Self::Headphone => DeviceSetting::HeadphoneDb(
                f64::from(protocol::alsa_hp_to_fw(profile, alsa))
                    / f64::from(profile.profile().hp_scale),
            ),
            Self::Gain => DeviceSetting::GainRaw(
                (f64::from(alsa) * 0.5 * f64::from(profile.profile().gain_scale)) as u16,
            ),
        }
    }
}
trait Alsa: Send {
    /// Rediscover incomplete roles; true requires reasserting firmware intent.
    fn refresh(&mut self, _now: Instant) -> Result<bool> {
        Ok(false)
    }
    fn expected(&self, field: Field, value: i32) -> Result<i32>;
    fn read(&mut self, field: Field) -> Result<i32>;
    /// Success means the returned control value confirms the clamped write.
    fn write(&mut self, field: Field, value: i32) -> Result<()>;
}
struct CardControls {
    unit: UnitId,
    card: u32,
    controls: AlsaControls,
    runner: CommandRunner,
    root: PathBuf,
    last_discovery: Instant,
}
impl CardControls {
    fn open(unit: UnitId) -> Result<Self> {
        Self::open_at(unit, Path::new("/proc/asound"), CommandRunner::default())
    }
    fn open_at(unit: UnitId, root: &Path, runner: CommandRunner) -> Result<Self> {
        let cards = card_identities(root, unit)?;
        let card = protocol::card_for_unit(unit, &cards).ok_or_else(|| {
            OperationError::unavailable("Exact USB ALSA interface is not ready or is ambiguous")
        })?;
        let mut result = Self {
            unit,
            card,
            controls: AlsaControls::default(),
            runner,
            root: root.to_owned(),
            last_discovery: Instant::now(),
        };
        result.discover()?;
        Ok(result)
    }
    fn control(&self, field: Field) -> Result<AlsaControl> {
        match field {
            Field::Mute => self.controls.mute,
            Field::Headphone => self.controls.hp_volume,
            Field::Gain => self.controls.gain,
        }
        .ok_or_else(|| {
            OperationError::unavailable(format!("ALSA {field:?} control is unavailable"))
        })
    }
    fn complete(&self) -> bool {
        Field::ALL.into_iter().all(|field| {
            if !field.enabled(self.unit.profile) {
                return true;
            }
            let control = match field {
                Field::Mute => self.controls.mute,
                Field::Headphone => self.controls.hp_volume,
                Field::Gain => self.controls.gain,
            };
            control.is_some_and(|control| {
                field == Field::Mute || control.range.is_some_and(|range| range.min <= range.max)
            })
        })
    }
    fn discover(&mut self) -> Result<bool> {
        let contents = self.command(vec!["contents".into()])?;
        // Do not admit output collected across a card replacement.
        self.validate_identity()?;
        let controls = protocol::parse_alsa_controls(&contents);
        let changed = controls != self.controls;
        self.controls = controls;
        Ok(changed)
    }
    fn validate_identity(&self) -> Result<()> {
        if protocol::card_for_unit(self.unit, &card_identities(&self.root, self.unit)?)
            != Some(self.card)
        {
            return Err(OperationError::new(
                ErrorCode::Identity,
                "ALSA card identity changed",
            ));
        }
        Ok(())
    }
    fn command(&self, args: Vec<String>) -> Result<String> {
        // Revalidate before every command; a recycled card number is not authority.
        self.validate_identity()?;
        let mut full = vec!["-c".into(), self.card.to_string()];
        full.extend(args);
        let output = self.runner.run("amixer", &full, COMMAND_TIMEOUT)?;
        String::from_utf8(output.stdout)
            .map_err(|_| OperationError::invalid("Invalid ALSA control output"))
    }
    fn value(field: Field, output: &str) -> Result<i32> {
        match field {
            Field::Mute => protocol::parse_alsa_mute(output).map(i32::from),
            _ => protocol::parse_alsa_volume(output),
        }
        .ok_or_else(|| OperationError::unavailable("ALSA control value is unknown"))
    }
}
impl Alsa for CardControls {
    fn refresh(&mut self, now: Instant) -> Result<bool> {
        if self.complete() || now.duration_since(self.last_discovery) < ALSA_POLL {
            return Ok(false);
        }
        self.last_discovery = now;
        self.discover()
    }
    fn expected(&self, field: Field, value: i32) -> Result<i32> {
        let control = self.control(field)?;
        if field == Field::Mute {
            Ok(value)
        } else {
            control.clamp(value)
        }
    }
    fn read(&mut self, field: Field) -> Result<i32> {
        let control = self.control(field)?;
        Self::value(
            field,
            &self.command(vec!["cget".into(), format!("numid={}", control.numid)])?,
        )
    }
    fn write(&mut self, field: Field, value: i32) -> Result<()> {
        let control = self.control(field)?;
        let value = self.expected(field, value)?;
        let argument = if field == Field::Mute {
            if value != 0 {
                "off".into()
            } else {
                "on".into()
            }
        } else {
            value.to_string()
        };
        let output = self.command(vec![
            "cset".into(),
            format!("numid={}", control.numid),
            argument,
        ])?;
        if Self::value(field, &output)? != value {
            return Err(OperationError::unavailable(
                "ALSA mirror write was not confirmed",
            ));
        }
        Ok(())
    }
}

#[derive(Default)]
struct Mirror {
    last: Option<DeviceState>,
    pending: [Option<i32>; 3],
    last_read: Option<Instant>,
}
impl Mirror {
    fn observe(
        &mut self,
        config: &mut ConfigBuffer,
        alsa: &mut dyn Alsa,
        now: Instant,
    ) -> (bool, Vec<OperationIssue>) {
        let profile = config.profile();
        let state = config.state();
        let read_due = self
            .last_read
            .is_none_or(|last| now.duration_since(last) >= ALSA_POLL);
        if read_due {
            self.last_read = Some(now);
        }
        let mut dirty = false;
        let mut errors = Vec::new();
        let rediscovered = match alsa.refresh(now) {
            Ok(changed) => changed,
            Err(error) => {
                // A failed discovery cannot discharge firmware mirror intent,
                // even when this is the first otherwise successful vendor poll.
                for field in Field::ALL {
                    if field.enabled(profile) {
                        self.pending[field.index()] =
                            Some(field.alsa(field.firmware(&state, profile), profile));
                    }
                }
                errors.push(OperationIssue {
                    target: "ALSA controls".into(),
                    message: error.to_string(),
                });
                return (false, errors);
            }
        };
        for field in Field::ALL {
            if !field.enabled(profile) {
                continue;
            }
            let value = field.firmware(&state, profile);
            let changed = self
                .last
                .as_ref()
                .is_none_or(|last| field.firmware(last, profile) != value);
            if changed || rediscovered {
                self.pending[field.index()] = Some(field.alsa(value, profile));
            }
            let result = if let Some(pending) = self.pending[field.index()] {
                // Never consume a stale read in the poll which resolves a mirror.
                alsa.write(field, pending).map(|()| {
                    self.pending[field.index()] = None;
                })
            } else if read_due && field != Field::Gain {
                alsa.read(field).and_then(|observed| {
                    if observed != alsa.expected(field, field.alsa(value, profile))? {
                        config.apply(field.setting(observed, profile))?;
                        dirty = true;
                    }
                    Ok(())
                })
            } else {
                Ok(())
            };
            if let Err(error) = result {
                errors.push(OperationIssue {
                    target: format!("ALSA {field:?}"),
                    message: error.to_string(),
                });
            }
        }
        (dirty, errors)
    }
    fn committed(&mut self, state: DeviceState) {
        self.last = Some(state);
    }
    fn requested(&mut self, state: &DeviceState, profile: ProfileId, settings: &[DeviceSetting]) {
        for setting in settings {
            let field = match setting {
                DeviceSetting::Mute(_) => Field::Mute,
                DeviceSetting::HeadphoneDb(_) => Field::Headphone,
                DeviceSetting::GainRaw(_) => Field::Gain,
                _ => continue,
            };
            if field.enabled(profile) {
                self.pending[field.index()] =
                    Some(field.alsa(field.firmware(state, profile), profile));
            }
        }
    }
}
trait UnitBackend: Send {
    fn info(&mut self) -> Result<DeviceInfo>;
    fn poll(&mut self) -> Result<(DeviceState, Vec<OperationIssue>)>;
    fn apply(&mut self, settings: &[DeviceSetting]) -> Result<DeviceState>;
    fn capture(
        &mut self,
        _reference: InputReference,
        _capture: CaptureOperation,
    ) -> Result<Vec<u8>> {
        Err(OperationError::new(
            ErrorCode::Unsupported,
            "Raw capture is unavailable for this backend",
        ))
    }
    fn unresponsive(&self) -> bool;
}
struct SyncedDevice {
    vendor: VendorDevice,
    alsa: Option<Box<dyn Alsa>>,
    mirror: Mirror,
}
impl UnitBackend for SyncedDevice {
    fn capture(&mut self, reference: InputReference, capture: CaptureOperation) -> Result<Vec<u8>> {
        self.vendor
            .with_raw_capture_reference(Some(reference), capture)
    }
    fn info(&mut self) -> Result<DeviceInfo> {
        self.vendor.read_info()
    }
    fn poll(&mut self) -> Result<(DeviceState, Vec<OperationIssue>)> {
        let mut config = self.vendor.read_config()?;
        let (dirty, errors) = if let Some(alsa) = self.alsa.as_mut() {
            self.mirror
                .observe(&mut config, alsa.as_mut(), Instant::now())
        } else {
            (false, Vec::new())
        };
        if dirty {
            self.vendor.write_config_raw(config.as_bytes())?;
        }
        let mut state = config.state();
        state.hardware_status = match self.vendor.read_status() {
            Ok(status) => status.map(openwave_core::model::Observation::Known),
            Err(error) => Some(openwave_core::model::Observation::Unknown(error)),
        };
        state.hardware_meters = match self.vendor.read_mk2_meters() {
            Ok(meters) => meters.map(openwave_core::model::Observation::Known),
            Err(error) => Some(openwave_core::model::Observation::Unknown(error)),
        };
        if self.vendor.unit.profile == ProfileId::WaveXlrMk2
            && openwave_core::hardware_status::supported(
                self.vendor.unit.profile,
                &self.vendor.read_info()?.firmware,
            )
        {
            state.hardware_led = Some(match self.vendor.read_led() {
                Ok(led) => {
                    if let Some(mode) = led.dial_mode() {
                        state.knob_mode = mode;
                    }
                    Observation::Known(led)
                }
                Err(error) => Observation::Unknown(error),
            });
        }
        self.mirror.committed(state.clone());
        Ok((state, errors))
    }
    fn apply(&mut self, settings: &[DeviceSetting]) -> Result<DeviceState> {
        // All validation precedes any transfer; one reserved-byte-preserving RMW.
        for setting in settings {
            protocol::validate_setting(self.vendor.unit.profile, *setting)?;
            if matches!(setting, DeviceSetting::AdjustGainIfUnlocked(_)) && settings.len() != 1 {
                return Err(OperationError::invalid(
                    "External gain requires a separate operation",
                ));
            }
        }
        if settings
            .iter()
            .any(|setting| matches!(setting, DeviceSetting::CalibrationGain { .. }))
        {
            let [DeviceSetting::CalibrationGain { reference, gain_db }] = settings else {
                return Err(OperationError::invalid(
                    "Calibration gain requires a separate operation",
                ));
            };
            let state = self.vendor.apply_calibration_gain(*reference, *gain_db)?;
            self.mirror.committed(state.clone());
            return Ok(state);
        }
        if settings
            .iter()
            .any(|setting| matches!(setting, DeviceSetting::CalibrationDynamics { .. }))
        {
            let [
                DeviceSetting::CalibrationDynamics {
                    reference,
                    settings,
                },
            ] = settings
            else {
                return Err(OperationError::invalid(
                    "Calibration dynamics requires a separate operation",
                ));
            };
            let state = self
                .vendor
                .apply_calibration_dynamics(*reference, *settings)?;
            self.mirror.committed(state.clone());
            return Ok(state);
        }
        if settings
            .iter()
            .any(|setting| matches!(setting, DeviceSetting::CalibrationEq { .. }))
        {
            let [
                DeviceSetting::CalibrationEq {
                    reference,
                    equalizer,
                    low_cut,
                },
            ] = settings
            else {
                return Err(OperationError::invalid(
                    "Calibration EQ requires a separate operation",
                ));
            };
            let state = self
                .vendor
                .apply_calibration_eq(*reference, *equalizer, *low_cut)?;
            self.mirror.committed(state.clone());
            return Ok(state);
        }
        let led_changes: Vec<_> = settings
            .iter()
            .filter_map(|setting| match setting {
                DeviceSetting::HardwareLed(change) => Some(*change),
                _ => None,
            })
            .collect();
        if !led_changes.is_empty() {
            if led_changes.len() != settings.len() {
                return Err(OperationError::invalid(
                    "LED and audio changes require separate operations",
                ));
            }
            let mut state = self.vendor.read_config()?.state();
            state.hardware_led = Some(Observation::Known(self.vendor.apply_led(&led_changes)?));
            self.mirror.committed(state.clone());
            return Ok(state);
        }
        let mut config = self.vendor.read_config()?;
        let before = self
            .vendor
            .unit
            .profile
            .profile()
            .legacy
            .is_none()
            .then(|| config.clone());
        for setting in settings {
            config.apply(*setting)?;
        }
        if let Some(before) = before {
            let wrote = self.vendor.write_changes(&before, &config)?;
            if wrote && self.vendor.unit.profile == ProfileId::WaveXlrMk2 {
                let verification_error = |error| {
                    OperationError::unavailable(format!(
                        "Could not verify MK.2 settings write: {error}"
                    ))
                };
                let observed = self.vendor.read_config().map_err(verification_error)?;
                // Applying the ordered batch in memory verifies its final values
                // while leaving unrelated physical changes in the readback intact.
                let mut expected = observed.clone();
                for &setting in settings {
                    // The lock precondition was checked before writing. A lock
                    // set afterward does not invalidate matching gain readback.
                    let setting = match setting {
                        DeviceSetting::AdjustGainIfUnlocked(_) => {
                            DeviceSetting::GainRaw(config.state().gain_raw)
                        }
                        setting => setting,
                    };
                    expected.apply(setting).map_err(verification_error)?;
                }
                if observed.blocks().ne(expected.blocks()) {
                    return Err(OperationError::unavailable(
                        "MK.2 settings readback differs from requested settings",
                    ));
                }
                config = observed;
            }
        } else {
            self.vendor.write_config_raw(config.as_bytes())?;
        }
        let state = config.state();
        self.mirror
            .requested(&state, self.vendor.unit.profile, settings);
        self.mirror.committed(state.clone());
        // Next ordinary poll retries pending fields and reports degraded sync.
        Ok(state)
    }
    fn unresponsive(&self) -> bool {
        self.vendor.transport.unresponsive()
    }
}
trait DeviceFactory: Send + Sync {
    fn scan(&self) -> Result<Vec<(ProfileId, u8, u8)>>;
    fn open(&self, unit: UnitId) -> Result<Box<dyn UnitBackend>>;
}
struct NativeFactory;
impl DeviceFactory for NativeFactory {
    fn scan(&self) -> Result<Vec<(ProfileId, u8, u8)>> {
        VendorDevice::scan()
    }
    fn open(&self, unit: UnitId) -> Result<Box<dyn UnitBackend>> {
        let vendor = VendorDevice::open(unit)?;
        let alsa = if unit.profile.profile().legacy.is_some() {
            Some(Box::new(CardControls::open(unit)?) as Box<dyn Alsa>)
        } else {
            None
        };
        Ok(Box::new(SyncedDevice {
            vendor,
            alsa,
            mirror: Mirror::default(),
        }))
    }
}

type CaptureOperation = Box<dyn FnOnce() -> Result<Vec<u8>> + Send>;
enum Job {
    Settings {
        id: u64,
        settings: Vec<DeviceSetting>,
    },
    Capture {
        reference: InputReference,
        operation: CaptureOperation,
        cancel: Arc<AtomicBool>,
        reply: mpsc::Sender<Result<Vec<u8>>>,
    },
}
#[derive(Default)]
struct QueueState {
    ready: bool,
    retiring: bool,
    unplugged: bool,
    jobs: VecDeque<Job>,
    capture_cancel: Option<Arc<AtomicBool>>,
}
#[derive(Default)]
struct Queue {
    state: Mutex<QueueState>,
    wake: Condvar,
}
impl Queue {
    fn lock_state(&self) -> std::sync::MutexGuard<'_, QueueState> {
        match self.state.lock() {
            Ok(state) => state,
            Err(poisoned) => {
                // Recovery permits only cancellation/draining, never more I/O.
                let mut state = poisoned.into_inner();
                state.ready = false;
                state.retiring = true;
                if let Some(cancel) = &state.capture_cancel {
                    cancel.store(true, Ordering::Release);
                }
                self.wake.notify_all();
                state
            }
        }
    }
    fn set_ready(&self, ready: bool) -> Result<bool> {
        let mut state = self.lock_state();
        if self.state.is_poisoned() {
            return Err(poisoned_owner());
        }
        if state.retiring {
            return Ok(false);
        }
        state.ready = ready;
        Ok(true)
    }
    fn retire(&self) {
        let mut state = self.lock_state();
        state.ready = false;
        state.retiring = true;
        if let Some(cancel) = &state.capture_cancel {
            cancel.store(true, Ordering::Release);
        }
        self.wake.notify_all();
    }
}
#[derive(Default)]
struct Registry {
    stopped: bool,
    units: HashMap<UnitId, Arc<Queue>>,
}
fn lock_registry(registry: &Mutex<Registry>) -> std::sync::MutexGuard<'_, Registry> {
    match registry.lock() {
        Ok(state) => state,
        Err(poisoned) => {
            let mut state = poisoned.into_inner();
            state.stopped = true;
            for queue in state.units.values() {
                queue.retire();
            }
            state
        }
    }
}
fn poisoned_owner() -> OperationError {
    OperationError::unavailable("USB owner state was poisoned; work retired")
}
enum ManagerCommand {
    Rescan,
    Stop,
}
pub struct DeviceManager {
    registry: Arc<Mutex<Registry>>,
    sender: mpsc::Sender<ManagerCommand>,
    thread: Option<JoinHandle<Result<()>>>,
}

/// A cloneable submission handle, never a second USB owner.
#[derive(Clone)]
pub struct DeviceCaptureClient {
    registry: Arc<Mutex<Registry>>,
}
impl DeviceCaptureClient {
    /// Blocks until capture AND restoration have finished. The operation must
    /// observe this cancellation flag and bound its own process lifetime.
    pub fn capture(
        &self,
        unit: UnitId,
        reference: InputReference,
        cancel: Arc<AtomicBool>,
        operation: impl FnOnce() -> Result<Vec<u8>> + Send + 'static,
    ) -> Result<Vec<u8>> {
        if unit.profile != ProfileId::WaveXlrMk2 {
            return Err(OperationError::new(
                ErrorCode::Unsupported,
                "Raw USB tap capture requires Wave XLR MK.2",
            ));
        }
        let (reply, result) = mpsc::channel();
        {
            let registry = lock_registry(&self.registry);
            if self.registry.is_poisoned() {
                return Err(poisoned_owner());
            }
            if registry.stopped || cancel.load(Ordering::Acquire) {
                return Err(cancelled());
            }
            let queue = registry.units.get(&unit).ok_or_else(|| {
                OperationError::unavailable("Captured device incarnation is absent")
            })?;
            let mut state = queue.lock_state();
            if state.retiring || !state.ready {
                return Err(cancelled());
            }
            state.jobs.push_back(Job::Capture {
                reference,
                operation: Box::new(operation),
                cancel,
                reply,
            });
            queue.wake.notify_one();
        }
        // Returning early on cancellation would let a caller outlive restoration.
        result.recv().map_err(|_| {
            OperationError::unavailable("USB capture owner stopped before completion")
        })?
    }
}
impl DeviceManager {
    pub fn capture_client(&self) -> DeviceCaptureClient {
        DeviceCaptureClient {
            registry: self.registry.clone(),
        }
    }
    pub fn start() -> Result<(Self, mpsc::Receiver<DeviceEvent>)> {
        Self::start_with(Arc::new(NativeFactory))
    }
    /// Run the real discovery owner with no hardware candidates.
    #[cfg(test)]
    pub(crate) fn start_empty_with_scan(
        scan: impl Fn() + Send + Sync + 'static,
    ) -> Result<(Self, mpsc::Receiver<DeviceEvent>)> {
        struct EmptyFactory<F>(F);
        impl<F: Fn() + Send + Sync> DeviceFactory for EmptyFactory<F> {
            fn scan(&self) -> Result<Vec<(ProfileId, u8, u8)>> {
                (self.0)();
                Ok(Vec::new())
            }
            fn open(&self, _: UnitId) -> Result<Box<dyn UnitBackend>> {
                unreachable!("empty discovery cannot open a device")
            }
        }
        Self::start_with(Arc::new(EmptyFactory(scan)))
    }
    fn start_with(factory: Arc<dyn DeviceFactory>) -> Result<(Self, mpsc::Receiver<DeviceEvent>)> {
        let registry = Arc::new(Mutex::new(Registry::default()));
        let (sender, receiver) = mpsc::channel();
        let (events, output) = mpsc::channel();
        let shared = registry.clone();
        let thread = thread::Builder::new()
            .name("openwave-usb-discovery".into())
            .spawn(move || discovery(factory, shared, receiver, events))?;
        Ok((
            Self {
                registry,
                sender,
                thread: Some(thread),
            },
            output,
        ))
    }
    pub fn submit(&self, unit: UnitId, job: u64, settings: Vec<DeviceSetting>) -> Result<()> {
        if settings.is_empty() {
            return Err(OperationError::invalid("Device job has no settings"));
        }
        let settings = settings
            .into_iter()
            .map(|s| protocol::validate_setting(unit.profile, s))
            .collect::<Result<Vec<_>>>()?;
        let registry = lock_registry(&self.registry);
        if self.registry.is_poisoned() {
            return Err(poisoned_owner());
        }
        if registry.stopped {
            return Err(cancelled());
        }
        let queue = registry
            .units
            .get(&unit)
            .ok_or_else(|| OperationError::unavailable("Captured device incarnation is absent"))?;
        let mut state = queue.lock_state();
        if state.retiring || !state.ready {
            return Err(OperationError::unavailable(
                "Captured device is not accepting work",
            ));
        }
        state.jobs.push_back(Job::Settings { id: job, settings });
        queue.wake.notify_one();
        Ok(())
    }
    pub fn rescan(&self) -> Result<()> {
        let stopped = lock_registry(&self.registry).stopped;
        if self.registry.is_poisoned() {
            return Err(poisoned_owner());
        }
        if stopped {
            return Err(cancelled());
        }
        self.sender
            .send(ManagerCommand::Rescan)
            .map_err(|_| cancelled())
    }
    pub fn stop(&mut self) -> Result<()> {
        {
            let mut registry = lock_registry(&self.registry);
            registry.stopped = true;
            for queue in registry.units.values() {
                queue.retire();
            }
        }
        let _ = self.sender.send(ManagerCommand::Stop);
        if let Some(thread) = self.thread.take() {
            thread
                .join()
                .map_err(|_| OperationError::unavailable("USB discovery worker panicked"))??;
        }
        if self.registry.is_poisoned() {
            return Err(poisoned_owner());
        }
        Ok(())
    }
}
impl Drop for DeviceManager {
    fn drop(&mut self) {
        let _ = self.stop();
    }
}
fn cancelled() -> OperationError {
    OperationError::new(
        ErrorCode::Cancelled,
        "Device job cancelled during retirement",
    )
}
fn snapshot(
    unit: UnitId,
    info: &DeviceInfo,
    state: Observation<DeviceState>,
    errors: Vec<OperationIssue>,
) -> UnitSnapshot {
    // Vendor u32 meter units have no verified PCM normalization. These legacy
    // snapshot fields are unavailable (zero); PCM meters live in the meter bank.
    UnitSnapshot {
        id: unit,
        info: info.clone(),
        state,
        desired_mute: None,
        input_peak: 0.0,
        output_peak: 0.0,
        errors,
    }
}
fn unit_worker(
    factory: Arc<dyn DeviceFactory>,
    unit: UnitId,
    queue: Arc<Queue>,
    events: mpsc::Sender<DeviceEvent>,
) -> bool {
    let mut unresponsive = false;
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| -> Result<()> {
        {
            let state = queue.lock_state();
            if queue.state.is_poisoned() {
                return Err(poisoned_owner());
            }
            if state.retiring {
                return Ok(());
            }
        }
        let mut device = factory.open(unit)?;
        let run = (|| -> Result<()> {
            let info = device.info()?;
            let (state, errors) = device.poll()?;
            if !queue.set_ready(true)? {
                return Ok(());
            }
            let _ = events.send(DeviceEvent::Connected(snapshot(
                unit,
                &info,
                Observation::Known(state),
                errors,
            )));
            let mut next_poll = Instant::now() + POLL;
            let mut failures = 0;
            loop {
                let job = {
                    let mut state = queue.lock_state();
                    while !state.retiring
                        && (!state.ready || state.jobs.is_empty())
                        && Instant::now() < next_poll
                    {
                        let timeout = next_poll.saturating_duration_since(Instant::now());
                        state = match queue.wake.wait_timeout(state, timeout) {
                            Ok((state, _)) => state,
                            Err(poisoned) => {
                                let (mut state, _) = poisoned.into_inner();
                                state.ready = false;
                                state.retiring = true;
                                return Err(poisoned_owner());
                            }
                        };
                    }
                    if queue.state.is_poisoned() {
                        return Err(poisoned_owner());
                    }
                    if state.retiring {
                        break;
                    }
                    // A due poll cannot starve behind a stream of writes.
                    if Instant::now() >= next_poll {
                        None
                    } else {
                        state.jobs.pop_front()
                    }
                };
                if let Some(job) = job {
                    let failed = match job {
                        Job::Settings { id, settings } => {
                            let result =
                                std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                                    device.apply(&settings)
                                }))
                                .unwrap_or_else(|_| {
                                    Err(OperationError::unavailable(
                                        "USB transaction panicked; unit retired",
                                    ))
                                });
                            let failed = result.as_ref().err().cloned();
                            let _ = events.send(DeviceEvent::Completed {
                                job: id,
                                unit,
                                result,
                            });
                            if matches!(
                                settings.as_slice(),
                                [DeviceSetting::AdjustGainIfUnlocked(_)]
                            ) && failed
                                .as_ref()
                                .is_some_and(|error| error.code == ErrorCode::DeviceGainLocked)
                            {
                                // This refusal precedes all writes. Publish the fresh lock
                                // state before taking another job for the same owner.
                                next_poll = Instant::now();
                                None
                            } else {
                                failed
                            }
                        }
                        Job::Capture {
                            reference,
                            operation,
                            cancel,
                            reply,
                        } => {
                            {
                                let mut state = queue.lock_state();
                                if state.retiring {
                                    cancel.store(true, Ordering::Release);
                                }
                                state.capture_cancel = Some(cancel.clone());
                            }
                            let result = if cancel.load(Ordering::Acquire) {
                                Err(cancelled())
                            } else {
                                std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                                    device.capture(reference, operation)
                                }))
                                .unwrap_or_else(|_| {
                                    Err(OperationError::unavailable(
                                        "USB capture panicked; unit retired",
                                    ))
                                })
                            };
                            queue.lock_state().capture_cancel = None;
                            let result = if result.is_ok() && cancel.load(Ordering::Acquire) {
                                Err(cancelled())
                            } else {
                                result
                            };
                            // Ordinary cancellation is expected; restoration failures
                            // remain errors and retire the owner before later writes.
                            let failed = result
                                .as_ref()
                                .err()
                                .filter(|error| error.code != ErrorCode::Cancelled)
                                .cloned();
                            let _ = reply.send(result);
                            failed
                        }
                    };
                    if let Some(error) = failed {
                        return Err(error);
                    }
                } else {
                    match device.poll() {
                        Ok((state, errors)) => {
                            if unit.profile == ProfileId::WaveXlrMk2
                                && failures != 0
                                && !queue.set_ready(true)?
                            {
                                break;
                            }
                            failures = 0;
                            let _ = events.send(DeviceEvent::Observed(snapshot(
                                unit,
                                &info,
                                Observation::Known(state),
                                errors,
                            )));
                        }
                        Err(error) => {
                            failures += 1;
                            if failures >= 3 {
                                return Err(error);
                            }
                            if unit.profile == ProfileId::WaveXlrMk2 {
                                // Keep this incarnation alive while retrying. Pending
                                // work stays queued until the next complete observation.
                                if !queue.set_ready(false)? {
                                    break;
                                }
                                let _ = events.send(DeviceEvent::Observed(snapshot(
                                    unit,
                                    &info,
                                    Observation::Unknown(error.clone()),
                                    Vec::new(),
                                )));
                            }
                            let _ = events.send(DeviceEvent::Error {
                                unit: Some(unit),
                                error,
                            });
                        }
                    }
                    next_poll = Instant::now() + POLL;
                }
            }
            Ok(())
        })();
        unresponsive = device.unresponsive();
        // The handle is dropped here only after the running operation returned.
        run
    }))
    .unwrap_or_else(|_| {
        Err(OperationError::unavailable(
            "USB owner panicked; unit retired",
        ))
    });
    queue.retire();
    let jobs = {
        let mut state = queue.lock_state();
        std::mem::take(&mut state.jobs)
    };
    for job in jobs {
        match job {
            Job::Settings { id, .. } => {
                let _ = events.send(DeviceEvent::Completed {
                    job: id,
                    unit,
                    result: Err(cancelled()),
                });
            }
            Job::Capture { cancel, reply, .. } => {
                cancel.store(true, Ordering::Release);
                let _ = reply.send(Err(cancelled()));
            }
        }
    }
    if let Err(error) = result {
        let _ = events.send(DeviceEvent::Error {
            unit: Some(unit),
            error,
        });
    }
    let _ = events.send(DeviceEvent::Retired(unit));
    unresponsive
}
fn discovery(
    factory: Arc<dyn DeviceFactory>,
    registry: Arc<Mutex<Registry>>,
    commands: mpsc::Receiver<ManagerCommand>,
    events: mpsc::Sender<DeviceEvent>,
) -> Result<()> {
    let mut workers: HashMap<UnitId, JoinHandle<bool>> = HashMap::new();
    let mut suppressed = HashSet::new();
    let mut next_scan = Instant::now();
    let mut errors = Vec::new();
    loop {
        let finished: Vec<_> = workers
            .iter()
            .filter(|(_, worker)| worker.is_finished())
            .map(|(unit, _)| *unit)
            .collect();
        for unit in finished {
            let worker = workers.remove(&unit).unwrap();
            let unplugged = lock_registry(&registry)
                .units
                .remove(&unit)
                .is_some_and(|q| q.lock_state().unplugged);
            match worker.join() {
                Ok(true) if !unplugged => {
                    suppressed.insert((unit.profile, unit.bus, unit.address));
                }
                Ok(_) => {}
                Err(_) => errors.push("USB unit worker panicked".to_string()),
            }
        }
        if lock_registry(&registry).stopped {
            break;
        }
        if Instant::now() >= next_scan {
            match factory.scan() {
                Ok(mut found) => {
                    found.sort_by_key(|(_, bus, address)| (*bus, *address));
                    found.dedup();
                    let wanted: HashSet<_> = found.iter().copied().collect();
                    suppressed.retain(|key| wanted.contains(key));
                    let mut shared = lock_registry(&registry);
                    for (unit, queue) in &shared.units {
                        if !wanted.contains(&(unit.profile, unit.bus, unit.address)) {
                            queue.lock_state().unplugged = true;
                            queue.retire();
                        }
                    }
                    if !shared.stopped {
                        for (profile, bus, address) in found {
                            if suppressed.contains(&(profile, bus, address))
                                || shared.units.keys().any(|u| {
                                    (u.profile, u.bus, u.address) == (profile, bus, address)
                                })
                            {
                                continue;
                            }
                            let incarnation = match INCARNATION.fetch_update(
                                Ordering::Relaxed,
                                Ordering::Relaxed,
                                |v| v.checked_add(1),
                            ) {
                                Ok(value) => value,
                                Err(_) => {
                                    errors.push("USB incarnation space exhausted".into());
                                    shared.stopped = true;
                                    break;
                                }
                            };
                            let unit = UnitId {
                                profile,
                                bus,
                                address,
                                incarnation,
                            };
                            let queue = Arc::new(Queue::default());
                            let (f, q, e) = (factory.clone(), queue.clone(), events.clone());
                            match thread::Builder::new()
                                .name(format!("openwave-usb-{bus}-{address}"))
                                .spawn(move || unit_worker(f, unit, q, e))
                            {
                                Ok(worker) => {
                                    shared.units.insert(unit, queue);
                                    workers.insert(unit, worker);
                                }
                                Err(error) => {
                                    let _ = events.send(DeviceEvent::Error {
                                        unit: Some(unit),
                                        error: error.into(),
                                    });
                                }
                            }
                        }
                    }
                }
                Err(error) => {
                    let _ = events.send(DeviceEvent::Error { unit: None, error });
                }
            }
            next_scan = Instant::now() + SCAN;
        }
        match commands.recv_timeout(Duration::from_millis(25)) {
            Ok(ManagerCommand::Stop) | Err(mpsc::RecvTimeoutError::Disconnected) => break,
            Ok(ManagerCommand::Rescan) => next_scan = Instant::now(),
            Err(mpsc::RecvTimeoutError::Timeout) => {}
        }
    }
    {
        let mut shared = lock_registry(&registry);
        shared.stopped = true;
        for queue in shared.units.values() {
            queue.retire();
        }
    }
    for (_, worker) in workers {
        if worker.join().is_err() {
            errors.push("USB unit worker panicked".into());
        }
    }
    lock_registry(&registry).units.clear();
    if registry.is_poisoned() {
        errors.push(poisoned_owner().to_string());
    }
    if errors.is_empty() {
        Ok(())
    } else {
        Err(OperationError::unavailable(errors.join("; ")))
    }
}
