use crate::transport::{SampleClock, Tick, TimeSignature};

pub(super) struct Metronome {
    enabled: bool,
    beat_ticks: u64,
    beats_per_bar: u64,
    next_beat: u64,
    next_frame: u64,
    last_click: Option<(u64, usize)>,
    clicks: [Vec<f32>; 2],
}

impl Metronome {
    pub fn new(enabled: bool, signature: TimeSignature, sample_rate: u32) -> Self {
        let frames = (sample_rate * 24 / 1000) as usize;
        let pulse = |frequency: f32, gain: f32| {
            (0..frames)
                .map(|frame| {
                    let phase =
                        std::f32::consts::TAU * frequency * frame as f32 / sample_rate as f32;
                    let fade = 1.0 - frame as f32 / frames as f32;
                    gain * phase.cos() * fade.powi(3)
                })
                .collect()
        };
        Self {
            enabled,
            beat_ticks: signature.beat_ticks(),
            beats_per_bar: u64::from(signature.beats_per_bar),
            next_beat: 0,
            next_frame: 0,
            last_click: None,
            clicks: [pulse(900.0, 0.14), pulse(1450.0, 0.24)],
        }
    }

    pub fn count_in_frames(&self, clock: SampleClock) -> u64 {
        if self.enabled {
            clock.frame_at(Tick(self.beat_ticks))
        } else {
            0
        }
    }

    pub fn count_in_sample(&self, frame: u64) -> f32 {
        if self.enabled {
            self.clicks[0].get(frame as usize).copied().unwrap_or(0.0)
        } else {
            0.0
        }
    }

    pub fn reposition(&mut self, position: u64, clock: SampleClock) {
        self.last_click = None;
        self.next_beat = clock.tick_at(position).0 / self.beat_ticks;
        self.next_frame = clock.frame_at(Tick(self.next_beat * self.beat_ticks));
        if self.next_frame < position {
            self.advance_beat(clock);
        }
    }

    pub fn set_enabled(&mut self, enabled: bool, position: u64, clock: SampleClock) {
        if enabled != self.enabled {
            self.enabled = enabled;
            self.reposition(position, clock);
        }
    }

    pub fn sample(&mut self, position: u64, clock: SampleClock) -> f32 {
        if !self.enabled {
            return 0.0;
        }
        if position == self.next_frame {
            let accent = usize::from(self.next_beat.is_multiple_of(self.beats_per_bar));
            self.last_click = Some((position, accent));
            self.advance_beat(clock);
        }
        let Some((start, accent)) = self.last_click else {
            return 0.0;
        };
        if let Some(&sample) = self.clicks[accent].get((position - start) as usize) {
            sample
        } else {
            self.last_click = None;
            0.0
        }
    }

    fn advance_beat(&mut self, clock: SampleClock) {
        self.next_beat += 1;
        self.next_frame = clock.frame_at(Tick(self.next_beat * self.beat_ticks));
    }
}
