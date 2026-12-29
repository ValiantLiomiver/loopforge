use crate::{
    audio::{
        Activity, ArmChange, Audio, MAX_MASTER_DB, MIN_MASTER_DB, TimelineEvent, TimelinePhase,
        TimelineStatus,
    },
    project::{self, Project},
    timeline::{AudioClip, ClipId, SlotId, SlotType, TrackId},
    transport::{
        LoopWindow, PlayState, PreviewClock, SampleClock, TICKS_PER_QUARTER, Tick, Transport,
    },
};
use serde::Serialize;
use std::{
    io,
    path::{Path, PathBuf},
    time::{Instant, SystemTime, UNIX_EPOCH},
};

pub struct Session {
    pub project: Project,
    pub audio: Audio,
    transport: Transport,
    timeline_live: bool,
    timeline_uses_media: bool,
    pub scheduled_recording: bool,
    pub last_take_error: Option<String>,
    preview: PreviewClock,
    last_update: Instant,
    pub dirty: bool,
    pub saved_directory: Option<PathBuf>,
}

#[derive(Serialize)]
pub struct TransportStatus {
    pub state: &'static str,
    pub sample_frame: u64,
    pub sample_rate: u32,
    pub tick: Tick,
    pub bar: u64,
    pub beat: u64,
    pub audio_online: bool,
}

impl Default for Session {
    fn default() -> Self {
        Self {
            project: Project::default(),
            audio: Audio::default(),
            transport: Transport::default(),
            timeline_live: false,
            timeline_uses_media: false,
            scheduled_recording: false,
            last_take_error: None,
            preview: PreviewClock::default(),
            last_update: Instant::now(),
            dirty: false,
            saved_directory: None,
        }
    }
}

impl Session {
    fn clock(&self) -> SampleClock {
        SampleClock::new(self.project.bpm, self.project.sample_rate)
            .expect("validated project clock")
    }

    pub fn status(&self) -> TransportStatus {
        let audio = self.audio.status();
        let label = |state| match state {
            PlayState::Playing => "playing",
            PlayState::Paused => "paused",
            PlayState::Stopped => "stopped",
        };
        let (tick, frame, rate, state) =
            if let Some(timeline) = audio.timeline.filter(|_| self.timeline_live) {
                let state = match timeline.phase {
                    TimelinePhase::Playing => PlayState::Playing,
                    TimelinePhase::Paused => PlayState::Paused,
                    TimelinePhase::Stopped => PlayState::Stopped,
                };
                (timeline.tick, timeline.frame, timeline.sample_rate, state)
            } else {
                (
                    self.clock().tick_at(self.transport.frame()),
                    self.transport.frame(),
                    self.project.sample_rate,
                    self.transport.state(),
                )
            };
        let tick = tick.min(self.project.end());
        let (bar, beat) = self.project.time_signature.bar_beat(tick);
        TransportStatus {
            state: label(state),
            sample_frame: frame,
            sample_rate: rate,
            tick,
            bar,
            beat,
            audio_online: !matches!(audio.activity, Activity::Idle),
        }
    }

    pub fn scheduler_status(&self) -> Option<TimelineStatus> {
        self.audio.status().timeline
    }

    pub fn configure_scheduler(&mut self, recording_enabled: bool) -> io::Result<()> {
        self.sync_timeline();
        if self.status().state != "stopped" {
            return Err(io::Error::other(
                "Stop the transport before changing scheduled recording",
            ));
        }
        self.scheduled_recording = recording_enabled;
        Ok(())
    }

    pub fn can_edit_slots(&self) -> bool {
        !self.timeline_live
    }

