mod storage;

pub(crate) use storage::{media_path, save_with_media};

pub use storage::{SESSION_FILE, load, save, save_to};

use crate::{
    timeline::{
        AudioClip, PlaybackState, RecordingSlot, RecordingState, SlotId, SlotType, Track, TrackId,
    },
    transport::{SampleClock, Tick, TimeSignature},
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
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Project {
    pub format_version: u32,
    pub metadata: Metadata,
    pub bpm: u32,
    pub time_signature: TimeSignature,
    pub sample_rate: u32,
    pub timeline: TimelineSettings,
    pub tracks: Vec<Track>,
    pub clips: Vec<AudioClip>,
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
            timeline: TimelineSettings {
                bars: 16,
                looping: false,
            },
            tracks: vec![Track::new(TrackId(1), "Audio 1".into())],
            clips: Vec::new(),
        }
    }
}

impl Project {
    pub fn end(&self) -> Tick {
        Tick(u64::from(self.timeline.bars) * self.time_signature.bar_ticks())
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
        self.validate_span(start, duration)?;
        let id = self
            .tracks
            .iter()
            .flat_map(|track| &track.slots)
            .map(|slot| slot.id.0)
            .max()
            .unwrap_or(0)
            .checked_add(1)
            .ok_or("Slot IDs exhausted")?;
        let track = self
            .tracks
            .iter_mut()
            .find(|track| track.id == track_id)
            .ok_or("Track does not exist")?;
        track.slots.push(RecordingSlot {
            id: SlotId(id),
            track_id,
            start,
            duration,
            kind,
            clip_id: None,
            recording_state: RecordingState::Idle,
            playback_state: PlaybackState::Idle,
        });
        Ok(SlotId(id))
    }

    pub fn validate(&self) -> Result<(), &'static str> {
        if self.format_version != FORMAT_VERSION {
            return Err("Unsupported project format version");
        }
        if SampleClock::new(self.bpm, self.sample_rate).is_none() {
            return Err("BPM or sample rate is out of range");
        }
        if !self.time_signature.is_valid() || !(1..=MAX_BARS).contains(&self.timeline.bars) {
            return Err("Invalid time signature or arrangement length");
        }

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
