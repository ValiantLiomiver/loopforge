use std::{
    io::{BufReader, Read, Write},
    path::Path,
    process::{Child, Command, Stdio},
    sync::mpsc::{self, Receiver, SyncSender},
    time::{Duration, Instant},
};

mod clap;
mod editor;
mod vst3;

use serde::{Deserialize, Serialize};

use super::plugin_registry::{self, Format, Plugin};
use crate::audio::{Result, dsp::Stereo};

pub(crate) const BLOCK: usize = 128;
const MAX_MESSAGE: usize = 4_000_000;
const AUDIO_WAIT: Duration = Duration::from_millis(16);

pub(super) struct Bridge {
    child: Option<Child>,
    requests: SyncSender<Request>,
    responses: Receiver<Result<Vec<u8>>>,
}

// Keep the audio message inline to avoid boxing on every rendered block.
#[allow(clippy::large_enum_variant)]
enum Request {
    Init(Vec<u8>),
    Audio {
        frames: [Stereo; BLOCK],
        len: usize,
        steady: u64,
        changes: Vec<(u32, f64)>,
    },
}

impl Bridge {
    pub(super) fn start(format: Format, mode: &str, path: &Path) -> Result<Self> {
        let mut child = Command::new(std::env::current_exe()?)
            .arg("--fx-plugin-worker")
            .arg(format.name())
            .arg(mode)
            .arg(path)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()?;
        let mut input = child.stdin.take().expect("piped stdin");
        let mut output = BufReader::new(child.stdout.take().expect("piped stdout"));
        let (send, requests) = mpsc::sync_channel(1);
        let (responses, receive) = mpsc::sync_channel(1);
        let scan = mode == "scan";
        let result = std::thread::Builder::new()
            .name("loopforge-plugin-ipc".into())
            .spawn(move || {
                if scan {
                    let _ = responses.send(read_message(&mut output));
                    return;
                }
                let mut input_bytes = Vec::with_capacity(8 + BLOCK * 8);
                for request in requests {
                    let result = match request {
                        Request::Init(bytes) => write_message(&mut input, &bytes),
                        Request::Audio {
                            frames,
                            len,
                            steady,
                            changes,
                        } => {
                            input_bytes.clear();
                            input_bytes.extend(steady.to_le_bytes());
                            input_bytes.extend((changes.len() as u32).to_le_bytes());
                            for (id, value) in changes {
                                input_bytes.extend(id.to_le_bytes());
                                input_bytes.extend(value.to_le_bytes());
                            }
                            for sample in frames[..len].iter().flatten() {
                                input_bytes.extend(sample.to_le_bytes());
                            }
                            write_message(&mut input, &input_bytes)
                        }
                    }
                    .and_then(|()| read_message(&mut output));
                    let failed = result.is_err();
                    if responses.send(result).is_err() || failed {
                        return;
                    }
                }
            });
        if let Err(error) = result {
            let _ = child.kill();
            let _ = child.wait();
            return Err(error.into());
        }
        Ok(Self {
            child: Some(child),
            requests: send,
            responses: receive,
        })
    }

    pub(super) fn response(&mut self, timeout: Duration) -> Result<Vec<u8>> {
        self.responses
            .recv_timeout(timeout)
            .map_err(|error| match error {
                mpsc::RecvTimeoutError::Timeout => "Plugin did not respond before the timeout",
                mpsc::RecvTimeoutError::Disconnected => "Plugin process disconnected",
            })?
    }
}

impl Drop for Bridge {
    fn drop(&mut self) {
        if let Some(mut child) = self.child.take() {
            // Reap failed or slow helpers outside the arrangement worker.
            std::thread::spawn(move || {
                let _ = child.kill();
                let _ = child.wait();
            });
        }
    }
}

#[derive(Serialize, Deserialize)]
struct Init {
    id: String,
    rate: u32,
    state: Vec<u8>,
    parameters: Vec<(u32, f64)>,
}

