use clap::Parser;
use openwave_core::{
    model::{OperationError, Result},
    profiles::ProfileId,
};
use openwave_runtime::probe::{Args, ProbeCommand, ProbeDevice, execute};
use std::{
    io::Cursor,
    sync::atomic::{AtomicBool, Ordering},
    time::Duration,
};
struct Device {
    profile: ProfileId,
    selectors: Vec<u16>,
    config: Vec<u8>,
    writes: Vec<Vec<u8>>,
    reads: usize,
    short: bool,
    fail_read: bool,
    fail_write: bool,
    mismatch: bool,
}

#[test]
fn mk2_control_watch_reads_only_known_blocks_and_traces_complete_changes() {
    struct ControlDevice<'a> {
        profile: ProfileId,
        version: [u8; 3],
        calls: Vec<(u16, usize)>,
        short: Option<(usize, u16)>,
        cancelled: &'a AtomicBool,
    }
    impl ProbeDevice for ControlDevice<'_> {
        fn profile(&self) -> ProfileId {
            self.profile
        }
        fn read_raw(&mut self, selector: u16, bytes: &mut [u8]) -> Result<usize> {
            self.calls.push((selector, bytes.len()));
            bytes.fill(0);
            if selector == 0 {
                assert_eq!(bytes.len(), 117);
                bytes[5..8].copy_from_slice(&self.version);
                bytes[35..41].copy_from_slice(b"SECRET");
                return Ok(bytes.len() - usize::from(self.short == Some((0, 0))));
            }
            let sample = (self.calls.len() - 2) / 4;
            match selector {
                4 if sample == 1 => bytes[8] = 0x11,
                1 if sample == 1 => bytes[4] = 0x05,
                6 if sample == 2 => self.cancelled.store(true, Ordering::Release),
                4 | 5 | 1 | 6 => {}
                _ => panic!("unexpected block"),
            }
            Ok(bytes.len() - usize::from(self.short == Some((sample, selector))))
        }
        fn write_config(&mut self, _: &[u8]) -> Result<()> {
            panic!("control watch must never write")
        }
    }
    let command = Args::try_parse_from(["probe", "watch", "--mk2-controls", "--interval", "0.001"])
        .unwrap()
        .command;
    let blocks = [(4, 38), (5, 2), (1, 6), (6, 17)];
    for (profile, version, short, expected_calls, success) in [
        (ProfileId::WaveXlrMk2, [1, 0, 15], None, 13, true),
        (ProfileId::XlrDockMk2, [1, 0, 15], None, 0, false),
        (ProfileId::WaveXlrMk2, [1, 0, 14], None, 1, false),
        (ProfileId::WaveXlrMk2, [2, 0, 0], None, 1, false),
        (ProfileId::WaveXlrMk2, [1, 0, 15], Some((0, 0)), 1, false),
        (ProfileId::WaveXlrMk2, [1, 0, 15], Some((0, 6)), 5, false),
        (ProfileId::WaveXlrMk2, [1, 0, 15], Some((1, 6)), 9, false),
    ] {
        let cancelled = AtomicBool::new(false);
        let mut device = ControlDevice {
            profile,
            version,
            calls: vec![],
            short,
            cancelled: &cancelled,
        };
        let mut output = Vec::new();
        let result = execute(
            &mut device,
            &command,
            &mut Cursor::new(""),
            &mut output,
            &cancelled,
        );
        assert_eq!(result.is_ok(), success);
        assert_eq!(
            device.calls,
            std::iter::once((0, 117))
                .chain(blocks.into_iter().cycle())
                .take(expected_calls)
                .collect::<Vec<_>>(),
        );
        let output = String::from_utf8(output).unwrap();
        assert!(!output.contains("SECRET"));
        if success {
            assert!(output.contains("Firmware: 1.0.15"));
            assert!(output.contains("settings (0x0004) off  8: 00 -> 11"));
            assert!(output.contains("settings (0x0004) off  8: 11 -> 00"));
            assert!(output.contains("monitor (0x0001) off  4: 00 -> 05"));
            assert!(output.contains("monitor (0x0001) off  4: 05 -> 00"));
        } else if short == Some((1, 6)) {
            assert!(output.contains("Firmware: 1.0.15"));
            assert!(!output.contains(" -> "), "discard the incomplete sample");
        } else {
            assert!(output.is_empty(), "report only after a complete baseline");
        }
    }
}

