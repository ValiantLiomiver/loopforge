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

    pub fn begin_count_in(&mut self, position: u64, end: u64, clock: SampleClock) -> u64 {
        if !self.enabled {
            return 0;
        }
        let earlier_beats = clock.frame_at(Tick((self.beats_per_bar - 1) * self.beat_ticks));
        if self.next_beat == 0 || self.next_frame >= end {
            return clock.frame_at(Tick(self.beats_per_bar * self.beat_ticks));
        }
        let previous_beat = clock.frame_at(Tick((self.next_beat - 1) * self.beat_ticks));
        let accent = usize::from(self.beats_per_bar == 1);
        // Keep the last count-in click ringing if playback starts just after the previous beat.
        self.last_click = Some((previous_beat, accent));
        earlier_beats + position - previous_beat
    }

    pub fn count_in_sample(&self, frame: u64, clock: SampleClock) -> f32 {
        if !self.enabled {
            return 0.0;
        }
        let beat = clock.tick_at(frame).0 / self.beat_ticks;
        let start = clock.frame_at(Tick(beat * self.beat_ticks));
        self.clicks[usize::from(beat == 0)]
            .get((frame - start) as usize)
            .copied()
            .unwrap_or(0.0)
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn count_in_matches_the_downbeat_and_stays_on_grid_from_an_offbeat_cursor() {
        let clock = SampleClock::new(137, 8_000).unwrap();
        let mut metronome = Metronome::new(true, TimeSignature::default(), 8_000);
        let beat = metronome.beat_ticks;
        let first = clock.frame_at(Tick(beat));
        let second = clock.frame_at(Tick(2 * beat));
        let cursor = first + 50;
        metronome.reposition(cursor, clock);
        let count_in = metronome.begin_count_in(cursor, second + 1, clock);

        let earlier_beats = clock.frame_at(Tick(3 * beat));
        assert_eq!(count_in + second - cursor, earlier_beats + second - first);
        assert_eq!(
            metronome.sample(cursor, clock),
            metronome.count_in_sample(count_in, clock)
        );
        assert_eq!(metronome.sample(second - 1, clock), 0.0);
        assert_ne!(metronome.sample(second, clock), 0.0);

        metronome.reposition(0, clock);
        assert_eq!(
            metronome.begin_count_in(0, second, clock),
            clock.frame_at(Tick(4 * beat))
        );
        for frame in 0..192 {
            assert_eq!(
                metronome.sample(frame, clock),
                metronome.count_in_sample(frame, clock)
            );
        }
    }
}
