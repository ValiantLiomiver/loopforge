use super::{Result, dsp::Stereo, playback::Decoded};
use crate::{
    project::Project,
    timeline::{ClipId, SlotId, SlotType, TrackId},
    transport::{SampleClock, Tick},
};
use std::{collections::HashMap, sync::Arc};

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
    source: Option<Arc<Decoded>>,
}

struct Voice {
    placement: usize,
    source: Arc<Decoded>,
}

struct Capture {
    target: usize,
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
    looping: bool,
    position: u64,
    targets: Vec<Target>,
    placements: Vec<Placement>,
    next_target: usize,
    next_placement: usize,
    captures: Vec<Capture>,
    voices: Vec<Voice>,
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
        let position = if start >= project.end() {
            0
        } else {
            clock.frame_at(start)
        };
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
                match slot.kind {
                    SlotType::RecordingTarget if armed && track.armed => {
                        capture_budget = capture_budget.saturating_add(end - start);
                        if capture_budget > MAX_CAPTURE_FRAMES {
                            return Err(
                                "Armed recording targets exceed the scheduled take buffer budget"
                                    .into(),
                            );
                        }
                        targets.push(Target {
                            id: slot.id,
                            track: track.id,
                            duration: slot.duration,
                            start,
                            end,
                        });
                    }
                    SlotType::PlaybackSlot => placements.push(Placement {
                        id: slot.id,
                        track: track.id,
                        duration: slot.duration,
                        start,
                        end,
                        gains,
                        source: slot.clip_id.and_then(|id| clips.get(&id).cloned()),
                    }),
                    _ => {}
                }
            }
        }
        placements.sort_unstable_by_key(|slot| (slot.start, slot.id.0));
        targets.sort_unstable_by_key(|slot| (slot.start, slot.id.0));
        let next_target = targets.partition_point(|slot| slot.start < position);
        let next_placement = placements.partition_point(|slot| slot.start < position);
        let voices = placements
            .iter()
            .take(next_placement)
            .enumerate()
            .filter(|(_, slot)| slot.end > position)
            .filter_map(|(placement, slot)| {
                slot.source
                    .clone()
                    .map(|source| Voice { placement, source })
            })
            .collect();
        Ok(Self {
            clock,
            rate,
            end,
            looping: project.timeline.looping,
            position,
            targets,
            placements,
            next_target,
            next_placement,
            captures: Vec::new(),
            voices,
        })
    }

    pub fn position(&self) -> u64 {
        self.position
    }
    pub fn finished(&self) -> bool {
        self.position >= self.end
    }
    pub fn needs_input(&self) -> bool {
        !self.targets.is_empty()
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
        if self.looping {
            u64::MAX
        } else {
            self.end - self.position
        }
    }

    pub fn frame(&mut self, input: f32, completed: &mut Vec<Take>) -> Stereo {
        if self.finished() {
            return [0.0; 2];
        }
        while let Some(target) = self
            .targets
            .get(self.next_target)
            .filter(|target| target.start == self.position)
        {
            self.captures.push(Capture {
                target: self.next_target,
                samples: Vec::with_capacity((target.end - target.start) as usize),
            });
            self.next_target += 1;
        }
        while let Some(slot) = self
            .placements
            .get(self.next_placement)
            .filter(|slot| slot.start == self.position)
        {
            if let Some(source) = &slot.source {
                self.voices.push(Voice {
                    placement: self.next_placement,
                    source: source.clone(),
                });
            }
            self.next_placement += 1;
        }
        for capture in &mut self.captures {
            capture
                .samples
                .push(if input.is_finite() { input } else { 0.0 });
        }
        let mut output = [0.0; 2];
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
        let targets = &self.targets;
        let placements = &mut self.placements;
        self.captures.retain_mut(|capture| {
            let target = &targets[capture.target];
            if target.end != self.position {
                return true;
            }
            let audio = Arc::new(Decoded {
                mono: std::mem::take(&mut capture.samples),
                rate: self.rate,
            });
            for slot in placements
                .iter_mut()
                .filter(|slot| slot.track == target.track && slot.duration == target.duration)
            {
                slot.source = Some(audio.clone());
            }
            completed.push(Take {
                slot: target.id,
                track: target.track,
                duration: target.duration,
                audio,
            });
            false
        });
        if self.finished() && self.looping {
            self.position = 0;
            self.next_target = 0;
            self.next_placement = 0;
        }
        output
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::transport::TimeSignature;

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
    fn new_pass_restarts_targets_once_and_uses_the_previous_take() {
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
        let mut render = || {
            (0..500)
                .map(|frame| scheduler.frame(frame as f32 * 0.001, &mut takes)[0])
                .collect::<Vec<_>>()
        };
        let first = render();
        let second = render();
        assert_eq!(takes.len(), 2);
        assert_eq!(takes[0].audio.mono.len(), 33);
        assert_eq!(first[0], 0.0);
        assert_eq!(second[0], takes[0].audio.mono[0]);
        assert_eq!(scheduler.position(), 0);
    }
}
