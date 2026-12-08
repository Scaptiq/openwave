//! Plugin request encoding and background inspection of native modules.
use crate::{paths::RuntimePaths, process::CommandRunner};
use openwave_core::{
    model::{OperationError, Result},
    plugins::{CHAIN_REQUEST_LIMIT, ParameterReport, PluginClass, PluginEntry, decode_inspection},
};
use serde::Serialize;
use std::{
    io::{self, Read, Write},
    path::{Path, PathBuf},
    sync::{Arc, atomic::AtomicBool},
    time::Duration,
};

pub(crate) fn write_live_request(
    output: impl Write,
    entries: &[PluginEntry],
    publish_capture_source: bool,
) -> Result<()> {
    #[derive(Serialize)]
    struct Request<'a> {
        sample_rate: u32,
        channels: usize,
        block_size: usize,
        publish_capture_source: bool,
        effects: &'a [PluginEntry],
    }

    struct Capped<W> {
        remaining: usize,
        output: W,
    }

    impl<W: Write> Write for Capped<W> {
        fn write(&mut self, data: &[u8]) -> io::Result<usize> {
            if data.len() > self.remaining {
                return Err(io::Error::other(
                    "Saved plugin chain exceeds the worker's request size limit",
                ));
            }
            let written = self.output.write(data)?;
            self.remaining -= written;
            Ok(written)
        }

        fn flush(&mut self) -> io::Result<()> {
            self.output.flush()
        }
    }

    serde_json::to_writer(
        Capped {
            remaining: CHAIN_REQUEST_LIMIT,
            output,
        },
        &Request {
            sample_rate: 48000,
            channels: 2,
            block_size: 4096,
            publish_capture_source,
            effects: entries,
        },
    )?;
    Ok(())
}

#[derive(Debug)]
pub struct InspectedModule {
    pub module: PathBuf,
    pub classes: Vec<PluginClass>,
}

/// Inspect the exact instance draft, including saved state and overrides.
/// Like module discovery, this is a blocking background-thread operation.
pub fn inspect_parameters(
    paths: &RuntimePaths,
    entry: &PluginEntry,
    cancel: Arc<AtomicBool>,
) -> Result<ParameterReport> {
    entry.validate()?;
    let mut entry = entry.clone();
    entry.module = entry.module.canonicalize()?;
    let helper = paths.bin_file("openwave-plugin-probe")?;
    let directory = tempfile::tempdir()?;
    let request = directory.path().join("request.json");
    let report = directory.path().join("parameters.json");
    let file = std::fs::File::create(&request)?;
    serde_json::to_writer(
        file,
        &serde_json::json!({
            "module": entry.module, "class_id": entry.class_id,
            "sample_rate": 48000, "channels": 2, "block_size": 4096,
            "state": entry.state, "parameters": entry.parameters,
        }),
    )?;
    let text = |path: &Path| {
        path.to_str()
            .map(str::to_owned)
            .ok_or_else(|| OperationError::invalid("Plugin inspection requires UTF-8 paths"))
    };
    CommandRunner::new(cancel).run(
        &text(&helper)?,
        &[
            "--request".into(),
            text(&request)?,
            "--report".into(),
            text(&report)?,
        ],
        Duration::from_secs(10),
    )?;
    let mut bytes = Vec::new();
    std::fs::File::open(report)?
        .take(16 * 1024 * 1024 + 1)
        .read_to_end(&mut bytes)?;
    ParameterReport::decode(&bytes, &entry)
}

/// Call from a background thread, never GTK's or the controller's event loop.
/// Cancellation/deadline terminate and reap the owned process group. This is
/// crash isolation, not a security sandbox for hostile native plugins.
pub fn inspect_module(
    paths: &RuntimePaths,
    module: &Path,
    cancel: Arc<AtomicBool>,
) -> Result<InspectedModule> {
    let module = module.canonicalize()?;
    let helper = paths.bin_file("openwave-plugin-probe")?;
    let directory = tempfile::tempdir()?;
    let report = directory.path().join("report.json");
    let text = |path: &Path| {
        path.to_str()
            .map(str::to_owned)
            .ok_or_else(|| OperationError::invalid("Plugin inspection requires UTF-8 paths"))
    };
    CommandRunner::new(cancel).run(
        &text(&helper)?,
        &[
            "--module".into(),
            text(&module)?,
            "--report".into(),
            text(&report)?,
        ],
        Duration::from_secs(10),
    )?;
    let mut bytes = Vec::new();
    std::fs::File::open(report)?
        .take(16 * 1024 * 1024 + 1)
        .read_to_end(&mut bytes)?;
    let classes = decode_inspection(&bytes, &module)?;
    Ok(InspectedModule { module, classes })
}
