mod arrangement;
mod device;
mod dsp;
pub mod effects;
mod metronome;
mod playback;
mod record;
mod scheduler;
mod waveform;

use arrangement::{Arrangement, CompletedTake, TimelineRequest};
pub use arrangement::{TimelinePhase, TimelineStatus};
pub use device::Devices;
use dsp::Master;
pub use dsp::{AudioDiagnostics, MAX_MASTER_DB, MIN_MASTER_DB};
pub use waveform::Waveform;

use crate::{
    project::Project,
    timeline::{AudioClip, ClipId, TrackId},
    transport::Tick,
};
use device::Direction;
use playback::Playback;
use record::Recording;
use serde::{Deserialize, Serialize};
use std::{
    path::PathBuf,
    sync::{
        Arc, Mutex,
        mpsc::{self, RecvTimeoutError, SyncSender},
    },
    time::Duration,
};

type Result<T> = std::result::Result<T, Box<dyn std::error::Error + Send + Sync>>;
type Job = Box<dyn FnOnce(&mut Engine) + Send>;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct AudioSettings {
    pub input_device: Option<String>,
    pub output_device: Option<String>,
    pub sample_rate: Option<u32>,
    pub buffer_frames: Option<u32>,
    pub input_channel: u16,
    pub recording_offset_ms: i32,
}

impl Default for AudioSettings {
    fn default() -> Self {
        Self {
            input_device: None,
            output_device: None,
            sample_rate: None,
            buffer_frames: None,
            input_channel: 1,
            recording_offset_ms: 0,
        }
    }
}

#[derive(Clone, Debug, Default, Serialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum Activity {
    #[default]
    Idle,
    Recording {
        track_id: TrackId,
        device: String,
        sample_rate: u32,
    },
    Timeline,
    Playing {
        clip_id: ClipId,
        device: String,
        sample_rate: u32,
    },
}

#[derive(Clone, Default, Serialize)]
pub struct AudioStatus {
    pub settings: AudioSettings,
    pub activity: Activity,
    pub last_error: Option<String>,
    pub timeline: Option<TimelineStatus>,
}

enum Active {
    Idle,
    Recording(Box<Recording>),
    Playing(Playback),
    Timeline(Box<Arrangement>),
}

struct Engine {
    host: cpal::Host,
    active: Active,
    master: Arc<Master>,
    status: Arc<Mutex<AudioStatus>>,
}

impl Engine {
    fn set_activity(&mut self, activity: Activity) {
        let mut status = self.status.lock().unwrap();
        if matches!(activity, Activity::Idle) {
            self.master.clear_peak();
        }
        status.activity = activity;
        status.last_error = None;
    }

    fn service(&mut self) {
        let result = match &mut self.active {
            Active::Idle => return,
            Active::Recording(recording) => recording.drain().map(|()| false),
            Active::Playing(playback) => playback.complete(),
            Active::Timeline(arrangement) => {
                let result = arrangement.service();
                if !matches!(result, Ok(false)) {
                    let mut timeline = arrangement.status();
                    self.active = Active::Idle;
                    self.master.clear_peak();
                    timeline.phase = TimelinePhase::Stopped;
                    timeline.count_in_frames = 0;
                    timeline.recording_slots.clear();
                    timeline.playback_slots.clear();
                    let mut status = self.status.lock().unwrap();
                    status.activity = Activity::Idle;
                    status.last_error = result.err().map(|error| error.to_string());
                    status.timeline = Some(timeline);
                } else {
                    let mut status = self.status.lock().unwrap();
                    if let Some(timeline) = status.timeline.as_mut() {
                        arrangement.update_status(timeline);
                    }
                }
                return;
            }
        };
        match result {
            Ok(false) => {}
            Ok(true) => {
                self.active = Active::Idle;
                self.set_activity(Activity::Idle);
            }
            Err(error) => {
                self.active = Active::Idle;
                self.master.clear_peak();
                let mut status = self.status.lock().unwrap();
                status.activity = Activity::Idle;
                status.last_error = Some(error.to_string());
            }
        }
    }

