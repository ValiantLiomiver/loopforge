use cpal::{FromSample, SizedSample};
use serde::Serialize;
use std::sync::{
    Arc,
    atomic::{AtomicU8, AtomicU32, AtomicU64, Ordering::Relaxed},
};

use std::time::{Duration, Instant};

pub const MIN_MASTER_DB: f32 = -60.0;
pub const MAX_MASTER_DB: f32 = 12.0;

pub(super) type Stereo = [f32; 2];

#[derive(Serialize)]
pub struct AudioDiagnostics {
    pub output_peak: f32,
    pub output_frames: u64,
    pub input_frames: u64,
    pub clipped_frames: u64,
    pub input_overruns: u64,
    pub output_underruns: u64,
    pub backend_xruns: u64,
    pub stream_errors: u64,
    pub realtime_warnings: u64,
}

pub(super) struct Master {
    gain: AtomicU32,
    peak: AtomicU32,
    output_frames: AtomicU64,
    pub input_frames: AtomicU64,
    clipped_frames: AtomicU64,
    pub input_overruns: AtomicU64,
    pub output_underruns: AtomicU64,
    backend_xruns: AtomicU64,
    stream_errors: AtomicU64,
    realtime_warnings: AtomicU64,
}

impl Default for Master {
    fn default() -> Self {
        Self {
            gain: AtomicU32::new(1.0_f32.to_bits()),
            peak: AtomicU32::default(),
            output_frames: AtomicU64::default(),
            input_frames: AtomicU64::default(),
            clipped_frames: AtomicU64::default(),
            input_overruns: AtomicU64::default(),
            output_underruns: AtomicU64::default(),
            backend_xruns: AtomicU64::default(),
            stream_errors: AtomicU64::default(),
            realtime_warnings: AtomicU64::default(),
        }
    }
}

impl Master {
    pub fn set_gain_db(&self, db: f32) {
        self.gain.store(10.0_f32.powf(db / 20.0).to_bits(), Relaxed);
    }

    fn gain(&self) -> f32 {
        f32::from_bits(self.gain.load(Relaxed))
    }

    pub fn output_frames(&self) -> u64 {
        self.output_frames.load(Relaxed)
    }

    pub fn clear_peak(&self) {
        self.peak.store(0, Relaxed);
    }

    pub fn diagnostics(&self) -> AudioDiagnostics {
        AudioDiagnostics {
            output_peak: f32::from_bits(self.peak.load(Relaxed)),
            output_frames: self.output_frames.load(Relaxed),
            input_frames: self.input_frames.load(Relaxed),
            clipped_frames: self.clipped_frames.load(Relaxed),
            input_overruns: self.input_overruns.load(Relaxed),
            output_underruns: self.output_underruns.load(Relaxed),
            backend_xruns: self.backend_xruns.load(Relaxed),
            stream_errors: self.stream_errors.load(Relaxed),
            realtime_warnings: self.realtime_warnings.load(Relaxed),
        }
    }
}

/// A prepared stage owns its state. Processing a frame must not allocate, lock or perform I/O.
trait Processor {
    fn process(&mut self, frame: Stereo) -> Stereo;
}

struct Gain {
    current: f32,
    target: f32,
    delta: f32,
    remaining: u32,
    ramp_frames: u32,
}

impl Gain {
    fn retarget(&mut self, gain: f32) {
        if self.target != gain {
            self.target = gain;
            self.remaining = self.ramp_frames;
            self.delta = (gain - self.current) / self.ramp_frames as f32;
        }
    }
}

impl Processor for Gain {
    fn process(&mut self, [left, right]: Stereo) -> Stereo {
        if self.remaining != 0 {
            self.remaining -= 1;
            self.current = if self.remaining == 0 {
                self.target
            } else {
                self.current + self.delta
            };
        }
        [left * self.current, right * self.current]
    }
}

pub(super) struct OutputStage {
    master: Arc<Master>,
    gain: Gain,
    peak: f32,
    clipped: u64,
    frames: u64,
}

impl OutputStage {
    pub fn new(master: Arc<Master>, sample_rate: u32) -> Self {
        let gain = master.gain();
        Self {
            master,
            gain: Gain {
                current: gain,
                target: gain,
                delta: 0.0,
                remaining: 0,
                ramp_frames: (sample_rate / 200).max(1),
            },
            peak: 0.0,
            clipped: 0,
            frames: 0,
        }
    }

    pub fn begin(&mut self) {
        self.gain.retarget(self.master.gain());
        self.peak = 0.0;
        self.clipped = 0;
        self.frames = 0;
    }

    pub fn end(&self) {
        self.master.peak.store(self.peak.to_bits(), Relaxed);
        self.master.clipped_frames.fetch_add(self.clipped, Relaxed);
        self.master.output_frames.fetch_add(self.frames, Relaxed);
    }

    fn measure(&mut self, peak: f32) {
        self.peak = self.peak.max(peak);
        self.clipped += u64::from(peak > 1.0);
        self.frames += 1;
    }

    pub fn write_mono<T: SizedSample + FromSample<f32>>(&mut self, sample: f32, frame: &mut [T]) {
        let [value, _] = self.gain.process([sample; 2]);
        self.measure(value.abs());
        frame.fill(convert(value));
    }

