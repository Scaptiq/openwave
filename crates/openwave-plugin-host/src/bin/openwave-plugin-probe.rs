use clap::Parser;
use openwave_plugin_host::ProbeReport;
use std::{io::Write, path::PathBuf};

#[derive(Parser)]
#[command(
    version,
    about = "Inspect one native VST3 module; run through the supervised inspection API"
)]
struct Args {
    #[arg(long)]
    module: PathBuf,
    #[arg(long)]
    report: PathBuf,
}

fn run(args: Args) -> Result<(), Box<dyn std::error::Error>> {
    let module = args.module.canonicalize()?;
    let details = vst3_host::discovery::get_detailed_plugin_info(&module)?;
    let report = ProbeReport {
        schema: 1,
        module,
        details,
    };
    let parent = args
        .report
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(std::path::Path::new("."));
    let mut output = tempfile::NamedTempFile::new_in(parent)?;
    serde_json::to_writer(&mut output, &report)?;
    output.flush()?;
    output.persist_noclobber(args.report)?;
    Ok(())
}

fn main() -> std::process::ExitCode {
    match run(Args::parse()) {
        Ok(()) => std::process::ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("VST3 probe: {error}");
            std::process::ExitCode::FAILURE
        }
    }
}