    fn require_idle(&self) -> Result<()> {
        if matches!(self.active, Active::Idle) {
            Ok(())
        } else {
            Err("Stop the current recording or playback first".into())
        }
    }
}

pub(crate) enum ArmChange {
    Applied,
    NeedsInput,
}

pub(crate) enum TimelineEvent {
    Disarmed(TrackId),
    TakeSaved(std::result::Result<CompletedTake, String>),
}

type MediaEvents = Arc<Mutex<Vec<TimelineEvent>>>;

pub struct Audio {
    jobs: Option<SyncSender<Job>>,
    worker: Option<std::thread::JoinHandle<()>>,
    media_events: MediaEvents,
    master: Arc<Master>,
    status: Arc<Mutex<AudioStatus>>,
}

impl Default for Audio {
    fn default() -> Self {
        let (jobs, receiver) = mpsc::sync_channel::<Job>(8);
        let status = Arc::new(Mutex::new(AudioStatus::default()));
        let worker_status = status.clone();
        let master = Arc::new(Master::default());
        let worker_master = master.clone();
        let worker = std::thread::spawn(move || {
            let mut engine = Engine {
                host: cpal::default_host(),
                active: Active::Idle,
                master: worker_master,
                status: worker_status,
            };
            loop {
                let next = if matches!(engine.active, Active::Idle) {
                    receiver.recv().map_err(|_| RecvTimeoutError::Disconnected)
                } else {
                    receiver.recv_timeout(Duration::from_millis(8))
                };
                match next {
                    Ok(job) => job(&mut engine),
                    Err(RecvTimeoutError::Timeout) => (),
                    Err(RecvTimeoutError::Disconnected) => break,
                }
                engine.service();
            }
        });
        Self {
            jobs: Some(jobs),
            worker: Some(worker),
            media_events: Arc::new(Mutex::new(Vec::new())),
            master,
            status,
        }
    }
}

