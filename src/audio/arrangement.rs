use super::{
    ArmChange, AudioSettings, MediaEvents, Result, TimelineEvent,
    device::{Direction, INIT_TIMEOUT, pcm},
    dsp::{Master, OutputStage, Stereo, StreamFault, Watchdog},
    effects::{BLOCK, PluginChanges},
    playback,
    record::write_take,
    scheduler::{Scheduler, Take},
};
use crate::{
    project::{self, Project},
    timeline::{AudioClip, ClipId, SlotId, SlotType, TrackId},
    transport::Tick,
};
use cpal::{
    FromSample, Sample, SizedSample,
    traits::{DeviceTrait, StreamTrait},
};
use rtrb::{Consumer, Producer, RingBuffer};
use serde::Serialize;
use std::{
    collections::HashMap,
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicI64, AtomicU64, Ordering},
        mpsc::{self, SyncSender, TrySendError},
    },
    thread::JoinHandle,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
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
    pub count_in_frames: u64,
    pub tick: Tick,
    pub recording_slots: Vec<SlotId>,
    pub playback_slots: Vec<SlotId>,
    pub effect_errors: Vec<(TrackId, String)>,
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
    input_failed: StreamFault,
    output_failed: StreamFault,
    master: Arc<Master>,
    overrun: AtomicBool,
    underrun: AtomicBool,
    output_frame: AtomicU64,
    count_in_frames: AtomicU64,
    playback_origin: AtomicI64,
    input_clock_offset: AtomicI64,
    output_clock_offset: AtomicI64,
}

#[derive(Clone, Copy)]
struct InputFrame {
    device_frame: i64,
    sample: f32,
}

const NO_PLAYBACK_ORIGIN: i64 = i64::MIN;

fn device_frame(nanos: u128, offset: i64, rate: u32) -> i64 {
    let relative = nanos as i128 + i128::from(offset);
    ((relative * i128::from(rate) + 500_000_000).div_euclid(1_000_000_000)) as i64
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
    events: MediaEvents,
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
        let writer_events = events.clone();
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
                writer_events
                    .lock()
                    .unwrap()
                    .push(TimelineEvent::TakeSaved(result));
            }
        });
        Self {
            send: Some(send),
            thread: Some(thread),
            failed,
            events,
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
    input: Option<Consumer<InputFrame>>,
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
    recording_offset_frames: i64,
    input_watch: Watchdog,
    output_watch: Watchdog,
}

pub(super) struct TimelineRequest {
    pub project: Project,
    pub directory: Option<PathBuf>,
    pub start: Tick,
    pub armed: bool,
    pub count_in: bool,
}

