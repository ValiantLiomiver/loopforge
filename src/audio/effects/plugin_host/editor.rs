use std::{io, path::Path, time::Duration};

use clack_extensions::gui::{GuiApiType, GuiConfiguration, GuiSize, PluginGui, Window};
use clack_host::prelude::*;

use super::{EditorReply, Init, clap, read_message, vst3, write_message};
use crate::audio::Result;

pub(super) fn worker(format: &str, path: &Path) -> Result<()> {
    let init: Init = serde_json::from_slice(&read_message(&mut io::stdin().lock())?)?;
    let result = run_native_editor(format, path, &init)
        .unwrap_or_else(|error| EditorReply::Failed(error.to_string()));
    write_message(&mut io::stdout().lock(), &serde_json::to_vec(&result)?)
}

fn run_native_editor(format: &str, path: &Path, init: &Init) -> Result<EditorReply> {
    use std::{cell::RefCell, rc::Rc};

    let mut backend = match format {
        "CLAP" => {
            // The editor also runs in a disposable process.
            let entry = unsafe { PluginEntry::load(path) }?;
            let mut plugin = clap::configure(&entry, init)?;
            let handle = plugin.plugin_handle();
            let gui = handle
                .get_extension::<PluginGui>()
                .ok_or("This CLAP plugin has no native editor")?;
            let apis: &[GuiApiType] = if cfg!(target_os = "macos") {
                &[GuiApiType::COCOA]
            } else if cfg!(target_os = "windows") {
                &[GuiApiType::WIN32]
            } else {
                &[GuiApiType::X11, GuiApiType::WAYLAND]
            };
            let config = apis
                .iter()
                .flat_map(|&api_type| {
                    [true, false].map(move |is_floating| GuiConfiguration {
                        api_type,
                        is_floating,
                    })
                })
                .find(|&config| {
                    (config.is_floating || config.api_type.supports_embedding())
                        && gui.is_api_supported(&handle, config)
                })
                .ok_or("This CLAP plugin does not offer a compatible native editor")?;
            EditorBackend::Clap {
                plugin,
                gui,
                config,
                opened: false,
            }
        }
        "VST3" => {
            let mut host = vst3::host(init.rate)?;
            let mut plugin = host.load_plugin_class(path, &init.id)?;
            if !plugin.info().has_gui {
                return Err("This VST3 plugin has no native editor".into());
            }
            if !init.state.is_empty() {
                plugin.load_state(&init.state)?;
            }
            for &(id, value) in &init.parameters {
                plugin.set_parameter(id, value)?;
            }
            let plugin = std::sync::Arc::new(std::sync::Mutex::new(plugin));
            let window = vst3_host::window::PluginWindow::new(plugin.clone());
            EditorBackend::Vst3 {
                plugin,
                window,
                _host: Box::new(host),
            }
        }
        _ => return Err("Unknown plugin editor format".into()),
    };

    let reply = Rc::new(RefCell::new(EditorReply::Cancelled));
    let state = reply.clone();
    let embedded = matches!(&backend, EditorBackend::Clap { config, .. } if !config.is_floating);
    let options = eframe::NativeOptions {
        viewport: eframe::egui::ViewportBuilder::default()
            .with_inner_size([270., 76.])
            .with_resizable(!embedded),
        ..Default::default()
    };
    eframe::run_native(
        if embedded {
            "Loopforge CLAP Editor"
        } else {
            "Loopforge Plugin Editor"
        },
        options,
        Box::new(move |context| {
            backend.open(context)?;
            Ok(Box::new(EditorApp {
                backend,
                reply: state,
                embedded,
            }))
        }),
    )
    .map_err(|error| error.to_string())?;
    Ok(reply.replace(EditorReply::Cancelled))
}

enum EditorBackend {
    Clap {
        plugin: PluginInstance<clap::Host>,
        gui: PluginGui,
        config: GuiConfiguration<'static>,
        opened: bool,
    },
    Vst3 {
        plugin: std::sync::Arc<std::sync::Mutex<vst3_host::Plugin>>,
        window: vst3_host::window::PluginWindow,
        _host: Box<vst3_host::Vst3Host>,
    },
}

