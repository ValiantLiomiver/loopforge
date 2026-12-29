use std::{
    io::{self, BufReader, Write},
    path::Path,
    sync::atomic::{AtomicBool, AtomicU64, Ordering},
};

use clack_extensions::{
    audio_ports::{AudioPortInfoBuffer, PluginAudioPorts},
    gui::{GuiSize, HostGui, HostGuiImpl},
    params::{ParamInfoBuffer, ParamInfoFlags, PluginParams},
    state::PluginState,
    thread_check::{HostThreadCheck, HostThreadCheckImpl},
};
use clack_host::{
    events::{Pckn, event_types::ParamValueEvent},
    prelude::*,
};

use super::{BLOCK, Init, exchange_audio, read_message, write_message};
use crate::audio::{
    Result,
    effects::plugin_registry::{Format, Plugin, PluginParameter},
};

thread_local! {
    static CLAP_AUDIO_THREAD: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

fn as_clap_audio<T>(call: impl FnOnce() -> T) -> T {
    CLAP_AUDIO_THREAD.with(|flag| {
        flag.set(true);
        let result = call();
        flag.set(false);
        result
    })
}

pub(super) struct Requests {
    main: std::thread::ThreadId,
    callback: AtomicBool,
    restart: AtomicBool,
    editor_closed: AtomicBool,
    embedded_editor: AtomicBool,
    editor_resize: AtomicU64,
}

impl<'a> SharedHandler<'a> for Requests {
    fn request_restart(&self) {
        self.restart.store(true, Ordering::Release);
    }
    fn request_process(&self) {}
    fn request_callback(&self) {
        self.callback.store(true, Ordering::Release);
    }
}

impl HostThreadCheckImpl for Requests {
    fn is_main_thread(&self) -> bool {
        std::thread::current().id() == self.main
    }

    fn is_audio_thread(&self) -> bool {
        CLAP_AUDIO_THREAD.get()
    }
}

impl HostGuiImpl for Requests {
    fn resize_hints_changed(&self) {}
    fn request_resize(&self, size: GuiSize) -> std::result::Result<(), HostError> {
        if self.embedded_editor.load(Ordering::Acquire)
            && (1..=8192).contains(&size.width)
            && (1..=8192).contains(&size.height)
        {
            self.editor_resize
                .store(size.pack_to_u64(), Ordering::Release);
            return Ok(());
        }
        Err(HostError::Message("Unsupported CLAP editor resize"))
    }
    fn request_show(&self) -> std::result::Result<(), HostError> {
        Err(HostError::Message("Use the editor window"))
    }
    fn request_hide(&self) -> std::result::Result<(), HostError> {
        Err(HostError::Message("Use the editor window"))
    }
    fn closed(&self, _: bool) {
        self.editor_closed.store(true, Ordering::Release);
    }
}

pub(super) struct Host;

impl HostHandlers for Host {
    type Shared<'a> = Requests;
    type MainThread<'a> = ();
    type AudioProcessor<'a> = ();

    fn declare_extensions(builder: &mut HostExtensions<Self>, _: &Self::Shared<'_>) {
        builder.register::<HostThreadCheck>().register::<HostGui>();
    }
}

fn instance(entry: &PluginEntry, id: &std::ffi::CStr) -> Result<PluginInstance<Host>> {
    let info = HostInfo::new("Loopforge", "Loopforge", "", env!("CARGO_PKG_VERSION"))?;
    Ok(PluginInstance::new(
        |_| Requests {
            main: std::thread::current().id(),
            callback: AtomicBool::new(false),
            restart: AtomicBool::new(false),
            editor_closed: AtomicBool::new(false),
            embedded_editor: AtomicBool::new(false),
            editor_resize: AtomicU64::new(0),
        },
        |_| (),
        entry,
        id,
        &info,
    )?)
}

fn channels(plugin: &mut PluginInstance<Host>) -> Result<(usize, usize)> {
    let handle = plugin.plugin_handle();
    let ports = handle
        .get_extension::<PluginAudioPorts>()
        .ok_or("Plugin has no CLAP audio ports")?;
    let side = |input| {
        if ports.count(&handle, input) != 1 {
            return Err("Plugin needs a single input and output bus");
        }
        let mut buffer = AudioPortInfoBuffer::new();
        match ports
            .get(&handle, 0, input, &mut buffer)
            .map(|p| p.channel_count)
        {
            Some(count @ (1 | 2)) => Ok(count as usize),
            _ => Err("Plugin requires unsupported audio channels"),
        }
    };
    Ok((side(true)?, side(false)?))
}

pub(super) fn parameters(plugin: &mut PluginInstance<Host>) -> Vec<PluginParameter> {
    let handle = plugin.plugin_handle();
    let Some(params) = handle.get_extension::<PluginParams>() else {
        return Vec::new();
    };
    let mut buffer = ParamInfoBuffer::new();
    (0..params.count(&handle).min(2048))
        .filter_map(|index| {
            let p = params.get_info(&handle, index, &mut buffer)?;
            if p.flags
                .intersects(ParamInfoFlags::IS_READONLY | ParamInfoFlags::IS_HIDDEN)
                || !p.min_value.is_finite()
                || !p.max_value.is_finite()
                || !(p.min_value..=p.max_value).contains(&p.default_value)
            {
                return None;
            }
            let value = params
                .get_value(&handle, p.id)
                .filter(|value| (p.min_value..=p.max_value).contains(value))
                .unwrap_or(p.default_value);
            Some(PluginParameter {
                id: p.id.get(),
                name: String::from_utf8_lossy(p.name).into(),
                min: p.min_value,
                max: p.max_value,
                default: p.default_value,
                value,
                stepped: p.flags.contains(ParamInfoFlags::IS_STEPPED),
            })
        })
        .collect()
}

fn scan(entry: &PluginEntry, path: &Path) -> Result<Vec<Plugin>> {
    let factory = entry
        .get_plugin_factory()
        .ok_or("CLAP bundle has no plugin factory")?;
    let mut found = Vec::new();
    for descriptor in factory.plugin_descriptors().take(128) {
        let Some(id) = descriptor.id() else { continue };
        let string = |text: Option<&std::ffi::CStr>| {
            text.map_or(String::new(), |text| text.to_string_lossy().into_owned())
        };
        let category = descriptor
            .features()
            .find_map(|feature| match feature.to_str().ok()? {
                "instrument" => Some("Instrument"),
                "equalizer" | "filter" => Some("EQ"),
                "compressor" | "limiter" | "gate" | "expander" => Some("Dynamics"),
                "flanger" | "chorus" | "phaser" => Some("Modulation"),
                "delay" | "reverb" => Some("Time-based"),
                "utility" => Some("Utility"),
                _ => None,
            })
            .unwrap_or("External");
        let mut listing = Plugin {
            id: string(Some(id)),
            name: string(descriptor.name()),
            vendor: string(descriptor.vendor()),
            category: category.into(),
            format: Format::Clap,
            path: path.into(),
            parameters: Vec::new(),
            state: Vec::new(),
            unavailable: None,
        };
        let inspected = (|| {
            let mut plugin = instance(entry, id)?;
            channels(&mut plugin)?;
            listing.parameters = parameters(&mut plugin);
            listing.state = capture_state(&mut plugin).unwrap_or_default();
            Ok::<_, Box<dyn std::error::Error + Send + Sync>>(())
        })();
        listing.unavailable = inspected.err().map(|e| e.to_string());
        found.push(listing);
    }
    Ok(found)
}

pub(super) fn capture_state(plugin: &mut PluginInstance<Host>) -> Result<Vec<u8>> {
    let handle = plugin.plugin_handle();
    let Some(state) = handle.get_extension::<PluginState>() else {
        return Ok(Vec::new());
    };
    let mut bytes = Vec::new();
    let mut writer = |input: &[u8]| {
        if bytes.len() + input.len() > 512_000 {
            return Err(io::Error::other("CLAP state exceeds the size limit"));
        }
        bytes.extend_from_slice(input);
        Ok(input.len())
    };
    state.save(&handle, &mut LimitedWriter(&mut writer))?;
    Ok(bytes)
}

struct LimitedWriter<F>(F);
impl<F: FnMut(&[u8]) -> io::Result<usize>> Write for LimitedWriter<F> {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        (self.0)(bytes)
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

pub(super) fn configure(entry: &PluginEntry, config: &Init) -> Result<PluginInstance<Host>> {
    let id = std::ffi::CString::new(config.id.as_bytes())?;
    let mut plugin = instance(entry, &id)?;
    let available = parameters(&mut plugin);
    let handle = plugin.plugin_handle();
    if !config.state.is_empty() {
        handle
            .get_extension::<PluginState>()
            .ok_or("Plugin no longer supports saved state")?
            .load(&handle, &mut config.state.as_slice())?;
    }
    if let Some(params) = handle.get_extension::<PluginParams>() {
        let mut events = EventBuffer::with_capacity(config.parameters.len());
        for &(id, value) in &config.parameters {
            if let Some(parameter) = available.iter().find(|parameter| parameter.id == id)
                && (parameter.min..=parameter.max).contains(&value)
            {
                events.push(&ParamValueEvent::new(
                    0,
                    ClapId::new(id),
                    Pckn::match_all(),
                    value,
                ));
            }
        }
        let mut inactive = plugin
            .inactive_plugin_handle()
            .ok_or("Expected an inactive CLAP instance")?;
        params.flush(
            &mut inactive,
            &InputEvents::from_buffer(&events),
            &mut OutputEvents::void(),
        );
    }
    Ok(plugin)
}

pub(super) fn worker(mode: &str, path: &Path) -> Result<()> {
    // Third-party code is loaded only inside this disposable helper process.
    let entry = unsafe { PluginEntry::load(path) }?;
    let mut output = io::stdout().lock();
    if mode == "scan" {
        return write_message(&mut output, &serde_json::to_vec(&scan(&entry, path)?)?);
    }
    if mode != "process" {
        return Err("Unknown CLAP worker mode".into());
    }
    let mut input = BufReader::new(io::stdin().lock());
    let config: Init = serde_json::from_slice(&read_message(&mut input)?)?;
    let initialized = (|| {
        let mut plugin = configure(&entry, &config)?;
        let (inputs, outputs) = channels(&mut plugin)?;
        let audio = plugin.activate(
            |_, _| (),
            PluginAudioConfiguration {
                sample_rate: f64::from(config.rate),
                min_frames_count: 1,
                max_frames_count: BLOCK as u32,
            },
        )?;
        Ok::<_, Box<dyn std::error::Error + Send + Sync>>((plugin, audio, inputs, outputs))
    })();
    let (mut plugin, audio, inputs, outputs) = match initialized {
        Ok(result) => result,
        Err(error) => return write_message(&mut output, error.to_string().as_bytes()),
    };
    let mut processor =
        as_clap_audio(|| audio.start_processing()).map_err(|error| error.to_string())?;
    let mut input_ports = AudioPorts::with_capacity(2, 1);
    let mut output_ports = AudioPorts::with_capacity(2, 1);
    let mut planar_in = [[0.; BLOCK]; 2];
    let mut planar_out = [[0.; BLOCK]; 2];
    let mut events = EventBuffer::with_capacity(32);
    exchange_audio(&mut input, &mut output, |frames, steady, changes| {
        if plugin.access_shared_handler(|handler| handler.callback.swap(false, Ordering::AcqRel)) {
            plugin.call_on_main_thread_callback();
        }
        if plugin.access_shared_handler(|handler| handler.restart.load(Ordering::Acquire)) {
            return Err("Plugin requested a restart".into());
        }
        let len = frames.len();
        for (i, &[left, right]) in frames.iter().enumerate() {
            planar_in[0][i] = if inputs == 1 {
                (left + right) * 0.5
            } else {
                left
            };
            planar_in[1][i] = right;
        }
        planar_out.fill([0.; BLOCK]);
        let audio_in = input_ports.with_input_buffers([AudioPortBuffer {
            latency: 0,
            channels: AudioPortBufferType::f32_input_only(
                planar_in[..inputs]
                    .iter_mut()
                    .map(|buffer| InputChannel::variable(&mut buffer[..len])),
            ),
        }]);
        let mut audio_out = output_ports.with_output_buffers([AudioPortBuffer {
            latency: 0,
            channels: AudioPortBufferType::f32_output_only(
                planar_out[..outputs]
                    .iter_mut()
                    .map(|buffer| &mut buffer[..len]),
            ),
        }]);
        events.clear();
        for &(id, value) in changes {
            if let Some(id) = ClapId::from_raw(id) {
                events.push(&ParamValueEvent::new(0, id, Pckn::match_all(), value));
            }
        }
        as_clap_audio(|| {
            processor.process(
                &audio_in,
                &mut audio_out,
                &InputEvents::from_buffer(&events),
                &mut OutputEvents::void(),
                Some(steady),
                None,
            )
        })?;
        for (i, frame) in frames.iter_mut().enumerate() {
            *frame = [planar_out[0][i], planar_out[outputs - 1][i]];
        }
        Ok(())
    })?;
    plugin.deactivate(as_clap_audio(|| processor.stop_processing()));
    Ok(())
}

pub(super) fn set_embedded_editor(plugin: &PluginInstance<Host>) {
    plugin.access_shared_handler(|handler| handler.embedded_editor.store(true, Ordering::Release));
}

pub(super) fn service_editor(plugin: &mut PluginInstance<Host>) -> (bool, Option<GuiSize>) {
    if plugin.access_shared_handler(|handler| handler.callback.swap(false, Ordering::AcqRel)) {
        plugin.call_on_main_thread_callback();
    }
    plugin.access_shared_handler(|handler| {
        let size = handler.editor_resize.swap(0, Ordering::AcqRel);
        (
            handler.editor_closed.load(Ordering::Acquire),
            (size != 0).then(|| GuiSize::unpack_from_u64(size)),
        )
    })
}