fn open_instance(config: &Plugin, rate: u32, mode: &str) -> Result<Bridge> {
    let path = plugin_registry::resolve(config)?;
    let bridge = Bridge::start(config.format, mode, &path)?;
    let init = Init {
        id: config.id.clone(),
        rate,
        state: config.state.clone(),
        parameters: config.parameters.iter().map(|p| (p.id, p.value)).collect(),
    };
    bridge
        .requests
        .try_send(Request::Init(serde_json::to_vec(&init)?))?;
    Ok(bridge)
}

pub struct NativeEditor(Bridge);

impl NativeEditor {
    pub fn open(plugin: &Plugin, rate: u32) -> Result<Self> {
        open_instance(plugin, rate, "edit").map(Self)
    }

    pub fn poll(&mut self, plugin: &mut Plugin) -> Option<Result<bool>> {
        match self.0.responses.try_recv() {
            Ok(Ok(bytes)) => Some((|| match serde_json::from_slice::<EditorReply>(&bytes)? {
                EditorReply::Cancelled => Ok(false),
                EditorReply::Failed(error) => Err(error.into()),
                EditorReply::Saved { state, values } => {
                    plugin.state = state;
                    for p in &mut plugin.parameters {
                        if let Some(&(_, value)) = values.iter().find(|&&(id, _)| id == p.id)
                            && (p.min..=p.max).contains(&value)
                        {
                            p.value = value;
                        }
                    }
                    Ok(true)
                }
            })()),
            Ok(Err(error)) => Some(Err(error)),
            Err(mpsc::TryRecvError::Disconnected) => {
                Some(Err("Plugin editor process disconnected".into()))
            }
            Err(mpsc::TryRecvError::Empty) => None,
        }
    }
}

#[derive(Serialize, Deserialize)]
enum EditorReply {
    Cancelled,
    Failed(String),
    Saved {
        state: Vec<u8>,
        values: Vec<(u32, f64)>,
    },
}

pub(super) struct Hosted {
    bridge: Option<Bridge>,
    error: Option<String>,
    name: String,
    steady: u64,
    changes: Vec<(u32, f64)>,
}

impl Hosted {
    pub fn prepare(config: &Plugin, rate: u32, enabled: bool) -> Self {
        let mut hosted = Self {
            bridge: None,
            error: None,
            name: config.name.clone(),
            steady: 0,
            changes: Vec::new(),
        };
        if enabled {
            match Self::spawn(config, rate) {
                Ok(bridge) => {
                    hosted.bridge = Some(bridge);
                    hosted.steady = BLOCK as u64;
                }
                Err(error) => hosted.fail(error.to_string()),
            }
        }
        hosted
    }

    fn spawn(config: &Plugin, rate: u32) -> Result<Bridge> {
        let mut bridge = open_instance(config, rate, "process")?;
        let result = bridge.response(Duration::from_secs(3))?;
        if !result.is_empty() {
            return Err(String::from_utf8_lossy(&result).into_owned().into());
        }
        // Warm the DSP before the instance is eligible for a live chain swap.
        bridge.requests.try_send(Request::Audio {
            frames: [[0.; 2]; BLOCK],
            len: BLOCK,
            steady: 0,
            changes: Vec::new(),
        })?;
        let warm = bridge.response(Duration::from_secs(3))?;
        if warm.len() != BLOCK * 8
            || warm
                .as_chunks::<4>()
                .0
                .iter()
                .any(|sample| !f32::from_le_bytes(*sample).is_finite())
        {
            return Err("Plugin returned invalid audio during preparation".into());
        }
        Ok(bridge)
    }

    pub fn update_parameters(&mut self, changes: Vec<(u32, f64)>) {
        self.changes = changes;
    }

