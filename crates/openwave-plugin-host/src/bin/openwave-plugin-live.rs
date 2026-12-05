#[cfg(target_os = "linux")]
mod linux {
    use clap::Parser;
    use openwave_plugin_host::chain::{Chain, ChainRequest};
    use std::{
        ffi::{CString, c_char, c_void},
        path::PathBuf,
    };
    use vst3_host::AudioBuffers;

    #[derive(Parser)]
    #[command(
        name = "openwave-plugin-live",
        version,
        about = "Run a VST3 chain as an explicitly linked PipeWire DSP node"
    )]
    struct Args {
        #[arg(long)]
        request: PathBuf,
        #[arg(long)]
        node: String,
        #[arg(long)]
        owner: String,
        #[arg(long, default_value = "OpenWave VST3")]
        description: String,
    }

    struct Processor {
        chain: Chain,
        buffers: AudioBuffers,
    }

    unsafe extern "C" {
        fn openwave_plugin_prepare_signals() -> i32;
        fn openwave_plugin_filter(
            name: *const c_char,
            owner: *const c_char,
            description: *const c_char,
            channels: u32,
            rate: u32,
            capacity: u32,
            latency: u32,
            publish_capture_source: u32,
            callback: extern "C" fn(*mut c_void, u32, *const *const f32, *const *mut f32) -> i32,
            userdata: *mut c_void,
        ) -> i32;
    }

    extern "C" fn process(
        opaque: *mut c_void,
        frames: u32,
        input: *const *const f32,
        output: *const *mut f32,
    ) -> i32 {
        // The C shim calls synchronously on the main loop, bounds frames by
        // capacity, and provides channels entries; all output pointers are valid.
        // Catch Rust panics so unwinding never crosses the C ABI boundary.
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let processor = unsafe { &mut *opaque.cast::<Processor>() };
            let frames = frames as usize;
            let channels = processor.buffers.inputs.len();
            processor.buffers.block_size = frames;
            for channel in 0..channels {
                let source = unsafe { *input.add(channel) };
                let destination = &mut processor.buffers.inputs[channel][..frames];
                if source.is_null() {
                    destination.fill(0.0);
                } else {
                    destination
                        .copy_from_slice(unsafe { std::slice::from_raw_parts(source, frames) });
                }
                if destination.iter().any(|value| !value.is_finite()) {
                    return false;
                }
                processor.buffers.outputs[channel][..frames].fill(0.0);
            }
            if processor.chain.process(&mut processor.buffers).is_err() {
                return false;
            }
            if processor
                .buffers
                .outputs
                .iter()
                .any(|channel| channel[..frames].iter().any(|value| !value.is_finite()))
            {
                return false;
            }
            for channel in 0..channels {
                let destination =
                    unsafe { std::slice::from_raw_parts_mut(*output.add(channel), frames) };
                destination.copy_from_slice(&processor.buffers.outputs[channel][..frames]);
            }
            true
        }));
        if matches!(result, Ok(true)) { 0 } else { 1 }
    }

    pub fn run() -> Result<(), Box<dyn std::error::Error>> {
        let args = Args::parse();
        if !args.node.starts_with("openwave_") || args.owner.is_empty() {
            return Err("live worker requires an openwave_ node name and nonempty owner".into());
        }
        // Do this before native modules or PipeWire can create threads. Blocking
        // only in the main loop leaves other threads subject to default SIGTERM.
        let signal_error = unsafe { openwave_plugin_prepare_signals() };
        if signal_error != 0 {
            return Err(std::io::Error::from_raw_os_error(signal_error).into());
        }
        let name = CString::new(args.node)?;
        let owner = CString::new(args.owner)?;
        let description = CString::new(args.description)?;
        let request = ChainRequest::read(&args.request)?;
        let chain = request.load()?;
        let latency = chain.latency_samples()?;
        let mut processor = Processor {
            chain,
            buffers: AudioBuffers::new(
                request.channels,
                request.channels,
                request.block_size,
                request.sample_rate as f64,
            ),
        };
        processor.chain.start()?;
        // All referenced data outlives the blocking C loop and filter teardown.
        let status = unsafe {
            openwave_plugin_filter(
                name.as_ptr(),
                owner.as_ptr(),
                description.as_ptr(),
                request.channels as u32,
                request.sample_rate,
                request.block_size as u32,
                latency,
                u32::from(request.publish_capture_source),
                process,
                (&mut processor as *mut Processor).cast(),
            )
        };
        processor.chain.stop()?;
        if status != 0 {
            return Err(format!("PipeWire plugin worker failed ({status})").into());
        }
        Ok(())
    }
}

fn main() -> std::process::ExitCode {
    #[cfg(target_os = "linux")]
    match linux::run() {
        Ok(()) => return std::process::ExitCode::SUCCESS,
        Err(error) => eprintln!("VST3 live worker: {error}"),
    }
    #[cfg(not(target_os = "linux"))]
    eprintln!("The live PipeWire worker requires Linux");
    std::process::ExitCode::FAILURE
}