#[test]
fn mk2_capture_tap_is_read_only_firmware_gated_and_omits_serials() {
    struct TapDevice {
        profile: ProfileId,
        version: [u8; 3],
        tap: u8,
        calls: Vec<u16>,
        short: Option<u16>,
    }
    impl ProbeDevice for TapDevice {
        fn profile(&self) -> ProfileId {
            self.profile
        }
        fn read_raw(&mut self, selector: u16, bytes: &mut [u8]) -> Result<usize> {
            self.calls.push(selector);
            bytes.fill(0);
            match selector {
                0 => {
                    assert_eq!(bytes.len(), 117);
                    bytes[5..8].copy_from_slice(&self.version);
                    bytes[35..41].copy_from_slice(b"SECRET");
                }
                1 => {
                    assert_eq!(bytes.len(), 6);
                    bytes.fill(0xa5);
                    bytes[4] = 0xfc | self.tap;
                }
                _ => panic!("unexpected block"),
            }
            Ok(bytes.len() - usize::from(self.short == Some(selector)))
        }
        fn write_config(&mut self, _: &[u8]) -> Result<()> {
            panic!("capture tap must never write")
        }
    }
    assert!(Args::try_parse_from(["probe", "capture-tap"]).is_ok());
    for tap in 0..4 {
        for (profile, version, short, expected_calls, success) in [
            (ProfileId::WaveXlrMk2, [1, 0, 15], None, vec![0, 1], true),
            (ProfileId::WaveXlrMk2, [1, 0, 14], None, vec![0], false),
            (ProfileId::WaveXlrMk2, [2, 0, 0], None, vec![0], false),
            (ProfileId::XlrDockMk2, [1, 0, 15], None, vec![], false),
            (ProfileId::WaveXlrMk2, [1, 0, 15], Some(0), vec![0], false),
            (
                ProfileId::WaveXlrMk2,
                [1, 0, 15],
                Some(1),
                vec![0, 1],
                false,
            ),
        ] {
            let mut device = TapDevice {
                profile,
                version,
                tap,
                short,
                calls: vec![],
            };
            let mut output = Vec::new();
            let result = execute(
                &mut device,
                &ProbeCommand::CaptureTap,
                &mut Cursor::new(""),
                &mut output,
                &AtomicBool::new(false),
            );
            assert_eq!(result.is_ok(), success);
            assert_eq!(device.calls, expected_calls);
            let output = String::from_utf8(output).unwrap();
            assert!(!output.contains("SECRET"));
            if success {
                let expected = match tap {
                    0 => "USB capture tap: before hardware DSP (0)",
                    1 => "USB capture tap: after hardware DSP (1)",
                    2 => "USB capture tap: after hardware DSP (2)",
                    _ => "USB capture tap: unknown (3)",
                };
                assert!(output.contains(expected));
            } else {
                assert!(
                    output.is_empty(),
                    "failed reads must not report false state"
                );
            }
        }
    }
}
#[test]
fn mk2_status_is_read_only_firmware_gated_and_omits_serials() {
    struct StatusDevice {
        profile: ProfileId,
        version: [u8; 3],
        calls: Vec<u16>,
        short: Option<u16>,
    }
    impl ProbeDevice for StatusDevice {
        fn profile(&self) -> ProfileId {
            self.profile
        }
        fn read_raw(&mut self, selector: u16, bytes: &mut [u8]) -> Result<usize> {
            self.calls.push(selector);
            bytes.fill(0);
            match selector {
                0 => {
                    assert_eq!(bytes.len(), 117);
                    bytes[5..8].copy_from_slice(&self.version);
                    bytes[35..41].copy_from_slice(b"SECRET");
                }
                6 => {
                    assert_eq!(bytes.len(), 17);
                    bytes[0] = 3;
                    bytes[10..14].copy_from_slice(&48000u32.to_le_bytes());
                    bytes[14] = 1;
                    bytes[15..17].copy_from_slice(&60u16.to_le_bytes());
                }
                _ => panic!("unexpected block"),
            }
            Ok(bytes.len() - usize::from(self.short == Some(selector)))
        }
        fn write_config(&mut self, _: &[u8]) -> Result<()> {
            panic!("status must never write")
        }
    }
    assert!(Args::try_parse_from(["probe", "status"]).is_ok());
    for (profile, version, short, expected_calls, success) in [
        (ProfileId::WaveXlrMk2, [1, 0, 15], None, vec![0, 6], true),
        (ProfileId::WaveXlrMk2, [1, 0, 14], None, vec![0], false),
        (ProfileId::WaveXlrMk2, [2, 0, 0], None, vec![0], false),
        (ProfileId::XlrDockMk2, [1, 0, 15], None, vec![], false),
        (ProfileId::WaveXlrMk2, [1, 0, 15], Some(0), vec![0], false),
        (
            ProfileId::WaveXlrMk2,
            [1, 0, 15],
            Some(6),
            vec![0, 6],
            false,
        ),
    ] {
        let mut device = StatusDevice {
            profile,
            version,
            short,
            calls: vec![],
        };
        let mut output = Vec::new();
        let result = execute(
            &mut device,
            &ProbeCommand::Status,
            &mut Cursor::new(""),
            &mut output,
            &AtomicBool::new(false),
        );
        assert_eq!(result.is_ok(), success);
        assert_eq!(device.calls, expected_calls);
        let output = String::from_utf8(output).unwrap();
        assert!(!output.contains("SECRET"));
        if success {
            assert!(output.contains("Microphone connected: true"));
            assert!(output.contains("Headphones connected: true"));
            assert!(output.contains("Sample rate: 48000 Hz"));
            assert!(output.contains("Storing settings: true"));
            assert!(output.contains("Microphone detection (raw): 60"));
        } else {
            assert!(
                output.is_empty(),
                "failed reads must not report false state"
            );
        }
    }
}
#[test]
fn mk2_meters_is_read_only_firmware_gated_and_omits_serials() {
    struct MetersDevice {
        profile: ProfileId,
        version: [u8; 3],
        calls: Vec<u16>,
        short: Option<u16>,
    }
    impl ProbeDevice for MetersDevice {
        fn profile(&self) -> ProfileId {
            self.profile
        }
        fn read_raw(&mut self, selector: u16, bytes: &mut [u8]) -> Result<usize> {
            self.calls.push(selector);
            bytes.fill(0);
            match selector {
                0 => {
                    assert_eq!(bytes.len(), 117);
                    bytes[5..8].copy_from_slice(&self.version);
                    bytes[35..41].copy_from_slice(b"SECRET");
                }
                2 => {
                    assert_eq!(bytes.len(), 21);
                    bytes.fill(240);
                    bytes[0] = 48;
                    bytes[1] = 49;
                    bytes[8] = 96;
                    bytes[11] = 3;
                }
                _ => panic!("unexpected block"),
            }
            Ok(bytes.len() - usize::from(self.short == Some(selector)))
        }
        fn write_config(&mut self, _: &[u8]) -> Result<()> {
            panic!("meters must never write")
        }
    }
    assert!(Args::try_parse_from(["probe", "meters"]).is_ok());
    for (profile, version, short, expected_calls, success) in [
        (ProfileId::WaveXlrMk2, [1, 0, 15], None, vec![0, 2], true),
        (ProfileId::WaveXlrMk2, [1, 0, 14], None, vec![0], false),
        (ProfileId::WaveXlrMk2, [2, 0, 0], None, vec![0], false),
        (ProfileId::XlrDockMk2, [1, 0, 15], None, vec![], false),
        (ProfileId::WaveXlrMk2, [1, 0, 15], Some(0), vec![0], false),
        (
            ProfileId::WaveXlrMk2,
            [1, 0, 15],
            Some(2),
            vec![0, 2],
            false,
        ),
    ] {
        let mut device = MetersDevice {
            profile,
            version,
            short,
            calls: vec![],
        };
        let mut output = Vec::new();
        let result = execute(
            &mut device,
            &ProbeCommand::Meters,
            &mut Cursor::new(""),
            &mut output,
            &AtomicBool::new(false),
        );
        assert_eq!(result.is_ok(), success);
        assert_eq!(device.calls, expected_calls);
        let output = String::from_utf8(output).unwrap();
        assert!(!output.contains("SECRET"));
        if success {
            assert!(output.contains("Input: L -12.00 dBFS, R -12.25 dBFS"));
            assert!(output.contains("Headphones: L floor, R floor"));
            assert!(output.contains("Expander: reduction 24.00 dB, detector floor, output floor"));
            assert!(output.contains("Compressor: reduction 0.75 dB"));
        } else {
            assert!(
                output.is_empty(),
                "failed reads must not report false state"
            );
        }
    }
}
impl Device {
    fn new() -> Self {
        Self {
            profile: ProfileId::Wave3,
            selectors: Vec::new(),
            config: vec![0; 16],
            writes: Vec::new(),
            reads: 0,
            short: false,
            fail_read: false,
            fail_write: false,
            mismatch: false,
        }
    }
}
impl ProbeDevice for Device {
    fn profile(&self) -> ProfileId {
        self.profile
    }
    fn read_raw(&mut self, selector: u16, buffer: &mut [u8]) -> Result<usize> {
        self.reads += 1;
        self.selectors.push(selector);
        if self.profile == ProfileId::XlrDockMk2 && selector != 4 {
            let count = match selector {
                5 => 2,
                1 => 6,
                _ => return Err(OperationError::invalid("unknown Dock block")),
            }
            .min(buffer.len());
            buffer[..count].fill(0);
            return Ok(count);
        }
        if self.fail_read {
            return Err(OperationError::unavailable("fixture transfer failed"));
        }
        let count = if self.short { 4 } else { self.config.len() }.min(buffer.len());
        buffer[..count].copy_from_slice(&self.config[..count]);
        if self.mismatch && !self.writes.is_empty() {
            buffer[0] ^= 1;
        }
        Ok(count)
    }
    fn write_config(&mut self, bytes: &[u8]) -> Result<()> {
        if self.fail_write {
            return Err(OperationError::unavailable("fixture write failed"));
        }
        self.config.copy_from_slice(bytes);
        self.writes.push(bytes.to_vec());
        Ok(())
    }
}
fn run(device: &mut Device, command: ProbeCommand, consent: &str) -> (Result<()>, String) {
    let mut output = Vec::new();
    let result = execute(
        device,
        &command,
        &mut Cursor::new(consent),
        &mut output,
        &AtomicBool::new(false),
    );
    (result, String::from_utf8(output).unwrap())
}
fn noop(yes: bool) -> ProbeCommand {
    ProbeCommand::Poke {
        offset: None,
        byte: None,
        noop: true,
        yes,
    }
}
#[test]
fn short_raw_dump_is_reported_but_cannot_be_replayed_as_a_production_config() {
    let mut device = Device::new();
    device.short = true;
    let (result, output) = run(
        &mut device,
        ProbeCommand::Dump {
            wvalue: None,
            len: 512,
        },
        "",
    );
    result.unwrap();
    assert!(output.contains("4 bytes"));
    assert!(output.contains("DEVIATION: expected 16 bytes, got 4"));
    let (result, _) = run(&mut device, noop(true), "");
    assert!(result.is_err());
    assert!(device.writes.is_empty());
}
#[test]
fn noop_warns_and_requires_consent_then_really_writes_and_verifies() {
    let mut device = Device::new();
    device.config[7] = 0xaa;
    let original = device.config.clone();
    let (result, output) = run(&mut device, noop(false), "n\n");
    result.unwrap();
    assert!(output.contains("REAL full config write"));
    assert!(output.contains("write? [y/N]"));
    assert!(device.writes.is_empty());
    assert_eq!(device.reads, 0);
    let (result, _) = run(&mut device, noop(false), "y\n");
    result.unwrap();
    assert_eq!(device.writes, vec![original]);
    assert_eq!(device.reads, 2);
}
#[test]
fn patch_preserves_every_other_byte_and_transfer_or_verification_failure_propagates() {
    let mut device = Device::new();
    device.config = (0..16).collect();
    let mut expected = device.config.clone();
    expected[10] = 0x55;
    run(
        &mut device,
        ProbeCommand::Poke {
            offset: Some(10),
            byte: Some(0x55),
            noop: false,
            yes: true,
        },
        "",
    )
    .0
    .unwrap();
    assert_eq!(device.writes, vec![expected]);
    device.mismatch = true;
    assert!(run(&mut device, noop(true), "").0.is_err());
    device.mismatch = false;
    device.fail_write = true;
    assert!(run(&mut device, noop(true), "").0.is_err());
    device.fail_read = true;
    assert!(
        run(
            &mut device,
            ProbeCommand::Dump {
                wvalue: Some(0),
                len: 512
            },
            ""
        )
        .0
        .is_err()
    );
}
#[test]
fn selected_short_profile_rejects_out_of_range_offsets_before_io() {
    let mut device = Device::new();
    assert!(
        run(
            &mut device,
            ProbeCommand::Poke {
                offset: Some(16),
                byte: Some(1),
                noop: false,
                yes: true
            },
            ""
        )
        .0
        .is_err()
    );
    assert_eq!(device.reads, 0);
    assert!(device.writes.is_empty());
}
#[test]
fn cli_rejects_invalid_ranges_conflicts_and_nonfinite_intervals_without_io() {
    for args in [
        vec!["dump", "--len", "0"],
        vec!["dump", "--len", "65536"],
        vec!["dump", "--wvalue", "0x10000"],
        vec!["watch", "--interval", "NaN"],
        vec!["watch", "--interval", "inf"],
        vec!["watch", "--interval", "0"],
        vec!["poke"],
        vec!["poke", "--offset", "3"],
        vec!["poke", "--offset", "38", "--byte", "1"],
        vec!["poke", "--offset", "0", "--byte", "256"],
        vec!["poke", "--noop", "--offset", "1", "--byte", "2"],
    ] {
        assert!(Args::try_parse_from(std::iter::once("openwave-probe").chain(args)).is_err());
    }
    let args = Args::try_parse_from(["openwave-probe", "dump", "--wvalue", "0xA", "--len", "512"])
        .unwrap();
    assert!(matches!(
        args.command,
        ProbeCommand::Dump {
            wvalue: Some(10),
            len: 512
        }
    ));
    let args = Args::try_parse_from(["openwave-probe", "watch"]).unwrap();
    assert!(
        matches!(args.command, ProbeCommand::Watch { interval, mk2_controls: false } if interval == Duration::from_millis(100))
    );
    let output = std::process::Command::new(env!("CARGO_BIN_EXE_openwave-probe"))
        .env_clear()
        .args(["watch", "--interval", "NaN"])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(2));
}

