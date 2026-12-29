use std::{
    path::Path,
    sync::mpsc::{Receiver, TryRecvError},
};

use eframe::egui;
use loopforge::{
    audio::effects::{
        Effect, EffectChain, EffectInstance, Native,
        plugin_host::NativeEditor,
        plugin_registry::Plugin,
        plugin_scanner,
        preset::{FACTORY_PRESETS, Preset, factory_preset},
    },
    timeline::TrackId,
};

use super::Window;

#[derive(Default)]
pub(super) struct Editor {
    pub track: Option<TrackId>,
    clipboard: Option<EffectChain>,
    browser: bool,
    search: String,
    category: &'static str,
    file: String,
    selected: Option<usize>,
    source: Source,
    plugins: Vec<Plugin>,
    scan: Option<Receiver<Vec<Plugin>>>,
    scanned: bool,
    pub(super) native_editor: Option<ExternalEdit>,
    message: Option<(String, bool)>,
}

#[derive(Clone, Copy, PartialEq, Eq, Default)]
enum Source {
    #[default]
    All,
    Native,
    External,
}

pub(super) struct ExternalEdit {
    track: TrackId,
    index: usize,
    original: Plugin,
    editor: NativeEditor,
}

impl Window {
    pub(super) fn update_native_editor(&mut self, ctx: &egui::Context) {
        let Some(edit) = &mut self.fx.native_editor else {
            return;
        };
        let mut plugin = edit.original.clone();
        let Some(result) = edit.editor.poll(&mut plugin) else {
            ctx.request_repaint_after(std::time::Duration::from_millis(100));
            return;
        };
        let track = edit.track;
        let index = edit.index;
        let result = result.and_then(|apply| {
            if !apply {
                return Ok(());
            }
            let mut chain = self
                .session
                .project
                .tracks
                .iter()
                .find(|item| item.id == track)
                .ok_or("The plugin’s track was removed")?
                .effects
                .clone();
            let slot = chain
                .effects
                .get_mut(index)
                .ok_or("The effect chain changed while its editor was open")?;
            if !matches!(&slot.effect, Effect::Plugin { plugin } if *plugin == edit.original) {
                return Err("The effect changed while its editor was open".into());
            }
            slot.preset = None;
            slot.effect = Effect::Plugin { plugin };
            self.session.set_track_effects(track, chain)?;
            Ok(())
        });
        self.fx.native_editor = None;
        if let Err(error) = result {
            self.notice = Some((error.to_string(), true));
        }
    }

    pub(super) fn effects_window(&mut self, ctx: &egui::Context) {
        let Some(id) = self.fx.track else { return };
        let Some(track) = self
            .session
            .project
            .tracks
            .iter()
            .find(|track| track.id == id)
        else {
            self.fx.track = None;
            return;
        };
        let error = self.session.scheduler_status().and_then(|status| {
            status
                .effect_errors
                .into_iter()
                .find(|(track, _)| *track == id)
                .map(|(_, error)| error)
        });
        let mut chain = track.effects.clone();
        let mut open = true;
        let mut reload = false;
        let rate = self.session.project.sample_rate;
        egui::Window::new(format!("FX · {}", track.name))
            .id(egui::Id::unique("track-effects"))
            .default_width(500.)
            .vscroll(true)
            .open(&mut open)
            .show(ctx, |ui| {
                self.fx.chain(ui, &mut chain);
                if chain
                    .effects
                    .iter()
                    .any(|effect| matches!(effect.effect, Effect::Plugin { .. }))
                {
                    reload = ui
                        .button("Reload plugins")
                        .on_hover_text("Retry loading this track’s plugins during playback")
                        .clicked();
                }
                if let Some(index) = self.fx.selected
                    && let Some(EffectInstance {
                        effect: Effect::Plugin { plugin },
                        ..
                    }) = chain.effects.get(index)
                    && ui
                        .add_enabled(
                            self.fx.native_editor.is_none() && plugin.availability().is_none(),
                            egui::Button::new("Open plugin editor"),
                        )
                        .clicked()
                {
                    match NativeEditor::open(plugin, rate) {
                        Ok(editor) => {
                            self.fx.native_editor = Some(ExternalEdit {
                                track: id,
                                index,
                                original: plugin.clone(),
                                editor,
                            })
                        }
                        Err(error) => self.fx.message = Some((error.to_string(), true)),
                    }
                }
                if let Some(error) = &error {
                    ui.colored_label(
                        egui::Color32::LIGHT_RED,
                        format!("Plugin bypassed: {error}"),
                    );
                }
            });
        if chain != track.effects
            && let Err(error) = self.session.set_track_effects(id, chain)
        {
            self.fx.message = Some((error.to_string(), true));
        }
        if reload && let Err(error) = self.session.reload_track_effects(id) {
            self.fx.message = Some((error.to_string(), true));
        }
        if !open {
            self.fx.track = None;
        }
    }
}