impl Drop for Audio {
    fn drop(&mut self) {
        drop(self.jobs.take());
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

impl Audio {
    fn request<T: Send + 'static>(
        &self,
        job: impl FnOnce(&mut Engine) -> Result<T> + Send + 'static,
    ) -> Result<T> {
        let (send, receive) = mpsc::sync_channel(1);
        self.jobs
            .as_ref()
            .expect("running audio worker")
            .send(Box::new(move |engine| {
                let _ = send.send(job(engine));
            }))
            .map_err(|_| "The audio worker stopped")?;
        let result = receive.recv().map_err(|_| "The audio worker stopped")?;
        if let Err(error) = &result {
            self.status.lock().unwrap().last_error = Some(error.to_string());
        }
        result
    }

    pub fn status(&self) -> AudioStatus {
        self.status.lock().unwrap().clone()
    }

    pub fn diagnostics(&self) -> AudioDiagnostics {
        self.master.diagnostics()
    }

    pub(crate) fn set_master_gain(&self, db: f32) {
        self.master.set_gain_db(db);
    }

    pub(crate) fn start_timeline(
        &self,
        project: Project,
        directory: Option<PathBuf>,
        start: Tick,
        armed: bool,
        count_in: bool,
    ) -> Result<()> {
        let events = self.media_events.clone();
        self.request(move |engine| {
            engine.require_idle()?;
            let settings = engine.status.lock().unwrap().settings.clone();
            let arrangement = Arrangement::new(
                &engine.host,
                settings,
                TimelineRequest {
                    project,
                    directory,
                    start,
                    armed,
                    count_in,
                },
                events,
                engine.master.clone(),
            )?;
            let timeline = arrangement.status();
            engine.active = Active::Timeline(Box::new(arrangement));
            engine.set_activity(Activity::Timeline);
            engine.status.lock().unwrap().timeline = Some(timeline);
            Ok(())
        })
    }

    pub(crate) fn set_timeline_effects(
        &self,
        track: TrackId,
        chain: &effects::EffectChain,
        previous: Option<&effects::EffectChain>,
    ) -> Result<()> {
        let Some(timeline) = self.status().timeline else {
            return Ok(());
        };
        if timeline.phase == TimelinePhase::Stopped {
            return Ok(());
        }
        if let Some(changes) = previous.and_then(|previous| chain.plugin_changes_from(previous)) {
            if changes.is_empty() {
                return Ok(());
            }
            return self.request(move |engine| {
                if let Active::Timeline(arrangement) = &mut engine.active {
                    arrangement.update_plugin_parameters(track, changes)?;
                }
                Ok(())
            });
        }
        let rate = timeline.sample_rate;
        let prepared = chain.prepare_update(rate, previous)?;
        self.request(move |engine| {
            if let Active::Timeline(arrangement) = &mut engine.active {
                arrangement.queue_effects(track, rate, prepared)?;
            }
            Ok(())
        })
    }

    pub(crate) fn set_timeline_metronome(&self, enabled: bool) -> Result<()> {
        self.request(move |engine| {
            if let Active::Timeline(arrangement) = &mut engine.active {
                arrangement.set_metronome(enabled);
            }
            Ok(())
        })
    }

    pub(crate) fn pause_timeline(&self, pause: bool) -> Result<()> {
        self.request(move |engine| {
            if let Active::Timeline(arrangement) = &mut engine.active {
                arrangement.pause(pause);
                if let Some(timeline) = engine.status.lock().unwrap().timeline.as_mut() {
                    arrangement.update_status(timeline);
                }
            }
            Ok(())
        })
    }

    pub(crate) fn set_timeline_track_arm(&self, track: TrackId, armed: bool) -> Result<ArmChange> {
        let events = self.media_events.clone();
        self.request(move |engine| {
            if let Active::Timeline(arrangement) = &mut engine.active {
                if matches!(
                    arrangement.set_track_arm(track, armed),
                    ArmChange::NeedsInput
                ) {
                    return Ok(ArmChange::NeedsInput);
                }
                if let Some(timeline) = engine.status.lock().unwrap().timeline.as_mut() {
                    arrangement.update_status(timeline);
                }
            }
            // An explicit arm/disarm takes precedence over older, unconsumed disarm events.
            events
                .lock()
                .unwrap()
                .retain(|event| !matches!(event, TimelineEvent::Disarmed(id) if *id == track));
            Ok(ArmChange::Applied)
        })
    }

    pub(crate) fn stop_timeline(&self) -> Result<()> {
        self.request(|engine| {
            if matches!(engine.active, Active::Timeline(_)) {
                engine.active = Active::Idle;
                engine.set_activity(Activity::Idle);
            }
            engine.status.lock().unwrap().timeline = None;
            Ok(())
        })
    }

    pub(crate) fn take_events(&self) -> Vec<TimelineEvent> {
        std::mem::take(&mut *self.media_events.lock().unwrap())
    }

    pub fn devices(&self) -> Result<Devices> {
        self.request(|engine| device::list(&engine.host))
    }

    pub fn configure(&self, settings: AudioSettings) -> Result<()> {
        self.request(move |engine| {
            engine.require_idle()?;
            if !matches!(settings.sample_rate, None | Some(8_000..=384_000))
                || !matches!(settings.buffer_frames, None | Some(16..=8192))
                || settings.input_channel == 0
            {
                return Err("Invalid audio sample rate, buffer size or input channel".into());
            }
            if !(-500..=500).contains(&settings.recording_offset_ms) {
                return Err("Recording offset must be between -500 and 500 ms".into());
            }
            for (direction, id) in [
                (Direction::Input, &settings.input_device),
                (Direction::Output, &settings.output_device),
            ] {
                if let Some(id) = id {
                    let device = direction.select(&engine.host, Some(id))?;
                    direction.config(&device, &settings)?;
                }
            }
            let mut status = engine.status.lock().unwrap();
            status.settings = settings;
            status.last_error = None;
            Ok(())
        })
    }

    pub(crate) fn record(
        &self,
        directory: PathBuf,
        clip: AudioClip,
        track_id: TrackId,
    ) -> Result<()> {
        self.request(move |engine| {
            engine.require_idle()?;
            let settings = engine.status.lock().unwrap().settings.clone();
            let device = Direction::Input.select(&engine.host, settings.input_device.as_deref())?;
            let (config, format) = Direction::Input.config(&device, &settings)?;
            let recording = Recording::start(
                &device,
                config,
                format,
                settings.input_channel,
                &directory,
                clip,
                engine.master.clone(),
            )?;
            engine.active = Active::Recording(Box::new(recording));
            engine.set_activity(Activity::Recording {
                track_id,
                device: device.to_string(),
                sample_rate: config.sample_rate,
            });
            Ok(())
        })
    }

    pub(crate) fn finish_recording(&self) -> Result<AudioClip> {
        self.request(|engine| {
            if !matches!(engine.active, Active::Recording(_)) {
                let status = engine.status.lock().unwrap();
                return Err(status
                    .last_error
                    .clone()
                    .unwrap_or_else(|| "No recording is active".into())
                    .into());
            }
            let Active::Recording(recording) = std::mem::replace(&mut engine.active, Active::Idle)
            else {
                unreachable!()
            };
            engine.set_activity(Activity::Idle);
            recording.finish()
        })
    }

    pub(crate) fn play(&self, id: ClipId, path: PathBuf) -> Result<()> {
        self.request(move |engine| {
            engine.require_idle()?;
            let settings = engine.status.lock().unwrap().settings.clone();
            let device =
                Direction::Output.select(&engine.host, settings.output_device.as_deref())?;
            let (config, format) = Direction::Output.config(&device, &settings)?;
            let decoded = playback::decode(&path)?;
            engine.active = Active::Playing(Playback::start(
                &device,
                config,
                format,
                decoded,
                engine.master.clone(),
            )?);
            engine.set_activity(Activity::Playing {
                clip_id: id,
                device: device.to_string(),
                sample_rate: config.sample_rate,
            });
            Ok(())
        })
    }

    pub fn stop_playback(&self) -> Result<()> {
        self.request(|engine| {
            if matches!(engine.active, Active::Playing(_)) {
                engine.active = Active::Idle;
                engine.set_activity(Activity::Idle);
            }
            Ok(())
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{session::Session, timeline::SlotType};

    #[test]
    fn completing_a_take_disarms_the_track_without_overwriting_a_later_rearm() {
        let mut session = Session::default();
        let track = TrackId(1);
        let source = session
            .add_slot(track, Tick(0), Tick(960), SlotType::RecordingTarget)
            .unwrap();
        let replay = session
            .add_slot(track, Tick(960), Tick(960), SlotType::PlaybackSlot)
            .unwrap();
        session.set_track_arm(track, true).unwrap();
        session
            .audio
            .media_events
            .lock()
            .unwrap()
            .push(TimelineEvent::Disarmed(track));
        session.sync_timeline();
        assert!(!session.project.tracks[0].armed);

        session.set_track_arm(track, true).unwrap();
        let clip = AudioClip {
            id: ClipId(1),
            track_id: Some(track),
            name: "Take 1".into(),
            path: "media/take.wav".into(),
        };
        session
            .audio
            .media_events
            .lock()
            .unwrap()
            .push(TimelineEvent::TakeSaved(Ok(CompletedTake {
                slot: source,
                duration: Tick(960),
                clip,
            })));
        session.sync_timeline();
        assert!(session.project.tracks[0].armed);
        assert_eq!(
            session.project.slot(replay).unwrap().clip_id,
            Some(ClipId(1))
        );
    }
}
