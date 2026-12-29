use super::{Result, dsp::Stereo, metronome::Metronome, playback::Decoded};
use crate::{
    project::Project,
    timeline::{ClipId, SlotId, SlotType, TrackId},
    transport::{SampleClock, Tick},
};
use std::{
    collections::{HashMap, HashSet},
    ops::Range,
    sync::Arc,
};

const MAX_CAPTURE_FRAMES: u64 = 32_000_000;

struct Target {
    id: SlotId,
    track: TrackId,
    duration: Tick,
    start: u64,
    end: u64,
}

struct Placement {
    id: SlotId,
    track: TrackId,
    duration: Tick,
    start: u64,
    end: u64,
    gains: Stereo,
    recording_target: bool,
    source: Option<Arc<Decoded>>,
}

struct Voice {
    placement: usize,
    source: Arc<Decoded>,
}

struct Capture {
    target: usize,
    first_frame: u64,
    samples: Vec<f32>,
}

pub(super) struct Take {
    pub slot: SlotId,
    pub track: TrackId,
    pub duration: Tick,
    pub audio: Arc<Decoded>,
}

/// A deterministic, frame-driven processor. The audio worker owns all its allocations.
pub(super) struct Scheduler {
    pub clock: SampleClock,
    rate: u32,
    end: u64,
    loop_frames: Option<Range<u64>>,
    position: u64,
    armed_tracks: HashSet<TrackId>,
    targets: Vec<Target>,
    placements: Vec<Placement>,
    next_target: usize,
    next_placement: usize,
    captures: Vec<Capture>,
    voices: Vec<Voice>,
    metronome: Metronome,
    count_in: Range<i64>,
    pub rendered_frames: u64,
}

impl Scheduler {
    pub fn new(
        project: &Project,
        rate: u32,
        start: Tick,
        armed: bool,
        clips: &HashMap<ClipId, Arc<Decoded>>,
    ) -> Result<Self> {
        let clock = SampleClock::new(project.bpm, rate).ok_or("Invalid arrangement clock")?;
        let end = clock.frame_at(project.end());
        let loop_frames = project.active_loop().map(|window| window.frames(clock));
        let requested = clock.frame_at(start);
        let position = if let Some(range) = &loop_frames {
            if range.contains(&requested) {
                requested
            } else {
                range.start
            }
        } else if requested >= end {
            0
        } else {
            requested
        };
        let armed_tracks = project
            .tracks
            .iter()
            .filter(|track| armed && track.armed)
            .map(|track| track.id)
            .collect();
        let mut targets = Vec::new();
        let mut placements = Vec::new();
        let any_solo = project.tracks.iter().any(|track| track.solo);
        let mut capture_budget = 0u64;
        for track in &project.tracks {
            let gain = if track.muted || (any_solo && !track.solo) {
                0.0
            } else {
                10.0_f32.powf(track.gain_db / 20.0)
            };
            let gains = [
                gain * (1.0 - track.pan.max(0.0)),
                gain * (1.0 + track.pan.min(0.0)),
            ];
            for slot in &track.slots {
                let start = clock.frame_at(slot.start);
                let end = clock.frame_at(Tick(slot.start.0 + slot.duration.0));
                let recording_target = slot.kind == SlotType::RecordingTarget;
                if recording_target
                    && armed
                    && loop_frames
                        .as_ref()
                        .is_none_or(|range| start >= range.start && end <= range.end)
                {
                    capture_budget = capture_budget.saturating_add(end - start);
                    if capture_budget > MAX_CAPTURE_FRAMES {
                        return Err("Recording targets in the playback range exceed the scheduled take buffer budget".into());
                    }
                    targets.push(Target {
                        id: slot.id,
                        track: track.id,
                        duration: slot.duration,
                        start,
                        end,
                    });
                }
                if recording_target || slot.kind == SlotType::PlaybackSlot {
                    placements.push(Placement {
                        id: slot.id,
                        track: track.id,
                        duration: slot.duration,
                        start,
                        end,
                        gains,
                        recording_target,
                        source: slot.clip_id.and_then(|id| clips.get(&id).cloned()),
                    });
                }
            }
        }
        placements.sort_unstable_by_key(|slot| (slot.start, slot.id.0));
        targets.sort_unstable_by_key(|slot| (slot.start, slot.id.0));
        let mut scheduler = Self {
            clock,
            rate,
            end,
            loop_frames,
            position,
            armed_tracks,
            targets,
            placements,
            next_target: 0,
            next_placement: 0,
            captures: Vec::new(),
            voices: Vec::new(),
            metronome: Metronome::new(project.timeline.metronome, project.time_signature, rate),
            count_in: 0..0,
            rendered_frames: 0,
        };
        scheduler.reposition(position);
        Ok(scheduler)
    }