impl Arrangement {
    pub fn new(
        host: &cpal::Host,
        mut settings: AudioSettings,
        request: TimelineRequest,
        events: MediaEvents,
        master: Arc<Master>,
    ) -> Result<Self> {
        let TimelineRequest {
            project,
            directory,
            start,
            armed,
            count_in,
        } = request;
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
            .filter(|slot| {
                matches!(
                    slot.kind,
                    SlotType::PlaybackSlot | SlotType::RecordingTarget
                )
            })
            .filter_map(|slot| slot.clip_id)
        {
            if let std::collections::hash_map::Entry::Vacant(entry) = clips.entry(id) {
                let clip = project
                    .clips
                    .iter()
                    .find(|clip| clip.id == id)
                    .ok_or("Playback slot references a missing clip")?;
                let directory = directory
                    .as_deref()
                    .ok_or("Save the project in a folder before starting scheduled audio")?;
                let path = project::media_path(directory, &clip.path, false)?;
                let audio = playback::decode(&path)?;
                samples += audio.mono.len() + audio.right.as_ref().map_or(0, Vec::len);
                if samples > 32_000_000 {
                    return Err(
                        "The arrangement exceeds the preloaded playback buffer budget".into(),
                    );
                }
                entry.insert(Arc::new(audio));
            }
        }
        let mut scheduler = Scheduler::new(&project, sample_rate, start, armed, &clips)?;
        if count_in {
            scheduler.begin_count_in();
        }
        let max_id = project
            .clips
            .iter()
            .map(|clip| clip.id.0)
            .max()
            .unwrap_or(0);
        let signals = Arc::new(StreamSignals {
            master,
            count_in_frames: AtomicU64::new(scheduler.count_in_remaining()),
            playback_origin: AtomicI64::new(NO_PLAYBACK_ORIGIN),
            ..Default::default()
        });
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
            signals.clone(),
            scheduler.end_frame()
        )?;
        let (input_stream, input, writer) = if scheduler.needs_input() {
            let directory =
                directory.ok_or("Save the project in a folder before starting scheduled audio")?;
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
            // CoreAudio uses the same host clock for both streams. Other backends may use
            // stream-local origins, so translate them to one monotonic reference.
            if !cfg!(target_os = "macos") {
                let reference = Instant::now();
                let offset = |stream: &cpal::Stream| {
                    let stream_now = stream.now().as_nanos() as i64;
                    reference.elapsed().as_nanos() as i64 - stream_now
                };
                signals
                    .input_clock_offset
                    .store(offset(stream), Ordering::Relaxed);
                signals
                    .output_clock_offset
                    .store(offset(&output), Ordering::Relaxed);
            }
            stream.play()?;
        }
        let mut arrangement = Self {
            _input: input_stream,
            output,
            input,
            feed,
            input_watch: Watchdog::new(signals.master.input_frames.load(Ordering::Relaxed)),
            output_watch: Watchdog::new(signals.master.output_frames()),
            signals,
            scheduler,
            writer,
            completed: Vec::new(),
            phase: TimelinePhase::Playing,
            sample_rate,
            lead,
            capacity,
            output_started: false,
            recording_offset_frames: (i64::from(settings.recording_offset_ms)
                * i64::from(sample_rate))
                / 1000,
        };
        arrangement.service()?;
        Ok(arrangement)
    }

    pub fn pause(&mut self, pause: bool) {
        let phase = if pause {
            TimelinePhase::Paused
        } else {
            TimelinePhase::Playing
        };
        if phase == self.phase {
            return;
        }
        self.phase = phase;
        if !pause {
            self.signals
                .playback_origin
                .store(NO_PLAYBACK_ORIGIN, Ordering::Release);
            self.input_watch =
                Watchdog::new(self.signals.master.input_frames.load(Ordering::Relaxed));
            self.output_watch = Watchdog::new(self.signals.master.output_frames());
        }
        self.signals.enabled.store(!pause, Ordering::Release);
    }

    pub fn queue_effects(
        &mut self,
        track: TrackId,
        rate: u32,
        chain: super::effects::PreparedChain,
    ) -> Result<()> {
        if rate != self.sample_rate {
            return Err("The timeline sample rate changed".into());
        }
        self.scheduler.queue_effects(track, chain)
    }

    pub fn update_plugin_parameters(
        &mut self,
        track: TrackId,
        changes: PluginChanges,
    ) -> Result<()> {
        self.scheduler.update_plugin_parameters(track, changes)
    }

    pub fn set_metronome(&mut self, enabled: bool) {
        self.scheduler.set_metronome(enabled);
    }

    pub fn set_track_arm(&mut self, track: TrackId, armed: bool) -> ArmChange {
        if armed && self.input.is_none() && self.scheduler.has_target(track) {
            return ArmChange::NeedsInput;
        }
        self.scheduler.set_track_arm(track, armed);
        ArmChange::Applied
    }

    pub fn status(&self) -> TimelineStatus {
        let mut status = TimelineStatus {
            phase: self.phase,
            sample_rate: self.sample_rate,
            frame: 0,
            rendered_frame: 0,
            count_in_frames: 0,
            tick: Tick(0),
            recording_slots: Vec::new(),
            playback_slots: Vec::new(),
            effect_errors: Vec::new(),
        };
        self.update_status(&mut status);
        status
    }

    pub fn update_status(&self, status: &mut TimelineStatus) {
        status.phase = self.phase;
        status.count_in_frames = self.signals.count_in_frames.load(Ordering::Acquire);
        status.frame = self.signals.output_frame.load(Ordering::Acquire);
        status.rendered_frame = self.scheduler.position();
        status.tick = self.scheduler.clock.tick_at(status.frame);
        status.recording_slots.clear();
        status.playback_slots.clear();
        let errors = self.scheduler.effect_errors();
        if !status
            .effect_errors
            .iter()
            .map(|(track, message)| (*track, message.as_str()))
            .eq(errors)
        {
            status.effect_errors = self
                .scheduler
                .effect_errors()
                .map(|(track, error)| (track, error.to_owned()))
                .collect();
        }
        if status.count_in_frames == 0 {
            status
                .recording_slots
                .extend(self.scheduler.recording_slots());
            status
                .playback_slots
                .extend(self.scheduler.playback_slots());
        }
    }

    pub fn service(&mut self) -> Result<bool> {
        let flag = |value: &AtomicBool| value.load(Ordering::Acquire);
        if let Some(message) = self.signals.input_failed.message() {
            return Err(format!("Scheduled input: {message}").into());
        }
        if let Some(message) = self.signals.output_failed.message() {
            return Err(format!("Scheduled output: {message}").into());
        }
        if flag(&self.signals.overrun) {
            return Err("Scheduled input queue overrun. Input frames were lost.".into());
        }
        if flag(&self.signals.underrun) {
            return Err("Scheduled output queue underrun. Playback ran out of frames.".into());
        }
        if self
            .writer
            .as_ref()
            .is_some_and(|writer| flag(&writer.failed))
        {
            return Err("A scheduled take could not be saved".into());
        }
        if flag(&self.signals.drained) && !self.scheduler.has_pending_capture() {
            return Ok(true);
        }
        if self.phase == TimelinePhase::Paused {
            return Ok(false);
        }

        if self.input.is_some()
            && (!self.scheduler.finished() || self.scheduler.has_pending_capture())
            && self
                .input_watch
                .stalled(self.signals.master.input_frames.load(Ordering::Relaxed))
        {
            return Err("Scheduled input stopped delivering frames".into());
        }
        if self.output_started
            && !flag(&self.signals.drained)
            && self
                .output_watch
                .stalled(self.signals.master.output_frames())
        {
            return Err("Scheduled output stopped consuming frames".into());
        }
        let origin = self.signals.playback_origin.load(Ordering::Acquire);
        if origin != NO_PLAYBACK_ORIGIN
            && let Some(input) = &mut self.input
        {
            let count = input.slots();
            let chunk = input.read_chunk(count).expect("reserved input samples");
            let (first, second) = chunk.as_slices();
            let mut used = 0;
            for packet in first.iter().chain(second) {
                let frame = packet.device_frame - origin - self.recording_offset_frames;
                if frame >= self.scheduler.rendered_frames as i64 && !self.scheduler.finished() {
                    break;
                }
                if frame >= 0 {
                    self.scheduler
                        .capture(frame as u64, packet.sample, &mut self.completed);
                }
                used += 1;
            }
            chunk.commit(used);
        }
        if let Some(writer) = &mut self.writer {
            if !self.completed.is_empty() {
                writer.events.lock().unwrap().extend(
                    self.completed
                        .iter()
                        .map(|take| TimelineEvent::Disarmed(take.track)),
                );
            }
            let mut on_time = true;
            for take in self.completed.drain(..) {
                on_time &= writer.queue(take)?;
            }
            if !on_time {
                return Err("The scheduled media writer fell behind".into());
            }
        }
        let queued = self.capacity - self.feed.slots();
        let count = self
            .lead
            .saturating_sub(queued)
            .min(self.scheduler.remaining_frames().min(usize::MAX as u64) as usize);
        let render_budget = if self.output_started {
            // Reserve time for the device callback and the next worker wakeup.
            let queued_ms = queued as u64 * 1000 / u64::from(self.sample_rate);
            queued_ms.saturating_sub(20).min(45)
        } else {
            250
        };
        render_block(
            &mut self.feed,
            &mut self.scheduler,
            count,
            Instant::now() + Duration::from_millis(render_budget),
        );
        if self.scheduler.finished() && !self.scheduler.has_pending_capture() {
            self.signals.end.store(true, Ordering::Release);
        }
        if !self.output_started
            && (self.capacity - self.feed.slots() >= self.lead || self.scheduler.finished())
        {
            self.output.play()?;
            self.output_watch = Watchdog::new(self.signals.master.output_frames());
            self.output_started = true;
        }
        Ok(false)
    }
}

