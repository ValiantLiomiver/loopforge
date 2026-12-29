//! Serializable per-track effect definitions and allocation-free prepared processors.

mod native;
pub mod plugin_host;
pub mod plugin_registry;
pub mod plugin_scanner;
pub mod preset;
pub use native::{Native, Parameter};

use serde::{Deserialize, Serialize};
use std::time::Instant;

pub(crate) use plugin_host::BLOCK;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Effect {
    Gain { db: f32 },
    Eq { bands: [EqBand; 4] },
    Native { kind: Native, values: [f32; 4] },
    Plugin { plugin: plugin_registry::Plugin },
}

impl Effect {
    pub fn name(&self) -> &str {
        match self {
            Self::Gain { .. } => "Gain",
            Self::Eq { .. } => "Parametric EQ",
            Self::Native { kind, .. } => kind.name(),
            Self::Plugin { plugin } => &plugin.name,
        }
    }

    pub fn category(&self) -> &str {
        match self {
            Self::Gain { .. } => "Utility",
            Self::Eq { .. } => "EQ",
            Self::Native { kind, .. } => kind.category(),
            Self::Plugin { plugin } => &plugin.category,
        }
    }

    pub fn native(kind: Native) -> Self {
        Self::Native {
            kind,
            values: kind.defaults(),
        }
    }

    pub fn eq() -> Self {
        Self::Eq {
            bands: [100., 400., 1600., 6400.].map(|frequency_hz| EqBand {
                frequency_hz,
                enabled: true,
                ..EqBand::default()
            }),
        }
    }

