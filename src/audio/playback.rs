use super::dsp::{Master, OutputStage, StreamFault, Watchdog};
use super::{
    Result,
    device::{INIT_TIMEOUT, pcm},
};
use cpal::{
    FromSample, SizedSample,
    traits::{DeviceTrait, StreamTrait},
};
use std::{
    fs::File,
    io::ErrorKind,
    path::Path,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};
use symphonia::core::{
    audio::SampleBuffer, codecs::DecoderOptions, errors::Error, formats::FormatOptions,
    io::MediaSourceStream, meta::MetadataOptions, probe::Hint,
};

const MAX_SAMPLES: usize = 32_000_000;

pub(super) struct Decoded {
    pub mono: Vec<f32>,
    pub right: Option<Vec<f32>>,
    pub rate: u32,
}

impl Decoded {
    pub fn at_phase(&self, phase: u64, output_rate: u32) -> f32 {
        Self::interpolate(&self.mono, phase, output_rate)
    }

    pub fn stereo_at_phase(&self, phase: u64, output_rate: u32) -> [f32; 2] {
        let left = self.at_phase(phase, output_rate);
        [
            left,
            self.right
                .as_ref()
                .map_or(left, |right| Self::interpolate(right, phase, output_rate)),
        ]
    }

    fn interpolate(samples: &[f32], phase: u64, output_rate: u32) -> f32 {
        let denominator = u64::from(output_rate);
        let index = (phase / denominator) as usize;
        let Some(&first) = samples.get(index) else {
            return 0.0;
        };
        let next = samples.get(index + 1).copied().unwrap_or(first);
        let fraction = (phase % denominator) as f32 / output_rate as f32;
        first + (next - first) * fraction
    }
}

pub(super) fn decode(path: &Path) -> Result<Decoded> {
    let mut mono = Vec::new();
    let mut right = None;
    let rate = read_frames(path, |frame| {
        if (mono.len() + 1) * if frame.len() == 2 { 2 } else { 1 } > MAX_SAMPLES {
            return Err("This take exceeds the preview buffer limit".into());
        }
        if let [left, right_sample] = *frame {
            mono.push(sanitize(f64::from(left)));
            right
                .get_or_insert_with(Vec::new)
                .push(sanitize(f64::from(right_sample)));
        } else {
            mono.push(mono_sample(frame));
        }
        Ok(())
    })?;
    Ok(Decoded { mono, right, rate })
}

fn sanitize(value: f64) -> f32 {
    if value.is_finite() {
        value.clamp(-1., 1.) as f32
    } else {
        0.
    }
}

fn mono_sample(frame: &[f32]) -> f32 {
    sanitize(frame.iter().map(|value| f64::from(*value)).sum::<f64>() / frame.len() as f64)
}

pub(super) fn read_mono(path: &Path, mut on_sample: impl FnMut(f32) -> Result<()>) -> Result<u32> {
    read_frames(path, |frame| on_sample(mono_sample(frame)))
}

fn read_frames(path: &Path, mut on_frame: impl FnMut(&[f32]) -> Result<()>) -> Result<u32> {
    let source = MediaSourceStream::new(Box::new(File::open(path)?), Default::default());
    let mut hint = Hint::new();
    hint.with_extension("wav");
    let mut format = symphonia::default::get_probe()
        .format(
            &hint,
            source,
            &FormatOptions::default(),
            &MetadataOptions::default(),
        )?
        .format;
    let track = format
        .default_track()
        .ok_or("The WAV contains no audio track")?;
    let id = track.id;
    let rate = track
        .codec_params
        .sample_rate
        .filter(|rate| *rate > 0)
        .ok_or("Missing WAV sample rate")?;
    let mut decoder =
        symphonia::default::get_codecs().make(&track.codec_params, &DecoderOptions::default())?;
    let mut buffer: Option<SampleBuffer<f32>> = None;
    let mut has_samples = false;
    let mut channel_count = None;
    loop {
        let packet = match format.next_packet() {
            Ok(packet) => packet,
            Err(Error::IoError(error)) if error.kind() == ErrorKind::UnexpectedEof => break,
            Err(error) => return Err(error.into()),
        };
        if packet.track_id() != id {
            continue;
        }
        let decoded = decoder.decode(&packet)?;
        let spec = *decoded.spec();
        let channels = spec.channels.count();
        if spec.rate != rate || channels == 0 || *channel_count.get_or_insert(channels) != channels
        {
            return Err("Unsupported WAV audio configuration".into());
        }
        let needed = decoded.capacity() * channels;
        if buffer
            .as_ref()
            .is_none_or(|buffer| buffer.capacity() < needed)
        {
            buffer = Some(SampleBuffer::new(decoded.capacity() as u64, spec));
        }
        let buffer = buffer.as_mut().expect("allocated sample buffer");
        buffer.copy_interleaved_ref(decoded);
        for frame in buffer.samples().chunks_exact(channels) {
            on_frame(frame)?;
            has_samples = true;
        }
    }
    if !has_samples {
        return Err("The WAV contains no audio samples".into());
    }
    Ok(rate)
}

