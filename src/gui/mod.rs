mod arrangement;
mod audio;
pub mod brand;
mod waveforms;

use crate::control::Call;
use brand::{CYAN, ORANGE};
use eframe::egui::{self, Color32, RichText};
use loopforge::{
    audio::{Activity, AudioStatus, TimelinePhase},
    project::SESSION_FILE,
    session::Session,
    timeline::{SlotType, TrackId},
    transport::Tick,
};
use std::{path::PathBuf, sync::mpsc::Receiver, time::Duration};

enum FileAction {
    Open,
    Recover,
    Save,
}

pub struct Window {
    session: Session,
    audio: audio::Controls,
    logo: egui::TextureHandle,
    remote: Option<Receiver<Call>>,
    path: String,
    notice: Option<(String, bool)>,
    pending: Option<(FileAction, PathBuf)>,
    track: Option<TrackId>,
    slot_start: u32,
    slot_bars: u32,
    slot_kind: SlotType,
    editor: arrangement::Editor,
}

impl Window {
    pub fn new(
        ctx: &egui::Context,
        remote: Option<Receiver<Call>>,
        artwork: egui::IconData,
    ) -> Self {
        brand::apply(ctx);
        let logo = ctx.load_texture(
            "loopforge-wordmark",
            egui::ColorImage::from_rgba_unmultiplied(
                [artwork.width as usize, artwork.height as usize],
                &artwork.rgba,
            ),
            egui::TextureOptions::LINEAR,
        );
        let session = Session::default();
        Self {
            track: session.project.tracks.first().map(|track| track.id),
            session,
            audio: audio::Controls::default(),
            logo,
            remote,
            path: "Untitled.loopforge".into(),
            notice: None,
            pending: None,
            slot_start: 1,
            slot_bars: 1,
            slot_kind: SlotType::RecordingTarget,
            editor: arrangement::Editor::new(ctx.clone()),
        }
    }

