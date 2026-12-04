use clap::Parser;
use openwave_core::plugins::{ParameterReport, PluginEntry, PluginParameter};
use openwave_plugin_host::ProbeReport;
use openwave_plugin_host::effect::EffectRequest;
use std::{io::Write, path::PathBuf};

#[derive(Parser)]
#[command(
    name = "openwave-plugin-probe",
    version,
    about = "Inspect one native VST3 module; run through the supervised inspection API"
)]
struct Args {
    #[arg(long, required_unless_present = "request", conflicts_with = "request")]
    module: Option<PathBuf>,
    #[arg(long)]
    request: Option<PathBuf>,
    #[arg(long)]
    report: PathBuf,
}

fn run(args: Args) -> Result<(), Box<dyn std::error::Error>> {
    let report = if let Some(path) = args.request {
        let mut request = EffectRequest::read(&path)?;
        request.module = request.module.canonicalize()?;
        let (_host, plugin) = request.load()?;
        let metadata = plugin.get_parameters()?;
        if metadata.len() > 4096 {
            return Err("plugin exposes too many parameters".into());
        }
        let mut parameters = Vec::new();
        for parameter in metadata {
            let step_count = u32::try_from(parameter.step_count)
                .map_err(|_| "negative plugin parameter step count")?;
            let choices = if (1..=128).contains(&step_count) {
                (0..=step_count)
                    .map(|step| {
                        plugin.format_parameter(parameter.id, step as f64 / step_count as f64)
                    })
                    .collect::<Result<Vec<_>, _>>()
                    .unwrap_or_default()
            } else {
                Vec::new()
            };
            parameters.push(PluginParameter {
                id: parameter.id,
                name: parameter.name,
                value: parameter.value,
                default: parameter.default,
                unit: parameter.unit,
                step_count,
                read_only: parameter.is_read_only,
                display: plugin.format_parameter(parameter.id, parameter.value).ok(),
                choices,
            });
        }
        let report = ParameterReport {
            schema: 1,
            module: request.module.clone(),
            class_id: request.class_id.clone(),
            parameters,
        };
        report.validate(&PluginEntry {
            id: "inspection".into(),
            name: String::new(),
            module: request.module,
            class_id: request.class_id,
            bypassed: false,
            parameters: request.parameters,
            state: request.state,
        })?;
        serde_json::to_value(report)?
    } else {
        let module = args
            .module
            .ok_or("module or request is required")?
            .canonicalize()?;
        let details = vst3_host::discovery::get_detailed_plugin_info(&module)?;
        serde_json::to_value(ProbeReport {
            schema: 1,
            module,
            details,
        })?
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
