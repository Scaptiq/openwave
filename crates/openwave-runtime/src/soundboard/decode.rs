//! Offline decoding. Disk IO stays on import/playback workers, never a device callback.
use super::{StagedAsset, copy_hash, regular};
use crate::process::OwnedChild;
use openwave_core::model::{ErrorCode, OperationError, Result};
use std::{
    io::{Read, Seek, SeekFrom},
    os::{fd::AsRawFd, unix::fs::FileExt},
    path::Path,
    process::Stdio,
    sync::atomic::{AtomicBool, Ordering},
    thread,
    time::{Duration, Instant},
};

/// Resource policy belongs to the caller, independent of the 50 MB input limit.
/// Exhaustion rejects the import; it never creates a shortened sound.
pub struct DecodeBudget {
    pub bytes: u64,
    pub timeout: Duration,
}

/// Verified 48 kHz stereo float PCM. Owns its temporary cache until committed
/// by a future library transaction; dropping it cleans up unsuccessful imports.
/// Lossy-codec overshoots above 0 dBFS are preserved, not silently normalized.
#[derive(Debug)]
pub struct DecodedMedia {
    cache: tempfile::NamedTempFile,
    frames: u64,
}
impl DecodedMedia {
    /// Transfer cache ownership to a clip shared by its active voices.
    pub fn into_clip(self, id: String) -> Result<openwave_core::soundboard::Clip> {
        openwave_core::soundboard::Clip::from_source(id, std::sync::Arc::new(self))
    }
    pub fn frame_count(&self) -> u64 {
        self.frames
    }

    /// Positional reads allow independent overlap voices without shared seeks.
    /// Returns frames read and zeroes the unused tail at EOF. Worker-thread IO.
    pub fn read_frames(&self, start: u64, output: &mut [[f32; 2]]) -> Result<usize> {
        output.fill([0.0; 2]);
        if start > self.frames {
            return Err(OperationError::invalid(
                "Soundboard position exceeds the sound",
            ));
        }
        let count = (self.frames - start).min(output.len() as u64) as usize;
        let mut bytes = [0u8; 8192];
        for (block, frames) in output[..count].chunks_mut(1024).enumerate() {
            let bytes = &mut bytes[..frames.len() * 8];
            self.cache
                .as_file()
                .read_exact_at(bytes, (start + (block * 1024) as u64) * 8)?;
            for (frame, raw) in frames.iter_mut().zip(bytes.chunks_exact(8)) {
                *frame = [
                    f32::from_le_bytes(raw[..4].try_into().unwrap()),
                    f32::from_le_bytes(raw[4..].try_into().unwrap()),
                ];
            }
        }
        Ok(count)
    }
}

impl openwave_core::soundboard::PcmSource for DecodedMedia {
    fn frame_count(&self) -> usize {
        // Checked before constructing DecodedMedia.
        self.frames as usize
    }
    fn read_frames(&self, start: usize, output: &mut [[f32; 2]]) -> Result<usize> {
        DecodedMedia::read_frames(self, start as u64, output)
    }
}

fn check(cancel: &AtomicBool, started: Instant, timeout: Duration) -> Result<()> {
    if cancel.load(Ordering::Acquire) {
        return Err(OperationError::new(
            ErrorCode::Cancelled,
            "Sound import cancelled",
        ));
    }
    if started.elapsed() >= timeout {
        return Err(OperationError::unavailable(
            "Sound decoding exceeded its time budget",
        ));
    }
    Ok(())
}

/// Decode an already staged hash-identified blob. Caller owns the private asset
/// and cache directories and serializes asset edits. FFmpeg reads the held file
/// descriptor through procfs, not the original selected path. Network protocols
/// and playlist/container formats outside the seven admitted types are disabled.
pub fn decode_media(
    assets: &Path,
    asset: &StagedAsset,
    cache_directory: &Path,
    budget: DecodeBudget,
    cancel: &AtomicBool,
) -> Result<DecodedMedia> {
    decode_media_in(
        &crate::paths::RuntimePaths::discover()?,
        assets,
        asset,
        cache_directory,
        budget,
        cancel,
    )
}

