use super::{
    AudioSettings, MediaEvents, Result,
    device::{Direction, INIT_TIMEOUT, pcm},
    playback,
    record::write_take,
    scheduler::{Scheduler, Stereo, Take},
};
use crate::{
    project::{self, Project},
    timeline::{AudioClip, ClipId, SlotId, SlotType},
    transport::Tick,
};
use cpal::{
    FromSample, SizedSample,
    traits::{DeviceTrait, StreamTrait},
};
use rtrb::{Consumer, Producer, RingBuffer};
use serde::Serialize;
use std::{
    collections::HashMap,
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU64, Ordering},
        mpsc::{self, SyncSender, TrySendError},
    },
    thread::JoinHandle,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

#[derive(Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum TimelinePhase {
    Playing,
    Paused,
    Stopped,
}

#[derive(Clone, Serialize)]
pub struct TimelineStatus {
    pub phase: TimelinePhase,
    pub sample_rate: u32,
    pub frame: u64,
    pub rendered_frame: u64,
    pub tick: Tick,
    pub recording_slots: Vec<SlotId>,
    pub playback_slots: Vec<SlotId>,
}

pub(crate) struct CompletedTake {
    pub slot: SlotId,
    pub duration: Tick,
    pub clip: AudioClip,
}

#[derive(Default)]
struct StreamSignals {
    enabled: AtomicBool,
    end: AtomicBool,
    drained: AtomicBool,
    input_failed: AtomicBool,
    output_failed: AtomicBool,
    overrun: AtomicBool,
    underrun: AtomicBool,
    output_frame: AtomicU64,
}

#[derive(Debug)]
struct OutputFrame {
    samples: Stereo,
    next_frame: u64,
}

struct MediaWriter {
    send: Option<SyncSender<(AudioClip, Take)>>,
    thread: Option<JoinHandle<()>>,
    failed: Arc<AtomicBool>,
    next_id: u64,
    nonce: u128,
}

impl MediaWriter {
    fn new(directory: PathBuf, max_id: u64, events: MediaEvents, capacity: usize) -> Self {
        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let (send, receive) = mpsc::sync_channel::<(AudioClip, Take)>(capacity);
        let failed = Arc::new(AtomicBool::new(false));
        let writer_failed = failed.clone();
        let thread = std::thread::spawn(move || {
            for (clip, take) in receive {
                let result = (|| {
                    let path = project::media_path(&directory, &clip.path, true)?;
                    write_take(path, take.audio.rate, &take.audio.mono)?;
                    Ok(CompletedTake {
                        slot: take.slot,
                        duration: take.duration,
                        clip,
                    })
                })();
                let result = result.map_err(|error: Box<dyn std::error::Error + Send + Sync>| {
                    writer_failed.store(true, Ordering::Release);
                    error.to_string()
                });
                events.lock().unwrap().push(result);
            }
        });
        Self {
            send: Some(send),
            thread: Some(thread),
            failed,
            next_id: max_id,
            nonce,
        }
    }

    fn queue(&mut self, take: Take) -> Result<bool> {
        self.next_id = self.next_id.checked_add(1).ok_or("Clip IDs exhausted")?;
        let id = self.next_id;
        let clip = AudioClip {
            id: ClipId(id),
            track_id: Some(take.track),
            name: format!("Take {id}"),
            path: format!("media/slot-{}-{}-{id}.wav", take.slot.0, self.nonce).into(),
        };
        let send = self.send.as_ref().expect("running media writer");
        match send.try_send((clip, take)) {
            Ok(()) => Ok(true),
            Err(TrySendError::Full(job)) => {
                send.send(job)
                    .map_err(|_| "The scheduled media writer stopped")?;
                Ok(false)
            }
            Err(TrySendError::Disconnected(_)) => Err("The scheduled media writer stopped".into()),
        }
    }
}