fn render_block(
    feed: &mut Producer<OutputFrame>,
    scheduler: &mut Scheduler,
    count: usize,
    deadline: Instant,
) {
    let mut buffer = [([0.; 2], 0); BLOCK];
    let mut remaining = count;
    while remaining > 0 {
        scheduler.apply_pending_effects();
        let size = remaining.min(BLOCK);
        let batch = &mut buffer[..size];
        scheduler.render_block(batch, deadline);
        feed.write_chunk_uninit(size)
            .expect("reserved output buffer space")
            .fill_from_iter(batch.iter().map(|&(samples, next_frame)| OutputFrame {
                samples,
                next_frame,
            }));
        remaining -= size;
    }
}

fn build_input<T: SizedSample>(
    device: &cpal::Device,
    config: cpal::StreamConfig,
    channel: u16,
    mut source: Producer<InputFrame>,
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
        move |data: &[T], info| {
            if !signals.enabled.load(Ordering::Acquire) || signals.end.load(Ordering::Acquire) {
                return;
            }
            let frames = data.len() / channels;
            let available = source.slots().min(frames);
            let start = device_frame(
                info.timestamp().capture.as_nanos(),
                signals.input_clock_offset.load(Ordering::Relaxed),
                config.sample_rate,
            );
            source
                .write_chunk_uninit(available)
                .expect("reserved input samples")
                .fill_from_iter(data.chunks_exact(channels).take(available).enumerate().map(
                    |(index, frame)| InputFrame {
                        device_frame: start + index as i64,
                        sample: f32::from_sample(frame[channel]),
                    },
                ));
            signals
                .master
                .input_frames
                .fetch_add(available as u64, Ordering::Relaxed);
            if available < frames && !signals.overrun.swap(true, Ordering::AcqRel) {
                signals
                    .master
                    .input_overruns
                    .fetch_add(1, Ordering::Relaxed);
            }
        },
        move |error| errors.input_failed.report(error.kind(), &errors.master),
        INIT_TIMEOUT,
    )?)
}

