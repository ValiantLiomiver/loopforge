use std::{
    fs::{File, OpenOptions},
    io::{self, Read, Write},
    path::Path,
};

use serde::{Deserialize, Serialize};

use super::{Effect, EffectChain, EffectInstance, Native};

#[derive(Serialize, Deserialize)]
#[serde(tag = "scope", content = "settings", rename_all = "snake_case")]
pub enum Preset {
    Effect(EffectInstance),
    Chain(EffectChain),
}

impl Preset {
    pub fn read(path: &Path) -> io::Result<Self> {
        let mut bytes = Vec::new();
        File::open(path)?.take(4_000_001).read_to_end(&mut bytes)?;
        if bytes.len() > 4_000_000 {
            return Err(io::Error::other("FX preset exceeds the file size limit"));
        }
        let preset: Self = serde_json::from_slice(&bytes)?;
        preset.validate()?;
        Ok(preset)
    }

    pub fn write(&self, path: &Path) -> io::Result<()> {
        self.validate()?;
        let bytes = serde_json::to_vec_pretty(self)?;
        if bytes.len() > 4_000_000 {
            return Err(io::Error::other("FX preset exceeds the file size limit"));
        }
        OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(path)?
            .write_all(&bytes)
    }

    fn validate(&self) -> io::Result<()> {
        match self {
            Self::Chain(chain) => chain.validate(),
            Self::Effect(effect) => EffectChain {
                effects: vec![effect.clone()],
                ..EffectChain::default()
            }
            .validate(),
        }
        .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))
    }
}

pub const FACTORY_PRESETS: [&str; 10] = [
    "Vocal Clean",
    "Vocal Presence",
    "Warm Vocal",
    "Drum Punch",
    "Drum Room",
    "Bass Tight",
    "Guitar Clean",
    "Guitar Wide",
    "Ambient Space",
    "Master Gentle Limiter",
];

pub fn factory_preset(name: &str) -> Option<EffectChain> {
    let tune = |kind: Native, overrides: &[(usize, f32)]| {
        let mut values = kind.defaults();
        for &(index, value) in overrides {
            values[index] = value;
        }
        Effect::Native { kind, values }
    };
    let eq = |frequency, gain| {
        let mut fx = Effect::eq();
        if let Effect::Eq { bands } = &mut fx {
            bands[0].frequency_hz = frequency;
            bands[0].gain_db = gain;
        }
        fx
    };
    use Native::*;
    let effects = match name {
        "Vocal Clean" => vec![tune(HighPass, &[(0, 95.)]), tune(Compressor, &[(3, 2.5)])],
        "Vocal Presence" => vec![
            tune(HighPass, &[]),
            eq(3300., 2.5),
            tune(Compressor, &[(3, 2.)]),
        ],
        "Warm Vocal" => vec![eq(220., 2.), tune(Compressor, &[(0, -21.), (3, 2.)])],
        "Drum Punch" => vec![tune(Compressor, &[(1, 65.), (2, 25.)]), tune(Limiter, &[])],
        "Drum Room" => vec![tune(Reverb, &[(0, 0.65), (2, 0.19)])],
        "Bass Tight" => vec![
            tune(HighPass, &[(0, 38.)]),
            tune(Compressor, &[(0, -22.), (3, 5.)]),
        ],
        "Guitar Clean" => vec![tune(HighPass, &[(0, 90.)]), eq(2300., 1.5)],
        "Guitar Wide" => vec![tune(Chorus, &[(2, 0.22)]), tune(StereoWidth, &[(0, 1.4)])],
        "Ambient Space" => vec![
            tune(StereoDelay, &[(0, 360.), (3, 540.)]),
            tune(Reverb, &[(0, 4.1), (2, 0.48)]),
        ],
        "Master Gentle Limiter" => vec![tune(Limiter, &[(0, -0.8), (1, 150.)])],
        _ => return None,
    };
    Some(EffectChain {
        effects: effects.into_iter().map(EffectInstance::new).collect(),
        preset: Some(name.into()),
        ..EffectChain::default()
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn factory_presets_validate_and_round_trip() {
        for name in FACTORY_PRESETS {
            let chain = factory_preset(name).unwrap();
            let preset = Preset::Chain(chain.clone());
            let bytes = serde_json::to_vec(&preset).unwrap();
            let restored: Preset = serde_json::from_slice(&bytes).unwrap();
            restored.validate().unwrap();
            assert!(matches!(restored, Preset::Chain(settings) if settings == chain));
        }
    }
}
