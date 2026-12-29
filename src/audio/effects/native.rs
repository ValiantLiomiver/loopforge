use serde::{Deserialize, Serialize};
use std::f32::consts::TAU;

use super::Biquad;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Native {
    Compressor,
    Limiter,
    Gate,
    Expander,
    Chorus,
    Flanger,
    Phaser,
    Delay,
    StereoDelay,
    Reverb,
    Pan,
    StereoWidth,
    HighPass,
    LowPass,
}

pub type Parameter = (&'static str, f32, f32, f32);

impl Native {
    pub const ALL: [Self; 14] = [
        Self::Compressor,
        Self::Limiter,
        Self::Gate,
        Self::Expander,
        Self::Chorus,
        Self::Flanger,
        Self::Phaser,
        Self::Delay,
        Self::StereoDelay,
        Self::Reverb,
        Self::Pan,
        Self::StereoWidth,
        Self::HighPass,
        Self::LowPass,
    ];

    pub fn name(self) -> &'static str {
        match self {
            Self::Compressor => "Compressor",
            Self::Limiter => "Limiter",
            Self::Gate => "Gate",
            Self::Expander => "Expander",
            Self::Chorus => "Chorus",
            Self::Flanger => "Flanger",
            Self::Phaser => "Phaser",
            Self::Delay => "Delay",
            Self::StereoDelay => "Stereo Delay",
            Self::Reverb => "Reverb",
            Self::Pan => "Pan",
            Self::StereoWidth => "Stereo Width",
            Self::HighPass => "High-pass Filter",
            Self::LowPass => "Low-pass Filter",
        }
    }

    pub fn category(self) -> &'static str {
        match self {
            Self::Compressor | Self::Limiter | Self::Gate | Self::Expander => "Dynamics",
            Self::Chorus | Self::Flanger | Self::Phaser => "Modulation",
            Self::Delay | Self::StereoDelay | Self::Reverb => "Time-based",
            _ => "Utility",
        }
    }

    pub fn parameters(self) -> &'static [Parameter] {
        const MIX: Parameter = ("Mix", 0.0, 1.0, 0.3);
        const ATTACK: Parameter = ("Attack (ms)", 0.1, 150.0, 10.0);
        const RELEASE: Parameter = ("Release (ms)", 5.0, 1000.0, 100.0);
        const FEEDBACK: Parameter = ("Feedback", 0.0, 0.9, 0.35);
        const Q: Parameter = ("Q", 0.1, 10.0, 0.707);
        match self {
            Self::Compressor => &[
                ("Threshold (dB)", -60., 0., -18.),
                RELEASE,
                ATTACK,
                ("Ratio", 1., 20., 4.),
            ],
            Self::Limiter => &[("Ceiling (dB)", -24., 0., -1.), RELEASE],
            Self::Gate => &[("Threshold (dB)", -90., 0., -45.), RELEASE, ATTACK],
            Self::Expander => &[
                ("Threshold (dB)", -90., 0., -36.),
                RELEASE,
                ATTACK,
                ("Ratio", 1., 10., 2.),
            ],
            Self::Chorus | Self::Flanger | Self::Phaser => &[
                ("Rate (Hz)", 0.05, 8., 0.4),
                ("Depth", 0., 1., 0.65),
                MIX,
                FEEDBACK,
            ],
            Self::Delay => &[("Time (ms)", 1., 2000., 300.), FEEDBACK, MIX],
            Self::StereoDelay => &[
                ("Left (ms)", 1., 2000., 260.),
                FEEDBACK,
                MIX,
                ("Right (ms)", 1., 2000., 390.),
            ],
            Self::Reverb => &[
                ("Decay (s)", 0.1, 8., 1.6),
                ("Damping", 0., 0.95, 0.35),
                MIX,
            ],
            Self::Pan => &[("Balance", -1., 1., 0.)],
            Self::StereoWidth => &[("Width", 0., 2., 1.)],
            Self::HighPass => &[("Frequency (Hz)", 10., 24_000., 80.), Q],
            Self::LowPass => &[("Frequency (Hz)", 10., 24_000., 8000.), Q],
        }
    }

    pub fn defaults(self) -> [f32; 4] {
        std::array::from_fn(|i| self.parameters().get(i).map_or(0.0, |p| p.3))
    }
}

