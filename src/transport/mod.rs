use serde::{Deserialize, Serialize};
use std::time::Duration;

pub const TICKS_PER_QUARTER: u64 = 960;
const SECONDS_PER_MINUTE: u128 = 60;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(transparent)]
pub struct Tick(pub u64);

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct LoopWindow {
    pub start: Tick,
    pub end: Tick,
}

impl LoopWindow {
    pub(crate) fn frames(self, clock: SampleClock) -> std::ops::Range<u64> {
        clock.frame_at(self.start)..clock.frame_at(self.end)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TimeSignature {
    pub beats_per_bar: u8,
    pub beat_unit: u8,
}

impl Default for TimeSignature {
    fn default() -> Self {
        Self {
            beats_per_bar: 4,
            beat_unit: 4,
        }
    }
}

impl TimeSignature {
    pub fn is_valid(self) -> bool {
        (1..=32).contains(&self.beats_per_bar) && matches!(self.beat_unit, 1 | 2 | 4 | 8 | 16 | 32)
    }

    pub fn beat_ticks(self) -> u64 {
        TICKS_PER_QUARTER * 4 / u64::from(self.beat_unit)
    }

    pub fn bar_ticks(self) -> u64 {
        self.beat_ticks() * u64::from(self.beats_per_bar)
    }

    pub fn bar_beat(self, tick: Tick) -> (u64, u64) {
        let beats = tick.0 / self.beat_ticks();
        let meter = u64::from(self.beats_per_bar);
        (beats / meter + 1, beats % meter + 1)
    }
}

/// A sample position counts audio frames, regardless of channel count.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SampleClock {
    bpm: u32,
    sample_rate: u32,
}

impl SampleClock {
    pub fn new(bpm: u32, sample_rate: u32) -> Option<Self> {
        ((20..=400).contains(&bpm) && (8_000..=384_000).contains(&sample_rate))
            .then_some(Self { bpm, sample_rate })
    }

    /// The first frame at or after this musical boundary.
    pub fn frame_at(self, tick: Tick) -> u64 {
        let numerator = u128::from(tick.0) * u128::from(self.sample_rate) * SECONDS_PER_MINUTE;
        let denominator = u128::from(self.bpm) * u128::from(TICKS_PER_QUARTER);
        u64::try_from(numerator.div_ceil(denominator)).unwrap_or(u64::MAX)
    }

