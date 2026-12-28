use super::dsp::{Master, StreamFault, Watchdog};
use super::{
    Result,
    device::{INIT_TIMEOUT, pcm},
};
use crate::timeline::AudioClip;
use cpal::{
    FromSample, Sample, SizedSample,
    traits::{DeviceTrait, StreamTrait},
};
use rtrb::{Consumer, Producer, RingBuffer};
use std::{
    fs::{self, File},
    io::BufWriter,
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
};

struct TakeFile {
    temporary: PathBuf,
    destination: PathBuf,
    writer: Option<hound::WavWriter<BufWriter<File>>>,
}

impl TakeFile {
    fn new(destination: PathBuf, sample_rate: u32) -> Result<Self> {
        let temporary = destination.with_extension("wav.part");
        let file = File::create_new(&temporary)?;
        let mut take = Self {
            temporary,
            destination,
            writer: None,
        };
        take.writer = Some(hound::WavWriter::new(
            BufWriter::new(file),
            hound::WavSpec {
                channels: 1,
                sample_rate,
                bits_per_sample: 32,
                sample_format: hound::SampleFormat::Float,
            },
        )?);
        Ok(take)
    }

    fn publish(mut self) -> Result<()> {
        let writer = self.writer.take().expect("open take");
        if writer.len() == 0 {
            return Err("No samples were received from the input device".into());
        }
        writer.finalize()?;
        File::open(&self.temporary)?.sync_all()?;
        fs::hard_link(&self.temporary, &self.destination)?;
        Ok(())
    }
}

pub(super) fn write_take(path: PathBuf, rate: u32, samples: &[f32]) -> Result<()> {
    let mut take = TakeFile::new(path, rate)?;
    let writer = take.writer.as_mut().expect("open take");
    for &sample in samples {
        writer.write_sample(sample)?;
    }
    take.publish()
}

impl Drop for TakeFile {
    fn drop(&mut self) {
        drop(self.writer.take());
        let _ = fs::remove_file(&self.temporary);
    }
}

pub(super) struct Recording {
    stream: Option<cpal::Stream>,
    samples: Consumer<f32>,
    failed: Arc<StreamFault>,
    overflow: Arc<AtomicBool>,
    master: Arc<Master>,
    watchdog: Watchdog,
    take: TakeFile,
    pub clip: AudioClip,
}

impl Recording {
    pub fn start(
        device: &cpal::Device,
        config: cpal::StreamConfig,
        format: cpal::SampleFormat,
        channel: u16,
        directory: &Path,
        clip: AudioClip,
        master: Arc<Master>,
    ) -> Result<Self> {
        if channel == 0 || channel > config.channels {
            return Err(format!("The selected input has {} channels", config.channels).into());
        }
        let take = TakeFile::new(directory.join(&clip.path), config.sample_rate)?;
        let (producer, samples) = RingBuffer::new(config.sample_rate as usize * 2);
        let failed = Arc::new(StreamFault::default());
        let overflow = Arc::new(AtomicBool::new(false));
        let stream = pcm!(
            format,
            input,
            device,
            config,
            channel,
            producer,
            failed.clone(),
            overflow.clone(),
            master.clone()
        )?;
        stream.play()?;
        Ok(Self {
            stream: Some(stream),
            samples,
            failed,
            overflow,
            watchdog: Watchdog::new(master.input_frames.load(Ordering::Relaxed)),
            master,
            take,
            clip,
        })
    }

    pub fn drain(&mut self) -> Result<()> {
        if let Some(message) = self.failed.message() {
            return Err(format!("Audio input: {message}").into());
        }
        if self.overflow.load(Ordering::Acquire) {
            return Err("Recording stopped because the disk worker fell behind audio input".into());
        }
        if self.stream.is_some()
            && self
                .watchdog
                .stalled(self.master.input_frames.load(Ordering::Relaxed))
        {
            return Err("Audio input stopped delivering frames".into());
        }
        let writer = self.take.writer.as_mut().expect("open take");
        let pending = self.samples.slots();
        const MAX_WAV_FRAMES: usize = (u32::MAX as usize - 128) / 4;
        if pending > MAX_WAV_FRAMES.saturating_sub(writer.len() as usize) {
            return Err("Recording exceeded the WAV file size limit".into());
        }
        if pending > 0 {
            let chunk = self
                .samples
                .read_chunk(pending)
                .expect("reserved input samples");
            let (first, second) = chunk.as_slices();
            for &sample in first.iter().chain(second) {
                writer.write_sample(sample)?;
            }
            chunk.commit_all();
        }
        Ok(())
    }

    pub fn finish(mut self) -> Result<AudioClip> {
        drop(self.stream.take());
        self.drain()?;
        self.take.publish()?;
        Ok(self.clip)
    }
}

fn input<T: SizedSample>(
    device: &cpal::Device,
    config: cpal::StreamConfig,
    channel: u16,
    mut producer: Producer<f32>,
    failed: Arc<StreamFault>,
    overflow: Arc<AtomicBool>,
    master: Arc<Master>,
) -> Result<cpal::Stream>
where
    f32: FromSample<T>,
{
    let channels = usize::from(config.channels);
    let channel = usize::from(channel - 1);
    let input_master = master.clone();
    Ok(device.build_input_stream(
        config,
        move |data: &[T], _| {
            capture(
                data,
                channels,
                channel,
                &mut producer,
                &overflow,
                &input_master,
            )
        },
        move |error| failed.report(error.kind(), &master),
        INIT_TIMEOUT,
    )?)
}

pub(super) fn capture<T: Copy + Sample>(
    data: &[T],
    channels: usize,
    channel: usize,
    producer: &mut Producer<f32>,
    overflow: &AtomicBool,
    master: &Master,
) where
    f32: FromSample<T>,
{
    if overflow.load(Ordering::Relaxed) {
        return;
    }
    let frames = data.len() / channels;
    let available = producer.slots().min(frames);
    if available > 0 {
        let chunk = producer
            .write_chunk_uninit(available)
            .expect("reserved input buffer space");
        chunk.fill_from_iter(
            data.chunks_exact(channels)
                .map(|frame| frame[channel].to_sample::<f32>()),
        );
        master
            .input_frames
            .fetch_add(available as u64, Ordering::Relaxed);
    }
    if available < frames {
        master.input_overruns.fetch_add(1, Ordering::Relaxed);
        overflow.store(true, Ordering::Release);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    #[test]
    fn captures_the_selected_channel_and_publishes_a_valid_wav() {
        let (mut producer, mut samples) = RingBuffer::new(3);
        let overflow = AtomicBool::new(false);
        let master = Master::default();
        capture(
            &[0.0, 0.25, 0.0, -0.5],
            2,
            1,
            &mut producer,
            &overflow,
            &master,
        );
        assert!(!overflow.load(Ordering::Relaxed));
        let path = std::env::temp_dir().join(format!(
            "loopforge-capture-{}-{}.wav",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let mut take = TakeFile::new(path.clone(), 48_000).unwrap();
        while let Ok(sample) = samples.pop() {
            take.writer.as_mut().unwrap().write_sample(sample).unwrap();
        }
        take.publish().unwrap();
        let decoded = super::super::playback::decode(&path).unwrap();
        fs::remove_file(&path).unwrap();
        assert_eq!(decoded.rate, 48_000);
        assert_eq!(decoded.mono, [0.25, -0.5]);

        capture(&[0.0; 8], 2, 0, &mut producer, &overflow, &master);
        assert!(overflow.load(Ordering::Relaxed));
    }
}
