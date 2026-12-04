//! Background-only plugin inspection. Native code runs in a bounded child group.
use crate::{paths::RuntimePaths, process::CommandRunner};
use openwave_core::{
    model::{OperationError, Result},
    plugins::{PluginClass, decode_inspection},
};
use std::{
    io::Read,
    path::{Path, PathBuf},
    sync::{Arc, atomic::AtomicBool},
    time::Duration,
};

#[derive(Debug)]
pub struct InspectedModule {
    pub module: PathBuf,
    pub classes: Vec<PluginClass>,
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
