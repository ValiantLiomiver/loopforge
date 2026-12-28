use super::{AudioSettings, Result};
use cpal::{
    Device, Host, SampleFormat, StreamConfig,
    traits::{DeviceTrait, HostTrait},
};
use serde::Serialize;

#[derive(Clone, Copy)]
pub(super) enum Direction {
    Input,
    Output,
}

#[derive(Serialize, Clone)]
pub struct DeviceInfo {
    pub id: String,
    pub name: String,
    pub channels: u16,
    pub sample_rate: u32,
    pub is_default: bool,
}

#[derive(Serialize, Clone)]
pub struct Devices {
    pub host: String,
    pub inputs: Vec<DeviceInfo>,
    pub outputs: Vec<DeviceInfo>,
}

impl Direction {
    fn default_device(self, host: &Host) -> Option<Device> {
        match self {
            Self::Input => host.default_input_device(),
            Self::Output => host.default_output_device(),
        }
    }

    fn default_format(
        self,
        device: &Device,
    ) -> std::result::Result<cpal::SupportedStreamConfig, cpal::Error> {
        match self {
            Self::Input => device.default_input_config(),
            Self::Output => device.default_output_config(),
        }
    }

    pub(super) fn select(self, host: &Host, id: Option<&str>) -> Result<Device> {
        if let Some(id) = id {
            host.device_by_id(&id.parse()?)
                .ok_or_else(|| format!("Audio device unavailable: {id}").into())
        } else {
            self.default_device(host).ok_or_else(|| match self {
                Self::Input => "No default input device".into(),
                Self::Output => "No default output device".into(),
            })
        }
    }

    pub(super) fn config(
        self,
        device: &Device,
        settings: &AudioSettings,
    ) -> Result<(StreamConfig, SampleFormat)> {
        let default = self.default_format(device)?;
        let rate = settings
            .sample_rate
            .unwrap_or_else(|| default.sample_rate());
        let needs_input_channel =
            matches!(self, Self::Input) && default.channels() < settings.input_channel;
        let supported = if rate != default.sample_rate() || needs_input_channel {
            let ranges: Vec<_> = match self {
                Self::Input => device.supported_input_configs()?.collect(),
                Self::Output => device.supported_output_configs()?.collect(),
            };
            ranges
                .into_iter()
                .filter(|range| {
                    range.min_sample_rate() <= rate
                        && rate <= range.max_sample_rate()
                        && (matches!(self, Self::Output)
                            || range.channels() >= settings.input_channel)
                })
                .min_by_key(|range| {
                    (
                        range.channels() != default.channels(),
                        range.sample_format() != default.sample_format(),
                    )
                })
                .ok_or("The device does not support the requested sample rate and channels")?
                .with_sample_rate(rate)
        } else {
            default
        };
        let mut config = supported.config();
        if config.channels == 0 || config.sample_rate == 0 {
            return Err("The device returned an invalid audio format".into());
        }
        if let Some(frames) = settings.buffer_frames {
            if let cpal::SupportedBufferSize::Range { min, max } = supported.buffer_size()
                && !(*min..=*max).contains(&frames)
            {
                return Err(format!("The device supports buffers of {min}–{max} frames").into());
            }
            config.buffer_size = cpal::BufferSize::Fixed(frames);
        }
        Ok((config, supported.sample_format()))
    }

    fn list(self, host: &Host) -> Result<Vec<DeviceInfo>> {
        let default = self
            .default_device(host)
            .and_then(|device| device.id().ok());
        let devices: Vec<_> = match self {
            Self::Input => host.input_devices()?.collect(),
            Self::Output => host.output_devices()?.collect(),
        };
        Ok(devices
            .into_iter()
            .filter_map(|device| {
                let id = device.id().ok()?;
                let config = self.default_format(&device).ok()?;
                Some(DeviceInfo {
                    is_default: default.as_ref() == Some(&id),
                    id: id.to_string(),
                    name: device.to_string(),
                    channels: config.channels(),
                    sample_rate: config.sample_rate(),
                })
            })
            .collect())
    }
}

pub(super) fn list(host: &Host) -> Result<Devices> {
    Ok(Devices {
        host: host.id().to_string(),
        inputs: Direction::Input.list(host)?,
        outputs: Direction::Output.list(host)?,
    })
}

pub(super) const INIT_TIMEOUT: Option<std::time::Duration> =
    Some(std::time::Duration::from_secs(3));

macro_rules! pcm {
    ($format:expr, $method:ident $(, $arg:expr)* $(,)?) => {
        match $format {
            cpal::SampleFormat::F32 => $method::<f32>($($arg),*),
            cpal::SampleFormat::F64 => $method::<f64>($($arg),*),
            cpal::SampleFormat::I8 => $method::<i8>($($arg),*),
            cpal::SampleFormat::I16 => $method::<i16>($($arg),*),
            cpal::SampleFormat::I24 => $method::<cpal::I24>($($arg),*),
            cpal::SampleFormat::I32 => $method::<i32>($($arg),*),
            cpal::SampleFormat::I64 => $method::<i64>($($arg),*),
            cpal::SampleFormat::U8 => $method::<u8>($($arg),*),
            cpal::SampleFormat::U16 => $method::<u16>($($arg),*),
            cpal::SampleFormat::U24 => $method::<cpal::U24>($($arg),*),
            cpal::SampleFormat::U32 => $method::<u32>($($arg),*),
            cpal::SampleFormat::U64 => $method::<u64>($($arg),*),
            other => Err(format!("Unsupported audio sample format: {other}").into()),
        }
    };
}
pub(super) use pcm;