    pub fn tick_at(self, frame: u64) -> Tick {
        let numerator = u128::from(frame) * u128::from(self.bpm) * u128::from(TICKS_PER_QUARTER);
        let denominator = u128::from(self.sample_rate) * SECONDS_PER_MINUTE;
        Tick(u64::try_from(numerator / denominator).unwrap_or(u64::MAX))
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum PlayState {
    #[default]
    Stopped,
    Playing,
    Paused,
}

#[derive(Default)]
pub struct Transport {
    state: PlayState,
    frame: u64,
}

impl Transport {
    pub fn state(&self) -> PlayState {
        self.state
    }

    pub fn frame(&self) -> u64 {
        self.frame
    }

    pub fn play(&mut self, clock: SampleClock, end: Tick, looping: Option<LoopWindow>) {
        if let Some(window) = looping {
            let range = window.frames(clock);
            if !range.contains(&self.frame) {
                self.frame = range.start;
            }
        } else if self.frame >= clock.frame_at(end) {
            self.frame = 0;
        }
        self.state = PlayState::Playing;
    }

    pub fn pause(&mut self) {
        if self.state == PlayState::Playing {
            self.state = PlayState::Paused;
        }
    }

    pub fn stop(&mut self) {
        *self = Self::default();
    }

    pub fn seek(&mut self, clock: SampleClock, tick: Tick, end: Tick) {
        self.frame = clock.frame_at(tick.min(end));
    }

    /// Advance through the half-open loop region or to the end of the arrangement.
    pub fn advance(
        &mut self,
        frames: u64,
        clock: SampleClock,
        end: Tick,
        looping: Option<LoopWindow>,
    ) {
        if self.state != PlayState::Playing {
            return;
        }
        let end = clock.frame_at(end);
        let next = u128::from(self.frame) + u128::from(frames);
        if let Some(range) = looping
            .map(|window| window.frames(clock))
            .filter(|range| !range.is_empty())
        {
            let relative = if range.contains(&self.frame) {
                self.frame - range.start
            } else {
                0
            };
            let next = u128::from(relative) + u128::from(frames);
            self.frame = range.start + (next % u128::from(range.end - range.start)) as u64;
        } else if next >= u128::from(end) {
            self.frame = end;
            self.state = PlayState::Stopped;
        } else {
            self.frame = next as u64;
        }
    }
}

/// Wall-clock source for the silent preview. An audio backend supplies frames directly.
#[derive(Default)]
pub struct PreviewClock {
    remainder: u128,
}

impl PreviewClock {
    pub fn frames_elapsed(&mut self, elapsed: Duration, clock: SampleClock) -> u64 {
        const NANOS_PER_SECOND: u128 = 1_000_000_000;
        let scaled = elapsed.as_nanos() * u128::from(clock.sample_rate) + self.remainder;
        self.remainder = scaled % NANOS_PER_SECOND;
        u64::try_from(scaled / NANOS_PER_SECOND).unwrap_or(u64::MAX)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rounds_boundaries_up_and_derives_duration_from_both_ends() {
        let clock = SampleClock::new(137, 44_100).unwrap();
        let start = Tick(1_234);
        let end = Tick(5_074);
        for tick in [start, end] {
            let frame = clock.frame_at(tick);
            assert!(clock.tick_at(frame - 1) < tick);
            assert_eq!(clock.tick_at(frame), tick);
        }
        assert_eq!(clock.frame_at(end) - clock.frame_at(start), 77_255);
        assert_eq!(
            TimeSignature {
                beats_per_bar: 6,
                beat_unit: 8
            }
            .bar_beat(Tick(3_360)),
            (2, 2)
        );
    }

    #[test]
    fn transport_wraps_exactly_and_pause_preserves_position() {
        let clock = SampleClock::new(120, 48_000).unwrap();
        let end = Tick(3_840);
        let length = clock.frame_at(end);
        let mut transport = Transport::default();
        transport.play(clock, end, None);
        let looping = Some(LoopWindow {
            start: Tick(0),
            end,
        });
        transport.advance(length * 2 + 11, clock, end, looping);
        transport.pause();
        transport.advance(100, clock, end, looping);
        assert_eq!(transport.frame(), 11);
        transport.play(clock, end, None);
        transport.advance(length, clock, end, None);
        assert_eq!(transport.state(), PlayState::Stopped);
        assert_eq!(transport.frame(), length);
        transport.play(clock, end, None);
        assert_eq!(transport.frame(), 0);
        transport.seek(clock, Tick(960), end);
        assert_eq!(transport.frame(), 24_000);
        transport.stop();
        assert_eq!(transport.frame(), 0);
    }

    #[test]
    fn starts_at_custom_loop_in_and_wraps_at_the_exclusive_end() {
        let clock = SampleClock::new(120, 48_000).unwrap();
        let window = LoopWindow {
            start: Tick(960),
            end: Tick(2880),
        };
        let end = Tick(3840);
        let mut transport = Transport::default();
        transport.play(clock, end, Some(window));
        assert_eq!(transport.frame(), 24_000);
        transport.advance(48_000 * 3 - 1, clock, end, Some(window));
        assert_eq!(transport.frame(), 71_999);
        transport.advance(1, clock, end, Some(window));
        assert_eq!(transport.frame(), 24_000);
        transport.seek(clock, Tick(1920), end);
        transport.play(clock, end, Some(window));
        assert_eq!(transport.frame(), 48_000);
    }

    #[test]
    fn preview_frames_are_independent_of_ui_update_partitioning() {
        let clock = SampleClock::new(120, 44_100).unwrap();
        let mut preview = PreviewClock::default();
        let frames: u64 = (0..1000)
            .map(|_| preview.frames_elapsed(Duration::from_millis(1), clock))
            .sum();
        assert_eq!(frames, 44_100);
    }
}