struct Cursor {
    audio: Decoded,
    phase: u64,
    output_rate: u32,
}

impl Cursor {
    fn done(&self) -> bool {
        self.phase / u64::from(self.output_rate) >= self.audio.mono.len() as u64
    }

    fn render<T: SizedSample + FromSample<f32>>(
        &mut self,
        data: &mut [T],
        channels: usize,
        stage: &mut OutputStage,
    ) -> usize {
        stage.begin();
        let mut written = 0;
        for frame in data.chunks_mut(channels) {
            let value = if self.done() {
                [0.0; 2]
            } else {
                let value = self.audio.stereo_at_phase(self.phase, self.output_rate);
                self.phase += u64::from(self.audio.rate);
                written += 1;
                value
            };
            stage.write_stereo(value, frame);
        }
        stage.end();
        written
    }
}

pub(super) struct Playback {
    _stream: cpal::Stream,
    finished: Arc<AtomicBool>,
    failed: Arc<StreamFault>,
    master: Arc<Master>,
    watchdog: Watchdog,
}

impl Playback {
    pub fn start(
        device: &cpal::Device,
        config: cpal::StreamConfig,
        format: cpal::SampleFormat,
        audio: Decoded,
        master: Arc<Master>,
    ) -> Result<Self> {
        let finished = Arc::new(AtomicBool::new(false));
        let failed = Arc::new(StreamFault::default());
        let stream = pcm!(
            format,
            output,
            device,
            config,
            audio,
            finished.clone(),
            failed.clone(),
            master.clone()
        )?;
        stream.play()?;
        Ok(Self {
            _stream: stream,
            finished,
            failed,
            watchdog: Watchdog::new(master.output_frames()),
            master,
        })
    }

    pub fn complete(&mut self) -> Result<bool> {
        if let Some(message) = self.failed.message() {
            return Err(format!("Audio output: {message}").into());
        }
        let finished = self.finished.load(Ordering::Acquire);
        if !finished && self.watchdog.stalled(self.master.output_frames()) {
            return Err("Audio output stopped consuming frames".into());
        }
        Ok(finished)
    }
}

fn output<T: SizedSample + FromSample<f32>>(
    device: &cpal::Device,
    config: cpal::StreamConfig,
    audio: Decoded,
    finished: Arc<AtomicBool>,
    failed: Arc<StreamFault>,
    master: Arc<Master>,
) -> Result<cpal::Stream> {
    let channels = usize::from(config.channels);
    let sample_rate = config.sample_rate;
    let mut cursor = Cursor {
        audio,
        phase: 0,
        output_rate: sample_rate,
    };
    let mut end_at = None;
    let mut stage = OutputStage::new(master.clone(), sample_rate);
    Ok(device.build_output_stream(
        config,
        move |data: &mut [T], info| {
            let written = cursor.render(data, channels, &mut stage);
            let timestamps = info.timestamp();
            if end_at.is_none() && cursor.done() {
                let nanos = (written as u64 * 1_000_000_000).div_ceil(u64::from(sample_rate));
                end_at = timestamps.playback.checked_add(Duration::from_nanos(nanos));
            }
            if end_at.is_some_and(|end| timestamps.callback >= end) {
                finished.store(true, Ordering::Release);
            }
        },
        move |error| failed.report(error.kind(), &master),
        INIT_TIMEOUT,
    )?)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resamples_across_callbacks_and_silences_the_output_tail() {
        let mut cursor = Cursor {
            audio: Decoded {
                right: None,
                mono: vec![0.0, 0.5],
                rate: 24_000,
            },
            phase: 0,
            output_rate: 48_000,
        };
        let mut stage = OutputStage::new(Arc::new(Master::default()), 48_000);
        let mut first = [0.0f32; 2];
        let mut rest = [9.0f32; 8];
        assert_eq!(cursor.render(&mut first, 2, &mut stage), 1);
        assert_eq!(cursor.render(&mut rest, 2, &mut stage), 3);
        assert_eq!(first, [0.0, 0.0]);
        assert_eq!(rest, [0.25, 0.25, 0.5, 0.5, 0.5, 0.5, 0.0, 0.0]);
        assert!(cursor.done());
    }
}
