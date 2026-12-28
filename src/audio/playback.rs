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
    pub rate: u32,
}

impl Decoded {
    pub fn at_phase(&self, phase: u64, output_rate: u32) -> f32 {
        let denominator = u64::from(output_rate);
        let index = (phase / denominator) as usize;
        let Some(&first) = self.mono.get(index) else {
            return 0.0;
        };
        let next = self.mono.get(index + 1).copied().unwrap_or(first);
        let fraction = (phase % denominator) as f32 / output_rate as f32;
        first + (next - first) * fraction
    }
}

pub(super) fn decode(path: &Path) -> Result<Decoded> {
    let mut mono = Vec::new();
    let rate = read_mono(path, |sample| {
        if mono.len() == MAX_SAMPLES {
            return Err("This take exceeds the preview buffer limit".into());
        }
        mono.push(sample);
        Ok(())
    })?;
    Ok(Decoded { mono, rate })
}

pub(super) fn read_mono(path: &Path, mut on_sample: impl FnMut(f32) -> Result<()>) -> Result<u32> {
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
        if spec.rate != rate || channels == 0 {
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
            let value = frame.iter().map(|value| f64::from(*value)).sum::<f64>() / channels as f64;
            let sample = if value.is_finite() {
                value.clamp(-1.0, 1.0) as f32
            } else {
                0.0
            };
            on_sample(sample)?;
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
    ) -> usize {
        let mut written = 0;
        for frame in data.chunks_mut(channels) {
            let value = if self.done() {
                0.0
            } else {
                let value = self.audio.at_phase(self.phase, self.output_rate);
                self.phase += u64::from(self.audio.rate);
                written += 1;
                value
            };
            frame.fill(T::from_sample(value.clamp(-1.0, 1.0 - f32::EPSILON)));
        }
        written
    }
}

pub(super) struct Playback {
    _stream: cpal::Stream,
    finished: Arc<AtomicBool>,
    failed: Arc<AtomicBool>,
}

impl Playback {
    pub fn start(
        device: &cpal::Device,
        config: cpal::StreamConfig,
        format: cpal::SampleFormat,
        audio: Decoded,
    ) -> Result<Self> {
        let finished = Arc::new(AtomicBool::new(false));
        let failed = Arc::new(AtomicBool::new(false));
        let stream = pcm!(
            format,
            output,
            device,
            config,
            audio,
            finished.clone(),
            failed.clone()
        )?;
        stream.play()?;
        Ok(Self {
            _stream: stream,
            finished,
            failed,
        })
    }

    pub fn complete(&self) -> Result<bool> {
        if self.failed.load(Ordering::Acquire) {
            return Err("Audio output stream failed or disconnected".into());
        }
        Ok(self.finished.load(Ordering::Acquire))
    }
}

fn output<T: SizedSample + FromSample<f32>>(
    device: &cpal::Device,
    config: cpal::StreamConfig,
    audio: Decoded,
    finished: Arc<AtomicBool>,
    failed: Arc<AtomicBool>,
) -> Result<cpal::Stream> {
    let channels = usize::from(config.channels);
    let sample_rate = config.sample_rate;
    let mut cursor = Cursor {
        audio,
        phase: 0,
        output_rate: sample_rate,
    };
    let mut end_at = None;
    Ok(device.build_output_stream(
        config,
        move |data: &mut [T], info| {
            let written = cursor.render(data, channels);
            let timestamps = info.timestamp();
            if end_at.is_none() && cursor.done() {
                let nanos = (written as u64 * 1_000_000_000).div_ceil(u64::from(sample_rate));
                end_at = timestamps.playback.checked_add(Duration::from_nanos(nanos));
            }
            if end_at.is_some_and(|end| timestamps.callback >= end) {
                finished.store(true, Ordering::Release);
            }
        },
        move |_| failed.store(true, Ordering::Release),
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
                mono: vec![0.0, 0.5],
                rate: 24_000,
            },
            phase: 0,
            output_rate: 48_000,
        };
        let mut first = [0.0f32; 2];
        let mut rest = [9.0f32; 8];
        assert_eq!(cursor.render(&mut first, 2), 1);
        assert_eq!(cursor.render(&mut rest, 2), 3);
        assert_eq!(first, [0.0, 0.0]);
        assert_eq!(rest, [0.25, 0.25, 0.5, 0.5, 0.5, 0.5, 0.0, 0.0]);
        assert!(cursor.done());
    }
}
