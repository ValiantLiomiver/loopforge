use std::{
    io::{self, BufReader},
    path::Path,
};

use super::{BLOCK, Init, exchange_audio, read_message, write_message};
use crate::audio::{
    Result,
    effects::plugin_registry::{Format, Plugin, PluginParameter},
};

fn vst3_channels(plugin: &vst3_host::Plugin) -> Result<(usize, usize)> {
    let layout = plugin.audio_bus_layout()?;
    match (layout.inputs.as_slice(), layout.outputs.as_slice()) {
        ([input], [output])
            if input.active
                && output.active
                && matches!(input.channel_count, 1 | 2)
                && matches!(output.channel_count, 1 | 2) =>
        {
            Ok((input.channel_count, output.channel_count))
        }
        _ => Err("Plugin requires unsupported audio buses or channels".into()),
    }
}

pub(super) fn host(rate: u32) -> Result<vst3_host::Vst3Host> {
    Ok(vst3_host::Vst3Host::builder()
        .sample_rate(f64::from(rate))
        .block_size(BLOCK)
        .build()?)
}

fn vst3_scan(path: &Path) -> Result<Vec<Plugin>> {
    let factory = vst3_host::list_plugin_classes(path)?;
    let mut host = host(48_000)?;
    let mut found = Vec::new();
    for class in factory
        .classes
        .into_iter()
        .filter(|class| class.category == "Audio Module Class")
        .take(128)
    {
        let category = class
            .sub_categories
            .iter()
            .find_map(|category| match category.as_str() {
                "Instrument" => Some("Instrument"),
                "EQ" | "Filter" => Some("EQ"),
                "Dynamics" => Some("Dynamics"),
                "Modulation" => Some("Modulation"),
                "Delay" | "Reverb" => Some("Time-based"),
                "Tools" => Some("Utility"),
                _ => None,
            })
            .unwrap_or("External");
        let mut listing = Plugin {
            id: class.class_id,
            name: class.name,
            format: Format::Vst3,
            category: category.into(),
            vendor: if class.vendor.is_empty() {
                factory.factory.vendor.clone()
            } else {
                class.vendor
            },
            path: path.into(),
            parameters: Vec::new(),
            state: Vec::new(),
            unavailable: None,
        };
        let inspected = (|| {
            if category == "Instrument" {
                return Err("Instrument plugins cannot be used as insert effects".into());
            }
            let plugin = host.load_plugin_class(path, &listing.id)?;
            vst3_channels(&plugin)?;
            listing.parameters = plugin
                .get_parameters()
                .unwrap_or_default()
                .into_iter()
                .filter(|p| {
                    !p.is_read_only
                        && (0.0..=1.0).contains(&p.default)
                        && (0.0..=1.0).contains(&p.value)
                })
                .take(2048)
                .map(|p| PluginParameter {
                    id: p.id,
                    name: p.name,
                    min: 0.,
                    max: 1.,
                    default: p.default,
                    value: p.value,
                    stepped: false,
                })
                .collect();
            if let Ok(state) = plugin.save_state()
                && state.len() <= 512_000
            {
                listing.state = state;
            }
            Ok::<_, Box<dyn std::error::Error + Send + Sync>>(())
        })();
        listing.unavailable = inspected.err().map(|error| error.to_string());
        found.push(listing);
    }
    Ok(found)
}

pub(super) fn worker(mode: &str, path: &Path) -> Result<()> {
    let mut output = io::stdout().lock();
    if mode == "scan" {
        return write_message(&mut output, &serde_json::to_vec(&vst3_scan(path)?)?);
    }
    if mode != "process" {
        return Err("Unknown VST3 worker mode".into());
    }
    let mut input = BufReader::new(io::stdin().lock());
    let config: Init = serde_json::from_slice(&read_message(&mut input)?)?;
    let initialized = (|| {
        let mut host = host(config.rate)?;
        let mut plugin = host.load_plugin_class(path, &config.id)?;
        if !config.state.is_empty() {
            plugin.load_state(&config.state)?;
        }
        let mut buffers = vst3_channels(&plugin).map(|(inputs, outputs)| {
            vst3_host::AudioBuffers::new(inputs, outputs, BLOCK, f64::from(config.rate))
        })?;
        for (id, value) in config.parameters {
            plugin.set_parameter(id, value)?;
        }
        buffers.clear();
        plugin.start_processing()?;
        Ok::<_, Box<dyn std::error::Error + Send + Sync>>((host, plugin, buffers))
    })();
    let (_host, mut plugin, mut buffers) = match initialized {
        Ok(result) => result,
        Err(error) => return write_message(&mut output, error.to_string().as_bytes()),
    };
    exchange_audio(&mut input, &mut output, |frames, _, changes| {
        for &(id, value) in changes {
            plugin.set_parameter(id, value)?;
        }
        buffers.block_size = frames.len();
        buffers.clear();
        let inputs = buffers.input_channels();
        for (i, &[left, right]) in frames.iter().enumerate() {
            buffers.inputs[0][i] = if inputs == 1 {
                (left + right) * 0.5
            } else {
                left
            };
            if inputs == 2 {
                buffers.inputs[1][i] = right;
            }
        }
        plugin.process_audio(&mut buffers)?;
        let right = buffers.output_channels() - 1;
        for (i, frame) in frames.iter_mut().enumerate() {
            *frame = [buffers.outputs[0][i], buffers.outputs[right][i]];
        }
        Ok(())
    })?;
    plugin.stop_processing()?;
    Ok(())
}