    fn reposition(&mut self, position: u64) {
        self.position = position;
        self.metronome.reposition(position, self.clock);
        self.next_target = self.targets.partition_point(|slot| slot.start < position);
        self.next_placement = self
            .placements
            .partition_point(|slot| slot.start < position);
        self.voices.clear();
        self.voices.extend(
            self.placements
                .iter()
                .take(self.next_placement)
                .enumerate()
                .filter(|(_, slot)| slot.end > position)
                .filter_map(|(placement, slot)| {
                    slot.source
                        .clone()
                        .map(|source| Voice { placement, source })
                }),
        );
    }

    pub fn begin_count_in(&mut self) {
        let eligible_targets = if self.loop_frames.is_some() {
            &self.targets[..]
        } else {
            &self.targets[self.next_target..]
        };
        if eligible_targets
            .iter()
            .any(|target| self.armed_tracks.contains(&target.track))
        {
            let end = self
                .loop_frames
                .as_ref()
                .map_or(self.end, |range| range.end);
            let frames = self
                .metronome
                .begin_count_in(self.position, end, self.clock);
            if frames > 0 {
                // Give the output stream time to start before the first audible transient.
                let startup_frames = i64::from(self.rate) / 20;
                self.count_in = -startup_frames..frames as i64;
            }
        }
    }

    pub fn count_in_remaining(&self) -> u64 {
        (self.count_in.end - self.count_in.start) as u64
    }

    pub fn set_metronome(&mut self, enabled: bool) {
        self.metronome
            .set_enabled(enabled, self.position, self.clock);
    }

    pub fn has_target(&self, track: TrackId) -> bool {
        self.targets.iter().any(|target| target.track == track)
    }

    pub fn set_track_arm(&mut self, track: TrackId, armed: bool) {
        if armed {
            self.armed_tracks.insert(track);
        } else {
            self.armed_tracks.remove(&track);
            self.captures
                .retain(|capture| self.targets[capture.target].track != track);
        }
    }

    pub fn position(&self) -> u64 {
        self.position
    }
    pub fn finished(&self) -> bool {
        self.position >= self.end
    }
    pub fn needs_input(&self) -> bool {
        self.targets
            .iter()
            .any(|target| self.armed_tracks.contains(&target.track))
    }

