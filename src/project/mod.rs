mod storage;

pub(crate) use storage::{media_path, save_with_media};

pub use storage::{PREVIOUS_FILE, SESSION_FILE, check, load, load_previous, save, save_to};

use crate::{
    audio::{MAX_MASTER_DB, MIN_MASTER_DB},
    timeline::{
        AudioClip, PlaybackState, RecordingSlot, RecordingState, SlotId, SlotType, Track, TrackId,
    },
    transport::{LoopWindow, SampleClock, Tick, TimeSignature},
};
use serde::{Deserialize, Serialize};
use std::{collections::HashSet, path::Component};

const FORMAT_VERSION: u32 = 1;
pub const MAX_BARS: u32 = 256;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Metadata {
    pub name: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TimelineSettings {
    pub bars: u32,
    pub looping: bool,
    #[serde(default)]
    pub metronome: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub loop_window: Option<LoopWindow>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Project {
    pub format_version: u32,
    pub metadata: Metadata,
    pub bpm: u32,
    pub time_signature: TimeSignature,
    pub sample_rate: u32,
    #[serde(default)]
    pub master_gain_db: f32,
    pub timeline: TimelineSettings,
    pub tracks: Vec<Track>,
    pub clips: Vec<AudioClip>,
    #[serde(default)]
    last_slot_id: u64,
}

impl Default for Project {
    fn default() -> Self {
        Self {
            format_version: FORMAT_VERSION,
            metadata: Metadata {
                name: "Untitled".into(),
            },
            bpm: 120,
            time_signature: TimeSignature::default(),
            sample_rate: 48_000,
            master_gain_db: 0.0,
            timeline: TimelineSettings {
                bars: 16,
                looping: false,
                metronome: false,
                loop_window: None,
            },
            tracks: vec![Track::new(TrackId(1), "Audio 1".into())],
            clips: Vec::new(),
            last_slot_id: 0,
        }
    }
}

impl Project {
    pub fn end(&self) -> Tick {
        Tick(u64::from(self.timeline.bars) * self.time_signature.bar_ticks())
    }

    pub fn loop_window(&self) -> LoopWindow {
        self.timeline.loop_window.unwrap_or(LoopWindow {
            start: Tick(0),
            end: self.end(),
        })
    }

    pub fn active_loop(&self) -> Option<LoopWindow> {
        self.timeline.looping.then(|| self.loop_window())
    }

    pub fn validate_loop_window(&self, window: LoopWindow) -> Result<(), &'static str> {
        if window.start >= window.end || window.end > self.end() {
            return Err(
                "Loop start must precede the end, and both must fit inside the arrangement",
            );
        }
        Ok(())
    }

    pub fn add_track(&mut self) -> Result<TrackId, &'static str> {
        let id = self
            .tracks
            .iter()
            .map(|track| track.id.0)
            .max()
            .unwrap_or(0)
            .checked_add(1)
            .ok_or("Track IDs exhausted")?;
        self.tracks
            .push(Track::new(TrackId(id), format!("Audio {id}")));
        Ok(TrackId(id))
    }

    pub fn add_slot(
        &mut self,
        track_id: TrackId,
        start: Tick,
        duration: Tick,
        kind: SlotType,
    ) -> Result<SlotId, &'static str> {
        self.insert_slot(track_id, start, duration, kind, None, false)
    }

    pub(crate) fn place_take(
        &mut self,
        clip: crate::timeline::ClipId,
        track: TrackId,
        start: Tick,
        duration: Tick,
    ) -> Result<SlotId, &'static str> {
        if !self.clips.iter().any(|take| take.id == clip) {
            return Err("Take does not exist");
        }
        self.insert_slot(
            track,
            start,
            duration,
            SlotType::PlaybackSlot,
            Some(clip),
            true,
        )
    }

    fn insert_slot(
        &mut self,
        track_id: TrackId,
        start: Tick,
        duration: Tick,
        kind: SlotType,
        clip_id: Option<crate::timeline::ClipId>,
        pinned_take: bool,
    ) -> Result<SlotId, &'static str> {
        self.validate_span(start, duration)?;
        let track = self.track_index(track_id)?;
        let id = self
            .max_slot_id()
            .checked_add(1)
            .ok_or("Slot IDs exhausted")?;
        self.tracks[track].slots.push(RecordingSlot {
            id: SlotId(id),
            track_id,
            start,
            duration,
            kind,
            clip_id,
            pinned_take,
            recording_state: RecordingState::Idle,
            playback_state: PlaybackState::Idle,
        });
        self.last_slot_id = id;
        Ok(SlotId(id))
    }

    fn max_slot_id(&self) -> u64 {
        // Old manifests have no counter, so include any IDs already present.
        self.tracks
            .iter()
            .flat_map(|track| &track.slots)
            .map(|slot| slot.id.0)
            .max()
            .unwrap_or(0)
            .max(self.last_slot_id)
    }

    fn track_index(&self, id: TrackId) -> Result<usize, &'static str> {
        self.tracks
            .iter()
            .position(|track| track.id == id)
            .ok_or("Track does not exist")
    }

    fn slot_index(&self, id: SlotId) -> Result<(usize, usize), &'static str> {
        self.tracks
            .iter()
            .enumerate()
            .find_map(|(track_index, track)| {
                track
                    .slots
                    .iter()
                    .position(|slot| slot.id == id)
                    .map(|slot| (track_index, slot))
            })
            .ok_or("Slot does not exist")
    }

    pub fn slot(&self, id: SlotId) -> Option<&RecordingSlot> {
        let (track, slot) = self.slot_index(id).ok()?;
        Some(&self.tracks[track].slots[slot])
    }

    pub fn move_slot(
        &mut self,
        id: SlotId,
        track: Option<TrackId>,
        start: Tick,
    ) -> Result<(), &'static str> {
        let (source, index) = self.slot_index(id)?;
        let slot = &self.tracks[source].slots[index];
        self.validate_span(start, slot.duration)?;
        let destination = self.track_index(track.unwrap_or(slot.track_id))?;
        if destination == source {
            self.tracks[source].slots[index].start = start;
        } else {
            let mut slot = self.tracks[source].slots.remove(index);
            slot.track_id = self.tracks[destination].id;
            slot.start = start;
            self.tracks[destination].slots.push(slot);
        }
        Ok(())
    }

    pub fn duplicate_slot(
        &mut self,
        id: SlotId,
        track: Option<TrackId>,
        start: Option<Tick>,
    ) -> Result<SlotId, &'static str> {
        let source = self.slot(id).ok_or("Slot does not exist")?;
        let start = start.unwrap_or(Tick(source.start.0.saturating_add(source.duration.0)));
        self.insert_slot(
            track.unwrap_or(source.track_id),
            start,
            source.duration,
            source.kind,
            source.clip_id,
            source.pinned_take,
        )
    }

    pub fn delete_slot(&mut self, id: SlotId) -> Result<(), &'static str> {
        let (track, slot) = self.slot_index(id)?;
        self.last_slot_id = self.max_slot_id();
        self.tracks[track].slots.remove(slot);
        Ok(())
    }

    pub fn validate(&self) -> Result<(), &'static str> {
        if self.format_version != FORMAT_VERSION {
            return Err("Unsupported project format version");
        }
        if SampleClock::new(self.bpm, self.sample_rate).is_none() {
            return Err("BPM or sample rate is out of range");
        }
        if !(MIN_MASTER_DB..=MAX_MASTER_DB).contains(&self.master_gain_db) {
            return Err("Master gain is out of range");
        }
        if !self.time_signature.is_valid() || !(1..=MAX_BARS).contains(&self.timeline.bars) {
            return Err("Invalid time signature or arrangement length");
        }

        self.validate_loop_window(self.loop_window())?;

        let mut clip_ids = HashSet::new();
        for clip in &self.clips {
            if clip.id.0 == 0 || !clip_ids.insert(clip.id) {
                return Err("Missing or duplicate clip ID");
            }
            let mut components = clip.path.components();
            if components.next() != Some(Component::Normal("media".as_ref()))
                || components.clone().next().is_none()
                || components.any(|part| !matches!(part, Component::Normal(name) if !name.to_string_lossy().contains(['\\', ':'])))
            {
                return Err("Clip paths must point inside the project's media directory");
            }
        }

        let mut track_ids = HashSet::new();
        let mut slot_ids = HashSet::new();
        for track in &self.tracks {
            if track.id.0 == 0 || !track_ids.insert(track.id) {
                return Err("Missing or duplicate track ID");
            }
            if !(-60.0..=12.0).contains(&track.gain_db) || !(-1.0..=1.0).contains(&track.pan) {
                return Err("Track gain or pan is out of range");
            }
            track.effects.validate()?;
            for slot in &track.slots {
                if slot.id.0 == 0 || !slot_ids.insert(slot.id) || slot.track_id != track.id {
                    return Err("Invalid slot ID or parent track");
                }
                self.validate_span(slot.start, slot.duration)?;
                if let Some(clip_id) = slot.clip_id
                    && (slot.kind == SlotType::EmptySlot || !clip_ids.contains(&clip_id))
                {
                    return Err("Invalid clip assignment");
                }
            }
        }
        if self
            .clips
            .iter()
            .any(|clip| clip.track_id.is_some_and(|id| !track_ids.contains(&id)))
        {
            return Err("Clip belongs to a missing track");
        }
        Ok(())
    }

    fn validate_span(&self, start: Tick, duration: Tick) -> Result<(), &'static str> {
        if duration.0 == 0 || start.0.saturating_add(duration.0) > self.end().0 {
            return Err("Slot must fit inside the arrangement");
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::timeline::ClipId;

    #[test]
    fn moves_and_copies_clips_by_reference_with_stable_slot_ids() {
        let mut project = Project::default();
        let other_track = project.add_track().unwrap();
        let original = project
            .add_slot(TrackId(1), Tick(10), Tick(480), SlotType::PlaybackSlot)
            .unwrap();
        let clip_id = ClipId(1);
        project.clips.push(AudioClip {
            id: clip_id,
            track_id: Some(TrackId(1)),
            name: "Take".into(),
            path: "media/take.wav".into(),
        });
        project.tracks[0].slots[0].clip_id = Some(clip_id);

        let snapshot = project.clone();
        assert!(
            project
                .move_slot(original, Some(other_track), project.end())
                .is_err()
        );
        assert!(
            project
                .move_slot(original, Some(TrackId(900)), Tick(0))
                .is_err()
        );
        assert!(
            project
                .duplicate_slot(original, None, Some(project.end()))
                .is_err()
        );
        assert_eq!(project, snapshot);

        let copy = project
            .duplicate_slot(original, Some(other_track), None)
            .unwrap();
        assert_eq!(project.slot(copy).unwrap().start, Tick(490));
        assert_eq!(project.slot(copy).unwrap().clip_id, Some(clip_id));
        project
            .move_slot(original, Some(other_track), Tick(125))
            .unwrap();
        assert_eq!(project.slot(original).unwrap().id, original);
        assert_eq!(project.slot(original).unwrap().track_id, other_track);
        assert_eq!(project.slot(original).unwrap().start, Tick(125));
        assert!(project.tracks[0].slots.is_empty());

        project.delete_slot(copy).unwrap();
        assert!(project.delete_slot(copy).is_err());
        let serialized = serde_json::to_string(&project).unwrap();
        let mut project: Project = serde_json::from_str(&serialized).unwrap();
        let new_id = project.duplicate_slot(original, None, None).unwrap();
        assert!(new_id.0 > copy.0);
        assert_eq!(project.clips.len(), 1);
        project.validate().unwrap();
    }
}
