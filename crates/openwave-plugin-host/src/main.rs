//! Standalone VST3 worker. Never load third-party code in the controller/GTK process.
//! This first transport is offline PCM; live PipeWire integration is separate.
use clap::Parser;
use openwave_core::plugins::PluginState;
use openwave_plugin_host::chain::ChainRequest;
use serde::Serialize;
use std::{
    fs::File,
    io::{Read, Write},
    path::{Path, PathBuf},
};
use vst3_host::{AudioBuffers, plugin::PluginInfo};

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

#[derive(Parser)]
#[command(about = "Render a native VST3 effect in a separate worker process")]
struct Args {
    /// JSON module/class, format, normalized parameters and optional saved state.
    #[arg(long)]
    request: PathBuf,
    /// Interleaved little-endian float32 PCM, no header.
    #[arg(long)]
    input: PathBuf,
    /// New output PCM file. Existing files are never overwritten.
    #[arg(long)]
    output: PathBuf,
    /// New JSON result containing plugin identity, latency, frame count and state.
    #[arg(long)]
    report: PathBuf,
}

#[derive(Serialize)]
struct Report<'a> {
    plugin: &'a PluginInfo,
    sample_rate: u32,
    channels: usize,
    frames: u64,
    latency_samples: u32,
    tail_samples: u32,
    state: PluginState,
}

// Reuse fixed-size storage. No padding is emitted for a final short block.
// Input/output validation is deliberately strict: invalid plugin audio fails
// the render instead of passing dry audio or NaNs to a future consumer.
fn render(
    input: &mut impl Read,
    output: &mut impl Write,
    buffers: &mut AudioBuffers,
    mut process: impl FnMut(&mut AudioBuffers) -> Result<()>,
) -> Result<u64> {
    let channels = buffers.inputs.len();
    let capacity = buffers.block_size;
    let frame_bytes = channels * 4;
    let mut bytes = vec![0u8; capacity * frame_bytes];
    let mut frames = 0;
    loop {
        let mut length = 0;
        while length < bytes.len() {
            match input.read(&mut bytes[length..]) {
                Ok(0) => break,
                Ok(count) => length += count,
                Err(error) if error.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(error) => return Err(error.into()),
            }
        }
        if length == 0 {
            break;
        }
        if length % frame_bytes != 0 {
            return Err("incomplete PCM frame".into());
        }
        buffers.block_size = length / frame_bytes;
        for channel in &mut buffers.inputs {
            channel.fill(0.0);
        }
        for channel in &mut buffers.outputs {
            channel.fill(0.0);
        }
        for (frame, samples) in bytes[..length].chunks_exact(frame_bytes).enumerate() {
            for (channel, sample) in samples.as_chunks::<4>().0.iter().enumerate() {
                let value = f32::from_le_bytes(*sample);
                if !value.is_finite() {
                    return Err("non-finite input sample".into());
                }
                buffers.inputs[channel][frame] = value;
            }
        }
        process(buffers)?;
        for (frame, samples) in bytes[..length].chunks_exact_mut(frame_bytes).enumerate() {
            for (channel, sample) in samples.as_chunks_mut::<4>().0.iter_mut().enumerate() {
                let value = buffers.outputs[channel][frame];
                if !value.is_finite() {
                    return Err("plugin produced non-finite audio".into());
                }
                sample.copy_from_slice(&value.to_le_bytes());
            }
        }
        output.write_all(&bytes[..length])?;
        frames += buffers.block_size as u64;
    }
    Ok(frames)
}

fn sibling_temp(path: &Path) -> Result<tempfile::NamedTempFile> {
    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    Ok(tempfile::NamedTempFile::new_in(parent)?)
}

fn run(args: Args) -> Result<()> {
    let request = ChainRequest::read(&args.request)?;
    if args.output == args.report || args.output.exists() || args.report.exists() {
        return Err("output and report must be distinct new files".into());
    }
    let mut input = File::open(&args.input)?;
    let mut output = sibling_temp(&args.output)?;
    let mut report_file = sibling_temp(&args.report)?;
    let mut chain = request.load()?;
    let mut buffers = AudioBuffers::new(
        request.channels,
        request.channels,
        request.block_size,
        request.sample_rate as f64,
    );
    chain.start()?;
    let rendered = render(&mut input, &mut output, &mut buffers, |buffers| {
        chain.process(buffers)?;
        Ok(())
    });
    let stopped = chain.stop();
    let frames = rendered?;
    stopped?;
    let mut saved = chain.snapshot()?;
    if request.legacy {
        let state = saved.effects[0]
            .state
            .take()
            .ok_or("Missing single-plugin state")?;
        serde_json::to_writer_pretty(
            &mut report_file,
            &Report {
                plugin: chain.first_info().ok_or("Missing single-plugin metadata")?,
                sample_rate: request.sample_rate,
                channels: request.channels,
                frames,
                latency_samples: chain.latency_samples()?,
                tail_samples: chain.tail_samples(),
                state,
            },
        )?;
    } else {
        serde_json::to_writer_pretty(
            &mut report_file,
            &serde_json::json!({
                "request": saved, "frames": frames, "latency_samples": chain.latency_samples()?,
                "tail_samples": chain.tail_samples(),
            }),
        )?;
    }
    output.flush()?;
    report_file.flush()?;
    output.persist_noclobber(&args.output)?;
    report_file.persist_noclobber(&args.report)?;
    Ok(())
}

fn main() -> std::process::ExitCode {
    match run(Args::parse()) {
        Ok(()) => std::process::ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("VST3 worker: {error}");
            std::process::ExitCode::FAILURE
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preserves_stereo_order_and_partial_block_length() {
        let samples: Vec<f32> = (0..35)
            .flat_map(|i| [i as f32 / 100.0, -(i as f32) / 100.0])
            .collect();
        let input: Vec<u8> = samples.iter().flat_map(|v| v.to_le_bytes()).collect();
        let mut output = Vec::new();
        let mut buffers = AudioBuffers::new(2, 2, 16, 48000.0);
        let mut blocks = Vec::new();
        let frames = render(&mut input.as_slice(), &mut output, &mut buffers, |b| {
            blocks.push(b.block_size);
            for channel in 0..2 {
                for frame in 0..b.block_size {
                    b.outputs[channel][frame] = b.inputs[channel][frame] * 0.5;
                }
            }
            Ok(())
        })
        .unwrap();
        assert_eq!(frames, 35);
        assert_eq!(blocks, [16, 16, 3]);
        let expected: Vec<u8> = samples
            .iter()
            .flat_map(|v| (v * 0.5).to_le_bytes())
            .collect();
        assert_eq!(output, expected);
    }

    #[test]
    fn rejects_invalid_pcm_and_processor_failures() {
        for input in [vec![0u8; 3], f32::NAN.to_le_bytes().to_vec()] {
            let mut output = Vec::new();
            let mut buffers = AudioBuffers::new(1, 1, 16, 48000.0);
            assert!(
                render(
                    &mut input.as_slice(),
                    &mut output,
                    &mut buffers,
                    |_| panic!("must not process invalid input")
                )
                .is_err()
            );
            assert!(output.is_empty());
        }
        for nonfinite in [false, true] {
            let mut output = Vec::new();
            let mut buffers = AudioBuffers::new(1, 1, 16, 48000.0);
            assert!(
                render(&mut [0u8; 64].as_slice(), &mut output, &mut buffers, |b| {
                    if nonfinite {
                        b.outputs[0][0] = f32::INFINITY;
                        Ok(())
                    } else {
                        Err("plugin failed".into())
                    }
                })
                .is_err()
            );
            assert!(output.is_empty());
        }
    }
}