    pub fn recording_slots(&self) -> impl Iterator<Item = SlotId> + '_ {
        self.captures
            .iter()
            .map(|capture| self.targets[capture.target].id)
    }

    pub fn playback_slots(&self) -> impl Iterator<Item = SlotId> + '_ {
        self.voices
            .iter()
            .map(|voice| self.placements[voice.placement].id)
    }

    pub fn end_frame(&self) -> u64 {
        self.end
    }

    pub fn remaining_frames(&self) -> u64 {
        if self.loop_frames.is_some() {
            u64::MAX
        } else {
            self.end - self.position + self.count_in_remaining()
        }
    }

    #[cfg(test)]
    pub fn frame(&mut self, input: f32, completed: &mut Vec<Take>) -> Stereo {
        let frame = self.rendered_frames;
        let output = self.render();
        self.capture(frame, input, completed);
        output
    }

    pub fn render(&mut self) -> Stereo {
        let frame = self.rendered_frames;
        self.rendered_frames += 1;
        if let Some(frame) = self.count_in.next() {
            let click = u64::try_from(frame).map_or(0.0, |frame| {
                self.metronome.count_in_sample(frame, self.clock)
            });
            return [click; 2];
        }
        if self.finished() {
            return [0.0; 2];
        }
        while let Some(target) = self
            .targets
            .get(self.next_target)
            .filter(|target| target.start == self.position)
        {
            if self.armed_tracks.contains(&target.track)
                && self
                    .captures
                    .iter()
                    .all(|capture| self.targets[capture.target].track != target.track)
            {
                self.captures.push(Capture {
                    target: self.next_target,
                    first_frame: frame,
                    samples: Vec::with_capacity((target.end - target.start) as usize),
                });
            }
            self.next_target += 1;
        }
        while let Some(slot) = self
            .placements
            .get(self.next_placement)
            .filter(|slot| slot.start == self.position)
        {
            if let Some(source) = &slot.source
                && (!slot.recording_target
                    || !self
                        .captures
                        .iter()
                        .any(|capture| self.targets[capture.target].id == slot.id))
            {
                self.voices.push(Voice {
                    placement: self.next_placement,
                    source: source.clone(),
                });
            }
            self.next_placement += 1;
        }
        let mut output = [self.metronome.sample(self.position, self.clock); 2];
        for voice in &self.voices {
            let slot = &self.placements[voice.placement];
            let phase = (self.position - slot.start) * u64::from(voice.source.rate);
            let value = voice.source.at_phase(phase, self.rate);
            output[0] += value * slot.gains[0];
            output[1] += value * slot.gains[1];
        }
        self.position += 1;
        self.voices
            .retain(|voice| self.placements[voice.placement].end > self.position);
        if let Some(range) = &self.loop_frames
            && self.position >= range.end
        {
            self.reposition(range.start);
        }
        output
    }

    pub fn capture(&mut self, frame: u64, input: f32, completed: &mut Vec<Take>) {
        let targets = &self.targets;
        let placements = &mut self.placements;
        self.captures.retain_mut(|capture| {
            let target = &targets[capture.target];
            let Some(offset) = frame.checked_sub(capture.first_frame) else {
                return true;
            };
            let length = (target.end - target.start) as usize;
            let index = (offset as usize).min(length);
            if index >= capture.samples.len() {
                capture.samples.resize(index, 0.0);
                if index < length {
                    capture
                        .samples
                        .push(if input.is_finite() { input } else { 0.0 });
                }
            }
            if capture.samples.len() != length {
                return true;
            }
            self.armed_tracks.remove(&target.track);
            let audio = Arc::new(Decoded {
                mono: std::mem::take(&mut capture.samples),
                rate: self.rate,
            });
            for (placement, slot) in placements.iter_mut().enumerate().filter(|(_, slot)| {
                slot.id == target.id
                    || (!slot.recording_target
                        && slot.track == target.track
                        && slot.duration == target.duration)
            }) {
                slot.source = Some(audio.clone());
                if slot.start < self.position
                    && self.position < slot.end
                    && self.voices.iter().all(|voice| voice.placement != placement)
                {
                    // Output can already be queued for the start of an adjacent slot.
                    self.voices.push(Voice {
                        placement,
                        source: audio.clone(),
                    });
                }
            }
            completed.push(Take {
                slot: target.id,
                track: target.track,
                duration: target.duration,
                audio,
            });
            false
        });
    }

    pub fn has_pending_capture(&self) -> bool {
        !self.captures.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::transport::{LoopWindow, TimeSignature};

    #[test]
    fn overlapping_tracks_capture_exact_boundaries_and_play_adjacent_slots() {
        let mut project = Project::default();
        let other = project.add_track().unwrap();
        let ignored = project.add_track().unwrap();
        project.tracks[0].armed = true;
        project.tracks[1].armed = true;
        for (track, start, duration, kind) in [
            (TrackId(1), 7, 11, SlotType::RecordingTarget),
            (other, 10, 11, SlotType::RecordingTarget),
            (ignored, 7, 11, SlotType::RecordingTarget),
            (TrackId(1), 18, 11, SlotType::PlaybackSlot),
            (other, 21, 11, SlotType::PlaybackSlot),
            (TrackId(1), 32, 12, SlotType::PlaybackSlot),
            (ignored, 32, 11, SlotType::PlaybackSlot),
            (TrackId(1), 44, 11, SlotType::EmptySlot),
        ] {
            project
                .add_slot(track, Tick(start), Tick(duration), kind)
                .unwrap();
        }

        let mut scheduler =
            Scheduler::new(&project, 8_000, Tick(0), true, &HashMap::new()).unwrap();
        let mut takes = Vec::new();
        let output: Vec<_> = (0..256)
            .map(|frame| scheduler.frame(frame as f32 * 0.001, &mut takes)[0])
            .collect();
        assert_eq!(takes.len(), 2);
        // 960 ticks per quarter, 120 BPM and 8 kHz give 25/6 frames per tick.
        assert_eq!(
            takes[0].audio.mono,
            (30..75)
                .map(|frame| frame as f32 * 0.001)
                .collect::<Vec<_>>()
        );
        assert_eq!(
            takes[1].audio.mono,
            (42..88)
                .map(|frame| frame as f32 * 0.001)
                .collect::<Vec<_>>()
        );
        assert!(output[..75].iter().all(|sample| *sample == 0.0));
        assert_eq!(output[75], takes[0].audio.mono[0]);
        assert_eq!(output[88], takes[0].audio.mono[13] + takes[1].audio.mono[0]);
        assert!(output[134..].iter().all(|sample| *sample == 0.0));
    }

    #[test]
    fn seek_skips_incomplete_capture_and_offsets_existing_playback() {
        let mut project = Project::default();
        project.tracks[0].armed = true;
        project
            .add_slot(TrackId(1), Tick(4), Tick(8), SlotType::RecordingTarget)
            .unwrap();
        project
            .add_slot(TrackId(1), Tick(4), Tick(8), SlotType::PlaybackSlot)
            .unwrap();
        project.tracks[0].slots[1].clip_id = Some(ClipId(1));
        let clip = Arc::new(Decoded {
            mono: (0..33).map(|frame| frame as f32 * 0.01).collect(),
            rate: 8_000,
        });
        let clips = HashMap::from([(ClipId(1), clip.clone())]);
        let mut scheduler = Scheduler::new(&project, 8_000, Tick(8), true, &clips).unwrap();
        let mut takes = Vec::new();
        let first = scheduler.frame(1.0, &mut takes);
        assert_eq!(first, [clip.mono[17]; 2]);
        for _ in 0..24 {
            scheduler.frame(1.0, &mut takes);
        }
        assert!(takes.is_empty());
    }

    #[test]
    fn captured_take_repeats_until_the_track_is_explicitly_rearmed() {
        let mut project = Project::default();
        project.timeline.bars = 1;
        project.timeline.looping = true;
        project.time_signature = TimeSignature {
            beats_per_bar: 1,
            beat_unit: 32,
        };
        project.tracks[0].armed = true;
        project
            .add_slot(TrackId(1), Tick(0), Tick(8), SlotType::PlaybackSlot)
            .unwrap();
        project
            .add_slot(TrackId(1), Tick(112), Tick(8), SlotType::RecordingTarget)
            .unwrap();
        let mut scheduler =
            Scheduler::new(&project, 8_000, Tick(0), true, &HashMap::new()).unwrap();
        let mut takes = Vec::new();
        let mut render = |scheduler: &mut Scheduler, input| {
            (0..500)
                .map(|_| scheduler.frame(input, &mut takes)[0])
                .collect::<Vec<_>>()
        };
        let first = render(&mut scheduler, 0.25);
        let second = render(&mut scheduler, 0.75);
        assert!(scheduler.armed_tracks.is_empty());
        scheduler.set_track_arm(TrackId(1), true);
        let rearmed = render(&mut scheduler, 0.5);
        let next = render(&mut scheduler, 0.75);
        assert_eq!(takes.len(), 2);
        assert_eq!(takes[0].audio.mono, [0.25; 33]);
        assert_eq!(takes[1].audio.mono, [0.5; 33]);
        assert_eq!(
            [first[0], second[0], rearmed[0], next[0]],
            [0.0, 0.25, 0.25, 0.5]
        );
        assert_eq!([second[467], rearmed[467], next[467]], [0.25, 0.0, 0.5]);
        assert_eq!(scheduler.position(), 0);
    }

    #[test]
    fn custom_loop_reenters_overlapping_playback_at_its_exact_offset() {
        let mut project = Project::default();
        project.timeline.looping = true;
        project.timeline.loop_window = Some(LoopWindow {
            start: Tick(24),
            end: Tick(96),
        });
        let track = TrackId(1);
        project.tracks[0].armed = true;
        let playback = project
            .add_slot(track, Tick(0), Tick(48), SlotType::PlaybackSlot)
            .unwrap();
        let wanted = project
            .add_slot(track, Tick(48), Tick(12), SlotType::RecordingTarget)
            .unwrap();
        project
            .add_slot(track, Tick(12), Tick(24), SlotType::RecordingTarget)
            .unwrap();
        project
            .add_slot(track, Tick(84), Tick(24), SlotType::RecordingTarget)
            .unwrap();
        let clip = Arc::new(Decoded {
            mono: (0..200).map(|index| index as f32 * 0.001).collect(),
            rate: 8_000,
        });
        project.tracks[0]
            .slots
            .iter_mut()
            .find(|slot| slot.id == playback)
            .unwrap()
            .clip_id = Some(ClipId(1));
        let mut scheduler = Scheduler::new(
            &project,
            8_000,
            Tick(0),
            true,
            &HashMap::from([(ClipId(1), clip.clone())]),
        )
        .unwrap();
        let mut takes = Vec::new();
        assert_eq!(scheduler.position(), 100);
        for _ in 0..2 {
            assert_eq!(scheduler.frame(0.5, &mut takes), [clip.mono[100]; 2]);
            for _ in 1..300 {
                scheduler.frame(0.5, &mut takes);
            }
            assert_eq!(scheduler.position(), 100);
        }
        assert_eq!(takes.len(), 1);
        assert_eq!(takes[0].slot, wanted);
        assert_eq!(takes[0].audio.mono.len(), 50);
    }

    #[test]
    fn disarming_discards_an_incomplete_take_and_overlaps_do_not_record_twice() {
        let mut project = Project::default();
        let track = TrackId(1);
        project.tracks[0].armed = true;
        project
            .add_slot(track, Tick(0), Tick(24), SlotType::RecordingTarget)
            .unwrap();
        let second = project
            .add_slot(track, Tick(12), Tick(24), SlotType::RecordingTarget)
            .unwrap();
        project
            .add_slot(track, Tick(14), Tick(16), SlotType::RecordingTarget)
            .unwrap();
        let mut scheduler =
            Scheduler::new(&project, 8_000, Tick(0), true, &HashMap::new()).unwrap();
        let mut takes = Vec::new();
        for _ in 0..20 {
            scheduler.frame(0.25, &mut takes);
        }
        scheduler.set_track_arm(track, false);
        assert!(scheduler.recording_slots().next().is_none());
        scheduler.set_track_arm(track, true);
        for _ in 20..200 {
            scheduler.frame(0.5, &mut takes);
        }
        assert_eq!(takes.len(), 1);
        assert_eq!(takes[0].slot, second);
        assert_eq!(takes[0].audio.mono, [0.5; 100]);
    }
}