/// Use the helper from an explicitly verified staged installation.
pub fn decode_media_in(
    paths: &crate::paths::RuntimePaths,
    assets: &Path,
    asset: &StagedAsset,
    cache_directory: &Path,
    budget: DecodeBudget,
    cancel: &AtomicBool,
) -> Result<DecodedMedia> {
    let started = Instant::now();
    check(cancel, started, budget.timeout)?;
    if budget.bytes < 8
        || budget.bytes >= i64::MAX as u64
        || asset.id.len() != 64
        || !asset
            .id
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    {
        return Err(OperationError::invalid(
            "Invalid sound asset or decode budget",
        ));
    }
    let input = regular(&assets.join(&asset.id))?;
    if copy_hash(input.try_clone()?, std::io::sink())? != *asset {
        return Err(OperationError::invalid(
            "Sound asset changed before decoding",
        ));
    }
    check(cancel, started, budget.timeout)?;
    let mut cache = tempfile::Builder::new()
        .prefix(".decoded-")
        .tempfile_in(cache_directory)?;
    let input_path = format!("/proc/{}/fd/{}", std::process::id(), input.as_raw_fd());
    let limit = (budget.bytes + 1).to_string();
    let args: Vec<String> = [
        "-nostdin",
        "-hide_banner",
        "-loglevel",
        "error",
        "-xerror",
        "-protocol_whitelist",
        "file",
        "-format_whitelist",
        "mp3,wav,ogg,mov,aac,flac,asf",
        "-threads",
        "1",
        "-i",
        &input_path,
        "-map",
        "0:a:0",
        "-vn",
        "-sn",
        "-dn",
        "-map_metadata",
        "-1",
        "-ac",
        "2",
        "-ar",
        "48000",
        "-c:a",
        "pcm_f32le",
        "-threads",
        "1",
        "-f",
        "f32le",
        "-fs",
        &limit,
        "pipe:1",
    ]
    .into_iter()
    .map(str::to_owned)
    .collect();
    let mut child = OwnedChild::spawn_in(
        paths,
        "ffmpeg",
        &args,
        Stdio::from(cache.as_file().try_clone()?),
    )?;
    loop {
        check(cancel, started, budget.timeout)?;
        if cache.as_file().metadata()?.len() > budget.bytes {
            return Err(OperationError::unavailable(
                "Decoded sound exceeds available cache budget",
            ));
        }
        if let Some(status) = child.try_wait()? {
            if !status.success() {
                let diagnostic = child.terminate_with_diagnostics()?;
                let diagnostic = String::from_utf8_lossy(&diagnostic[..diagnostic.len().min(4096)]);
                return Err(OperationError::invalid(format!(
                    "Audio decoder could not read this sound: {}",
                    diagnostic.trim()
                )));
            }
            break;
        }
        thread::sleep(Duration::from_millis(10));
    }
    child.terminate()?;
    let bytes = cache.as_file().metadata()?.len();
    if bytes == 0 || bytes % 8 != 0 || bytes > budget.bytes || usize::try_from(bytes / 8).is_err() {
        return Err(OperationError::invalid(
            "Decoded sound is empty, incomplete or exceeds the cache budget",
        ));
    }
    cache.as_file_mut().seek(SeekFrom::Start(0))?;
    let mut buffer = [0u8; 8192];
    let mut remaining = bytes;
    while remaining > 0 {
        check(cancel, started, budget.timeout)?;
        let count = remaining.min(buffer.len() as u64) as usize;
        cache.as_file_mut().read_exact(&mut buffer[..count])?;
        if buffer[..count]
            .chunks_exact(4)
            .any(|raw| !f32::from_le_bytes(raw.try_into().unwrap()).is_finite())
        {
            return Err(OperationError::invalid(
                "Decoded sound contains non-finite samples",
            ));
        }
        remaining -= count as u64;
    }
    cache.as_file().sync_all()?;
    Ok(DecodedMedia {
        cache,
        frames: bytes / 8,
    })
}
