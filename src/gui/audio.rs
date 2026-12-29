use super::{
    Window,
    brand::{CYAN, ORANGE},
};
use eframe::egui::{self, RichText};
use loopforge::{
    audio::{Activity, AudioSettings, AudioStatus, Devices, MAX_MASTER_DB, MIN_MASTER_DB},
    timeline::ClipId,
};

#[derive(Default)]
pub(super) struct Controls {
    devices: Option<Result<Devices, String>>,
    pub settings: AudioSettings,
    pub clip: Option<ClipId>,
}

impl Window {
    fn manual_record_button(&mut self, ui: &mut egui::Ui, status: &AudioStatus) {
        if matches!(status.activity, Activity::Recording { .. }) {
            if ui
                .button(RichText::new("Stop recording take").color(ORANGE))
                .clicked()
            {
                match self.session.finish_recording() {
                    Ok(id) => {
                        self.audio.clip = Some(id);
                        self.notice = Some((
                            "Take recorded. Save to keep the clip in the project.".into(),
                            false,
                        ));
                    }
                    Err(error) => self.notice = Some((error.to_string(), true)),
                }
            }
        } else if ui
            .add_enabled(
                self.track.is_some() && matches!(status.activity, Activity::Idle),
                egui::Button::new("Record take"),
            )
            .on_hover_text("Record a WAV independently of the timeline slots")
            .clicked()
            && let Some(track) = self.track
        {
            self.notice = self
                .session
                .record_audio(track)
                .err()
                .map(|error| (error.to_string(), true));
        }
    }