#[cfg(test)]
mod metronome_tests {
    use super::*;
    use crate::transport::{LoopWindow, TimeSignature};

    #[test]
    fn one_bar_count_in_holds_the_cursor_and_discards_input_until_beat_zero() {
        let mut project = Project::default();
        project.timeline.metronome = true;
        project.timeline.looping = true;
        project.timeline.loop_window = Some(LoopWindow {
            start: Tick(0),
            end: Tick(960),
        });
        let track = TrackId(1);
        project.tracks[0].armed = true;
        project
            .add_slot(track, Tick(0), Tick(960), SlotType::RecordingTarget)
            .unwrap();
        let clip_id = ClipId(1);
        project
            .add_slot(track, Tick(0), Tick(960), SlotType::PlaybackSlot)
            .unwrap();
        project.tracks[0].slots[1].clip_id = Some(clip_id);
        let clips = HashMap::from([(
            clip_id,
            Arc::new(Decoded {
                mono: vec![0.5; 4000],
                rate: 8000,
            }),
        )]);
        let mut scheduler = Scheduler::new(&project, 8_000, Tick(0), true, &clips).unwrap();
        let mut takes = Vec::new();
        scheduler.begin_count_in();
        assert_eq!(scheduler.count_in_remaining(), 16400);
        for frame in 0..16400 {
            let sound = scheduler.frame(1.0, &mut takes);
            if frame == 400 {
                assert_eq!(sound, [0.24; 2]);
            }
            if [4400, 8400, 12400].contains(&frame) {
                assert_eq!(sound, [0.14; 2]);
            }
            if frame < 400 || (frame - 400) % 4000 >= 192 {
                assert_eq!(sound, [0.0; 2]);
            }
            assert_eq!(scheduler.position(), 0);
            assert!(scheduler.recording_slots().next().is_none());
        }
        assert!(takes.is_empty());
        assert_eq!(scheduler.count_in_remaining(), 0);
        let beat_zero = scheduler.frame(0.0, &mut takes)[0];
        assert!((beat_zero - 0.74).abs() < 1e-6);
        for _ in 1..4000 {
            scheduler.frame(0.0, &mut takes);
        }
        assert_eq!(takes.len(), 1);
        assert_eq!(takes[0].audio.mono, [0.0; 4000]);
        assert_eq!(scheduler.position(), 0);
        assert_eq!(scheduler.count_in_remaining(), 0);
        assert_eq!(scheduler.frame(0.0, &mut takes), [0.24; 2]);

        let mut playback = Scheduler::new(&project, 8_000, Tick(0), false, &clips).unwrap();
        playback.begin_count_in();
        assert_eq!(playback.count_in_remaining(), 0);
        project.timeline.metronome = false;
        let mut silent = Scheduler::new(&project, 8_000, Tick(0), true, &clips).unwrap();
        silent.begin_count_in();
        assert_eq!(silent.count_in_remaining(), 0);
    }

