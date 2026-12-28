mod arrangement;

use crate::control::Call;
use eframe::egui::{self, Color32, RichText};
use loopforge::{
    project::SESSION_FILE,
    session::Session,
    timeline::{SlotType, TrackId},
    transport::Tick,
};
use std::{path::PathBuf, sync::mpsc::Receiver, time::Duration};

const ACCENT: Color32 = Color32::from_rgb(113, 226, 205);

enum FileAction {
    Open,
    Save,
}

pub struct Window {
    session: Session,
    remote: Option<Receiver<Call>>,
    path: String,
    notice: Option<(String, bool)>,
    pending: Option<(FileAction, PathBuf)>,
    track: Option<TrackId>,
    slot_start: u32,
    slot_bars: u32,
    slot_kind: SlotType,
}

impl Window {
    pub fn new(ctx: &egui::Context, remote: Option<Receiver<Call>>) -> Self {
        let mut visuals = egui::Visuals::dark();
        visuals.panel_fill = Color32::from_rgb(20, 23, 30);
        visuals.window_fill = Color32::from_rgb(28, 33, 42);
        visuals.widgets.inactive.bg_fill = Color32::from_rgb(41, 47, 59);
        visuals.selection.bg_fill = Color32::from_rgb(33, 85, 82);
        visuals.selection.stroke.color = ACCENT;
        ctx.set_visuals(visuals);
        ctx.style_mut_of(egui::Theme::Dark, |style| {
            style.spacing.item_spacing = egui::vec2(8.0, 6.0);
            style.spacing.button_padding = egui::vec2(10.0, 5.0);
        });

        let session = Session::default();
        Self {
            track: session.project.tracks.first().map(|track| track.id),
            session,
            remote,
            path: "Untitled.loopforge".into(),
            notice: None,
            pending: None,
            slot_start: 1,
            slot_bars: 1,
            slot_kind: SlotType::RecordingTarget,
        }
    }

