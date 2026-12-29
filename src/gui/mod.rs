mod arrangement;
mod audio;
pub mod brand;
mod effects;
mod waveforms;

use crate::control::Call;
use brand::{CYAN, ORANGE};
use eframe::egui::{self, Color32, RichText};
use loopforge::{
    audio::{Activity, AudioStatus, TimelinePhase},
    project::SESSION_FILE,
    session::Session,
    timeline::{SlotType, TrackId},
    transport::{LoopWindow, SampleClock, Tick, TimeSignature},
};
use std::{path::PathBuf, sync::mpsc::Receiver, time::Duration};

enum FileAction {
    Open,
    Recover,
    Save,
}

struct LoopEditor {
    original: LoopWindow,
    draft: LoopWindow,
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
    fx: effects::Editor,
    slot_start: u32,
    slot_bars: u32,
    slot_kind: SlotType,
    editor: arrangement::Editor,
    loop_editor: Option<LoopEditor>,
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
            fx: effects::Editor::default(),
            loop_editor: None,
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
            let armed = self.session.scheduled_recording;
            let record = RichText::new(if armed { "Record armed" } else { "Record" });
            let record = if armed { record.color(ORANGE) } else { record };
            if ui.add_enabled(
                self.session.status().state == "stopped" && matches!(audio.activity, Activity::Idle),
                egui::Button::new(record).selected(armed),
            )
                .on_hover_text("Arm scheduled recording. Press Play to capture targets on armed tracks.")
                .on_disabled_hover_text("Stop the transport or the current take before changing recording mode.")
                .clicked()
            {
                self.notice = match self.session.configure_scheduler(!armed) {
                    Ok(()) if !armed => Some((
                        "Scheduled recording armed. Save the project, arm the target track, then press Play.".into(),
                        false,
                    )),
                    Ok(()) => None,
                    Err(error) => Some((error.to_string(), true)),
                };
            }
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
            let mut metronome = self.session.project.timeline.metronome;
            if ui.toggle_value(&mut metronome, "Click")
                .on_hover_text("Metronome on the playback output")
                .changed()
            {
                self.notice = self.session.configure_metronome(metronome).err()
                    .map(|error| (error.to_string(), true));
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
                if let Some(timeline) = &audio.timeline
                    && timeline.phase == TimelinePhase::Playing
                    && timeline.count_in_frames > 0
                    && let Some(clock) = SampleClock::new(
                        self.session.project.bpm,
                        timeline.sample_rate,
                    )
                {
                    let beat_frames = clock.frame_at(Tick(meter.beat_ticks()));
                    let beats = timeline.count_in_frames.div_ceil(beat_frames)
                        .min(u64::from(meter.beats_per_bar));
                    ui.label(RichText::new(format!("Count-in  {beats}")).monospace().size(24.0).color(CYAN));
                    return;
                }
                let (label, color) = match audio.activity {
                    Activity::Idle => ("Audio idle", Color32::LIGHT_GRAY),
                    Activity::Recording { .. } => ("Recording take", ORANGE),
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
                let label = ui.label(RichText::new(label).small().color(color));
                if let Some(timeline) = &audio.timeline
                    && timeline.phase != TimelinePhase::Stopped
                {
                    label.on_hover_text(format!("{} Hz", timeline.sample_rate));
                }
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
        self.fx.track = None;
        self.fx.native_editor = None;
        if self
            .session
            .project
            .tracks
            .iter()
            .flat_map(|track| &track.effects.effects)
            .any(|slot| {
                matches!(
                    slot.effect,
                    loopforge::audio::effects::Effect::Plugin { .. }
                )
            })
        {
            self.fx.start_scan();
        }
        self.track = self.session.project.tracks.first().map(|track| track.id);
        self.slot_start = 1;
        self.slot_bars = 1;
        self.loop_editor = None;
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

    fn loop_bar(&mut self, ui: &mut egui::Ui) {
        let current = self.session.project.loop_window();
        if self
            .loop_editor
            .as_ref()
            .is_none_or(|editor| editor.original != current)
        {
            self.loop_editor = Some(LoopEditor {
                original: current,
                draft: current,
            });
        }
        let editor = self.loop_editor.as_mut().expect("loop editor initialized");
        let signature = self.session.project.time_signature;
        let end = self.session.project.end();
        ui.horizontal_wrapped(|ui| {
            loop_position(ui, "Loop start", &mut editor.draft.start, signature, end);
            loop_position(ui, "Loop end", &mut editor.draft.end, signature, end)
                .on_hover_text("Exclusive end. For example, 5 loops up to the start of bar 5.");
            if ui
                .add_enabled(
                    editor.draft != current || !self.session.project.timeline.looping,
                    egui::Button::new("Set loop"),
                )
                .clicked()
            {
                self.notice = match self.session.configure_loop(Some(editor.draft), Some(true)) {
                    Ok(()) => None,
                    Err(error) => Some((error.to_string(), true)),
                };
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
        self.fx.update_scan(ctx);
        self.update_native_editor(ctx);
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
            self.loop_bar(ui);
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
            self.effects_window(ui.ctx());
        });
    }
}

fn loop_position(
    ui: &mut egui::Ui,
    label: &str,
    tick: &mut Tick,
    signature: TimeSignature,
    end: Tick,
) -> egui::Response {
    ui.label(label);
    ui.add(
        egui::DragValue::new(&mut tick.0)
            .range(0..=end.0)
            .speed(signature.beat_ticks() as f32)
            .update_while_editing(false)
            .custom_formatter(move |value, _| {
                let tick = Tick(value as u64);
                let (bar, beat) = signature.bar_beat(tick);
                format!("{bar}.{beat}.{:03}", tick.0 % signature.beat_ticks())
            })
            .custom_parser(move |value| {
                parse_loop_position(signature, value).map(|tick| tick.0 as f64)
            }),
    )
    .on_hover_text("Bar.beat.tick. Enter a bar number to select its first beat.")
}

fn parse_loop_position(signature: TimeSignature, value: &str) -> Option<Tick> {
    let mut parts = value.trim().split('.');
    let bar = parts.next()?.parse::<u64>().ok()?.checked_sub(1)?;
    let beat = parts
        .next()
        .map(|value| value.parse::<u64>().ok()?.checked_sub(1))
        .unwrap_or(Some(0))?;
    let tick = parts
        .next()
        .map(|value| value.parse::<u64>().ok())
        .unwrap_or(Some(0))?;
    if parts.next().is_some()
        || beat >= u64::from(signature.beats_per_bar)
        || tick >= signature.beat_ticks()
    {
        return None;
    }
    let start = bar
        .checked_mul(signature.bar_ticks())?
        .checked_add(beat * signature.beat_ticks())?
        .checked_add(tick)?;
    Some(Tick(start))
}

#[cfg(test)]
mod tests {
    use super::*;
    use egui::{Event, Modifiers, PointerButton, Pos2, RawInput, Rect, Shape, vec2};

    #[test]
    fn loop_editor_accepts_bars_beats_and_exact_ticks() {
        let meter = TimeSignature::default();
        assert_eq!(parse_loop_position(meter, "3"), Some(Tick(7680)));
        assert_eq!(parse_loop_position(meter, "2.3.120"), Some(Tick(5880)));
        for invalid in ["0", "2.0", "1.5", "1.2.960", "2.1.0.4"] {
            assert_eq!(parse_loop_position(meter, invalid), None);
        }
    }

    #[test]
    fn transport_record_arms_slots_and_play_uses_the_scheduled_path() {
        let ctx = egui::Context::default();
        let mut window = Window::new(&ctx, None, brand::logo().unwrap());
        window.session.project.tracks[0].armed = true;
        window
            .session
            .add_slot(TrackId(1), Tick(0), Tick(3840), SlotType::RecordingTarget)
            .unwrap();

        let mut time = 0.0;
        let mut frame = |window: &mut Window, events| {
            time += 0.02;
            let mut output = ctx.run_ui(
                RawInput {
                    screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(920.0, 480.0))),
                    time: Some(time),
                    focused: true,
                    events,
                    ..Default::default()
                },
                |ui| {
                    let audio = window.session.audio.status();
                    window.transport_bar(ui, &audio);
                },
            );
            output.textures_delta.clear();
            output
        };
        let mut click = |window: &mut Window, label| {
            let output = frame(window, Vec::new());
            let position = output
                .shapes
                .iter()
                .find_map(|painted| match &painted.shape {
                    Shape::Text(text) if text.galley.text() == label => {
                        Some(text.visual_bounding_rect().center())
                    }
                    _ => None,
                })
                .expect("transport button is visible");
            for pressed in [true, false] {
                frame(
                    window,
                    vec![
                        Event::PointerMoved(position),
                        Event::PointerButton {
                            pos: position,
                            button: PointerButton::Primary,
                            pressed,
                            modifiers: Modifiers::NONE,
                        },
                    ],
                );
            }
        };

        click(&mut window, "Record");
        assert!(window.session.scheduled_recording);
        assert!(matches!(
            window.session.audio.status().activity,
            Activity::Idle
        ));
        assert!(window.session.project.clips.is_empty());

        click(&mut window, "Play");
        assert!(window.notice.as_ref().is_some_and(|(message, error)| {
            *error && message.contains("before starting scheduled audio")
        }));
        assert_eq!(window.session.status().state, "stopped");

        click(&mut window, "Record armed");
        assert!(!window.session.scheduled_recording);
        click(&mut window, "Play");
        assert_eq!(window.session.status().state, "playing");
        assert!(matches!(
            window.session.audio.status().activity,
            Activity::Idle
        ));
    }
}