#[test]
fn dock_dump_uses_known_blocks_and_poke_preserves_primary_settings() {
    let mut device = Device::new();
    device.profile = ProfileId::XlrDockMk2;
    device.config = (0..38).collect();
    run(
        &mut device,
        ProbeCommand::Dump {
            wvalue: None,
            len: 512,
        },
        "",
    )
    .0
    .unwrap();
    assert_eq!(device.selectors, [4, 5, 1]);
    device.selectors.clear();
    let mut expected = device.config.clone();
    expected[37] = 0xa5;
    run(
        &mut device,
        ProbeCommand::Poke {
            offset: Some(37),
            byte: Some(0xa5),
            noop: false,
            yes: true,
        },
        "",
    )
    .0
    .unwrap();
    assert_eq!(device.writes, [expected]);
    assert_eq!(device.selectors, [4, 4]);
    let mut output = Vec::new();
    execute(
        &mut device,
        &ProbeCommand::Watch {
            interval: Duration::from_millis(1),
            mk2_controls: false,
        },
        &mut Cursor::new(""),
        &mut output,
        &AtomicBool::new(true),
    )
    .unwrap();
    assert!(
        String::from_utf8(output)
            .unwrap()
            .contains("config: 38 bytes")
    );
    device.short = true;
    let writes = device.writes.clone();
    assert!(run(&mut device, noop(true), "").0.is_err());
    assert_eq!(device.writes, writes);
    assert!(
        run(
            &mut device,
            ProbeCommand::Watch {
                interval: Duration::from_millis(1),
                mk2_controls: false,
            },
            ""
        )
        .0
        .is_err()
    );
}