    fn transport_bar(&mut self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            ui.label(RichText::new("LOOPFORGE").strong().size(20.0).color(ACCENT));
            ui.separator();
            let playing = self.session.is_playing();
            if ui.button(if playing { "Pause" } else { "Play" }).clicked() {
                if playing {
                    self.session.pause();
                } else {
                    self.session.play();
                }
            }
            if ui.button("Stop").clicked() {
                self.session.stop();
            }
            ui.add_enabled(false, egui::Button::new("Record"))
                .on_disabled_hover_text("Audio recording arrives in a later milestone");
            ui.separator();

            let mut bpm = self.session.project.bpm;
            if ui
                .add(
                    egui::DragValue::new(&mut bpm)
                        .range(20..=400)
                        .suffix(" BPM"),
                )
                .changed()
            {
                let _ = self.session.configure(None, Some(bpm), None);
            }
            let meter = self.session.project.time_signature;
            ui.monospace(format!("{}/{}", meter.beats_per_bar, meter.beat_unit))
                .on_hover_text("Time signature");
            let status = self.session.status();
            ui.label(
                RichText::new(format!("{:03}.{:02}", status.bar, status.beat))
                    .monospace()
                    .size(22.0)
                    .color(ACCENT),
            )
            .on_hover_text("Bar and beat");
            ui.monospace(format!("{} smp", status.sample_frame))
                .on_hover_text("Sample frames");
            let mut looping = self.session.project.timeline.looping;
            if ui.checkbox(&mut looping, "Loop").changed() {
                let _ = self.session.configure(None, None, Some(looping));
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                ui.label(
                    RichText::new("Audio offline")
                        .small()
                        .color(Color32::from_rgb(222, 175, 115)),
                )
                .on_hover_text("Silent transport preview");
            });
        });
    }

    fn request_file_action(&mut self, action: FileAction) {
        if self.path.trim().is_empty() {
            self.notice = Some(("Enter a project folder".into(), true));
            return;
        }
        let directory = PathBuf::from(&self.path);
        let confirm = match action {
            FileAction::Open => self.session.dirty,
            FileAction::Save => {
                directory.join(SESSION_FILE).exists()
                    && !self.session.is_saved_directory(&directory)
            }
        };
        if confirm {
            self.pending = Some((action, directory));
        } else {
            self.file_action(action, directory, false);
        }
    }

    fn file_action(&mut self, action: FileAction, directory: PathBuf, confirmed: bool) {
        let result = match action {
            FileAction::Save => self
                .session
                .save(&directory, confirmed)
                .map(|()| "Project saved"),
            FileAction::Open => self.session.open(&directory, confirmed).map(|()| {
                self.reset_slot_selection();
                "Project opened"
            }),
        };
        self.notice = Some(match result {
            Ok(message) => (message.into(), false),
            Err(error) => (error.to_string(), true),
        });
    }

    fn reset_slot_selection(&mut self) {
        self.track = self.session.project.tracks.first().map(|track| track.id);
        self.slot_start = 1;
        self.slot_bars = 1;
    }

    fn project_bar(&mut self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            ui.label("Project");
            self.session.dirty |= ui
                .add(
                    egui::TextEdit::singleline(&mut self.session.project.metadata.name)
                        .desired_width(135.0)
                        .hint_text("Project name"),
                )
                .changed();
            if self.session.dirty {
                ui.label("Unsaved");
            }
            ui.separator();
            ui.label("Folder");
            ui.add(
                egui::TextEdit::singleline(&mut self.path)
                    .desired_width(270.0)
                    .hint_text("Project folder"),
            );
            if ui.button("Open").clicked() {
                self.request_file_action(FileAction::Open);
            }
            if ui.button("Save").clicked() {
                self.request_file_action(FileAction::Save);
            }
        });
    }

    fn slot_bar(&mut self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            if ui.button("+ Audio track").clicked() {
                match self.session.project.add_track() {
                    Ok(id) => {
                        self.track = Some(id);
                        self.session.dirty = true;
                    }
                    Err(message) => self.notice = Some((message.into(), true)),
                }
            }
            ui.separator();
            let track_name = self
                .session
                .project
                .tracks
                .iter()
                .find(|track| Some(track.id) == self.track)
                .map_or("Select a track", |track| track.name.as_str());
            egui::ComboBox::from_id_salt("slot-track")
                .selected_text(track_name)
                .truncate()
                .width(130.0)
                .show_ui(ui, |ui| {
                    for track in &self.session.project.tracks {
                        ui.selectable_value(&mut self.track, Some(track.id), &track.name);
                    }
                });
            egui::ComboBox::from_id_salt("slot-type")
                .width(151.0)
                .selected_text(self.slot_kind.label())
                .show_ui(ui, |ui| {
                    for kind in [
                        SlotType::RecordingTarget,
                        SlotType::PlaybackSlot,
                        SlotType::EmptySlot,
                    ] {
                        ui.selectable_value(&mut self.slot_kind, kind, kind.label());
                    }
                });
            ui.label("Start bar");
            let bars = self.session.project.timeline.bars;
            ui.add(egui::DragValue::new(&mut self.slot_start).range(1..=bars));
            ui.label("Length");
            ui.add(
                egui::DragValue::new(&mut self.slot_bars)
                    .range(1..=bars)
                    .suffix(" bars"),
            );
            if ui
                .add_enabled(self.track.is_some(), egui::Button::new("Add slot"))
                .clicked()
                && let Some(track) = self.track
            {
                let bar = self.session.project.time_signature.bar_ticks();
                let start = Tick(u64::from(self.slot_start - 1) * bar);
                let duration = Tick(u64::from(self.slot_bars) * bar);
                match self
                    .session
                    .project
                    .add_slot(track, start, duration, self.slot_kind)
                {
                    Ok(_) => {
                        self.notice = None;
                        self.session.dirty = true;
                    }
                    Err(message) => self.notice = Some((message.into(), true)),
                }
            }
        });
    }

    fn confirm_file_action(&mut self, ui: &mut egui::Ui) {
        let Some((action, directory)) = self.pending.as_ref() else {
            return;
        };
        let (message, label) = match action {
            FileAction::Open => (
                "Opening a project will discard unsaved changes.",
                "Discard and open",
            ),
            FileAction::Save => (
                "This folder already contains a saved session.",
                "Replace session",
            ),
        };
        let modal =
            egui::Modal::new(egui::Id::unique("project-confirmation")).show(ui.ctx(), |ui| {
                ui.label(message);
                ui.label(directory.display().to_string());
                ui.horizontal(|ui| (ui.button(label).clicked(), ui.button("Cancel").clicked()))
                    .inner
            });
        if modal.inner.0 {
            if let Some((action, directory)) = self.pending.take() {
                self.file_action(action, directory, true);
            }
        } else if modal.inner.1 || modal.should_close() {
            self.pending = None;
        }
    }
}

impl eframe::App for Window {
    fn logic(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        self.session.advance();
        while let Some(call) = self
            .remote
            .as_ref()
            .and_then(|remote| remote.try_recv().ok())
        {
            let opened = call.name == "project_open";
            let file_action = opened || call.name == "project_save";
            if call.run(&mut self.session) && file_action {
                if opened {
                    self.reset_slot_selection();
                    self.pending = None;
                }
                if let Some(directory) = &self.session.saved_directory {
                    self.path = directory.display().to_string();
                }
            }
        }
        if self.session.is_playing() {
            ctx.request_repaint_after(Duration::from_millis(16));
        }
    }

    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        egui::CentralPanel::default().show(ui, |ui| {
            self.transport_bar(ui);
            ui.separator();
            self.project_bar(ui);
            self.slot_bar(ui);
            if let Some((message, error)) = &self.notice {
                ui.colored_label(if *error { Color32::LIGHT_RED } else { ACCENT }, message);
            }
            ui.separator();
            self.arrangement(ui);
            self.confirm_file_action(ui);
        });
    }
}
