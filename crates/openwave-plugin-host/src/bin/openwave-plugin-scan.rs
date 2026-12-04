use clap::Parser;
use std::{io::Write, path::PathBuf, time::Duration};

#[derive(Parser)]
#[command(about = "Find and inspect native VST3 bundles in explicit search directories")]
struct Args {
    #[arg(long, required = true)]
    root: Vec<PathBuf>,
    /// Defaults to openwave-plugin-probe alongside this executable.
    #[arg(long)]
    probe: Option<PathBuf>,
    /// Per-plugin deadline in seconds.
    #[arg(long, default_value_t = 10, value_parser = clap::value_parser!(u64).range(1..=60))]
    timeout: u64,
    /// New JSON catalog. Individual failed modules are listed in failures.
    #[arg(long)]
    report: PathBuf,
}

fn run(args: Args) -> Result<(), Box<dyn std::error::Error>> {
    if args.report.exists() {
        return Err("catalog output already exists".into());
    }
    let probe = match args.probe {
        Some(path) => path,
        None => std::env::current_exe()?.with_file_name(if cfg!(windows) {
            "openwave-plugin-probe.exe"
        } else {
            "openwave-plugin-probe"
        }),
    };
    let report = openwave_plugin_host::discovery::scan(
        &args.root,
        &probe,
        Duration::from_secs(args.timeout),
    )?;
    let parent = args
        .report
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(std::path::Path::new("."));
    let mut output = tempfile::NamedTempFile::new_in(parent)?;
    serde_json::to_writer_pretty(&mut output, &report)?;
    output.flush()?;
    output.persist_noclobber(args.report)?;
    Ok(())
}

fn main() -> std::process::ExitCode {
    match run(Args::parse()) {
        Ok(()) => std::process::ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("VST3 scan: {error}");
            std::process::ExitCode::FAILURE
        }
    }
}