    pub fn reset(&mut self) {
        if let Self::Plugin { plugin } = self {
            plugin.reset();
            return;
        }
        *self = match *self {
            Self::Gain { .. } => Self::Gain { db: 0. },
            Self::Eq { .. } => Self::eq(),
            Self::Native { kind, .. } => Self::native(kind),
            Self::Plugin { .. } => unreachable!(),
        };
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct EffectInstance {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preset: Option<String>,
    pub bypassed: bool,
    pub effect: Effect,
}

impl EffectInstance {
    pub fn new(effect: Effect) -> Self {
        Self {
            bypassed: false,
            preset: None,
            effect,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct EqBand {
    pub frequency_hz: f32,
    pub gain_db: f32,
    pub q: f32,
    pub enabled: bool,
}

impl Default for EqBand {
    fn default() -> Self {
        Self {
            frequency_hz: 1000.0,
            gain_db: 0.0,
            q: 0.707,
            enabled: false,
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct EffectChain {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub preset: Option<String>,
    pub bypassed: bool,
    pub effects: Vec<EffectInstance>,
}

pub(crate) type PluginChanges = Vec<(usize, Vec<(u32, f64)>)>;

impl EffectChain {
    pub const MAX_EFFECTS: usize = 16;

    /// Validates project-supplied values before an effect can be prepared.
    pub fn validate(&self) -> Result<(), &'static str> {
        if self.effects.len() > Self::MAX_EFFECTS {
            return Err("Too many effects on one track");
        }
        for instance in &self.effects {
            let effect = &instance.effect;
            match effect {
                Effect::Gain { db } if !db.is_finite() || !(-60.0..=24.0).contains(db) => {
                    return Err("Effect gain is out of range");
                }
                Effect::Eq { bands } => {
                    for band in bands {
                        if !band.frequency_hz.is_finite()
                            || !(10.0..=24_000.0).contains(&band.frequency_hz)
                            || !band.gain_db.is_finite()
                            || !(-24.0..=24.0).contains(&band.gain_db)
                            || !band.q.is_finite()
                            || !(0.1..=10.0).contains(&band.q)
                        {
                            return Err("EQ band parameter is out of range");
                        }
                    }
                }
                Effect::Native { kind, values } => {
                    if values.iter().any(|value| !value.is_finite())
                        || kind
                            .parameters()
                            .iter()
                            .zip(values)
                            .any(|(&(_, min, max, _), v)| !(min..=max).contains(v))
                    {
                        return Err("Effect parameter is out of range");
                    }
                }
                Effect::Plugin { plugin } => plugin.validate()?,
                _ => (),
            }
        }
        Ok(())
    }

    pub(crate) fn plugin_changes_from(&self, previous: &Self) -> Option<PluginChanges> {
        if self.bypassed != previous.bypassed || self.effects.len() != previous.effects.len() {
            return None;
        }
        let mut changes = Vec::new();
        for (index, (now, before)) in self.effects.iter().zip(&previous.effects).enumerate() {
            if now.bypassed != before.bypassed {
                return None;
            }
            if now.effect == before.effect {
                continue;
            }
            let (Effect::Plugin { plugin: now }, Effect::Plugin { plugin: before }) =
                (&now.effect, &before.effect)
            else {
                return None;
            };
            if now.id != before.id
                || now.format != before.format
                || now.state != before.state
                || !now
                    .parameters
                    .iter()
                    .map(|p| p.id)
                    .eq(before.parameters.iter().map(|p| p.id))
            {
                return None;
            }
            changes.push((
                index,
                now.parameters.iter().map(|p| (p.id, p.value)).collect(),
            ));
        }
        Some(changes)
    }

    pub fn prepare(&self, sample_rate: u32) -> Result<PreparedChain, &'static str> {
        self.prepare_update(sample_rate, None)
    }

    pub(crate) fn prepare_update(
        &self,
        sample_rate: u32,
        previous: Option<&Self>,
    ) -> Result<PreparedChain, &'static str> {
        self.validate()?;
        if !(8_000..=384_000).contains(&sample_rate) {
            return Err("Invalid effect sample rate");
        }
        let mut used = [false; Self::MAX_EFFECTS];
        let processors = self
            .effects
            .iter()
            .map(|instance| {
                let processor = match &instance.effect {
                    Effect::Gain { db } => PreparedEffect::Gain(10.0_f32.powf(*db / 20.0)),
                    Effect::Eq { bands } => {
                        PreparedEffect::Eq(bands.map(|band| Biquad::peaking(band, sample_rate)))
                    }
                    Effect::Native { kind, values } => {
                        PreparedEffect::Native(native::Processor::new(*kind, *values, sample_rate))
                    }
                    Effect::Plugin { plugin } => {
                        let same = previous.and_then(|chain| {
                            chain
                                .effects
                                .iter()
                                .zip(&used)
                                .position(|(effect, used)| !used && effect == instance)
                        });
                        if let Some(index) = same {
                            used[index] = true;
                            PreparedEffect::Retained {
                                index,
                                parameters: None,
                            }
                        } else {
                            PreparedEffect::Plugin(plugin_host::Hosted::prepare(
                                plugin,
                                sample_rate,
                                !instance.bypassed,
                            ))
                        }
                    }
                };
                (instance.bypassed, processor)
            })
            .collect();
        Ok(PreparedChain {
            bypassed: self.bypassed,
            processors,
        })
    }
}

pub struct PreparedChain {
    bypassed: bool,
    processors: Vec<(bool, PreparedEffect)>,
}

impl PreparedChain {
    #[cfg(test)]
    pub fn process(&mut self, frame: [f32; 2]) -> [f32; 2] {
        let mut frames = [frame];
        self.process_block(&mut frames, Instant::now());
        frames[0]
    }

    pub(crate) fn process_block(&mut self, frames: &mut [[f32; 2]], deadline: Instant) {
        if self.bypassed || frames.is_empty() {
            return;
        }
        for (bypassed, effect) in &mut self.processors {
            if !*bypassed {
                effect.process_block(frames, deadline);
            }
        }
    }

    pub(crate) fn has_plugins(&self) -> bool {
        self.processors.iter().any(|(_, effect)| {
            matches!(
                effect,
                PreparedEffect::Plugin(_) | PreparedEffect::Retained { .. }
            )
        })
    }

    /// Relink retained instances when a queued update is superseded or becomes active.
    pub(crate) fn inherit_plugins(&mut self, source: &mut Self) {
        for (_, effect) in &mut self.processors {
            if let PreparedEffect::Retained { index, parameters } = effect
                && let Some((_, inherited)) = source.processors.get_mut(*index)
            {
                let mut inherited = std::mem::replace(inherited, PreparedEffect::Empty);
                if let Some(parameters) = parameters.take() {
                    inherited.update_parameters(parameters);
                }
                *effect = inherited;
            }
        }
    }

    pub(crate) fn update_plugin_parameters(&mut self, changes: PluginChanges) {
        for (index, values) in changes {
            if let Some((_, effect)) = self.processors.get_mut(index) {
                effect.update_parameters(values);
            }
        }
    }

    pub(crate) fn error(&self) -> Option<&str> {
        self.processors.iter().find_map(|(_, effect)| match effect {
            PreparedEffect::Plugin(hosted) => hosted.error(),
            _ => None,
        })
    }
}

enum PreparedEffect {
    Gain(f32),
    Eq([Biquad; 4]),
    Native(native::Processor),
    Plugin(plugin_host::Hosted),
    Retained {
        index: usize,
        parameters: Option<Vec<(u32, f64)>>,
    },
    Empty,
}

impl PreparedEffect {
    fn update_parameters(&mut self, values: Vec<(u32, f64)>) {
        match self {
            Self::Plugin(hosted) => hosted.update_parameters(values),
            Self::Retained { parameters, .. } => *parameters = Some(values),
            _ => {}
        }
    }
}

trait EffectProcessor {
    fn process_block(&mut self, frames: &mut [[f32; 2]], deadline: Instant);
}

impl EffectProcessor for PreparedEffect {
    fn process_block(&mut self, frames: &mut [[f32; 2]], deadline: Instant) {
        match self {
            Self::Gain(gain) => {
                for sample in frames.iter_mut().flatten() {
                    *sample *= *gain;
                }
            }
            Self::Eq(bands) => {
                for frame in frames {
                    for band in bands.iter_mut() {
                        *frame = band.process(*frame);
                    }
                }
            }
            Self::Native(processor) => {
                for frame in frames {
                    *frame = processor.process(*frame);
                }
            }
            Self::Plugin(hosted) => hosted.process(frames, deadline),
            Self::Empty | Self::Retained { .. } => {}
        }
    }
}

struct Biquad {
    b0: f32,
    b1: f32,
    b2: f32,
    a1: f32,
    a2: f32,
    z1: [f32; 2],
    z2: [f32; 2],
    enabled: bool,
}

impl Biquad {
    fn pass(frequency: f32, q: f32, rate: f32, high_pass: bool) -> Self {
        let w = std::f32::consts::TAU * frequency.min(rate * 0.49) / rate;
        let cos = w.cos();
        let alpha = w.sin() / (2. * q);
        let a0 = 1. + alpha;
        let sign = if high_pass { -1. } else { 1. };
        let b0 = (1. - sign * cos) / (2. * a0);
        Self {
            b0,
            b1: 2. * sign * b0,
            b2: b0,
            a1: -2. * cos / a0,
            a2: (1. - alpha) / a0,
            z1: [0.; 2],
            z2: [0.; 2],
            enabled: true,
        }
    }

    fn peaking(band: EqBand, rate: u32) -> Self {
        let w = std::f32::consts::TAU * band.frequency_hz.min(rate as f32 * 0.49) / rate as f32;
        let alpha = w.sin() / (2.0 * band.q);
        let a = 10.0_f32.powf(band.gain_db / 40.0);
        let a0 = 1.0 + alpha / a;
        Self {
            b0: (1.0 + alpha * a) / a0,
            b1: (-2.0 * w.cos()) / a0,
            b2: (1.0 - alpha * a) / a0,
            a1: (-2.0 * w.cos()) / a0,
            a2: (1.0 - alpha / a) / a0,
            z1: [0.0; 2],
            z2: [0.0; 2],
            enabled: band.enabled,
        }
    }
    fn process(&mut self, input: [f32; 2]) -> [f32; 2] {
        if !self.enabled {
            return input;
        }
        let mut output = [0.0; 2];
        for ch in 0..2 {
            output[ch] = self.b0 * input[ch] + self.z1[ch];
            self.z1[ch] = self.b1 * input[ch] - self.a1 * output[ch] + self.z2[ch];
            self.z2[ch] = self.b2 * input[ch] - self.a2 * output[ch];
        }
        output
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gain_chain_processes_stereo_and_round_trips() {
        let chain = EffectChain {
            preset: None,
            bypassed: false,
            effects: vec![EffectInstance::new(Effect::Gain { db: 6.0 })],
        };
        let mut prepared = chain.prepare(48_000).unwrap();
        let result = prepared.process([0.5, -0.5]);
        assert!(result[0] > 0.99 && result[1] < -0.99);
        assert_eq!(
            serde_json::from_str::<EffectChain>(&serde_json::to_string(&chain).unwrap()).unwrap(),
            chain
        );
    }

    #[test]
    fn rejects_invalid_parameters() {
        let chain = EffectChain {
            preset: None,
            bypassed: false,
            effects: vec![EffectInstance::new(Effect::Gain { db: f32::NAN })],
        };
        assert!(chain.prepare(48_000).is_err());
    }

    #[test]
    fn eq_band_processes_audio_and_instance_bypass_is_respected() {
        let mut bands = [EqBand::default(); 4];
        bands[0] = EqBand {
            frequency_hz: 1_000.0,
            gain_db: 12.0,
            q: 0.707,
            enabled: true,
        };
        let eq = EffectChain {
            preset: None,
            bypassed: false,
            effects: vec![EffectInstance::new(Effect::Eq { bands })],
        };
        let mut processor = eq.prepare(48_000).unwrap();
        assert!(processor.process([1.0, 1.0])[0] > 1.0);

        let bypassed = EffectChain {
            preset: None,
            bypassed: false,
            effects: vec![EffectInstance {
                preset: None,
                bypassed: true,
                effect: Effect::Gain { db: 12.0 },
            }],
        };
        assert_eq!(
            bypassed.prepare(48_000).unwrap().process([0.25, -0.5]),
            [0.25, -0.5]
        );
    }
    #[test]
    fn native_impulses_are_finite_and_limiter_order_changes_the_result() {
        for kind in Native::ALL {
            for rate in [8000, 48000, 192000] {
                let chain = EffectChain {
                    effects: vec![EffectInstance::new(Effect::native(kind))],
                    ..EffectChain::default()
                };
                let mut processor = chain.prepare(rate).unwrap();
                for i in 0..4096 {
                    let input = if i == 0 { [1.0, -0.5] } else { [0.0; 2] };
                    assert!(
                        processor
                            .process(input)
                            .iter()
                            .all(|sample| sample.is_finite()),
                        "{kind:?}"
                    );
                }
            }
        }
        let mut chain = EffectChain {
            effects: vec![
                EffectInstance::new(Effect::Gain { db: 12. }),
                EffectInstance::new(Effect::native(Native::Limiter)),
            ],
            ..EffectChain::default()
        };
        let input = [0.5, -0.25];
        let first = chain.prepare(48_000).unwrap().process(input);
        chain.effects.swap(0, 1);
        let reordered = chain.prepare(48_000).unwrap().process(input);
        assert!(first[0] < 0.9 && reordered[0] > 1.9);
        chain.bypassed = true;
        assert_eq!(chain.prepare(48_000).unwrap().process(input), input);
    }

    #[test]
    fn a_missing_plugin_preserves_parameters_and_state_and_passes_through() {
        let chain = EffectChain {
            effects: vec![EffectInstance::new(Effect::Plugin {
                plugin: plugin_registry::Plugin {
                    id: "org.loopforge.test.missing".into(),
                    name: "Missing".into(),
                    vendor: "Fixture".into(),
                    format: plugin_registry::Format::Clap,
                    category: "Utility".into(),
                    path: "/missing.clap".into(),
                    state: vec![1, 2, 3],
                    unavailable: None,
                    parameters: vec![plugin_registry::PluginParameter {
                        id: 1,
                        name: "Gain".into(),
                        min: 0.,
                        max: 2.,
                        default: 1.,
                        value: 1.5,
                        stepped: false,
                    }],
                },
            })],
            ..EffectChain::default()
        };
        let restored: EffectChain =
            serde_json::from_slice(&serde_json::to_vec(&chain).unwrap()).unwrap();
        assert_eq!(restored, chain);
        let mut prepared = restored.prepare(48_000).unwrap();
        assert!(prepared.error().unwrap().contains("missing"));
        assert_eq!(prepared.process([0.3, -0.5]), [0.3, -0.5]);
    }
    #[test]
    fn retained_plugin_keeps_its_instance_across_superseded_reorders() {
        use plugin_registry::{Format, Plugin};

        let plugin = |id: &str| {
            EffectInstance::new(Effect::Plugin {
                plugin: Plugin {
                    id: id.into(),
                    name: id.into(),
                    vendor: String::new(),
                    category: "Utility".into(),
                    format: Format::Clap,
                    path: "/missing.clap".into(),
                    parameters: Vec::new(),
                    state: Vec::new(),
                    unavailable: None,
                },
            })
        };
        let first = EffectChain {
            effects: vec![
                plugin("org.loopforge.test.a"),
                plugin("org.loopforge.test.b"),
            ],
            ..EffectChain::default()
        };
        let mut current = first.prepare(48_000).unwrap();
        let mut reordered = first.clone();
        reordered.effects.swap(0, 1);
        let mut pending = reordered.prepare_update(48_000, Some(&first)).unwrap();
        assert!(pending.error().is_none());

        let mut newest = reordered.clone();
        newest.effects.remove(0);
        let mut next = newest.prepare_update(48_000, Some(&reordered)).unwrap();
        next.inherit_plugins(&mut pending);
        next.inherit_plugins(&mut current);
        assert!(next.error().unwrap().starts_with("org.loopforge.test.a:"));
        assert!(
            current
                .error()
                .unwrap()
                .starts_with("org.loopforge.test.b:")
        );
    }
}
