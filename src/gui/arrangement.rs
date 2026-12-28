use super::{
    Window,
    brand::{CYAN, ORANGE, RAISED, SURFACE},
};
use eframe::egui::{self, Align2, Color32, FontId, Rect, Sense, Stroke, StrokeKind, pos2, vec2};
use loopforge::{
    timeline::{SlotType, Track},
    transport::Tick,
};

const HEADER: f32 = 34.0;
const ROW: f32 = 84.0;
const BAR: f32 = 142.0;
const TRACK_PANEL: f32 = 270.0;

impl Window {
    pub(super) fn arrangement(&mut self, ui: &mut egui::Ui) {
        let visible_height = ui.available_height();
        egui::ScrollArea::vertical()
            .auto_shrink(false)
            .show(ui, |ui| {
                ui.spacing_mut().item_spacing.y = 0.0;
                ui.set_min_height(visible_height);
                ui.horizontal_top(|ui| {
                    ui.vertical(|ui| {
                        ui.set_width(TRACK_PANEL);
                        ui.allocate_ui(vec2(TRACK_PANEL, HEADER), |ui| {
                            ui.label(egui::RichText::new("Tracks").strong());
                        });
                        for track in &mut self.session.project.tracks {
                            ui.push_id(track.id.0, |ui| {
                                ui.allocate_ui(vec2(TRACK_PANEL, ROW), |ui| {
                                    self.session.dirty |= track_controls(ui, track);
                                });
                            });
                        }
                        if self.session.project.tracks.is_empty() {
                            ui.weak("Add an audio track to begin");
                        }
                    });

                    egui::ScrollArea::horizontal()
                        .auto_shrink(false)
                        .show(ui, |ui| self.timeline(ui));
                });
            });
    }