    pub fn process(&mut self, frames: &mut [Stereo], deadline: Instant) {
        let Some(bridge) = &mut self.bridge else {
            return;
        };
        let mut buffer = [[0.; 2]; BLOCK];
        buffer[..frames.len()].copy_from_slice(frames);
        let time_left = deadline
            .saturating_duration_since(Instant::now())
            .min(AUDIO_WAIT);
        let result = if time_left.is_zero() {
            Err("Plugin render deadline exceeded".into())
        } else {
            bridge
                .requests
                .try_send(Request::Audio {
                    frames: buffer,
                    len: frames.len(),
                    steady: self.steady,
                    changes: std::mem::take(&mut self.changes),
                })
                .map_err(|_| "Plugin request queue unavailable")
                .map_err(Into::into)
                .and_then(|()| bridge.response(time_left))
        };
        self.steady += frames.len() as u64;
        match result {
            Ok(bytes) if bytes.len() == frames.len() * 8 => {
                let mut rendered = [[0.; 2]; BLOCK];
                for (value, bytes) in rendered.iter_mut().flatten().zip(bytes.as_chunks::<4>().0) {
                    *value = f32::from_le_bytes(*bytes);
                }
                if rendered.iter().flatten().all(|sample| sample.is_finite()) {
                    frames.copy_from_slice(&rendered[..frames.len()]);
                } else {
                    self.fail("Plugin returned non-finite audio".into());
                }
            }
            Ok(_) => self.fail("Plugin returned an invalid audio block".into()),
            Err(error) => self.fail(error.to_string()),
        }
    }

    fn fail(&mut self, error: String) {
        self.error = Some(format!("{}: {error}", self.name));
        self.bridge = None;
    }

    pub fn error(&self) -> Option<&str> {
        self.error.as_deref()
    }
}

fn read_message(input: &mut impl Read) -> Result<Vec<u8>> {
    let mut size = [0; 4];
    input.read_exact(&mut size)?;
    let size = u32::from_le_bytes(size) as usize;
    if size > MAX_MESSAGE {
        return Err("Plugin message exceeds the size limit".into());
    }
    let mut bytes = vec![0; size];
    input.read_exact(&mut bytes)?;
    Ok(bytes)
}

fn write_message(output: &mut impl Write, bytes: &[u8]) -> Result<()> {
    if bytes.len() > MAX_MESSAGE {
        return Err("Plugin message exceeds the size limit".into());
    }
    output.write_all(&(bytes.len() as u32).to_le_bytes())?;
    output.write_all(bytes)?;
    output.flush()?;
    Ok(())
}

pub fn worker(format: &str, mode: &str, path: &Path) -> Result<()> {
    if mode == "edit" {
        return editor::worker(format, path);
    }
    match format {
        "CLAP" => clap::worker(mode, path),
        "VST3" => vst3::worker(mode, path),
        _ => Err("Unknown plugin format".into()),
    }
}

fn exchange_audio(
    input: &mut impl Read,
    output: &mut impl Write,
    mut process: impl FnMut(&mut [Stereo], u64, &[(u32, f64)]) -> Result<()>,
) -> Result<()> {
    write_message(output, &[])?;
    let mut frame_buffer = [[0.; 2]; BLOCK];
    let mut reply = Vec::with_capacity(BLOCK * 8);
    let mut changes = Vec::new();
    while let Ok(bytes) = read_message(input) {
        if bytes.len() < 12 {
            return Err("Invalid plugin block header".into());
        }
        let count = u32::from_le_bytes(bytes[8..12].try_into()?) as usize;
        if count > 2048 || bytes.len() < 12 + count * 12 {
            return Err("Invalid plugin parameter packet".into());
        }
        let (parameters, data) = bytes[12..].split_at(count * 12);
        if data.is_empty() || data.len() > BLOCK * 8 || data.len() % 8 != 0 {
            return Err("Invalid plugin audio block".into());
        }
        changes.clear();
        for parameter in parameters.as_chunks::<12>().0 {
            changes.push((
                u32::from_le_bytes(parameter[..4].try_into()?),
                f64::from_le_bytes(parameter[4..].try_into()?),
            ));
        }
        let steady = u64::from_le_bytes(bytes[..8].try_into()?);
        let frames = &mut frame_buffer[..data.len() / 8];
        for (sample, bytes) in frames.iter_mut().flatten().zip(data.as_chunks::<4>().0) {
            *sample = f32::from_le_bytes(*bytes);
        }
        process(frames, steady, &changes)?;
        reply.clear();
        for sample in frames.iter().flatten() {
            reply.extend(sample.to_le_bytes());
        }
        write_message(output, &reply)?;
    }
    Ok(())
}
