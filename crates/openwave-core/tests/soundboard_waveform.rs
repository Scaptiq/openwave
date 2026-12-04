use openwave_core::{
    model::{ErrorCode, OperationError, Result},
    soundboard::{Clip, PcmSource, WaveformPeak},
};
use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};

#[test]
fn waveform_covers_uneven_bins_and_keeps_stereo_extrema() {
    let clip = Clip::new(
        "sound".into(),
        vec![
            [1.0, -1.0],
            [0.2, 0.3],
            [0.5, -0.5],
            [0.0, 0.0],
            [-0.75, 0.25],
        ],
    )
    .unwrap();
    let waveform = clip.waveform(2, || Ok(())).unwrap();
    assert_eq!(waveform.frames, 5);
    assert_eq!(
        waveform.peaks,
        [
            WaveformPeak {
                min: -1.0,
                max: 1.0
            },
            WaveformPeak {
                min: -0.75,
                max: 0.5
            }
        ]
    );
    assert_eq!(clip.waveform(4096, || Ok(())).unwrap().peaks.len(), 5);
    assert!(clip.waveform(0, || Ok(())).is_err());
    assert!(clip.waveform(4097, || Ok(())).is_err());
}

#[derive(Debug)]
struct Generated {
    reads: Arc<AtomicUsize>,
    fault: u8,
}
impl PcmSource for Generated {
    fn frame_count(&self) -> usize {
        10003
    }
    fn read_frames(&self, start: usize, output: &mut [[f32; 2]]) -> Result<usize> {
        assert!(output.len() <= 256);
        assert!(start + output.len() <= self.frame_count());
        self.reads.fetch_add(1, Ordering::SeqCst);
        if start >= 256 {
            match self.fault {
                1 => return Ok(output.len() - 1),
                2 => return Err(OperationError::unavailable("read failed")),
                3 => {
                    output.fill([f32::NAN; 2]);
                    return Ok(output.len());
                }
                _ => {}
            }
        }
        for (i, frame) in output.iter_mut().enumerate() {
            *frame = [
                (start + i) as f32 / 10003.0,
                -((start + i) as f32 / 10003.0),
            ];
        }
        Ok(output.len())
    }
}

#[test]
fn streaming_waveform_matches_memory_and_reads_in_bounded_chunks() {
    let reads = Arc::new(AtomicUsize::new(0));
    let source = Arc::new(Generated {
        reads: reads.clone(),
        fault: 0,
    });
    let clip = Clip::from_source("stream".into(), source).unwrap();
    let memory = Clip::new(
        "memory".into(),
        (0..10003)
            .map(|i| [i as f32 / 10003.0, -(i as f32 / 10003.0)])
            .collect(),
    )
    .unwrap();
    for bins in [1, 17, 512, 4096] {
        assert_eq!(
            clip.waveform(bins, || Ok(())).unwrap(),
            memory.waveform(bins, || Ok(())).unwrap()
        );
    }
    assert!(reads.load(Ordering::SeqCst) > 40);
}

#[test]
fn cancellation_and_source_failures_never_return_partial_waveforms() {
    let reads = Arc::new(AtomicUsize::new(0));
    let clip = Clip::from_source(
        "stream".into(),
        Arc::new(Generated {
            reads: reads.clone(),
            fault: 0,
        }),
    )
    .unwrap();
    let cancelled = || Err(OperationError::new(ErrorCode::Cancelled, "cancelled"));
    assert_eq!(
        clip.waveform(1, cancelled).unwrap_err().code,
        ErrorCode::Cancelled
    );
    assert_eq!(reads.load(Ordering::SeqCst), 0);
    assert_eq!(
        clip.waveform(1, || if reads.load(Ordering::SeqCst) >= 2 {
            cancelled()
        } else {
            Ok(())
        })
        .unwrap_err()
        .code,
        ErrorCode::Cancelled
    );
    assert_eq!(reads.load(Ordering::SeqCst), 2);
    for fault in 1..=3 {
        let clip = Clip::from_source(
            "broken".into(),
            Arc::new(Generated {
                reads: reads.clone(),
                fault,
            }),
        )
        .unwrap();
        assert!(clip.waveform(1, || Ok(())).is_err());
    }
}