#[derive(Clone, Copy)]
enum Change {
    Select(usize),
    Move(usize, usize),
    Duplicate(usize),
    Remove(usize),
}

impl Editor {
    pub(super) fn start_scan(&mut self) {
        if self.scan.is_none() {
            self.scan = Some(plugin_scanner::scan());
        }
    }

    pub(super) fn update_scan(&mut self, ctx: &egui::Context) {
        let Some(scan) = &self.scan else { return };
        match scan.try_recv() {
            Ok(plugins) => {
                self.plugins = plugins;
                self.scan = None;
                self.scanned = true;
            }
            Err(TryRecvError::Disconnected) => {
                self.scan = None;
                self.message = Some(("Plugin scan stopped".into(), true));
            }
            Err(TryRecvError::Empty) => {
                ctx.request_repaint_after(std::time::Duration::from_millis(150))
            }
        }
    }

    pub fn open(&mut self, track: TrackId) {
        if self.track != Some(track) {
            self.selected = None;
            self.message = None;
        }
        self.track = Some(track);
    }

    fn chain(&mut self, ui: &mut egui::Ui, chain: &mut EffectChain) {
        ui.horizontal_wrapped(|ui| {
            if ui.button("+ Add Effect").clicked() {
                self.browser = !self.browser;
                if self.browser && !self.scanned {
                    self.start_scan();
                }
            }
            ui.toggle_value(&mut chain.bypassed, "Bypass chain");
            if ui.button("Copy chain").clicked() {
                self.clipboard = Some(chain.clone());
            }
            if ui
                .add_enabled(self.clipboard.is_some(), egui::Button::new("Paste chain"))
                .clicked()
                && let Some(paste) = &self.clipboard
            {
                *chain = paste.clone();
                self.selected = None;
            }
            ui.menu_button("Factory presets", |ui| {
                for name in FACTORY_PRESETS {
                    if ui.button(name).clicked() {
                        *chain = factory_preset(name).expect("known factory preset");
                        self.selected = None;
                        ui.close();
                    }
                }
            });
        });
        if let Some(name) = &chain.preset {
            ui.label(name);
        }
        if self.browser {
            self.browser(ui, chain);
        }
        ui.separator();
        let mut action = None;
        let len = chain.effects.len();
        for (index, instance) in chain.effects.iter_mut().enumerate() {
            ui.push_id(index, |ui| {
                let (_, dropped) = ui.dnd_drop_zone::<usize, _>(egui::Frame::NONE, |ui| {
                    ui.horizontal_wrapped(|ui| {
                        ui.dnd_drag_source(ui.scope_id().with("fx-drag"), index, |ui| {
                            ui.label("⠿").on_hover_text("Drag to reorder");
                        });
                        ui.toggle_value(&mut instance.bypassed, "Bypass")
                            .on_hover_text("Bypass effect");
                        if ui
                            .selectable_label(self.selected == Some(index), instance.effect.name())
                            .clicked()
                        {
                            action = Some(Change::Select(index));
                        }
                        if ui
                            .add_enabled(index > 0, egui::Button::new("↑"))
                            .on_hover_text("Move effect up")
                            .clicked()
                        {
                            action = Some(Change::Move(index, index - 1));
                        }
                        if ui
                            .add_enabled(index + 1 < len, egui::Button::new("↓"))
                            .on_hover_text("Move effect down")
                            .clicked()
                        {
                            action = Some(Change::Move(index, index + 1));
                        }
                        if ui
                            .add_enabled(
                                len < EffectChain::MAX_EFFECTS,
                                egui::Button::new("Duplicate"),
                            )
                            .clicked()
                        {
                            action = Some(Change::Duplicate(index));
                        }
                        if ui.button("Remove").clicked() {
                            action = Some(Change::Remove(index));
                        }
                        if let Effect::Plugin { plugin } = &instance.effect
                            && let Some(message) = plugin.availability()
                        {
                            ui.colored_label(egui::Color32::LIGHT_RED, "Unavailable")
                                .on_hover_text(message);
                        }
                    });
                });
                if let Some(from) = dropped {
                    action = Some(Change::Move(*from, index));
                }
            });
        }
        match action {
            Some(Change::Select(index)) => self.selected = Some(index),
            Some(Change::Move(from, to)) if from < len && from != to => {
                let effect = chain.effects.remove(from);
                chain.effects.insert(to, effect);
                self.selected = Some(to);
            }
            Some(Change::Duplicate(index)) => {
                chain
                    .effects
                    .insert(index + 1, chain.effects[index].clone());
                self.selected = Some(index + 1);
            }
            Some(Change::Remove(index)) => {
                chain.effects.remove(index);
                self.selected = None;
            }
            _ => {}
        }
        if let Some(effect) = self
            .selected
            .and_then(|selected| chain.effects.get_mut(selected))
        {
            ui.separator();
            ui.horizontal(|ui| {
                ui.strong(effect.effect.name());
                if ui.button("Reset parameters").clicked() {
                    effect.effect.reset();
                    effect.preset = None;
                }
            });
            if let Some(name) = &effect.preset {
                ui.label(name);
            }
            parameters(ui, &mut effect.effect);
        }
        self.files(ui, chain);
        if let Some((message, is_error)) = &self.message {
            ui.colored_label(
                if *is_error {
                    egui::Color32::LIGHT_RED
                } else {
                    super::CYAN
                },
                message,
            );
        }
    }