fn build_output<T: SizedSample + FromSample<f32>>(
    device: &cpal::Device,
    config: cpal::StreamConfig,
    mut sink: Consumer<OutputFrame>,
    signals: Arc<StreamSignals>,
    terminal_frame: u64,
) -> Result<cpal::Stream> {
    let channels = usize::from(config.channels);
    let rate = u64::from(config.sample_rate);
    let errors = signals.clone();
    let mut end_at = None;
    let mut submitted = 0i64;
    let mut stage = OutputStage::new(signals.master.clone(), config.sample_rate);
    Ok(device.build_output_stream(
        config,
        move |data: &mut [T], info| {
            data.fill(T::from_sample(0.0));
            if !signals.enabled.load(Ordering::Acquire) {
                signals.master.clear_peak();
                return;
            }
            let timestamp = info.timestamp();
            if end_at.is_some_and(|end| timestamp.callback >= end) {
                signals.drained.store(true, Ordering::Release);
            }
            let requested = data.len() / channels;
            let available = sink.slots().min(requested);
            stage.begin();
            if available > 0 {
                if signals.playback_origin.load(Ordering::Relaxed) == NO_PLAYBACK_ORIGIN {
                    let origin = device_frame(
                        timestamp.playback.as_nanos(),
                        signals.output_clock_offset.load(Ordering::Relaxed),
                        config.sample_rate,
                    ) - submitted;
                    signals.playback_origin.store(origin, Ordering::Release);
                }
                submitted += available as i64;
                let chunk = sink.read_chunk(available).expect("reserved output samples");
                let (first, second) = chunk.as_slices();
                let mut last_position = 0;
                for (index, (packet, frame)) in first
                    .iter()
                    .chain(second)
                    .zip(data.chunks_exact_mut(channels))
                    .enumerate()
                {
                    stage.write_stereo(packet.samples, frame);
                    last_position = packet.next_frame;
                    if packet.next_frame == terminal_frame {
                        let time = Duration::from_nanos(
                            ((index as u64 + 1) * 1_000_000_000).div_ceil(rate),
                        );
                        end_at = timestamp.playback.checked_add(time);
                    }
                }
                chunk.commit_all();
                signals.output_frame.store(last_position, Ordering::Release);
                let remaining = signals.count_in_frames.load(Ordering::Relaxed);
                if remaining > 0 {
                    signals.count_in_frames.store(
                        remaining.saturating_sub(available as u64),
                        Ordering::Release,
                    );
                }
            }
            stage.end();
            if available < requested
                && end_at.is_none()
                && !signals.underrun.swap(true, Ordering::AcqRel)
            {
                signals
                    .master
                    .output_underruns
                    .fetch_add(1, Ordering::Relaxed);
            }
        },
        move |error| errors.output_failed.report(error.kind(), &errors.master),
        INIT_TIMEOUT,
    )?)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{fs, sync::Mutex};

    #[test]
    fn take_uses_the_played_frame_when_input_arrives_after_rendering() {
        let mut project = Project::default();
        project.tracks[0].armed = true;
        let slot = project
            .add_slot(TrackId(1), Tick(24), Tick(24), SlotType::RecordingTarget)
            .unwrap();
        let mut scheduler =
            Scheduler::new(&project, 8_000, Tick(0), true, &HashMap::new()).unwrap();
        for _ in 0..400 {
            scheduler.render();
        }
        assert!(scheduler.has_pending_capture());
        let mut takes = Vec::new();
        let origin = device_frame(500_000_000, 0, 8_000);
        for index in 0..200 {
            let captured = device_frame(500_000_000 + index * 125_000, 0, 8_000);
            scheduler.capture((captured - origin) as u64, index as f32, &mut takes);
        }
        assert!(!scheduler.has_pending_capture());
        assert_eq!(takes.len(), 1);
        assert_eq!(takes[0].slot, slot);
        assert_eq!(
            takes[0].audio.mono,
            (100..200).map(|index| index as f32).collect::<Vec<_>>()
        );
    }

    #[test]
    fn batched_output_preserves_frame_order_across_ring_wraparound() {
        let mut project = Project::default();
        project.timeline.bars = 1;
        project.time_signature = crate::transport::TimeSignature {
            beats_per_bar: 1,
            beat_unit: 32,
        };
        let mut scheduler =
            Scheduler::new(&project, 8_000, Tick(0), false, &HashMap::new()).unwrap();
        let (mut output, mut device) = RingBuffer::new(47);
        let mut frame = 0;
        while !scheduler.finished() {
            let count = 19.min(scheduler.remaining_frames() as usize);
            render_block(&mut output, &mut scheduler, count, Instant::now());
            let block = device.read_chunk(count).unwrap();
            let (left, right) = block.as_slices();
            for packet in left.iter().chain(right) {
                frame += 1;
                assert_eq!(packet.next_frame, frame);
            }
            block.commit_all();
        }
        assert_eq!(frame, scheduler.end_frame());
    }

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
                    right: None,
                    mono: samples.clone(),
                    rate: 8_000,
                }),
            })
            .unwrap();
        drop(writer);
        let mut events = events.lock().unwrap();
        let TimelineEvent::TakeSaved(Ok(event)) = events.pop().unwrap() else {
            panic!("expected a saved take");
        };
        assert_eq!(event.clip.id, ClipId(8));
        assert_eq!(event.slot, SlotId(2));
        let path = directory.join(event.clip.path);
        assert!(path.is_file());
        assert!(!path.with_extension("wav.part").exists());
        assert_eq!(playback::decode(&path).unwrap().mono, samples);
    }
}