    fn transport_bar(&mut self, ui: &mut egui::Ui, audio: &AudioStatus) {
        ui.horizontal(|ui| {
            ui.add(brand::wordmark(&self.logo));
            ui.separator();
            let playing = self.session.is_playing();
            if ui.button(if playing { "Pause" } else { "Play" }).clicked() {
                let result = if playing {
                    self.session.pause()
                } else {
                    self.session.play()
                };
                self.notice = result.err().map(|error| (error.to_string(), true));
            }
            if ui.button("Stop").clicked() {
                self.notice = self
                    .session
                    .stop()
                    .err()
                    .map(|error| (error.to_string(), true));
            }
            self.record_button(ui, audio);
            ui.separator();

            let mut bpm = self.session.project.bpm;
            if ui
                .add(
                    egui::DragValue::new(&mut bpm)
                        .range(20..=400)
                        .suffix(" BPM"),
                )
                .changed()
                && let Err(error) = self.session.configure(None, Some(bpm), None)
            {
                self.notice = Some((error.to_string(), true));
            }
            let meter = self.session.project.time_signature;
            ui.monospace(format!("{}/{}", meter.beats_per_bar, meter.beat_unit))
                .on_hover_text("Time signature");
            let status = self.session.status();
            ui.label(
                RichText::new(format!("{:03}.{:02}", status.bar, status.beat))
                    .monospace()
                    .size(22.0)
                    .color(CYAN),
            )
            .on_hover_text("Bar and beat");
            ui.monospace(format!("{} smp", status.sample_frame))
                .on_hover_text("Sample frames");
            let mut looping = self.session.project.timeline.looping;
            if ui.checkbox(&mut looping, "Loop").changed()
                && let Err(error) = self.session.configure(None, None, Some(looping))
            {
                self.notice = Some((error.to_string(), true));
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let (label, color) = match audio.activity {
                    Activity::Idle => ("Audio idle", Color32::LIGHT_GRAY),
                    Activity::Recording { .. } => ("Recording", ORANGE),
                    Activity::Playing { .. } => ("Playing take", CYAN),
                    Activity::Timeline
                        if audio
                            .timeline
                            .as_ref()
                            .is_some_and(|timeline| timeline.phase == TimelinePhase::Paused) =>
                    {
                        ("Audio paused", Color32::LIGHT_GRAY)
                    }
                    Activity::Timeline
                        if audio
                            .timeline
                            .as_ref()
                            .is_some_and(|timeline| !timeline.recording_slots.is_empty()) =>
                    {
                        ("Slot recording", ORANGE)
                    }
                    Activity::Timeline => ("Scheduled audio", CYAN),
                };
                ui.label(RichText::new(label).small().color(color));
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
            FileAction::Open | FileAction::Recover => self.session.dirty,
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
                self.audio.clip = None;
                "Project opened"
            }),
            FileAction::Recover => self.session.recover(&directory, confirmed).map(|()| {
                self.reset_slot_selection();
                self.audio.clip = None;
                "Previous save loaded. Save to make it the current project."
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
        self.editor.reset();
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
            if ui
                .button("Recover")
                .on_hover_text("Load the previous valid save")
                .clicked()
            {
                self.request_file_action(FileAction::Recover);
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
            ui.label("Length (bars)");
            ui.add(egui::DragValue::new(&mut self.slot_bars).range(1..=bars));
            if ui
                .add_enabled(
                    self.track.is_some() && self.session.can_edit_slots(),
                    egui::Button::new("Add slot"),
                )
                .clicked()
                && let Some(track) = self.track
            {
                let bar = self.session.project.time_signature.bar_ticks();
                self.create_slot(track, Tick(u64::from(self.slot_start - 1) * bar));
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
            FileAction::Recover => (
                "Loading the previous save will discard unsaved changes.",
                "Discard and recover",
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
            let opened = matches!(call.name.as_str(), "project_open" | "project_recover");
            let file_action = opened || call.name == "project_save";
            let audio_config = call.name == "audio_configure";
            let succeeded = call.run(&mut self.session);
            if audio_config && succeeded {
                self.audio.settings = self.session.audio.status().settings;
            }
            if succeeded && file_action {
                if opened {
                    self.reset_slot_selection();
                    self.audio.clip = None;
                    self.pending = None;
                }
                if let Some(directory) = &self.session.saved_directory {
                    self.path = directory.display().to_string();
                }
            }
        }
        let audio_active = self.session.audio.status().activity;
        let recording = matches!(audio_active, Activity::Recording { .. })
            || self
                .session
                .scheduler_status()
                .is_some_and(|timeline| !timeline.recording_slots.is_empty());
        if recording && ctx.input(|input| input.viewport().close_requested()) {
            ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
            self.notice = Some((
                "Stop recording and save the take before closing.".into(),
                true,
            ));
        }
        if self.session.is_playing() {
            ctx.request_repaint_after(Duration::from_millis(16));
        } else if !matches!(audio_active, Activity::Idle) {
            ctx.request_repaint_after(Duration::from_millis(100));
        }
    }

    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        egui::CentralPanel::default().show(ui, |ui| {
            let audio = self.session.audio.status();
            self.transport_bar(ui, &audio);
            ui.separator();
            self.project_bar(ui);
            self.slot_bar(ui);
            self.arrangement_toolbar(ui);
            ui.horizontal(|ui| {
                let mut enabled = self.session.scheduled_recording;
                ui.add_enabled_ui(self.session.status().state == "stopped", |ui| {
                    if ui
                        .checkbox(&mut enabled, "Schedule recording")
                        .on_hover_text(
                            "Record targets on armed tracks when the transport reaches them",
                        )
                        .changed()
                        && let Err(error) = self.session.configure_scheduler(enabled)
                    {
                        self.notice = Some((error.to_string(), true));
                    }
                });
                if let Some(timeline) = &audio.timeline
                    && timeline.phase != TimelinePhase::Stopped
                {
                    ui.monospace(format!("{} Hz", timeline.sample_rate));
                }
            });
            self.audio_panel(ui, &audio);
            if let Some(error) = &self.session.last_take_error {
                ui.colored_label(ORANGE, error);
            }
            if let Some((message, error)) = &self.notice {
                ui.colored_label(if *error { Color32::LIGHT_RED } else { CYAN }, message);
            }
            ui.separator();
            self.arrangement(ui);
            self.confirm_file_action(ui);
        });
    }
}