impl EditorBackend {
    fn open(&mut self, context: &eframe::CreationContext<'_>) -> Result<()> {
        match self {
            Self::Clap {
                plugin,
                gui,
                config,
                opened,
            } => {
                if !config.is_floating {
                    clap::set_embedded_editor(plugin);
                }
                let handle = plugin.plugin_handle();
                gui.create(&handle, *config)?;
                *opened = true;
                if !config.is_floating {
                    let window = Window::from_window(context)
                        .filter(|window| window.api_type() == config.api_type)
                        .ok_or("The active window backend is incompatible with this CLAP editor")?;
                    let size = gui
                        .get_size(&handle)
                        .ok_or("CLAP editor did not report its size")?;
                    resize(&context.egui_ctx, config.api_type, size);
                    // The editor is destroyed in on_exit, before eframe releases its native view.
                    unsafe { gui.set_parent(&handle, window) }?;
                }
                gui.show(&handle)?;
            }
            Self::Vst3 { window, .. } => window.open()?,
        }
        Ok(())
    }

    fn service(&mut self, ctx: &eframe::egui::Context) -> Result<bool> {
        match self {
            Self::Clap { plugin, config, .. } => {
                let (closed, size) = clap::service_editor(plugin);
                if let Some(size) = size {
                    resize(ctx, config.api_type, size);
                }
                Ok(closed)
            }
            Self::Vst3 { window, .. } => {
                window.service_platform_events()?;
                Ok(window.closed_by_user())
            }
        }
    }

    fn save(&mut self) -> Result<EditorReply> {
        let (state, values) = match self {
            Self::Clap { plugin, .. } => {
                let values = clap::parameters(plugin)
                    .into_iter()
                    .map(|p| (p.id, p.value))
                    .collect();
                (clap::capture_state(plugin)?, values)
            }
            Self::Vst3 { plugin, .. } => {
                let plugin = plugin.lock().unwrap();
                let state = plugin.save_state().unwrap_or_default();
                let values = plugin
                    .get_parameters()?
                    .into_iter()
                    .map(|p| (p.id, p.value))
                    .collect();
                (state, values)
            }
        };
        if state.len() > 512_000 {
            return Err("Plugin editor state exceeds the size limit".into());
        }
        Ok(EditorReply::Saved { state, values })
    }
}

impl EditorBackend {
    fn close(&mut self) {
        match self {
            Self::Clap {
                plugin,
                gui,
                opened,
                ..
            } if *opened => {
                *opened = false;
                gui.destroy(&plugin.plugin_handle());
            }
            Self::Vst3 { window, .. } => window.close(),
            _ => {}
        }
    }
}

fn resize(ctx: &eframe::egui::Context, api: GuiApiType<'_>, size: GuiSize) {
    let factor = if api.uses_logical_size() {
        1.
    } else {
        ctx.pixels_per_point()
    };
    let size = eframe::egui::vec2(size.width as f32, size.height as f32) / factor;
    ctx.send_viewport_cmd(eframe::egui::ViewportCommand::InnerSize(size));
}

impl Drop for EditorBackend {
    fn drop(&mut self) {
        self.close();
    }
}

struct EditorApp {
    embedded: bool,
    backend: EditorBackend,
    reply: std::rc::Rc<std::cell::RefCell<EditorReply>>,
}

impl EditorApp {
    fn apply(&mut self) {
        let reply = self
            .backend
            .save()
            .unwrap_or_else(|error| EditorReply::Failed(error.to_string()));
        self.reply.replace(reply);
    }
}

impl eframe::App for EditorApp {
    fn logic(&mut self, ctx: &eframe::egui::Context, _: &mut eframe::Frame) {
        match self.backend.service(ctx) {
            Ok(closed)
                if closed
                    || (self.embedded && ctx.input(|input| input.viewport().close_requested())) =>
            {
                self.apply();
                ctx.send_viewport_cmd(eframe::egui::ViewportCommand::Close);
            }
            Err(error) => {
                self.reply.replace(EditorReply::Failed(error.to_string()));
                ctx.send_viewport_cmd(eframe::egui::ViewportCommand::Close);
            }
            _ => {}
        }
        ctx.request_repaint_after(Duration::from_millis(16));
    }

    fn ui(&mut self, ui: &mut eframe::egui::Ui, _: &mut eframe::Frame) {
        if self.embedded {
            return;
        }
        ui.horizontal(|ui| {
            if ui.button("Apply and close").clicked() {
                self.apply();
                ui.ctx()
                    .send_viewport_cmd(eframe::egui::ViewportCommand::Close);
            }
            if ui.button("Cancel").clicked() {
                self.reply.replace(EditorReply::Cancelled);
                ui.ctx()
                    .send_viewport_cmd(eframe::egui::ViewportCommand::Close);
            }
        });
    }

    fn on_exit(&mut self) {
        self.backend.close();
    }
}
