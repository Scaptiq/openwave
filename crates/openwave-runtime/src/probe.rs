//! Engineer-only known-profile probing; all vendor access is lease guarded.
use crate::{
    device::VendorDevice,
    diag::hexdump,
    paths::{Lease, RuntimePaths},
};
use clap::{Parser, Subcommand};
use openwave_core::{
    hardware_status,
    model::{OperationError, Result, UnitId},
    profiles::ProfileId,
    protocol::{DOCK_BLOCKS, MAX_CONFIG_LEN, WAVE_XLR_MK2_BLOCKS, decode_wave_xlr_mk2_info},
};
use std::{
    io::{self, BufRead, Read, Write},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::{Duration, Instant},
};

fn integer(text: &str) -> std::result::Result<u16, String> {
    let value = if let Some(hex) = text.strip_prefix("0x").or_else(|| text.strip_prefix("0X")) {
        u16::from_str_radix(hex, 16)
    } else {
        text.parse()
    };
    value.map_err(|_| "expected a decimal or 0x hexadecimal integer in 0..65535".into())
}
fn length(text: &str) -> std::result::Result<u16, String> {
    let value = integer(text)?;
    if value == 0 {
        Err("length must be in 1..65535".into())
    } else {
        Ok(value)
    }
}
fn byte(text: &str) -> std::result::Result<u8, String> {
    u8::try_from(integer(text)?).map_err(|_| "byte must be in 0..255".into())
}
fn offset(text: &str) -> std::result::Result<u16, String> {
    let value = integer(text)?;
    if usize::from(value) >= MAX_CONFIG_LEN {
        Err(format!(
            "offset must be below {MAX_CONFIG_LEN}; the selected profile may be shorter"
        ))
    } else {
        Ok(value)
    }
}
fn interval(text: &str) -> std::result::Result<Duration, String> {
    let value = text
        .parse::<f64>()
        .map_err(|_| "interval must be positive finite seconds".to_owned())?;
    if !value.is_finite() || value <= 0.0 {
        return Err("interval must be positive finite seconds".into());
    }
    let duration = Duration::try_from_secs_f64(value)
        .map_err(|_| "interval is outside the supported duration range".to_owned())?;
    if duration.is_zero() {
        Err("interval is below clock resolution".into())
    } else {
        Ok(duration)
    }
}
#[derive(Parser, Debug)]
#[command(name = "openwave-probe", version = crate::VERSION, about = "Known-profile USB protocol probe. Close OpenWave (including its tray) and other vendor clients first.")]
pub struct Args {
    #[command(subcommand)]
    pub command: ProbeCommand,
}
#[derive(Subcommand, Debug)]
pub enum ProbeCommand {
    /// Read firmware-gated MK.2 connection/storage status; no writes or serial output.
    Status,
    /// Read one firmware-gated MK.2 hardware meter sample; no writes or serial output.
    Meters,
    /// Read the firmware-gated MK.2 USB capture tap; does not switch the signal path.
    CaptureTap,
    /// Read blocks and report actual lengths; dumps may contain serials.
    Dump {
        #[arg(long, value_parser = integer)]
        wvalue: Option<u16>,
        #[arg(long, default_value = "512", value_parser = length)]
        len: u16,
    },
    /// Observe control byte changes until Ctrl+C; no writes.
    Watch {
        #[arg(long, default_value = "0.1", value_parser = interval)]
        interval: Duration,
        /// Observe Wave XLR MK.2 settings, headphones, monitor and status together.
        #[arg(long)]
        mk2_controls: bool,
    },
    /// Dangerous real full-block write, including --noop. Never use to test phantom power.
    Poke {
        #[arg(long, value_parser = offset, requires = "byte", conflicts_with = "noop", required_unless_present = "noop")]
        offset: Option<u16>,
        #[arg(long, value_parser = byte, requires = "offset", conflicts_with = "noop", required_unless_present = "noop")]
        byte: Option<u8>,
        #[arg(long, conflicts_with_all = ["offset", "byte"])]
        noop: bool,
        #[arg(long)]
        yes: bool,
    },
}
impl ProbeCommand {
    /// Validate again for non-CLI callers, before any config read or write.
    pub fn validate(&self, profile: ProfileId) -> Result<()> {
        match self {
            Self::Status
            | Self::Meters
            | Self::CaptureTap
            | Self::Watch {
                mk2_controls: true, ..
            } if profile != ProfileId::WaveXlrMk2 => Err(OperationError::invalid(
                "Telemetry decoding is only available for Wave XLR MK.2",
            )),
            Self::Dump { len: 0, .. } => Err(OperationError::invalid(
                "USB read length must be in 1..65535",
            )),
            Self::Watch { interval, .. } if interval.is_zero() => {
                Err(OperationError::invalid("Watch interval must be positive"))
            }
            Self::Poke {
                offset, byte, noop, ..
            } => {
                if *noop {
                    if offset.is_some() || byte.is_some() {
                        return Err(OperationError::invalid(
                            "--noop excludes --offset and --byte",
                        ));
                    }
                } else {
                    let off = offset.ok_or_else(|| {
                        OperationError::invalid("poke requires --offset and --byte, or --noop")
                    })?;
                    if byte.is_none() || usize::from(off) >= config_block(profile).1 {
                        return Err(OperationError::invalid(
                            "poke offset is outside the selected profile config, or byte is missing",
                        ));
                    }
                }
                Ok(())
            }
            _ => Ok(()),
        }
    }
}
/// Raw boundary shared by production transport and deterministic protocol fixtures.
/// Exact primary-block lengths stay enforced even when dump accepts a short transfer.
pub trait ProbeDevice {
    fn profile(&self) -> ProfileId;
    fn read_raw(&mut self, selector: u16, buffer: &mut [u8]) -> Result<usize>;
    fn write_config(&mut self, bytes: &[u8]) -> Result<()>;
}
impl ProbeDevice for VendorDevice {
    fn profile(&self) -> ProfileId {
        self.unit.profile
    }
    fn read_raw(&mut self, selector: u16, buffer: &mut [u8]) -> Result<usize> {
        VendorDevice::read_raw(self, selector, buffer)
    }
    fn write_config(&mut self, bytes: &[u8]) -> Result<()> {
        self.write_config_raw(bytes)
    }
}
fn config_block(profile: ProfileId) -> (u16, usize) {
    match profile.profile().legacy {
        Some(p) => (p.wvalue_config, p.config_len),
        None => (DOCK_BLOCKS[0].1, DOCK_BLOCKS[0].2),
    }
}
fn read_config(device: &mut dyn ProbeDevice, bytes: &mut [u8]) -> Result<()> {
    let (selector, expected) = config_block(device.profile());
    read_exact_block(device, "config", selector, &mut bytes[..expected])
}
fn read_exact_block(
    device: &mut dyn ProbeDevice,
    name: &str,
    selector: u16,
    bytes: &mut [u8],
) -> Result<()> {
    let expected = bytes.len();
    let count = device.read_raw(selector, bytes)?;
    if count != expected {
        return Err(OperationError::unavailable(format!(
            "USB {name} transfer returned {count} bytes; expected {expected}"
        )));
    }
    Ok(())
}
fn mk2_telemetry_firmware(device: &mut dyn ProbeDevice) -> Result<String> {
    let mut identity = [0; 117];
    let count = device.read_raw(0, &mut identity)?;
    if count != identity.len() {
        return Err(OperationError::unavailable("Incomplete MK.2 identity read"));
    }
    let info = decode_wave_xlr_mk2_info(&identity)?;
    if !hardware_status::supported(device.profile(), &info.firmware) {
        return Err(OperationError::invalid(
            "Telemetry requires MK.2 firmware 1.0.15 or newer in the 1.x family",
        ));
    }
    Ok(info.firmware)
}
pub fn execute(
    device: &mut dyn ProbeDevice,
    command: &ProbeCommand,
    input: &mut dyn BufRead,
    output: &mut dyn Write,
    cancelled: &AtomicBool,
) -> Result<()> {
    command.validate(device.profile())?;
    let mut primary = [0; MAX_CONFIG_LEN];
    let primary = &mut primary[..config_block(device.profile()).1];
    match command {
        ProbeCommand::Status | ProbeCommand::Meters | ProbeCommand::CaptureTap => {
            let firmware = mk2_telemetry_firmware(device)?;
            if matches!(command, ProbeCommand::CaptureTap) {
                use openwave_core::capture_tap::{self, CaptureTap};
                let mut bytes = [0; capture_tap::LENGTH];
                let count = device.read_raw(capture_tap::BLOCK, &mut bytes)?;
                if count != bytes.len() {
                    return Err(OperationError::unavailable(
                        "Incomplete MK.2 capture tap read",
                    ));
                }
                let tap = capture_tap::decode(&bytes)?;
                writeln!(output, "Firmware: {firmware}")?;
                match tap {
                    CaptureTap::BeforeDsp => {
                        writeln!(output, "USB capture tap: before hardware DSP (0)")?
                    }
                    CaptureTap::AfterDsp { selector } => {
                        writeln!(output, "USB capture tap: after hardware DSP ({selector})")?
                    }
                    CaptureTap::Unknown => writeln!(output, "USB capture tap: unknown (3)")?,
                }
                output.flush()?;
                return Ok(());
            } else if matches!(command, ProbeCommand::Meters) {
                use openwave_core::hardware_meters;
                let mut bytes = [0; hardware_meters::LENGTH];
                let count = device.read_raw(hardware_meters::BLOCK, &mut bytes)?;
                if count != bytes.len() {
                    return Err(OperationError::unavailable("Incomplete MK.2 meter read"));
                }
                let meters = hardware_meters::decode(&bytes)?;
                let level = |value: Option<f32>| {
                    value.map_or_else(|| "floor".to_owned(), |db| format!("{db:.2} dBFS"))
                };
                writeln!(output, "Firmware: {firmware}")?;
                for (name, pair) in [
                    ("Input", meters.input),
                    ("Headphones", meters.headphones),
                    ("USB", meters.usb),
                    ("Processed", meters.processed),
                    ("After insert", meters.after_insert),
                    ("Monitor", meters.monitor),
                ] {
                    writeln!(
                        output,
                        "{name}: L {}, R {}",
                        level(pair.left_dbfs),
                        level(pair.right_dbfs)
                    )?;
                }
                for (name, dynamics) in [
                    ("Expander", meters.expander),
                    ("Compressor", meters.compressor),
                ] {
                    writeln!(
                        output,
                        "{name}: reduction {:.2} dB, detector {}, output {}",
                        dynamics.reduction_db,
                        level(dynamics.detector_dbfs),
                        level(dynamics.output_dbfs)
                    )?;
                }
                output.flush()?;
                return Ok(());
            }
            let mut bytes = [0; hardware_status::LENGTH];
            let count = device.read_raw(hardware_status::BLOCK, &mut bytes)?;
            if count != bytes.len() {
                return Err(OperationError::unavailable("Incomplete MK.2 status read"));
            }
            let status = hardware_status::decode(&bytes)?;
            writeln!(output, "Firmware: {firmware}")?;
            writeln!(
                output,
                "Microphone connected: {}",
                status.microphone_connected
            )?;
            writeln!(
                output,
                "Headphones connected: {}",
                status.headphones_connected
            )?;
            writeln!(output, "Sample rate: {} Hz", status.sample_rate_hz)?;
            writeln!(output, "Storing settings: {}", status.storing_settings)?;
            writeln!(
                output,
                "Microphone detection (raw): {}",
                status.microphone_detection_raw
            )?;
            output.flush()?;
        }
        ProbeCommand::Dump { wvalue, len } => {
            let p = device.profile().profile();
            let mut bytes = vec![0; usize::from(*len)];
            let legacy_blocks = p.legacy.map(|legacy| {
                [
                    ("config", legacy.wvalue_config, legacy.config_len),
                    ("meter", legacy.wvalue_meter, legacy.meter_len),
                    ("devinfo", legacy.wvalue_devinfo, legacy.devinfo_len),
                ]
            });
            let blocks: &[(&str, u16, usize)] = match legacy_blocks.as_ref() {
                Some(blocks) => blocks,
                None if device.profile() == ProfileId::WaveXlrMk2 => &WAVE_XLR_MK2_BLOCKS,
                None => &DOCK_BLOCKS,
            };
            let mut first_error = None;
            for (name, selector, expected) in blocks {
                let selector = wvalue.unwrap_or(*selector);
                if wvalue.is_none() {
                    writeln!(output, "-- {name} (expected {expected} bytes)")?;
                }
                let result = device.read_raw(selector, &mut bytes).and_then(|count| {
                    if count > bytes.len() {
                        return Err(OperationError::unavailable(
                            "USB transfer exceeded requested buffer",
                        ));
                    }
                    writeln!(
                        output,
                        "wValue 0x{selector:04X}: {count} bytes\n{}",
                        hexdump(&bytes[..count])
                    )?;
                    if wvalue.is_none() && count != *expected {
                        writeln!(
                            output,
                            "   DEVIATION: expected {expected} bytes, got {count}"
                        )?;
                    }
                    Ok(())
                });
                if let Err(error) = result {
                    writeln!(output, "wValue 0x{selector:04X}: {error}")?;
                    if first_error.is_none() {
                        first_error = Some(error);
                    }
                }
                if wvalue.is_some() || cancelled.load(Ordering::Acquire) {
                    break;
                }
            }
            output.flush()?;
            if let Some(error) = first_error {
                return Err(error);
            }
        }
        ProbeCommand::Watch {
            interval,
            mk2_controls,
        } => {
            let firmware = if *mk2_controls {
                Some(mk2_telemetry_firmware(device)?)
            } else {
                None
            };
            let (selector, length) = config_block(device.profile());
            let blocks = if *mk2_controls {
                WAVE_XLR_MK2_BLOCKS
                    .into_iter()
                    .filter(|&(_, selector, _)| selector != 0) // Keep identity out of the trace.
                    .chain([("status", hardware_status::BLOCK, hardware_status::LENGTH)])
                    .collect::<Vec<_>>()
            } else {
                vec![("config", selector, length)]
            };
            let mut previous = blocks
                .iter()
                .map(|&(_, _, length)| vec![0; length])
                .collect::<Vec<_>>();
            let mut current = previous.clone();
            let mut read_sample = |sample: &mut [Vec<u8>]| -> Result<()> {
                for (&(name, selector, _), bytes) in blocks.iter().zip(sample) {
                    read_exact_block(device, name, selector, bytes)?;
                }
                Ok(())
            };
            read_sample(&mut previous)?;
            if let Some(firmware) = firmware {
                writeln!(output, "Firmware: {firmware}")?;
                writeln!(
                    output,
                    "Watching settings, headphones, monitor and status; Ctrl+C to stop"
                )?;
            } else {
                let config = &previous[0];
                writeln!(
                    output,
                    "config: {} bytes — twiddle controls, Ctrl+C to stop\n{}",
                    config.len(),
                    hexdump(config)
                )?;
            }
            output.flush()?;
            while !cancelled.load(Ordering::Acquire) {
                let start = Instant::now();
                while start.elapsed() < *interval && !cancelled.load(Ordering::Acquire) {
                    thread::sleep(
                        interval
                            .saturating_sub(start.elapsed())
                            .min(Duration::from_millis(100)),
                    );
                }
                if cancelled.load(Ordering::Acquire) {
                    break;
                }
                read_sample(&mut current)?;
                if current != previous {
                    let stamp = glib::DateTime::now_local()
                        .and_then(|d| d.format("%H:%M:%S"))
                        .map_err(|e| OperationError::unavailable(e.to_string()))?;
                    for (&(name, selector, _), (before, after)) in
                        blocks.iter().zip(previous.iter().zip(&current))
                    {
                        for (off, (a, b)) in before.iter().zip(after).enumerate() {
                            if a != b {
                                write!(output, "{stamp}  ")?;
                                if *mk2_controls {
                                    write!(output, "{name} (0x{selector:04X}) ")?;
                                }
                                writeln!(output, "off {off:2}: {a:02x} -> {b:02x}")?;
                            }
                        }
                    }
                    output.flush()?;
                    std::mem::swap(&mut previous, &mut current);
                }
            }
        }
        ProbeCommand::Poke {
            offset,
            byte,
            noop,
            yes,
        } => {
            writeln!(
                output,
                "WARNING: poke performs a REAL full config write, even with --noop. An unchanged write may trigger firmware side effects. Unknown offsets can damage connected equipment; never use this to test phantom power."
            )?;
            output.flush()?;
            if !yes {
                write!(output, "write? [y/N] ")?;
                output.flush()?;
                let mut answer = String::new();
                input.take(128).read_line(&mut answer)?;
                if answer.trim().to_lowercase() != "y" {
                    writeln!(output, "Cancelled; no write performed.")?;
                    return Ok(());
                }
            }
            if cancelled.load(Ordering::Acquire) {
                return Ok(());
            }
            // Read after consent, so a slow interactive prompt cannot replay a
            // stale full block over a physical adjustment made while waiting.
            read_config(device, primary)?;
            let bytes = primary;
            if let (Some(off), Some(value)) = (offset, byte) {
                writeln!(
                    output,
                    "off {off}: {:02x} -> {value:02x}",
                    bytes[usize::from(*off)]
                )?;
                bytes[usize::from(*off)] = *value;
            }
            if cancelled.load(Ordering::Acquire) {
                return Ok(());
            }
            device.write_config(bytes)?;
            let mut verified = [0; MAX_CONFIG_LEN];
            let verified = &mut verified[..bytes.len()];
            read_config(device, verified)?;
            if verified != bytes {
                return Err(OperationError::unavailable(
                    "USB write verification failed: read-back differs from the submitted config",
                ));
            }
            writeln!(
                output,
                "wrote and verified {} bytes{}\n{}",
                bytes.len(),
                if *noop { " unchanged" } else { "" },
                hexdump(verified)
            )?;
            output.flush()?;
        }
    }
    Ok(())
}
pub fn cli() -> i32 {
    let args = Args::parse();
    let cancelled = Arc::new(AtomicBool::new(false));
    let result = (|| -> Result<()> {
        let paths = RuntimePaths::discover()?;
        let _installation = Lease::installation_shared(&paths.identity)?;
        let _vendor = Lease::vendor_control(None)?;
        let (profile, bus, address) = VendorDevice::scan()?
            .into_iter()
            .next()
            .ok_or_else(|| OperationError::unavailable("No supported USB device found"))?;
        args.command.validate(profile)?;
        let p = profile.profile();
        println!(
            "selected first bus/address-sorted supported unit: {} ({:04x}:{:04x}) at {bus:03}/{address:03}",
            p.display_name, p.vid, p.pid
        );
        println!(
            "Use only one supported unit when investigating a specific device. Dumps may contain serials."
        );
        let mut device = VendorDevice::open(UnitId {
            profile,
            bus,
            address,
            incarnation: 0,
        })?;
        let interrupt =
            signal_hook::flag::register(signal_hook::consts::SIGINT, cancelled.clone())?;
        let terminate =
            match signal_hook::flag::register(signal_hook::consts::SIGTERM, cancelled.clone()) {
                Ok(id) => id,
                Err(e) => {
                    signal_hook::low_level::unregister(interrupt);
                    return Err(e.into());
                }
            };
        let result = execute(
            &mut device,
            &args.command,
            &mut io::stdin().lock(),
            &mut io::stdout().lock(),
            &cancelled,
        );
        signal_hook::low_level::unregister(interrupt);
        signal_hook::low_level::unregister(terminate);
        result
    })();
    match result {
        Ok(()) => 0,
        Err(e) => {
            eprintln!("openwave-probe: {e}");
            1
        }
    }
}
