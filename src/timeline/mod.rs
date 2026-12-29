use crate::transport::Tick;
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct TrackId(pub u64);

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct SlotId(pub u64);

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct ClipId(pub u64);

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SlotType {
    #[default]
    RecordingTarget,
    PlaybackSlot,
    EmptySlot,
}

impl SlotType {
    pub fn label(self) -> &'static str {
        match self {
            Self::RecordingTarget => "Recording target",
            Self::PlaybackSlot => "Playback slot",
            Self::EmptySlot => "Empty slot",
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum RecordingState {
    #[default]
    Idle,
    Recording,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum PlaybackState {
    #[default]
    Idle,
    Playing,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RecordingSlot {
    pub id: SlotId,
    pub track_id: TrackId,
    pub start: Tick,
    pub duration: Tick,
    pub kind: SlotType,
    pub clip_id: Option<ClipId>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub pinned_take: bool,
    #[serde(skip)]
    pub recording_state: RecordingState,
    #[serde(skip)]
    pub playback_state: PlaybackState,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AudioClip {
    pub id: ClipId,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub track_id: Option<TrackId>,
    pub name: String,
    /// Relative to the project directory and rooted under media/.
    pub path: PathBuf,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Track {
    pub id: TrackId,
    pub name: String,
    pub color: [u8; 3],
    pub gain_db: f32,
    pub pan: f32,
    pub muted: bool,
    pub solo: bool,
    pub armed: bool,
    #[serde(default)]
    pub effects: crate::audio::effects::EffectChain,
    pub slots: Vec<RecordingSlot>,
}

impl Track {
    pub fn new(id: TrackId, name: String) -> Self {
        const COLORS: [[u8; 3]; 4] = [
            [85, 201, 188],
            [128, 155, 244],
            [219, 170, 105],
            [186, 139, 227],
        ];
        Self {
            id,
            name,
            color: COLORS[((id.0.saturating_sub(1)) % COLORS.len() as u64) as usize],
            gain_db: 0.0,
            pan: 0.0,
            muted: false,
            solo: false,
            armed: false,
            effects: crate::audio::effects::EffectChain::default(),
            slots: Vec::new(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn older_track_data_defaults_to_an_empty_effect_chain() {
        let mut value = serde_json::to_value(Track::new(TrackId(1), "Audio 1".into())).unwrap();
        value.as_object_mut().unwrap().remove("effects");
        let track: Track = serde_json::from_value(value).unwrap();
        assert!(track.effects.effects.is_empty());
        assert!(!track.effects.bypassed);
    }
}