    pub fn write_stereo<T: SizedSample + FromSample<f32>>(
        &mut self,
        samples: Stereo,
        frame: &mut [T],
    ) {
        if frame.len() == 1 {
            self.write_mono((samples[0] + samples[1]) * 0.5, frame);
        } else {
            let [left, right] = self.gain.process(samples);
            self.measure(left.abs().max(right.abs()));
            frame[0] = convert(left);
            frame[1] = convert(right);
        }
    }
}

fn convert<T: SizedSample + FromSample<f32>>(sample: f32) -> T {
    T::from_sample(sample.clamp(-1.0, 1.0 - f32::EPSILON))
}

/// Checked by the control worker, never by a device callback.
pub(super) struct Watchdog {
    frames: u64,
    last_progress: Instant,
}

impl Watchdog {
    const TIMEOUT: Duration = Duration::from_secs(3);

    pub fn new(frames: u64) -> Self {
        Self {
            frames,
            last_progress: Instant::now(),
        }
    }

    pub fn stalled(&mut self, frames: u64) -> bool {
        self.stalled_at(frames, Instant::now())
    }

    fn stalled_at(&mut self, frames: u64, now: Instant) -> bool {
        if frames != self.frames {
            self.frames = frames;
            self.last_progress = now;
        }
        now.duration_since(self.last_progress) >= Self::TIMEOUT
    }
}

/// Keep the first fatal cause so the non-real-time worker can report it.
#[derive(Default)]
pub(super) struct StreamFault(AtomicU8);

impl StreamFault {
    pub fn report(&self, kind: cpal::ErrorKind, master: &Master) {
        use cpal::ErrorKind;
        let code = match kind {
            ErrorKind::RealtimeDenied => {
                master.realtime_warnings.fetch_add(1, Relaxed);
                return;
            }
            ErrorKind::DeviceNotAvailable => 1,
            ErrorKind::DeviceChanged | ErrorKind::StreamInvalidated => 2,
            ErrorKind::PermissionDenied => 3,
            ErrorKind::Xrun => {
                master.backend_xruns.fetch_add(1, Relaxed);
                4
            }
            ErrorKind::HostUnavailable => 5,
            _ => 6,
        };
        master.stream_errors.fetch_add(1, Relaxed);
        let _ = self.0.compare_exchange(0, code, Relaxed, Relaxed);
    }

    pub fn message(&self) -> Option<&'static str> {
        match self.0.load(Relaxed) {
            0 => None,
            1 => Some("device unavailable or disconnected"),
            2 => Some("device route changed or stream invalidated; restart the stream"),
            3 => Some("permission denied by the audio backend"),
            4 => Some("device buffer underrun or overrun"),
            5 => Some("audio host unavailable"),
            _ => Some("audio backend failure"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn master_ramps_gain_measures_clips_and_preserves_channel_layout() {
        let master = Arc::new(Master::default());
        let mut stage = OutputStage::new(master.clone(), 8_000);
        master.set_gain_db(6.0);
        stage.begin();
        let mut stereo = [0.0_f32; 2];
        stage.write_stereo([0.75, -0.5], &mut stereo);
        assert!(stereo[0] > 0.75 && stereo[0] < 0.8);
        for _ in 1..40 {
            stage.write_stereo([0.75, -0.5], &mut stereo);
        }
        assert!(stereo[0] > 0.99 && stereo[0] < 1.0);
        assert!(stereo[1] < -0.99);
        stage.end();
        let stats = master.diagnostics();
        assert_eq!(stats.output_frames, 40);
        assert!(stats.output_peak > 1.0 && stats.clipped_frames > 0);
        stage.begin();
        let mut mono = [0.0_f32];
        stage.write_stereo([0.5, -0.5], &mut mono);
        stage.end();
        assert_eq!(mono, [0.0]);
        assert_eq!(master.diagnostics().output_peak, 0.0);
    }

    #[test]
    fn timeout_tracks_device_progress_from_the_worker_clock() {
        let start = Instant::now();
        let mut watchdog = Watchdog {
            frames: 10,
            last_progress: start,
        };
        assert!(!watchdog.stalled_at(10, start + Duration::from_secs(2)));
        assert!(!watchdog.stalled_at(20, start + Duration::from_secs(3)));
        assert!(!watchdog.stalled_at(20, start + Duration::from_secs(5)));
        assert!(watchdog.stalled_at(20, start + Duration::from_secs(6)));
    }

    #[test]
    fn driver_notice_keeps_stream_alive_and_first_fatal_cause_is_retained() {
        let master = Master::default();
        let fault = StreamFault::default();
        fault.report(cpal::ErrorKind::RealtimeDenied, &master);
        assert!(fault.message().is_none());
        fault.report(cpal::ErrorKind::DeviceNotAvailable, &master);
        fault.report(cpal::ErrorKind::Xrun, &master);
        assert_eq!(fault.message(), Some("device unavailable or disconnected"));
        let stats = master.diagnostics();
        assert_eq!(
            (
                stats.realtime_warnings,
                stats.stream_errors,
                stats.backend_xruns
            ),
            (1, 2, 1)
        );
    }
}
