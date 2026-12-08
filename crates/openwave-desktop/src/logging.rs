//! OBS WebSocket tracing contains authentication proofs and private payloads.
//! An explicit RUST_LOG submodule directive must not bypass that exclusion.
struct ApplicationLogger(env_logger::Logger);
impl log::Log for ApplicationLogger {
    fn enabled(&self, metadata: &log::Metadata<'_>) -> bool {
        metadata.target() != "tungstenite"
            && !metadata.target().starts_with("tungstenite::")
            && self.0.enabled(metadata)
    }
    fn log(&self, record: &log::Record<'_>) {
        if self.enabled(record.metadata()) {
            self.0.log(record);
        }
    }
    fn flush(&self) {
        self.0.flush();
    }
}
pub(crate) fn init() {
    let logger = env_logger::Builder::from_env(env_logger::Env::default()).build();
    let level = logger.filter();
    if log::set_boxed_logger(Box::new(ApplicationLogger(logger))).is_ok() {
        log::set_max_level(level);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use log::Log;
    use std::{
        io::Write,
        sync::{Arc, Mutex},
    };
    struct Output(Arc<Mutex<Vec<u8>>>);
    impl Write for Output {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(bytes);
            Ok(bytes.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    #[test]
    fn explicit_websocket_trace_never_logs_authentication_or_obs_payloads() {
        let output = Arc::new(Mutex::new(Vec::new()));
        let inner = env_logger::Builder::new()
            .filter_level(log::LevelFilter::Trace)
            .filter_module("tungstenite::protocol::frame", log::LevelFilter::Trace)
            .target(env_logger::Target::Pipe(Box::new(Output(output.clone()))))
            .build();
        let logger = ApplicationLogger(inner);
        for target in [
            "tungstenite",
            "tungstenite::protocol",
            "tungstenite::protocol::frame",
        ] {
            logger.log(
                &log::Record::builder()
                    .target(target)
                    .level(log::Level::Trace)
                    .args(format_args!("private OBS proof and settings"))
                    .build(),
            );
        }
        logger.log(
            &log::Record::builder()
                .target("openwave_desktop")
                .level(log::Level::Trace)
                .args(format_args!("ordinary diagnostic trace"))
                .build(),
        );
        logger.flush();
        let text = String::from_utf8(output.lock().unwrap().clone()).unwrap();
        assert!(text.contains("ordinary diagnostic trace"));
        assert!(!text.contains("private OBS"));
    }
}
