//! 48 kHz archive recorder (local patch).
//!
//! The live pipeline is fixed at 16 kHz (STT, VAD and AEC models), so `audio.mp3` came out
//! at 16 kHz. This runs a second raw capture at 48 kHz (mic left, speaker right, no AEC) and,
//! when the session ends, swaps its MP3 in for `audio.mp3`. Any failure keeps the original.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use anlg_audio::{AudioProvider, CaptureConfig, CaptureEvent};
use anlg_mp3::StereoStreamEncoder;
use tokio_util::sync::CancellationToken;

const HQ_RATE: u32 = 48_000;
const HQ_CHUNK: usize = 4_800;
const HQ_FILE: &str = "audio_hq.mp3";
const FINAL_FILE: &str = "audio.mp3";
const OPEN_ATTEMPTS: usize = 50;

// shortcut: process-wide flag mirrored from the source actor's mute, fine while one session records at a time.
pub(crate) static MIC_MUTED: AtomicBool = AtomicBool::new(false);

pub(crate) struct HqRecorder {
    cancel: CancellationToken,
    task: tokio::task::JoinHandle<Option<f64>>,
    dir: PathBuf,
    started: Instant,
}

impl HqRecorder {
    pub(crate) fn spawn(
        audio: Arc<dyn AudioProvider>,
        mic_device: Option<String>,
        dir: PathBuf,
    ) -> Self {
        MIC_MUTED.store(false, Ordering::Relaxed);
        let cancel = CancellationToken::new();
        let task = tokio::spawn(run(audio, mic_device, dir.join(HQ_FILE), cancel.clone()));
        Self {
            cancel,
            task,
            dir,
            started: Instant::now(),
        }
    }

    /// Stops the capture. Call after the regular recorder has written `audio.mp3`.
    pub(crate) async fn finish(self) {
        self.cancel.cancel();
        let secs = self.task.await.ok().flatten();
        let hq = self.dir.join(HQ_FILE);
        let wall = self.started.elapsed().as_secs_f64();
        match secs {
            Some(secs) if swap_allowed(&self.dir, secs, wall) => {
                if let Err(error) = std::fs::rename(&hq, self.dir.join(FINAL_FILE)) {
                    tracing::warn!(error.message = %error, "hq_audio_swap_failed");
                    let _ = std::fs::remove_file(&hq);
                }
            }
            _ => {
                tracing::warn!("hq_audio_discarded");
                let _ = std::fs::remove_file(&hq);
            }
        }
    }
}

// Keep the original unless the HQ file covers nearly the whole session and an audio.mp3 exists to replace.
fn swap_allowed(dir: &Path, hq_secs: f64, wall_secs: f64) -> bool {
    dir.join(FINAL_FILE).exists() && hq_secs >= 1.0 && hq_secs >= wall_secs * 0.9
}

async fn run(
    audio: Arc<dyn AudioProvider>,
    mic_device: Option<String>,
    path: PathBuf,
    cancel: CancellationToken,
) -> Option<f64> {
    let mut stream = None;
    for _ in 0..OPEN_ATTEMPTS {
        let config = CaptureConfig {
            sample_rate: HQ_RATE,
            chunk_size: HQ_CHUNK,
            mic_device: mic_device.clone(),
            enable_aec: false,
        };
        match audio.open_capture(config) {
            Ok(opened) => {
                stream = Some(opened);
                break;
            }
            // The main capture may hold the mic start-up lock right now; retry shortly.
            Err(_) => tokio::select! {
                _ = cancel.cancelled() => return None,
                _ = tokio::time::sleep(Duration::from_millis(200)) => {}
            },
        }
    }
    let mut stream = stream?;

    std::fs::create_dir_all(path.parent()?).ok()?;
    let mut out = std::io::BufWriter::new(std::fs::File::create(&path).ok()?);
    let mut encoder = StereoStreamEncoder::new(HQ_RATE).ok()?;
    let mut bytes = Vec::new();
    let mut frames = 0usize;

    loop {
        let item = tokio::select! {
            _ = cancel.cancelled() => break,
            item = stream.next_event() => item,
        };
        match item {
            Some(Ok(CaptureEvent::Frame(frame) | CaptureEvent::Gap(frame))) => {
                let mic: &[f32] = &frame.raw_mic;
                let silence;
                let mic = if MIC_MUTED.load(Ordering::Relaxed) {
                    silence = vec![0.0f32; mic.len()];
                    &silence[..]
                } else {
                    mic
                };
                bytes.clear();
                encoder.encode_f32(mic, &frame.raw_speaker, &mut bytes).ok()?;
                out.write_all(&bytes).ok()?;
                frames += mic.len().max(frame.raw_speaker.len());
            }
            Some(Ok(_)) => {}
            // Capture died: a partial file must never replace the full recording.
            Some(Err(_)) | None => return None,
        }
    }

    bytes.clear();
    encoder.finish(&mut bytes).ok()?;
    out.write_all(&bytes).ok()?;
    out.flush().ok()?;
    Some(frames as f64 / HQ_RATE as f64)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn swap_needs_existing_audio_and_full_coverage() {
        let dir = std::env::temp_dir().join(format!("hq-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let _ = std::fs::remove_file(dir.join(FINAL_FILE));
        assert!(!swap_allowed(&dir, 60.0, 60.0));
        std::fs::write(dir.join(FINAL_FILE), b"x").unwrap();
        assert!(swap_allowed(&dir, 59.0, 60.0));
        assert!(!swap_allowed(&dir, 30.0, 60.0));
        assert!(!swap_allowed(&dir, 0.5, 0.5));
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