    fn browser(&mut self, ui: &mut egui::Ui, chain: &mut EffectChain) {
        ui.group(|ui| {
            ui.horizontal(|ui| {
                ui.add(egui::TextEdit::singleline(&mut self.search).hint_text("Search effects"));
                egui::ComboBox::from_id_salt("fx-category")
                    .selected_text(if self.category.is_empty() {
                        "All categories"
                    } else {
                        self.category
                    })
                    .show_ui(ui, |ui| {
                        ui.selectable_value(&mut self.category, "", "All categories");
                        for category in [
                            "EQ",
                            "Dynamics",
                            "Modulation",
                            "Time-based",
                            "Utility",
                            "External",
                            "Instrument",
                        ] {
                            ui.selectable_value(&mut self.category, category, category);
                        }
                    });
            });
            ui.horizontal(|ui| {
                ui.selectable_value(&mut self.source, Source::All, "All formats");
                ui.selectable_value(&mut self.source, Source::Native, "Native");
                ui.selectable_value(&mut self.source, Source::External, "External");
                if ui
                    .add_enabled(self.scan.is_none(), egui::Button::new("Rescan plugins"))
                    .clicked()
                {
                    self.start_scan();
                }
                if self.scan.is_some() {
                    ui.spinner();
                }
            });
            let search = self.search.trim().to_lowercase();
            let matches = |name: &str, category: &str| {
                name.to_lowercase().contains(&search)
                    && (self.category.is_empty() || self.category == category)
            };
            let mut selected = None;
            egui::ScrollArea::vertical()
                .id_salt("fx-browser")
                .max_height(190.)
                .show(ui, |ui| {
                    if self.source != Source::External {
                        for effect in [Effect::Gain { db: 0. }, Effect::eq()]
                            .into_iter()
                            .chain(Native::ALL.into_iter().map(Effect::native))
                        {
                            if !matches(effect.name(), effect.category()) {
                                continue;
                            }
                            ui.horizontal(|ui| {
                                if ui
                                    .add_enabled(
                                        chain.effects.len() < EffectChain::MAX_EFFECTS,
                                        egui::Button::new(effect.name()),
                                    )
                                    .clicked()
                                {
                                    selected = Some(effect.clone());
                                }
                                ui.weak(format!("{} · Native · Loopforge", effect.category()));
                            });
                        }
                    }
                    if self.source != Source::Native {
                        for plugin in &self.plugins {
                            if !matches(&plugin.name, &plugin.category) {
                                continue;
                            }
                            ui.horizontal(|ui| {
                                let available = plugin.unavailable.is_none()
                                    && chain.effects.len() < EffectChain::MAX_EFFECTS;
                                if ui
                                    .add_enabled(available, egui::Button::new(&plugin.name))
                                    .clicked()
                                {
                                    selected = Some(Effect::Plugin {
                                        plugin: plugin.clone(),
                                    });
                                }
                                ui.weak(format!(
                                    "{} · {} · {}",
                                    plugin.category,
                                    plugin.format.name(),
                                    if plugin.vendor.is_empty() {
                                        "Unknown vendor"
                                    } else {
                                        &plugin.vendor
                                    }
                                ));
                                if let Some(error) = &plugin.unavailable {
                                    ui.colored_label(egui::Color32::LIGHT_RED, "Unavailable")
                                        .on_hover_text(error);
                                }
                            });
                        }
                    }
                });
            if let Some(effect) = selected {
                chain.effects.push(EffectInstance::new(effect));
                self.selected = Some(chain.effects.len() - 1);
                self.browser = false;
            }
        });
    }

