use crate::{
    audio::{Activity, Audio},
    project::{self, Project},
    timeline::{AudioClip, ClipId, TrackId},
    transport::{PlayState, PreviewClock, SampleClock, Tick, Transport},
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
    preview: PreviewClock,
    last_update: Instant,
    pub dirty: bool,
    pub saved_directory: Option<PathBuf>,
}

#[derive(Serialize)]
pub struct TransportStatus {
    pub state: &'static str,
    pub sample_frame: u64,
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
        let tick = self
            .clock()
            .tick_at(self.transport.frame())
            .min(self.project.end());
        let (bar, beat) = self.project.time_signature.bar_beat(tick);
        TransportStatus {
            state: match self.transport.state() {
                PlayState::Playing => "playing",
                PlayState::Paused => "paused",
                PlayState::Stopped => "stopped",
            },
            sample_frame: self.transport.frame(),
            tick,
            bar,
            beat,
            audio_online: !matches!(self.audio.status().activity, Activity::Idle),
        }
    }

    pub fn is_playing(&self) -> bool {
        self.transport.state() == PlayState::Playing
    }

    pub fn advance(&mut self) {
        let now = Instant::now();
        if self.is_playing() {
            let clock = self.clock();
            let frames = self.preview.frames_elapsed(now - self.last_update, clock);
            self.transport.advance(
                frames,
                clock,
                self.project.end(),
                self.project.timeline.looping,
            );
        }
        self.last_update = now;
    }

    pub fn play(&mut self) {
        if !self.is_playing() {
            self.last_update = Instant::now();
            self.transport.play(self.clock(), self.project.end());
        }
    }

    pub fn pause(&mut self) {
        self.transport.pause();
    }

    pub fn stop(&mut self) {
        self.transport.stop();
        self.preview = PreviewClock::default();
    }

    pub fn seek(&mut self, tick: Tick) {
        self.transport.seek(self.clock(), tick, self.project.end());
        self.preview = PreviewClock::default();
    }

    pub fn configure(
        &mut self,
        name: Option<String>,
        bpm: Option<u32>,
        looping: Option<bool>,
    ) -> Result<(), &'static str> {
        if let Some(bpm) = bpm {
            if SampleClock::new(bpm, self.project.sample_rate).is_none() {
                return Err("BPM must be between 20 and 400");
            }
            if self.project.bpm != bpm {
                let tick = self.status().tick;
                self.project.bpm = bpm;
                self.seek(tick);
                self.dirty = true;
            }
        }
        if let Some(name) = name {
            self.dirty |= self.project.metadata.name != name;
            self.project.metadata.name = name;
        }
        if let Some(looping) = looping {
            self.dirty |= self.project.timeline.looping != looping;
            self.project.timeline.looping = looping;
        }
        Ok(())
    }

    pub fn open(&mut self, directory: &Path, discard_unsaved: bool) -> io::Result<()> {
        if self.dirty && !discard_unsaved {
            return Err(io::Error::other(
                "Unsaved changes. Save first or explicitly discard them.",
            ));
        }
        self.check_recording()?;
        let project = project::load(directory)?;
        self.audio.stop_playback().map_err(io::Error::other)?;
        self.project = project;
        self.stop();
        self.saved_directory = Some(
            directory
                .canonicalize()
                .unwrap_or_else(|_| directory.into()),
        );
        self.dirty = false;
        Ok(())
    }

    pub fn record_audio(&mut self, track_id: TrackId) -> io::Result<()> {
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