pub(super) enum Processor {
    Scale([f32; 2]),
    Width(f32),
    Filter(Biquad),
    Dynamics {
        kind: Native,
        threshold: f32,
        ratio: f32,
        attack: f32,
        release: f32,
        gain: f32,
    },
    Echo {
        line: DelayLine,
        offsets: [f32; 2],
        increment: f32,
        depth: f32,
        phase: f32,
        feedback: f32,
        mix: f32,
    },
    Phaser {
        memory: [[f32; 2]; 4],
        last: [f32; 2],
        phase: f32,
        increment: f32,
        depth: f32,
        feedback: f32,
        mix: f32,
        rate: f32,
    },
    Reverb {
        lines: [DelayLine; 4],
        feedback: [f32; 4],
        damped: [[f32; 2]; 4],
        damping: f32,
        mix: f32,
    },
}

pub(super) struct DelayLine {
    buffer: Vec<[f32; 2]>,
    cursor: usize,
}

impl DelayLine {
    fn new(max_delay: f32) -> Self {
        Self {
            buffer: vec![[0.; 2]; max_delay.ceil() as usize + 2],
            cursor: 0,
        }
    }

    fn tap(&self, channel: usize, delay: f32) -> f32 {
        let index = delay as usize;
        let fraction = delay.fract();
        let size = self.buffer.len();
        let near = (self.cursor + size - index) % size;
        let far = (near + size - 1) % size;
        self.buffer[near][channel] * (1. - fraction) + self.buffer[far][channel] * fraction
    }

    fn push(&mut self, frame: [f32; 2]) {
        self.buffer[self.cursor] = frame;
        self.cursor = (self.cursor + 1) % self.buffer.len();
    }
}

impl Processor {
    pub fn new(kind: Native, [a, b, c, d]: [f32; 4], rate: u32) -> Self {
        let rate = rate as f32;
        let frames = |ms: f32| (rate * ms / 1000.).max(1.);
        let smooth = |ms: f32| (-1000. / (rate * ms)).exp();
        match kind {
            Native::Pan => Self::Scale([1. - a.max(0.), 1. + a.min(0.)]),
            Native::StereoWidth => Self::Width(a),
            Native::LowPass | Native::HighPass => {
                Self::Filter(Biquad::pass(a, b, rate, kind == Native::HighPass))
            }
            Native::Compressor | Native::Limiter | Native::Gate | Native::Expander => {
                Self::Dynamics {
                    kind,
                    threshold: 10_f32.powf(a / 20.),
                    ratio: d,
                    attack: smooth(c.max(0.1)),
                    release: smooth(b),
                    gain: 1.,
                }
            }
            Native::Delay | Native::StereoDelay => {
                let offsets = [frames(a), frames(if kind == Native::Delay { a } else { d })];
                Self::Echo {
                    line: DelayLine::new(offsets[0].max(offsets[1])),
                    offsets,
                    increment: 0.,
                    depth: 0.,
                    phase: 0.,
                    feedback: b,
                    mix: c,
                }
            }
            Native::Chorus | Native::Flanger => {
                let (base, span) = if kind == Native::Chorus {
                    (19., 7.)
                } else {
                    (3., 2.5)
                };
                Self::Echo {
                    line: DelayLine::new(frames(base + span)),
                    offsets: [frames(base); 2],
                    increment: a / rate,
                    depth: frames(span) * b,
                    phase: 0.,
                    feedback: d,
                    mix: c,
                }
            }
            Native::Phaser => Self::Phaser {
                memory: [[0.; 2]; 4],
                last: [0.; 2],
                phase: 0.,
                increment: a / rate,
                depth: b,
                feedback: d,
                mix: c,
                rate,
            },
            Native::Reverb => {
                let delays = [29.7, 37.1, 41.1, 43.7];
                Self::Reverb {
                    lines: delays.map(|delay| DelayLine::new(frames(delay))),
                    feedback: delays.map(|delay| 0.001_f32.powf(delay / (1000. * a))),
                    damped: [[0.; 2]; 4],
                    damping: b,
                    mix: c,
                }
            }
        }
    }