    fn files(&mut self, ui: &mut egui::Ui, chain: &mut EffectChain) {
        ui.separator();
        ui.add(
            egui::TextEdit::singleline(&mut self.file)
                .hint_text("FX preset JSON path")
                .desired_width(f32::INFINITY),
        );
        let path = Path::new(self.file.trim());
        let name = path
            .file_stem()
            .and_then(|name| name.to_str())
            .unwrap_or("Preset");
        ui.add_enabled_ui(!self.file.trim().is_empty(), |ui| {
            ui.horizontal_wrapped(|ui| {
                if ui.button("Import preset").clicked() {
                    let result = Preset::read(path).and_then(|preset| {
                        match preset {
                            Preset::Chain(mut settings) => {
                                settings.preset = Some(name.into());
                                *chain = settings;
                                self.selected = None;
                            }
                            Preset::Effect(mut effect) => {
                                effect.preset = Some(name.into());
                                if let Some(index) = self.selected {
                                    chain.effects[index] = effect;
                                } else if chain.effects.len() < EffectChain::MAX_EFFECTS {
                                    self.selected = Some(chain.effects.len());
                                    chain.effects.push(effect);
                                } else {
                                    return Err(std::io::Error::other(
                                        "Select an effect to replace",
                                    ));
                                }
                            }
                        }
                        Ok(())
                    });
                    self.message = Some(result.map_or_else(
                        |error| (error.to_string(), true),
                        |()| ("Preset imported".into(), false),
                    ));
                }
                if ui.button("Export chain").clicked() {
                    let result = Preset::Chain(chain.clone()).write(path);
                    self.message = Some(result.map_or_else(
                        |error| (error.to_string(), true),
                        |()| ("Chain preset exported".into(), false),
                    ));
                }
                if let Some(effect) = self.selected.and_then(|index| chain.effects.get(index))
                    && ui.button("Export selected effect").clicked()
                {
                    let result = Preset::Effect(effect.clone()).write(path);
                    self.message = Some(result.map_or_else(
                        |error| (error.to_string(), true),
                        |()| ("Effect preset exported".into(), false),
                    ));
                }
            });
        });
    }
}

fn parameters(ui: &mut egui::Ui, effect: &mut Effect) {
    match effect {
        Effect::Gain { db } => {
            parameter(ui, "Gain (dB)", db, -60., 24.);
        }
        Effect::Eq { bands } => {
            for (index, band) in bands.iter_mut().enumerate() {
                ui.push_id(index, |ui| {
                    ui.horizontal(|ui| {
                        ui.checkbox(&mut band.enabled, format!("Band {}", index + 1));
                    });
                    ui.add_enabled_ui(band.enabled, |ui| {
                        parameter(ui, "Frequency (Hz)", &mut band.frequency_hz, 10., 24_000.);
                        parameter(ui, "Gain (dB)", &mut band.gain_db, -24., 24.);
                        parameter(ui, "Q", &mut band.q, 0.1, 10.);
                    });
                });
            }
        }
        Effect::Native { kind, values } => {
            for (&(name, min, max, _), value) in kind.parameters().iter().zip(values) {
                parameter(ui, name, value, min, max);
            }
        }
        Effect::Plugin { plugin } => {
            if let Some(error) = plugin.availability() {
                ui.colored_label(egui::Color32::LIGHT_RED, error);
            }
            for p in &mut plugin.parameters {
                let mut slider = egui::Slider::new(&mut p.value, p.min..=p.max).text(&p.name);
                if p.stepped {
                    slider = slider.integer();
                }
                ui.add(slider);
            }
        }
    }
}

fn parameter(ui: &mut egui::Ui, name: &str, value: &mut f32, min: f32, max: f32) {
    ui.add(
        egui::Slider::new(value, min..=max)
            .text(name)
            .logarithmic(max >= 1000. && min > 0.),
    );
}
