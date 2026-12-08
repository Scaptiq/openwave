//! Private request/reply protocol for one live worker generation.
//!
//! The supervisor owns the peer of an inherited Unix socket. It sends one
//! request at a time and must discard the connection after any I/O failure.
use super::PluginState;
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use std::io::{self, Read, Write};

pub const REQUEST_LIMIT: usize = 2 * 1024;
pub const RESPONSE_LIMIT: usize = 16 * 1024 * 1024 + 8 * REQUEST_LIMIT;
pub const STATE_LIMIT: usize = 4 * 1024 * 1024;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "command", rename_all = "snake_case", deny_unknown_fields)]
pub enum Command {
    Open { entry: String },
    Close { entry: String },
    Status,
    Capture { entry: String },
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "result", rename_all = "snake_case", deny_unknown_fields)]
pub enum Reply {
    Done,
    Status { entry: Option<String> },
    State { state: PluginState },
    StatePending,
    Error { message: String },
}

pub fn read_frame<T: DeserializeOwned>(input: &mut impl Read, limit: usize) -> io::Result<T> {
    let mut length = [0; 4];
    input.read_exact(&mut length)?;
    let length = u32::from_be_bytes(length) as usize;
    if length == 0 || length > limit {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "invalid plugin control frame size",
        ));
    }
    let mut bytes = vec![0; length];
    input.read_exact(&mut bytes)?;
    serde_json::from_slice(&bytes).map_err(io::Error::other)
}

pub fn write_frame<T: Serialize>(
    output: &mut impl Write,
    limit: usize,
    value: &T,
) -> io::Result<()> {
    let bytes = serde_json::to_vec(value).map_err(io::Error::other)?;
    let length = u32::try_from(bytes.len())
        .ok()
        .filter(|_| bytes.len() <= limit)
        .ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::InvalidData,
                "plugin control frame is too large",
            )
        })?;
    output.write_all(&length.to_be_bytes())?;
    output.write_all(&bytes)
}