    fn check_slot_edit(&mut self) -> Result<(), &'static str> {
        self.sync_timeline();
        if self.can_edit_slots() {
            Ok(())
        } else {
            Err("Stop scheduled transport before editing slots")
        }
    }

    pub fn add_slot(
        &mut self,
        track: TrackId,
        start: Tick,
        duration: Tick,
        kind: SlotType,
    ) -> Result<SlotId, &'static str> {
        self.check_slot_edit()?;
        let id = self.project.add_slot(track, start, duration, kind)?;
        self.dirty = true;
        Ok(id)
    }

    pub fn paste_take(
        &mut self,
        clip: ClipId,
        track: TrackId,
        start: Tick,
        duration: Option<Tick>,
    ) -> io::Result<SlotId> {
        self.check_slot_edit().map_err(io::Error::other)?;
        let duration = match duration {
            Some(duration) => duration,
            None => {
                let take = self
                    .project
                    .clips
                    .iter()
                    .find(|take| take.id == clip)
                    .ok_or_else(|| io::Error::other("Take does not exist"))?;
                let directory = self
                    .saved_directory
                    .as_ref()
                    .ok_or_else(|| io::Error::other("Open a saved audio project first"))?;
                let path = project::media_path(directory, &take.path, false)?;
                let wav = hound::WavReader::open(path).map_err(io::Error::other)?;
                let rate = u128::from(wav.spec().sample_rate);
                if rate == 0 || wav.duration() == 0 {
                    return Err(io::Error::other("The take has no valid audio duration"));
                }
                let ticks = (u128::from(wav.duration())
                    * u128::from(self.project.bpm)
                    * u128::from(TICKS_PER_QUARTER))
                .div_ceil(rate * 60);
                Tick(u64::try_from(ticks).map_err(io::Error::other)?)
            }
        };
        let slot = self
            .project
            .place_take(clip, track, start, duration)
            .map_err(io::Error::other)?;
        self.dirty = true;
        Ok(slot)
    }

    pub fn move_slot(
        &mut self,
        id: SlotId,
        track: Option<TrackId>,
        start: Tick,
    ) -> Result<(), &'static str> {
        self.check_slot_edit()?;
        let slot = self.project.slot(id).ok_or("Slot does not exist")?;
        if slot.start == start && track.is_none_or(|track| track == slot.track_id) {
            return Ok(());
        }
        self.project.move_slot(id, track, start)?;
        self.dirty = true;
        Ok(())
    }

    pub fn duplicate_slot(
        &mut self,
        id: SlotId,
        track: Option<TrackId>,
        start: Option<Tick>,
    ) -> Result<SlotId, &'static str> {
        self.check_slot_edit()?;
        let copy = self.project.duplicate_slot(id, track, start)?;
        self.dirty = true;
        Ok(copy)
    }

    pub fn delete_slot(&mut self, id: SlotId) -> Result<(), &'static str> {
        self.check_slot_edit()?;
        self.project.delete_slot(id)?;
        self.dirty = true;
        Ok(())
    }

    fn has_scheduled_media(&self) -> bool {
        self.project.tracks.iter().any(|track| {
            track.slots.iter().any(|slot| {
                (matches!(
                    slot.kind,
                    SlotType::PlaybackSlot | SlotType::RecordingTarget
                ) && slot.clip_id.is_some())
                    || (self.scheduled_recording
                        && track.armed
                        && slot.kind == SlotType::RecordingTarget)
            })
        })
    }

    pub fn needs_audio_project(&self) -> bool {
        self.timeline_uses_media || self.has_scheduled_media()
    }

    fn uses_audio_timeline(&self) -> bool {
        self.project.timeline.metronome || self.has_scheduled_media()
    }

    pub fn is_playing(&self) -> bool {
        self.status().state == "playing"
    }

    pub fn advance(&mut self) {
        self.sync_timeline();
        let now = Instant::now();
        if !self.timeline_live && self.transport.state() == PlayState::Playing {
            let clock = self.clock();
            let frames = self.preview.frames_elapsed(now - self.last_update, clock);
            self.transport.advance(
                frames,
                clock,
                self.project.end(),
                self.project.active_loop(),
            );
        }
        self.last_update = now;
    }

    pub fn sync_timeline(&mut self) {
        self.collect_takes();
        if self.timeline_live
            && let Some(timeline) = self.scheduler_status()
            && timeline.phase == TimelinePhase::Stopped
        {
            // A stopped snapshot is published after the media writer has drained.
            self.collect_takes();
            self.timeline_live = false;
            self.timeline_uses_media = false;
            self.transport.stop();
            self.transport
                .seek(self.clock(), timeline.tick, self.project.end());
        }
    }

    fn collect_takes(&mut self) {
        for event in self.audio.take_events() {
            match event {
                TimelineEvent::Disarmed(track) => {
                    if let Some(track) = self
                        .project
                        .tracks
                        .iter_mut()
                        .find(|candidate| candidate.id == track)
                    {
                        self.dirty |= track.armed;
                        track.armed = false;
                    }
                }
                TimelineEvent::TakeSaved(Ok(take)) => {
                    self.apply_take(take.slot, take.duration, take.clip)
                }
                TimelineEvent::TakeSaved(Err(message)) => self.last_take_error = Some(message),
            }
        }
    }

    fn apply_take(&mut self, source: crate::timeline::SlotId, duration: Tick, clip: AudioClip) {
        if let Some(track) = self
            .project
            .tracks
            .iter_mut()
            .find(|track| Some(track.id) == clip.track_id)
        {
            for slot in &mut track.slots {
                if slot.id == source
                    || (slot.kind == SlotType::PlaybackSlot
                        && !slot.pinned_take
                        && slot.duration == duration)
                {
                    slot.clip_id = Some(clip.id);
                }
            }
        }
        self.project.clips.push(clip);
        self.dirty = true;
    }

    pub fn play(&mut self) -> io::Result<()> {
        self.play_from_cursor(true)
    }

    fn play_from_cursor(&mut self, count_in: bool) -> io::Result<()> {
        self.sync_timeline();
        if self.timeline_live {
            self.audio.pause_timeline(false).map_err(io::Error::other)?;
        } else if self.transport.state() != PlayState::Playing && self.uses_audio_timeline() {
            let uses_media = self.has_scheduled_media();
            let directory = if uses_media {
                Some(self.saved_directory.clone().ok_or_else(|| {
                    io::Error::other("Save the project in a folder before starting scheduled audio")
                })?)
            } else {
                None
            };
            self.audio
                .start_timeline(
                    self.project.clone(),
                    directory,
                    self.status().tick,
                    self.scheduled_recording,
                    count_in,
                )
                .map_err(io::Error::other)?;
            self.timeline_live = true;
            self.timeline_uses_media = uses_media;
            self.last_take_error = None;
        }
        self.last_update = Instant::now();
        self.transport
            .play(self.clock(), self.project.end(), self.project.active_loop());
        Ok(())
    }

    pub fn pause(&mut self) -> io::Result<()> {
        self.sync_timeline();
        if self.timeline_live {
            self.audio.pause_timeline(true).map_err(io::Error::other)?;
        }
        self.transport.pause();
        Ok(())
    }

    pub fn stop(&mut self) -> io::Result<()> {
        self.end_timeline()?;
        self.transport.stop();
        self.preview = PreviewClock::default();
        Ok(())
    }

    fn end_timeline(&mut self) -> io::Result<()> {
        if self.timeline_live || self.scheduler_status().is_some() {
            self.audio.stop_timeline().map_err(io::Error::other)?;
            self.timeline_live = false;
            self.timeline_uses_media = false;
        }
        self.collect_takes();
        Ok(())
    }

    pub fn seek(&mut self, tick: Tick) -> io::Result<()> {
        self.sync_timeline();
        let playing = self.is_playing();
        let restart = self.timeline_live && playing;
        let tick = if playing
            && let Some(window) = self.project.active_loop()
            && (tick < window.start || tick >= window.end)
        {
            window.start
        } else {
            tick
        };
        self.end_timeline()?;
        if restart {
            self.transport.pause();
        }
        self.transport.seek(self.clock(), tick, self.project.end());
        self.preview = PreviewClock::default();
        self.last_update = Instant::now();
        if restart && tick < self.project.end() {
            self.play_from_cursor(false)?;
        }
        Ok(())
    }

    pub fn set_track_arm(&mut self, id: TrackId, armed: bool) -> io::Result<()> {
        self.sync_timeline();
        let index = self
            .project
            .tracks
            .iter()
            .position(|track| track.id == id)
            .ok_or_else(|| io::Error::other("Track does not exist"))?;
        let running = self.is_playing();
        let needs_input = if self.timeline_live {
            matches!(
                self.audio
                    .set_timeline_track_arm(id, armed)
                    .map_err(io::Error::other)?,
                ArmChange::NeedsInput
            )
        } else {
            false
        };
        if needs_input {
            let tick = self.status().tick;
            self.end_timeline()?;
            self.transport.seek(self.clock(), tick, self.project.end());
        }
        self.dirty |= self.project.tracks[index].armed != armed;
        self.project.tracks[index].armed = armed;
        if running && !self.timeline_live && self.uses_audio_timeline() {
            self.transport.pause();
            self.play_from_cursor(false)?;
        }
        Ok(())
    }

    pub fn configure(
        &mut self,
        name: Option<String>,
        bpm: Option<u32>,
        looping: Option<bool>,
    ) -> io::Result<()> {
        self.configure_timing(bpm, looping, None)?;
        if let Some(name) = name {
            self.dirty |= self.project.metadata.name != name;
            self.project.metadata.name = name;
        }
        Ok(())
    }

    pub fn set_track_effects(
        &mut self,
        id: TrackId,
        effects: crate::audio::effects::EffectChain,
    ) -> io::Result<()> {
        effects
            .validate()
            .map_err(|error| io::Error::new(io::ErrorKind::InvalidInput, error))?;
        self.sync_timeline();
        let track = self
            .project
            .tracks
            .iter_mut()
            .find(|track| track.id == id)
            .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "Track is unavailable"))?;
        if track.effects != effects {
            self.audio
                .set_timeline_effects(id, &effects, Some(&track.effects))
                .map_err(io::Error::other)?;
            track.effects = effects;
            self.dirty = true;
        }
        Ok(())
    }

    pub fn reload_track_effects(&self, id: TrackId) -> io::Result<()> {
        let track = self
            .project
            .tracks
            .iter()
            .find(|track| track.id == id)
            .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "Track is unavailable"))?;
        self.audio
            .set_timeline_effects(id, &track.effects, None)
            .map_err(io::Error::other)
    }

    pub fn configure_metronome(&mut self, enabled: bool) -> io::Result<()> {
        self.sync_timeline();
        if self.project.timeline.metronome == enabled {
            return Ok(());
        }
        if self.timeline_live {
            self.audio
                .set_timeline_metronome(enabled)
                .map_err(io::Error::other)?;
        }
        self.project.timeline.metronome = enabled;
        if enabled && !self.timeline_live && self.transport.state() == PlayState::Playing {
            self.transport.pause();
            if let Err(error) = self.play_from_cursor(false) {
                self.project.timeline.metronome = false;
                self.transport
                    .play(self.clock(), self.project.end(), self.project.active_loop());
                self.last_update = Instant::now();
                return Err(error);
            }
        }
        self.dirty = true;
        Ok(())
    }

    pub fn configure_loop(
        &mut self,
        window: Option<LoopWindow>,
        looping: Option<bool>,
    ) -> io::Result<()> {
        if let Some(window) = window {
            self.project
                .validate_loop_window(window)
                .map_err(io::Error::other)?;
        }
        self.configure_timing(None, looping, window)
    }

    fn configure_timing(
        &mut self,
        bpm: Option<u32>,
        looping: Option<bool>,
        window: Option<LoopWindow>,
    ) -> io::Result<()> {
        if bpm.is_some_and(|bpm| SampleClock::new(bpm, self.project.sample_rate).is_none()) {
            return Err(io::Error::other("BPM must be between 20 and 400"));
        }
        self.sync_timeline();
        let bpm = bpm.unwrap_or(self.project.bpm);
        let looping = looping.unwrap_or(self.project.timeline.looping);
        let window_changed = window.is_some_and(|window| window != self.project.loop_window());
        let timing_changed = bpm != self.project.bpm
            || looping != self.project.timeline.looping
            || (looping && window_changed);
        let tick = self.status().tick;
        let restart = timing_changed && self.timeline_live && self.is_playing();
        if timing_changed {
            self.end_timeline()?;
            if restart {
                self.transport.pause();
            }
        }
        self.project.bpm = bpm;
        self.project.timeline.looping = looping;
        if window_changed {
            self.project.timeline.loop_window = window;
        }
        self.dirty |= timing_changed || window_changed;
        if timing_changed {
            self.transport.seek(self.clock(), tick, self.project.end());
            self.preview = PreviewClock::default();
            self.last_update = Instant::now();
        }
        if restart {
            self.play_from_cursor(false)?;
        }
        Ok(())
    }

    pub fn configure_master(&mut self, gain_db: f32) -> io::Result<()> {
        if !(MIN_MASTER_DB..=MAX_MASTER_DB).contains(&gain_db) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "Master gain must be between −60 and +12 dB",
            ));
        }
        self.dirty |= self.project.master_gain_db != gain_db;
        self.project.master_gain_db = gain_db;
        self.audio.set_master_gain(gain_db);
        Ok(())
    }

    pub fn open(&mut self, directory: &Path, discard_unsaved: bool) -> io::Result<()> {
        self.open_manifest(directory, discard_unsaved, false)
    }

    pub fn recover(&mut self, directory: &Path, discard_unsaved: bool) -> io::Result<()> {
        self.open_manifest(directory, discard_unsaved, true)
    }

    fn open_manifest(
        &mut self,
        directory: &Path,
        discard_unsaved: bool,
        previous: bool,
    ) -> io::Result<()> {
        self.sync_timeline();
        if self.dirty && !discard_unsaved {
            return Err(io::Error::other(
                "Unsaved changes. Save first or explicitly discard them.",
            ));
        }
        self.check_recording()?;
        let project = if previous {
            project::load_previous(directory)?
        } else {
            project::load(directory)?
        };
        self.audio.stop_playback().map_err(io::Error::other)?;
        self.stop()?;
        self.audio.set_master_gain(project.master_gain_db);
        self.project = project;
        self.scheduled_recording = false;
        self.last_take_error = None;
        self.saved_directory = Some(
            directory
                .canonicalize()
                .unwrap_or_else(|_| directory.into()),
        );
        self.dirty = previous;
        Ok(())
    }

    pub fn record_audio(&mut self, track_id: TrackId) -> io::Result<()> {
        self.sync_timeline();
        if !self.project.tracks.iter().any(|track| track.id == track_id) {
            return Err(io::Error::other("Track does not exist"));
        }
        let directory = self
            .saved_directory
            .as_ref()
            .ok_or_else(|| io::Error::other("Save the project in a folder before recording"))?;
        let id = self
            .project
            .clips
            .iter()
            .map(|clip| clip.id.0)
            .max()
            .unwrap_or(0)
            .checked_add(1)
            .ok_or_else(|| io::Error::other("Clip IDs exhausted"))?;
        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let clip = AudioClip {
            id: ClipId(id),
            track_id: Some(track_id),
            name: format!("Take {id}"),
            path: format!("media/take-{id}-{nonce}.wav").into(),
        };
        project::media_path(directory, &clip.path, true)?;
        self.audio
            .record(directory.clone(), clip, track_id)
            .map_err(io::Error::other)
    }

    pub fn finish_recording(&mut self) -> io::Result<ClipId> {
        let clip = self.audio.finish_recording().map_err(io::Error::other)?;
        let id = clip.id;
        self.project.clips.push(clip);
        self.dirty = true;
        Ok(id)
    }

    pub fn play_audio(&self, id: ClipId) -> io::Result<()> {
        let directory = self
            .saved_directory
            .as_ref()
            .ok_or_else(|| io::Error::other("Open a saved audio project first"))?;
        let clip = self
            .project
            .clips
            .iter()
            .find(|clip| clip.id == id)
            .ok_or_else(|| io::Error::other("Clip does not exist"))?;
        let path = project::media_path(directory, &clip.path, false)?;
        self.audio.play(id, path).map_err(io::Error::other)
    }

    fn check_recording(&self) -> io::Result<()> {
        if self.timeline_live {
            return Err(io::Error::other(
                "Stop scheduled transport before opening or saving a project",
            ));
        }
        if matches!(self.audio.status().activity, Activity::Recording { .. }) {
            Err(io::Error::other(
                "Finish recording before opening or saving a project",
            ))
        } else {
            Ok(())
        }
    }

    pub fn is_saved_directory(&self, directory: &Path) -> bool {
        self.saved_directory.as_ref().is_some_and(|saved| {
            saved == directory
                || directory
                    .canonicalize()
                    .is_ok_and(|candidate| candidate == *saved)
        })
    }

    pub fn save(&mut self, directory: &Path, overwrite: bool) -> io::Result<()> {
        self.sync_timeline();
        self.check_recording()?;
        let same_directory = self.is_saved_directory(directory);
        let replace = overwrite || same_directory;
        if let Some(source) = self.saved_directory.as_deref()
            && !same_directory
            && !self.project.clips.is_empty()
        {
            project::save_with_media(source, directory, &self.project, replace)?;
        } else {
            project::save_to(directory, &self.project, replace)?;
        }
        self.saved_directory = Some(
            directory
                .canonicalize()
                .unwrap_or_else(|_| directory.into()),
        );
        self.dirty = false;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recorded_clip_is_assigned_only_to_matching_slots_on_its_track() {
        let mut session = Session::default();
        let track = TrackId(1);
        let other = session.project.add_track().unwrap();
        let duration = Tick(960);
        let source = session
            .project
            .add_slot(track, Tick(0), duration, SlotType::RecordingTarget)
            .unwrap();
        for (track, start, length, kind) in [
            (track, Tick(960), duration, SlotType::PlaybackSlot),
            (track, Tick(1920), duration, SlotType::PlaybackSlot),
            (track, Tick(2880), Tick(480), SlotType::PlaybackSlot),
            (track, Tick(3840), duration, SlotType::EmptySlot),
            (other, Tick(0), duration, SlotType::PlaybackSlot),
        ] {
            session
                .project
                .add_slot(track, start, length, kind)
                .unwrap();
        }
        let clip = AudioClip {
            id: ClipId(1),
            track_id: Some(track),
            name: "Take 1".into(),
            path: "media/take.wav".into(),
        };
        session.apply_take(source, duration, clip);
        let refs: Vec<_> = session.project.tracks[0]
            .slots
            .iter()
            .map(|slot| slot.clip_id)
            .collect();
        assert_eq!(
            refs,
            [
                Some(ClipId(1)),
                Some(ClipId(1)),
                Some(ClipId(1)),
                None,
                None
            ]
        );
        assert_eq!(session.project.tracks[1].slots[0].clip_id, None);
        assert!(session.dirty);
        session.project.validate().unwrap();
    }
    #[test]
    fn pasted_manual_take_uses_wav_length_and_survives_scheduled_recording() {
        let root = std::env::temp_dir().join(format!(
            "loopforge-paste-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        struct Cleanup(PathBuf);
        impl Drop for Cleanup {
            fn drop(&mut self) {
                let _ = std::fs::remove_dir_all(&self.0);
            }
        }
        let _cleanup = Cleanup(root.clone());
        std::fs::create_dir_all(root.join("media")).unwrap();
        let mut session = Session::default();
        session.project.bpm = 120;
        session.saved_directory = Some(root.clone());
        let path = PathBuf::from("media/manual.wav");
        let mut writer = hound::WavWriter::create(
            root.join(&path),
            hound::WavSpec {
                channels: 1,
                sample_rate: 48_000,
                bits_per_sample: 16,
                sample_format: hound::SampleFormat::Int,
            },
        )
        .unwrap();
        for _ in 0..24_001 {
            writer.write_sample(0_i16).unwrap();
        }
        writer.finalize().unwrap();

        let track = session.project.add_track().unwrap();
        let id = ClipId(1);
        session.project.clips.push(AudioClip {
            id,
            track_id: Some(TrackId(1)),
            name: "Manual".into(),
            path,
        });
        let pasted = session.paste_take(id, track, Tick(0), None).unwrap();
        let duration = Tick(961);
        assert_eq!(session.project.slot(pasted).unwrap().duration, duration);
        let target = session
            .add_slot(track, Tick(1920), duration, SlotType::RecordingTarget)
            .unwrap();
        let follower = session
            .add_slot(track, Tick(3840), duration, SlotType::PlaybackSlot)
            .unwrap();
        session.apply_take(
            target,
            duration,
            AudioClip {
                id: ClipId(2),
                track_id: Some(track),
                name: "Scheduled".into(),
                path: "media/next.wav".into(),
            },
        );
        assert_eq!(session.project.slot(pasted).unwrap().clip_id, Some(id));
        assert_eq!(
            session.project.slot(follower).unwrap().clip_id,
            Some(ClipId(2))
        );
        project::save(&root, &session.project).unwrap();
        let restored = project::load(&root).unwrap();
        assert_eq!(restored.slot(pasted), session.project.slot(pasted));
        assert_eq!(restored.clips[0].track_id, Some(TrackId(1)));
    }
}