    pub(super) fn audio_panel(&mut self, ui: &mut egui::Ui, status: &AudioStatus) {
        egui::CollapsingHeader::new("Audio devices and takes").show(ui, |ui| {
            if self.audio.devices.is_none() {
                self.refresh_devices();
            }
            let idle = matches!(status.activity, Activity::Idle);
            ui.add_enabled_ui(idle, |ui| {
                ui.horizontal(|ui| {
                    if ui.button("Refresh devices").clicked() {
                        self.refresh_devices();
                    }
                    match self.audio.devices.as_ref() {
                        Some(Ok(devices)) => {
                            let available = [
                                (
                                    "Input",
                                    &devices.inputs,
                                    &mut self.audio.settings.input_device,
                                ),
                                (
                                    "Output",
                                    &devices.outputs,
                                    &mut self.audio.settings.output_device,
                                ),
                            ];
                            for (label, devices, selection) in available {
                                ui.label(label);
                                let name = selection.as_ref().map_or("System default", |id| {
                                    devices
                                        .iter()
                                        .find(|device| &device.id == id)
                                        .map_or("Unavailable", |device| device.name.as_str())
                                });
                                egui::ComboBox::from_id_salt(label)
                                    .selected_text(name)
                                    .width(165.0)
                                    .truncate()
                                    .show_ui(ui, |ui| {
                                        ui.selectable_value(selection, None, "System default");
                                        for device in devices {
                                            let label = format!(
                                                "{} · {} ch · {} Hz",
                                                device.name, device.channels, device.sample_rate
                                            );
                                            ui.selectable_value(
                                                selection,
                                                Some(device.id.clone()),
                                                label,
                                            );
                                        }
                                    });
                            }
                        }
                        Some(Err(message)) => {
                            ui.colored_label(ORANGE, message);
                        }
                        None => (),
                    }
                });
                ui.horizontal(|ui| {
                    let settings = &mut self.audio.settings;
                    ui.label("Input ch");
                    ui.add(egui::DragValue::new(&mut settings.input_channel).range(1..=u16::MAX));
                    optional_value(
                        ui,
                        "Rate",
                        &mut settings.sample_rate,
                        48_000,
                        8_000..=384_000,
                        " Hz",
                    );
                    optional_value(
                        ui,
                        "Buffer",
                        &mut settings.buffer_frames,
                        256,
                        16..=8192,
                        " frames",
                    );
                    ui.label("Recording offset");
                    ui.add(egui::DragValue::new(&mut settings.recording_offset_ms).range(-500..=500).suffix(" ms"))
                        .on_hover_text("Positive values move new scheduled takes earlier to compensate for device latency");
                    if ui.button("Apply").clicked() {
                        self.notice = Some(match self.session.audio.configure(settings.clone()) {
                            Ok(()) => ("Audio settings applied".into(), false),
                            Err(error) => (error.to_string(), true),
                        });
                    }
                });
            });
            ui.horizontal(|ui| {
                ui.label("Master");
                let mut gain_db = self.session.project.master_gain_db;
                if ui
                    .add(
                        egui::DragValue::new(&mut gain_db)
                            .range(MIN_MASTER_DB..=MAX_MASTER_DB)
                            .speed(0.25)
                            .fixed_decimals(1)
                            .suffix(" dB"),
                    )
                    .changed()
                    && let Err(error) = self.session.configure_master(gain_db)
                {
                    self.notice = Some((error.to_string(), true));
                }
                let diagnostics = self.session.audio.diagnostics();
                let peak = diagnostics.output_peak;
                let label = if peak > 0.0 {
                    format!("{:+.1} dBFS", 20.0 * peak.log10())
                } else {
                    "−∞ dBFS".into()
                };
                ui.add(
                    egui::ProgressBar::new(peak.min(1.0))
                        .desired_width(140.0)
                        .text(label)
                        .fill(if peak > 1.0 { ORANGE } else { CYAN }),
                )
                .on_hover_text("Output peak before clipping");
            });
            ui.horizontal(|ui| {
                self.manual_record_button(ui, status);
                ui.separator();
                let clips = &self.session.project.clips;
                if self
                    .audio
                    .clip
                    .is_none_or(|id| clips.iter().all(|clip| clip.id != id))
                {
                    self.audio.clip = clips.last().map(|clip| clip.id);
                }
                let clip = clips.iter().find(|clip| Some(clip.id) == self.audio.clip);
                let take_picker = egui::ComboBox::from_id_salt("audio-take")
                    .width(176.0)
                    .truncate()
                    .selected_text(clip.map_or("No recorded takes", |clip| clip.name.as_str()))
                    .show_ui(ui, |ui| {
                        let mut selected = false;
                        for clip in clips {
                            let track = clip.track_id.and_then(|id| {
                                self.session
                                    .project
                                    .tracks
                                    .iter()
                                    .find(|track| track.id == id)
                            });
                            let label = track.map_or_else(
                                || clip.name.clone(),
                                |track| format!("{} · {}", clip.name, track.name),
                            );
                            selected |= ui.selectable_value(&mut self.audio.clip, Some(clip.id), label).clicked();
                        }
                        selected
                    });
                if take_picker.inner == Some(true) {
                    take_picker.response.request_focus();
                }
                let copy_take = ui.add_enabled(self.audio.clip.is_some(), egui::Button::new("Copy take"));
                if (copy_take.clicked() || (take_picker.response.has_focus()
                        && ui.input(|input| input.events.contains(&egui::Event::Copy))))
                    && let Some(id) = self.audio.clip
                {
                    self.copy_take(ui.ctx(), id, None);
                }
                if matches!(status.activity, Activity::Playing { .. }) {
                    if ui.button("Stop take").clicked() {
                        self.notice = self
                            .session
                            .audio
                            .stop_playback()
                            .err()
                            .map(|error| (error.to_string(), true));
                    }
                } else if ui
                    .add_enabled(
                        idle && self.audio.clip.is_some(),
                        egui::Button::new("Play take"),
                    )
                    .clicked()
                    && let Some(id) = self.audio.clip
                {
                    self.notice = self
                        .session
                        .play_audio(id)
                        .err()
                        .map(|error| (error.to_string(), true));
                }
                match &status.activity {
                    Activity::Idle | Activity::Timeline => (),
                    Activity::Recording {
                        device,
                        sample_rate,
                        ..
                    }
                    | Activity::Playing {
                        device,
                        sample_rate,
                        ..
                    } => {
                        ui.colored_label(CYAN, format!("{device} · {sample_rate} Hz"));
                    }
                }
            });
        });
        if let Some(error) = &status.last_error {
            ui.colored_label(ORANGE, error);
        }
    }

    fn refresh_devices(&mut self) {
        self.audio.devices = Some(
            self.session
                .audio
                .devices()
                .map_err(|error| error.to_string()),
        );
    }
}

fn optional_value(
    ui: &mut egui::Ui,
    name: &str,
    value: &mut Option<u32>,
    default: u32,
    range: std::ops::RangeInclusive<u32>,
    unit: &str,
) {
    let mut enabled = value.is_some();
    if ui
        .checkbox(&mut enabled, name)
        .on_hover_text("Override the device default")
        .changed()
    {
        *value = enabled.then_some(default);
    }
    if let Some(value) = value {
        ui.add(egui::DragValue::new(value).range(range).suffix(unit));
    }
}