    pub fn process(&mut self, input: [f32; 2]) -> [f32; 2] {
        let blend = |wet: [f32; 2], mix: f32| {
            std::array::from_fn(|ch| input[ch] + (wet[ch] - input[ch]) * mix)
        };
        match self {
            Self::Scale([left, right]) => [input[0] * *left, input[1] * *right],
            Self::Width(width) => {
                let mid = (input[0] + input[1]) * 0.5;
                let side = (input[0] - input[1]) * 0.5 * *width;
                [mid + side, mid - side]
            }
            Self::Filter(filter) => filter.process(input),
            Self::Dynamics {
                kind,
                threshold,
                ratio,
                attack,
                release,
                gain,
            } => {
                let peak = input[0].abs().max(input[1].abs());
                let target = match kind {
                    Native::Limiter if peak > *threshold => *threshold / peak,
                    Native::Compressor if peak > *threshold => {
                        (*threshold / peak).powf(1. - 1. / *ratio)
                    }
                    Native::Gate if peak < *threshold => 0.,
                    Native::Expander if peak < *threshold => (peak / *threshold).powf(*ratio - 1.),
                    _ => 1.,
                };
                let coeff = if target < *gain {
                    if *kind == Native::Limiter {
                        0.
                    } else {
                        *attack
                    }
                } else {
                    *release
                };
                *gain = target + (*gain - target) * coeff;
                input.map(|sample| sample * *gain)
            }
            Self::Echo {
                line,
                offsets,
                increment,
                depth,
                phase,
                feedback,
                mix,
            } => {
                let modulation = (TAU * *phase).sin() * *depth;
                *phase = (*phase + *increment).fract();
                let wet = [
                    line.tap(0, (offsets[0] + modulation).max(1.)),
                    line.tap(1, (offsets[1] - modulation).max(1.)),
                ];
                line.push(std::array::from_fn(|ch| input[ch] + wet[ch] * *feedback));
                blend(wet, *mix)
            }
            Self::Phaser {
                memory,
                last,
                phase,
                increment,
                depth,
                feedback,
                mix,
                rate,
            } => {
                let sweep = (TAU * *phase).sin() * *depth;
                *phase = (*phase + *increment).fract();
                let wet = std::array::from_fn(|ch| {
                    let frequency = 850. + 730. * if ch == 0 { sweep } else { -sweep };
                    let w = (TAU * 0.5 * frequency / *rate).tan();
                    let coeff = (w - 1.) / (w + 1.);
                    let mut sample = input[ch] + last[ch] * *feedback * 0.75;
                    for stage in memory.iter_mut() {
                        let out = coeff * sample + stage[ch];
                        stage[ch] = sample - coeff * out;
                        sample = out;
                    }
                    sample
                });
                *last = wet;
                blend(wet, *mix)
            }
            Self::Reverb {
                lines,
                feedback,
                damped,
                damping,
                mix,
            } => {
                let mut wet = [0.; 2];
                for (i, line) in lines.iter_mut().enumerate() {
                    let delay = (line.buffer.len() - 2) as f32;
                    let tap = [
                        line.tap(0, delay),
                        line.tap(1, (delay - 17. - i as f32).max(1.)),
                    ];
                    for ch in 0..2 {
                        damped[i][ch] = tap[ch] + (damped[i][ch] - tap[ch]) * *damping;
                        wet[ch] += tap[ch] * 0.25;
                    }
                    line.push(std::array::from_fn(|ch| {
                        input[ch] + feedback[i] * damped[i][ch ^ 1]
                    }));
                }
                blend(wet, *mix)
            }
        }
    }
}