    fn timeline(&mut self, ui: &mut egui::Ui) {
        let count = self.session.project.timeline.bars;
        let width = BAR * count as f32;
        let height = HEADER + ROW * self.session.project.tracks.len() as f32;
        let (rect, response) = ui.allocate_exact_size(vec2(width, height), Sense::click());
        let painter = ui.painter_at(rect);
        let meter = self.session.project.time_signature;
        let x_at = |tick: Tick| rect.left() + BAR * (tick.0 as f32 / meter.bar_ticks() as f32);
        let y_at = |row: usize| rect.top() + HEADER + ROW * row as f32;

        painter.rect_filled(rect, 4.0, SURFACE);
        painter.rect_filled(
            Rect::from_min_max(rect.min, pos2(rect.right(), y_at(0))),
            4.0,
            RAISED,
        );
        let clip = painter.clip_rect();
        let first = ((clip.left() - rect.left()) / BAR).floor().max(0.0) as u32;
        let last = (((clip.right() - rect.left()) / BAR).ceil() as u32).min(count);
        for bar in first..last {
            let x = rect.left() + BAR * bar as f32;
            for beat in 0..meter.beats_per_bar {
                let beat_x = x + BAR * f32::from(beat) / f32::from(meter.beats_per_bar);
                let shade = if beat == 0 { 62 } else { 41 };
                painter.vline(
                    beat_x,
                    y_at(0)..=rect.bottom(),
                    Stroke::new(1.0, Color32::from_gray(shade)),
                );
            }
            painter.text(
                pos2(x + 8.0, rect.top() + 10.0),
                Align2::LEFT_TOP,
                (bar + 1).to_string(),
                FontId::monospace(13.0),
                Color32::LIGHT_GRAY,
            );
        }
        let active = self.session.scheduler_status();
        for (index, track) in self.session.project.tracks.iter().enumerate() {
            if y_at(index + 1) < clip.top() || y_at(index) > clip.bottom() {
                continue;
            }
            painter.hline(
                rect.x_range(),
                y_at(index),
                Stroke::new(1.0, Color32::from_gray(60)),
            );
            for slot in &track.slots {
                let slot_rect = Rect::from_min_max(
                    pos2(x_at(slot.start), y_at(index) + 10.0),
                    pos2(
                        x_at(Tick(slot.start.0 + slot.duration.0)),
                        y_at(index + 1) - 10.0,
                    ),
                );
                if !slot_rect.intersects(clip) || slot_rect.width() <= 0.0 {
                    continue;
                }
                let (fill, edge) = match slot.kind {
                    SlotType::RecordingTarget => (Color32::from_rgb(66, 39, 23), ORANGE),
                    SlotType::PlaybackSlot => (Color32::from_rgb(19, 57, 64), CYAN),
                    SlotType::EmptySlot => (
                        Color32::from_rgb(44, 49, 64),
                        Color32::from_rgb(160, 174, 197),
                    ),
                };
                painter.rect_filled(slot_rect, 4.0, fill);
                let active = active.as_ref().is_some_and(|timeline| {
                    timeline.recording_slots.contains(&slot.id)
                        || timeline.playback_slots.contains(&slot.id)
                });
                painter.rect_stroke(
                    slot_rect,
                    4.0,
                    Stroke::new(if active { 3.0 } else { 1.0 }, edge),
                    StrokeKind::Inside,
                );
                let label = slot
                    .clip_id
                    .and_then(|id| self.session.project.clips.iter().find(|clip| clip.id == id))
                    .map_or_else(|| slot.kind.label(), |clip| clip.name.as_str());
                painter.with_clip_rect(slot_rect).text(
                    slot_rect.left_top() + vec2(7.0, 9.0),
                    Align2::LEFT_TOP,
                    label,
                    FontId::proportional(13.0),
                    edge,
                );
            }
        }

        if response.clicked()
            && let Some(pointer) = response.interact_pointer_pos()
        {
            let bar = ((pointer.x - rect.left()) / BAR).clamp(0.0, count as f32);
            if pointer.y < y_at(0) {
                let tick = Tick((bar * meter.bar_ticks() as f32) as u64);
                if let Err(error) = self.session.seek(tick) {
                    self.notice = Some((error.to_string(), true));
                }
            } else {
                let row = ((pointer.y - y_at(0)) / ROW) as usize;
                if let Some(track) = self.session.project.tracks.get(row) {
                    self.track = Some(track.id);
                    self.slot_start = (bar as u32 + 1).min(count);
                }
            }
        }
        let tick = self.session.status().tick;
        let playhead = x_at(tick).min(rect.right() - 1.0);
        painter.vline(playhead, rect.top()..=rect.bottom(), Stroke::new(2.0, CYAN));
    }
}

fn track_controls(ui: &mut egui::Ui, track: &mut Track) -> bool {
    let mut changed = false;
    ui.horizontal(|ui| {
        let (marker, _) = ui.allocate_exact_size(vec2(5.0, 23.0), Sense::hover());
        let [red, green, blue] = track.color;
        ui.painter()
            .rect_filled(marker, 2.0, Color32::from_rgb(red, green, blue));
        changed |= ui
            .add(
                egui::TextEdit::singleline(&mut track.name)
                    .desired_width(187.0)
                    .hint_text("Track name"),
            )
            .changed();
        changed |= ui
            .color_edit_button_srgb(&mut track.color)
            .on_hover_text("Track color")
            .changed();
    });
    ui.horizontal(|ui| {
        changed |= ui
            .add(
                egui::DragValue::new(&mut track.gain_db)
                    .range(-60.0..=12.0)
                    .speed(0.2)
                    .fixed_decimals(1)
                    .suffix(" dB"),
            )
            .on_hover_text("Track gain")
            .changed();
        changed |= ui
            .add(
                egui::DragValue::new(&mut track.pan)
                    .range(-1.0..=1.0)
                    .speed(0.02)
                    .fixed_decimals(2)
                    .prefix("Pan "),
            )
            .changed();
    });
    ui.horizontal(|ui| {
        changed |= ui.toggle_value(&mut track.muted, "Mute").changed();
        changed |= ui.toggle_value(&mut track.solo, "Solo").changed();
        changed |= ui.toggle_value(&mut track.armed, "Arm").changed();
    });
    changed
}