impl Drop for MediaWriter {
    fn drop(&mut self) {
        drop(self.send.take());
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

pub(super) struct Arrangement {
    _input: Option<cpal::Stream>,
    output: cpal::Stream,
    input: Option<Consumer<f32>>,
    feed: Producer<OutputFrame>,
    signals: Arc<StreamSignals>,
    scheduler: Scheduler,
    writer: Option<MediaWriter>,
    completed: Vec<Take>,
    phase: TimelinePhase,
    sample_rate: u32,
    lead: usize,
    capacity: usize,
    output_started: bool,
}

impl Arrangement {
    pub fn new(
        host: &cpal::Host,
        mut settings: AudioSettings,
        project: Project,
        directory: PathBuf,
        start: Tick,
        armed: bool,
        events: MediaEvents,
    ) -> Result<Self> {
        project.validate()?;
        let sample_rate = settings.sample_rate.unwrap_or(project.sample_rate);
        settings.sample_rate = Some(sample_rate);
        let output = Direction::Output.select(host, settings.output_device.as_deref())?;
        let (output_config, output_format) = Direction::Output.config(&output, &settings)?;
        let mut clips = HashMap::new();
        let mut samples = 0usize;
        for id in project
            .tracks
            .iter()
            .flat_map(|track| &track.slots)
            .filter(|slot| slot.kind == SlotType::PlaybackSlot)
            .filter_map(|slot| slot.clip_id)
        {
            if let std::collections::hash_map::Entry::Vacant(entry) = clips.entry(id) {
                let clip = project
                    .clips
                    .iter()
                    .find(|clip| clip.id == id)
                    .ok_or("Playback slot references a missing clip")?;
                let path = project::media_path(&directory, &clip.path, false)?;
                let audio = playback::decode(&path)?;
                samples += audio.mono.len();
                if samples > 32_000_000 {
                    return Err(
                        "The arrangement exceeds the preloaded playback buffer budget".into(),
                    );
                }
                entry.insert(Arc::new(audio));
            }
        }
        let scheduler = Scheduler::new(&project, sample_rate, start, armed, &clips)?;
        let max_id = project
            .clips
            .iter()
            .map(|clip| clip.id.0)
            .max()
            .unwrap_or(0);
        let signals = Arc::new(StreamSignals::default());
        signals
            .output_frame
            .store(scheduler.position(), Ordering::Relaxed);
        let lead =
            (sample_rate as usize / 10).max(settings.buffer_frames.unwrap_or(0) as usize * 3);
        let capacity = lead * 4;
        let (feed, sink) = RingBuffer::new(capacity);
        let output = pcm!(
            output_format,
            build_output,
            &output,
            output_config,
            sink,
            signals.clone()
        )?;
        let (input_stream, input, writer) = if scheduler.needs_input() {
            project::media_path(
                &directory,
                std::path::Path::new("media/.scheduled-take"),
                true,
            )?;
            let device = Direction::Input.select(host, settings.input_device.as_deref())?;
            let (config, format) = Direction::Input.config(&device, &settings)?;
            let (source, input) = RingBuffer::new((sample_rate as usize * 2).max(capacity));
            let stream = pcm!(
                format,
                build_input,
                &device,
                config,
                settings.input_channel,
                source,
                signals.clone()
            )?;
            let queue = project
                .tracks
                .iter()
                .map(|track| track.slots.len())
                .sum::<usize>()
                .max(8);
            (
                Some(stream),
                Some(input),
                Some(MediaWriter::new(directory, max_id, events, queue)),
            )
        } else {
            (None, None, None)
        };
        signals.enabled.store(true, Ordering::Release);
        if let Some(stream) = &input_stream {
            stream.play()?;
        }
        let mut arrangement = Self {
            _input: input_stream,
            output,
            input,
            feed,
            signals,
            scheduler,
            writer,
            completed: Vec::new(),
            phase: TimelinePhase::Playing,
            sample_rate,
            lead,
            capacity,
            output_started: false,
        };
        arrangement.service()?;
        Ok(arrangement)
    }

    pub fn pause(&mut self, pause: bool) {
        self.phase = if pause {
            TimelinePhase::Paused
        } else {
            TimelinePhase::Playing
        };
        self.signals.enabled.store(!pause, Ordering::Release);
    }

    pub fn status(&self) -> TimelineStatus {
        let rendered_frame = self.scheduler.position();
        let frame = self.signals.output_frame.load(Ordering::Acquire);
        TimelineStatus {
            phase: self.phase,
            sample_rate: self.sample_rate,
            frame,
            rendered_frame,
            tick: self.scheduler.clock.tick_at(frame),
            recording_slots: self.scheduler.recording_slots(),
            playback_slots: self.scheduler.playback_slots(),
        }
    }

    pub fn service(&mut self) -> Result<bool> {
        let flag = |value: &AtomicBool| value.load(Ordering::Acquire);
        if flag(&self.signals.input_failed) || flag(&self.signals.output_failed) {
            return Err("Scheduled audio device failed or disconnected".into());
        }
        if flag(&self.signals.overrun) || flag(&self.signals.underrun) {
            return Err("Scheduled audio lost synchronization between its device buffers".into());
        }
        if self
            .writer
            .as_ref()
            .is_some_and(|writer| flag(&writer.failed))
        {
            return Err("A scheduled take could not be saved".into());
        }
        if flag(&self.signals.drained) {
            return Ok(true);
        }
        if self.phase == TimelinePhase::Paused {
            return Ok(false);
        }

        let desired = self.lead.saturating_sub(self.capacity - self.feed.slots());
        for _ in 0..desired {
            if self.scheduler.finished() {
                break;
            }
            let input = match &mut self.input {
                Some(input) => match input.pop() {
                    Ok(sample) => sample,
                    Err(_) => break,
                },
                None => 0.0,
            };
            let samples = self.scheduler.frame(input, &mut self.completed);
            self.feed
                .push(OutputFrame {
                    samples,
                    next_frame: self.scheduler.position(),
                })
                .expect("reserved output buffer space");
            if let Some(writer) = &mut self.writer {
                let mut on_time = true;
                for take in self.completed.drain(..) {
                    on_time &= writer.queue(take)?;
                }
                if !on_time {
                    return Err("The scheduled media writer fell behind".into());
                }
            }
        }
        if self.scheduler.finished() {
            self.signals.end.store(true, Ordering::Release);
        }
        if !self.output_started
            && (self.capacity - self.feed.slots() >= self.lead || self.scheduler.finished())
        {
            self.output.play()?;
            self.output_started = true;
        }
        Ok(false)
    }
}

fn build_input<T: SizedSample>(
    device: &cpal::Device,
    config: cpal::StreamConfig,
    channel: u16,
    mut source: Producer<f32>,
    signals: Arc<StreamSignals>,
) -> Result<cpal::Stream>
where
    f32: FromSample<T>,
{
    if channel == 0 || channel > config.channels {
        return Err("Selected input channel is unavailable".into());
    }
    let channels = usize::from(config.channels);
    let channel = usize::from(channel - 1);
    let errors = signals.clone();
    Ok(device.build_input_stream(
        config,
        move |data: &[T], _| {
            if !signals.enabled.load(Ordering::Acquire) || signals.end.load(Ordering::Acquire) {
                return;
            }
            for frame in data.chunks_exact(channels) {
                if source.push(frame[channel].to_sample::<f32>()).is_err() {
                    signals.overrun.store(true, Ordering::Release);
                    break;
                }
            }
        },
        move |_| errors.input_failed.store(true, Ordering::Release),
        INIT_TIMEOUT,
    )?)
}

fn build_output<T: SizedSample + FromSample<f32>>(
    device: &cpal::Device,
    config: cpal::StreamConfig,
    mut sink: Consumer<OutputFrame>,
    signals: Arc<StreamSignals>,
) -> Result<cpal::Stream> {
    let channels = usize::from(config.channels);
    let rate = u64::from(config.sample_rate);
    let errors = signals.clone();
    let mut end_at = None;
    let convert = |value: f32| T::from_sample(value.clamp(-1.0, 1.0 - f32::EPSILON));
    Ok(device.build_output_stream(
        config,
        move |data: &mut [T], info| {
            data.fill(T::from_sample(0.0));
            if !signals.enabled.load(Ordering::Acquire) {
                return;
            }
            let timestamp = info.timestamp();
            if end_at.is_some_and(|end| timestamp.callback >= end) {
                signals.drained.store(true, Ordering::Release);
            }
            let mut last = None;
            for (index, frame) in data.chunks_exact_mut(channels).enumerate() {
                let Ok(OutputFrame {
                    samples: [left, right],
                    next_frame,
                }) = sink.pop()
                else {
                    if signals.end.load(Ordering::Acquire) {
                        if end_at.is_none() {
                            let time =
                                Duration::from_nanos((index as u64 * 1_000_000_000).div_ceil(rate));
                            end_at = timestamp.playback.checked_add(time);
                        }
                    } else {
                        signals.underrun.store(true, Ordering::Release);
                    }
                    break;
                };
                last = Some(next_frame);
                if channels == 1 {
                    frame[0] = convert((left + right) * 0.5);
                } else {
                    frame[0] = convert(left);
                    frame[1] = convert(right);
                }
            }
            if let Some(frame) = last {
                signals.output_frame.store(frame, Ordering::Release);
            }
        },
        move |_| errors.output_failed.store(true, Ordering::Release),
        INIT_TIMEOUT,
    )?)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::timeline::TrackId;
    use std::{fs, sync::Mutex};

    #[test]
    fn scheduled_writer_publishes_the_complete_wav_before_reporting_a_take() {
        let directory = std::env::temp_dir().join(format!(
            "loopforge-scheduled-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir(&directory).unwrap();
        struct Cleanup(PathBuf);
        impl Drop for Cleanup {
            fn drop(&mut self) {
                let _ = fs::remove_dir_all(&self.0);
            }
        }
        let _cleanup = Cleanup(directory.clone());
        let events: MediaEvents = Arc::new(Mutex::new(Vec::new()));
        let mut writer = MediaWriter::new(directory.clone(), 7, events.clone(), 2);
        let samples = vec![0.125, -0.25, 0.5];
        writer
            .queue(Take {
                slot: SlotId(2),
                track: TrackId(1),
                duration: Tick(1),
                audio: Arc::new(playback::Decoded {
                    mono: samples.clone(),
                    rate: 8_000,
                }),
            })
            .unwrap();
        drop(writer);
        let mut events = events.lock().unwrap();
        let event = events.pop().unwrap().unwrap();
        assert_eq!(event.clip.id, ClipId(8));
        assert_eq!(event.slot, SlotId(2));
        let path = directory.join(event.clip.path);
        assert!(path.is_file());
        assert!(!path.with_extension("wav.part").exists());
        assert_eq!(playback::decode(&path).unwrap().mono, samples);
    }
}