    #[test]
    fn click_observes_beat_grid_loop_and_live_toggle_without_entering_the_take() {
        let mut project = Project::default();
        project.bpm = 137;
        project.time_signature = TimeSignature {
            beats_per_bar: 3,
            beat_unit: 8,
        };
        project.timeline.metronome = true;
        project.timeline.looping = true;
        project.timeline.loop_window = Some(LoopWindow {
            start: Tick(480),
            end: Tick(1920),
        });
        let track = TrackId(1);
        project.tracks[0].armed = true;
        project
            .add_slot(track, Tick(480), Tick(480), SlotType::RecordingTarget)
            .unwrap();
        let mut scheduler =
            Scheduler::new(&project, 8_000, Tick(0), true, &HashMap::new()).unwrap();
        let clock = scheduler.clock;
        let mut takes = Vec::new();
        let start = clock.frame_at(Tick(480));
        let end = clock.frame_at(Tick(1920));
        let output: Vec<_> = (start..end)
            .map(|_| scheduler.frame(0.0, &mut takes)[0])
            .collect();
        assert_eq!(output[0], 0.14);
        assert_eq!(output[(clock.frame_at(Tick(960)) - start) as usize], 0.14);
        assert_eq!(output[(clock.frame_at(Tick(1440)) - start) as usize], 0.24);
        assert_eq!(
            output[(clock.frame_at(Tick(1440)) - start - 1) as usize],
            0.0
        );
        assert_eq!(takes.len(), 1);
        assert_eq!(
            takes[0].audio.mono.len() as u64,
            clock.frame_at(Tick(960)) - start
        );
        assert!(takes[0].audio.mono.iter().all(|sample| *sample == 0.0));

        assert_eq!(scheduler.position(), start);
        assert_eq!(scheduler.frame(0.0, &mut takes), [0.14; 2]);
        scheduler.set_metronome(false);
        assert_eq!(scheduler.frame(0.0, &mut takes), [0.0; 2]);
        scheduler.set_metronome(true);
        assert_eq!(scheduler.frame(0.0, &mut takes), [0.0; 2]);
    }
}
