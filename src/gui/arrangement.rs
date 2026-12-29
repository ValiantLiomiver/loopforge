use super::{
    Window,
    brand::{CYAN, ORANGE, RAISED, SURFACE},
    waveforms::{Preview, Waveforms},
};
use eframe::egui::{
    self, Align2, Color32, FontId, Key, Modifiers, PointerButton, Rect, Sense, Stroke, StrokeKind,
    pos2, vec2,
};
use loopforge::{
    audio::Waveform,
    project::Project,
    session::TransportStatus,
    timeline::{ClipId, RecordingSlot, SlotId, SlotType, Track, TrackId},
    transport::{TICKS_PER_QUARTER, Tick},
};

const HEADER: f32 = 34.0;
const ROW: f32 = 84.0;
const TRACK_PANEL: f32 = 270.0;

#[derive(Clone, Copy)]
struct Drag {
    slot: SlotId,
    source_track: TrackId,
    source_tick: Tick,
    duration: Tick,
    grab_x: f32,
}

struct CopiedTake {
    clip: ClipId,
    duration: Option<Tick>,
    clipboard_text: String,
}

pub(super) struct Editor {
    selected: Option<SlotId>,
    copied_take: Option<CopiedTake>,
    paste_tick: Tick,
    source: Option<(TrackId, Tick)>,
    target_track: Option<TrackId>,
    target_tick: u64,
    drag: Option<Drag>,
    waveforms: Waveforms,
    bar_width: f32,
    follow: bool,
    scroll_x: f32,
    viewport_width: f32,
}

impl Editor {
    pub fn new(ctx: egui::Context) -> Self {
        Self {
            selected: None,
            copied_take: None,
            paste_tick: Tick(0),
            source: None,
            target_track: None,
            target_tick: 0,
            drag: None,
            waveforms: Waveforms::new(ctx),
            bar_width: 142.0,
            follow: true,
            scroll_x: 0.0,
            viewport_width: 0.0,
        }
    }

    pub fn reset(&mut self) {
        self.selected = None;
        self.copied_take = None;
        self.paste_tick = Tick(0);
        self.source = None;
        self.target_track = None;
        self.drag = None;
        self.scroll_x = 0.0;
        self.viewport_width = 0.0;
        self.waveforms.reset();
    }

    fn set_selection(&mut self, id: Option<SlotId>, project: &Project) {
        self.selected = id;
        self.source = id
            .and_then(|id| project.slot(id))
            .map(|slot| (slot.track_id, slot.start));
        self.target_track = self.source.map(|(track, _)| track);
        self.target_tick = self.source.map_or(0, |(_, tick)| tick.0);
        if let Some((_, tick)) = self.source {
            self.paste_tick = tick;
        }
    }
}

enum Edit {
    Move(SlotId, Option<TrackId>, Tick),
    Duplicate(SlotId, Option<TrackId>, Option<Tick>),
    Delete(SlotId),
}

impl Window {
    pub(super) fn copy_take(&mut self, ctx: &egui::Context, clip: ClipId, duration: Option<Tick>) {
        if let Some(take) = self
            .session
            .project
            .clips
            .iter()
            .find(|take| take.id == clip)
        {
            let clipboard_text = format!("Loopforge take #{}", clip.0);
            ctx.copy_text(clipboard_text.clone());
            self.editor.copied_take = Some(CopiedTake {
                clip,
                duration,
                clipboard_text,
            });
            self.notice = Some((format!("Copied {}", take.name), false));
        }
    }

    fn paste_take(&mut self) {
        let (Some(track), Some(take)) = (self.track, &self.editor.copied_take) else {
            return;
        };
        match self
            .session
            .paste_take(take.clip, track, self.editor.paste_tick, take.duration)
        {
            Ok(id) => {
                self.select_slot(Some(id));
                self.notice = None;
            }
            Err(error) => self.notice = Some((error.to_string(), true)),
        }
    }

    pub(super) fn create_slot(&mut self, track: TrackId, start: Tick) {
        let duration =
            Tick(u64::from(self.slot_bars) * self.session.project.time_signature.bar_ticks());
        match self
            .session
            .add_slot(track, start, duration, self.slot_kind)
        {
            Ok(id) => {
                self.select_slot(Some(id));
                self.notice = None;
            }
            Err(message) => self.notice = Some((message.into(), true)),
        }
    }

    fn select_slot(&mut self, id: Option<SlotId>) {
        self.editor.set_selection(id, &self.session.project);
        if let Some((track, tick)) = self.editor.source {
            self.track = Some(track);
            self.slot_start = (tick.0 / self.session.project.time_signature.bar_ticks() + 1) as u32;
        }
    }

    fn edit_slot(&mut self, edit: Edit) {
        let result = match edit {
            Edit::Move(id, track, start) => {
                self.session.move_slot(id, track, start).map(|()| Some(id))
            }
            Edit::Duplicate(id, track, start) => {
                self.session.duplicate_slot(id, track, start).map(Some)
            }
            Edit::Delete(id) => self.session.delete_slot(id).map(|()| None),
        };
        match result {
            Ok(id) => {
                self.select_slot(id);
                self.notice = None;
            }
            Err(message) => self.notice = Some((message.into(), true)),
        }
    }

    pub(super) fn arrangement_toolbar(&mut self, ui: &mut egui::Ui) {
        let slot = self
            .editor
            .selected
            .and_then(|id| self.session.project.slot(id));
        if slot.map(|slot| (slot.track_id, slot.start)) != self.editor.source {
            self.select_slot(slot.map(|slot| slot.id));
        }
        let mut selected = self.editor.selected;
        let mut edit = None;
        ui.horizontal_wrapped(|ui| {
            let project = &self.session.project;
            egui::ComboBox::from_id_salt("inspect-slot")
                .width(122.0)
                .truncate()
                .selected_text(selected.and_then(|id| project.slot(id)).map_or(
                    "Select slot".into(),
                    |slot| {
                        let (bar, beat) = project.time_signature.bar_beat(slot.start);
                        format!("Slot {} · {bar}.{beat}", slot.id.0)
                    },
                ))
                .show_ui(ui, |ui| {
                    for track in &project.tracks {
                        for slot in &track.slots {
                            let (bar, beat) = project.time_signature.bar_beat(slot.start);
                            ui.selectable_value(
                                &mut selected,
                                Some(slot.id),
                                format!(
                                    "{} · #{} · {bar}.{beat} · {}",
                                    track.name,
                                    slot.id.0,
                                    slot.kind.label()
                                ),
                            );
                        }
                    }
                });
            ui.separator();
            let may_edit = self.session.can_edit_slots();
            ui.add_enabled_ui(selected.is_some() && may_edit, |ui| {
                ui.label("To");
                let target = &mut self.editor.target_track;
                egui::ComboBox::from_id_salt("slot-destination")
                    .width(100.0)
                    .truncate()
                    .selected_text(
                        project
                            .tracks
                            .iter()
                            .find(|track| Some(track.id) == *target)
                            .map_or("Track", |track| track.name.as_str()),
                    )
                    .show_ui(ui, |ui| {
                        for track in &project.tracks {
                            ui.selectable_value(target, Some(track.id), &track.name);
                        }
                    });
                let max = selected
                    .and_then(|id| project.slot(id))
                    .map_or(0, |slot| project.end().0.saturating_sub(slot.duration.0));
                ui.add(
                    egui::DragValue::new(&mut self.editor.target_tick)
                        .range(0..=max)
                        .suffix(" ticks"),
                )
                .on_hover_text("Slot destination · 960 ticks per quarter note");
                if let Some(id) = self.editor.selected {
                    let start = Tick(self.editor.target_tick);
                    if ui.button("Move").clicked() {
                        edit = Some(Edit::Move(id, *target, start));
                    }
                    if ui
                        .button("Duplicate")
                        .on_hover_text("Use the destination or place the copy after the source")
                        .clicked()
                    {
                        let explicit = (self.editor.source != target.map(|track| (track, start)))
                            .then_some(start);
                        edit = Some(Edit::Duplicate(id, *target, explicit));
                    }
                    if ui
                        .button("Delete")
                        .on_hover_text("Remove the slot and keep its media")
                        .clicked()
                    {
                        edit = Some(Edit::Delete(id));
                    }
                }
            })
            .response
            .on_disabled_hover_text(if may_edit {
                "Select a slot to edit"
            } else {
                "Stop scheduled transport to edit slots"
            });
            ui.separator();
            ui.checkbox(&mut self.editor.follow, "Follow");
            ui.add(
                egui::DragValue::new(&mut self.editor.bar_width)
                    .prefix("Zoom ")
                    .range(64.0..=320.0)
                    .fixed_decimals(0),
            )
            .on_hover_text("Timeline points per bar");
        });
        if selected != self.editor.selected {
            self.select_slot(selected);
        } else if let Some(edit) = edit {
            self.edit_slot(edit);
        }
    }

    pub(super) fn arrangement(&mut self, ui: &mut egui::Ui) {
        self.editor
            .waveforms
            .prepare(self.session.saved_directory.as_deref());
        let visible_height = ui.available_height();
        let scroll = egui::scroll_area::ScrollSource::SCROLL_BAR
            | egui::scroll_area::ScrollSource::MOUSE_WHEEL;
        let status = self.session.status();
        let bar_width = self.editor.bar_width;
        let target = playhead_x(&self.session.project, &status, bar_width);
        let width = self.editor.viewport_width;
        let offset = self.editor.scroll_x;
        let follow = self.editor.follow
            && status.state == "playing"
            && width > 0.0
            && (target < offset || target > offset + width * 0.86);
        egui::ScrollArea::vertical()
            .auto_shrink(false)
            .scroll_source(scroll)
            .show(ui, |ui| {
                ui.spacing_mut().item_spacing.y = 0.0;
                ui.set_min_height(visible_height);
                ui.horizontal_top(|ui| {
                    let mut arm_change = None;
                    ui.vertical(|ui| {
                        ui.set_width(TRACK_PANEL);
                        ui.allocate_ui(vec2(TRACK_PANEL, HEADER), |ui| {
                            ui.label(egui::RichText::new("Tracks").strong());
                        });
                        for track in &mut self.session.project.tracks {
                            ui.push_id(track.id.0, |ui| {
                                ui.allocate_ui(vec2(TRACK_PANEL, ROW), |ui| {
                                    let (changed, armed, fx) = track_controls(ui, track);
                                    if fx {
                                        self.fx.open(track.id);
                                    }
                                    self.session.dirty |= changed;
                                    if let Some(armed) = armed {
                                        arm_change = Some((track.id, armed));
                                    }
                                });
                            });
                        }
                        if self.session.project.tracks.is_empty() {
                            ui.weak("Add an audio track to begin");
                        }
                    });
                    if let Some((track, armed)) = arm_change {
                        self.notice = self
                            .session
                            .set_track_arm(track, armed)
                            .err()
                            .map(|error| (error.to_string(), true));
                    }
                    let mut area = egui::ScrollArea::horizontal()
                        .id_salt("arrangement")
                        .auto_shrink(false)
                        .scroll_source(scroll);
                    if width == 0.0 {
                        area = area.horizontal_scroll_offset(0.0);
                    } else if follow && self.editor.drag.is_none() {
                        area = area.horizontal_scroll_offset((target - width * 0.24).max(0.0));
                    }
                    let output = area.show(ui, |ui| self.timeline(ui, target, visible_height));
                    self.editor.scroll_x = output.state.clamped_offset().x;
                    self.editor.viewport_width = output.inner_rect.width();
                });
            });
    }

    fn timeline(&mut self, ui: &mut egui::Ui, playhead: f32, visible_height: f32) {
        let project = &self.session.project;
        let meter = project.time_signature;
        let bar = self.editor.bar_width;
        let count = project.timeline.bars;
        let span = project.end();
        let tracks_bottom = HEADER + ROW * project.tracks.len() as f32;
        let (rect, _) = ui.allocate_exact_size(
            vec2(bar * count as f32, tracks_bottom.max(visible_height)),
            Sense::hover(),
        );
        let painter = ui.painter_at(rect);
        let clip = painter.clip_rect();
        let y_at = |row: usize| rect.top() + HEADER + ROW * row as f32;
        let x_at = |tick: Tick| rect.left() + bar * (tick.0 as f32 / meter.bar_ticks() as f32);
        let ruler = Rect::from_min_size(
            pos2(rect.left(), rect.top().max(clip.top())),
            vec2(rect.width(), HEADER),
        );
        let body = Rect::from_min_max(pos2(rect.left(), ruler.bottom()), rect.max);
        let body_painter = painter.with_clip_rect(body);
        let lane = ui.interact(
            body,
            ui.make_persistent_id("timeline-lanes"),
            Sense::click(),
        );
        let ruler_response =
            ui.interact(ruler, ui.make_persistent_id("time-ruler"), Sense::click());
        ruler_response.widget_info(|| {
            egui::WidgetInfo::labeled(egui::accesskit::Role::Button, true, "Timeline ruler · seek")
        });
        let row_at = |y: f32| -> Option<usize> {
            let local = y - y_at(0);
            let row = (local / ROW) as usize;
            (y >= ruler.bottom() && local >= 0.0 && row < project.tracks.len()).then_some(row)
        };

        painter.rect_filled(rect, 4.0, SURFACE);
        for (index, track) in project.tracks.iter().enumerate() {
            if y_at(index + 1) < body_painter.clip_rect().top() || y_at(index) > clip.bottom() {
                continue;
            }
            let fill = if Some(track.id) == self.track {
                Color32::from_rgb(25, 33, 39)
            } else if index % 2 == 0 {
                SURFACE
            } else {
                Color32::from_rgb(22, 25, 31)
            };
            body_painter.rect_filled(
                Rect::from_min_max(
                    pos2(rect.left(), y_at(index)),
                    pos2(rect.right(), y_at(index + 1)),
                ),
                0.0,
                fill,
            );
            body_painter.hline(
                rect.x_range(),
                y_at(index + 1),
                Stroke::new(1.0, Color32::from_gray(52)),
            );
        }
        painter.rect_filled(ruler, 0.0, RAISED);
        if let Some(window) = project.active_loop() {
            let start = x_at(window.start);
            let end = x_at(window.end);
            body_painter.rect_filled(
                Rect::from_min_max(pos2(start, ruler.bottom()), pos2(end, rect.bottom())),
                0.0,
                CYAN.gamma_multiply(0.055),
            );
            painter.hline(start..=end, ruler.top() + 2.0, Stroke::new(3.0, CYAN));
            for x in [start, end] {
                painter.vline(x, ruler.top()..=ruler.top() + 7.0, Stroke::new(2.0, CYAN));
            }
        }
        painter.hline(
            rect.x_range(),
            ruler.bottom(),
            Stroke::new(1.0, Color32::from_gray(64)),
        );
        let first = ((clip.left() - rect.left()) / bar).floor().max(0.0) as u32;
        let last = (((clip.right() - rect.left()) / bar).ceil() as u32).min(count);
        for index in first..last {
            let x = rect.left() + bar * index as f32;
            for beat in 0..meter.beats_per_bar {
                let beat_x = x + bar * f32::from(beat) / f32::from(meter.beats_per_bar);
                let shade = if beat == 0 { 66 } else { 41 };
                let stroke = Stroke::new(1.0, Color32::from_gray(shade));
                body_painter.vline(beat_x, ruler.bottom()..=rect.bottom(), stroke);
                let marker = if beat == 0 { 9.0 } else { 5.0 };
                painter.vline(beat_x, ruler.bottom() - marker..=ruler.bottom(), stroke);
            }
            painter.text(
                pos2(x + 8.0, ruler.top() + 8.0),
                Align2::LEFT_TOP,
                (index + 1).to_string(),
                FontId::monospace(13.0),
                Color32::LIGHT_GRAY,
            );
        }

        let can_edit = self.session.can_edit_slots();
        let active = self.session.scheduler_status();
        let mut selection = None;
        let mut edit = None;
        let mut copy = None;
        let mut paste_focus = lane.has_focus() || ruler_response.has_focus();
        for (index, track) in project.tracks.iter().enumerate() {
            if y_at(index + 1) < body_painter.clip_rect().top() || y_at(index) > clip.bottom() {
                continue;
            }
            for slot in &track.slots {
                let slot_rect = slot_rect(
                    x_at(slot.start),
                    x_at(Tick(slot.start.0 + slot.duration.0)),
                    y_at(index),
                );
                let hit = slot_rect.intersect(body_painter.clip_rect());
                if !hit.is_positive() {
                    continue;
                }
                let selected = Some(slot.id) == self.editor.selected;
                let active = active.as_ref().is_some_and(|timeline| {
                    timeline.recording_slots.contains(&slot.id)
                        || timeline.playback_slots.contains(&slot.id)
                });
                let audio_clip = slot
                    .clip_id
                    .and_then(|id| project.clips.iter().find(|clip| clip.id == id));
                let label = audio_clip.map_or_else(|| slot.kind.label(), |clip| clip.name.as_str());
                let response = ui.interact(
                    hit,
                    ui.make_persistent_id(("slot", slot.id.0)),
                    if can_edit {
                        Sense::click_and_drag()
                    } else {
                        Sense::click()
                    },
                );
                response.widget_info(|| {
                    egui::WidgetInfo::selected(
                        egui::accesskit::Role::Button,
                        true,
                        selected,
                        format!("{} · {label}", slot.kind.label()),
                    )
                });
                if response.clicked() || response.drag_started_by(PointerButton::Primary) {
                    selection = Some(slot.id);
                    response.request_focus();
                }
                if can_edit
                    && response.drag_started_by(PointerButton::Primary)
                    && let Some(origin) = ui.input(|input| input.pointer.press_origin())
                {
                    self.editor.drag = Some(Drag {
                        slot: slot.id,
                        source_track: track.id,
                        source_tick: slot.start,
                        duration: slot.duration,
                        grab_x: origin.x - slot_rect.left(),
                    });
                }
                if response.has_focus() && self.editor.drag.is_none() {
                    paste_focus = true;
                    if let Some(take) = audio_clip
                        && ui.input(|input| input.events.contains(&egui::Event::Copy))
                    {
                        copy = Some((take.id, slot.duration));
                    }
                }
                if can_edit && response.has_focus() && self.editor.drag.is_none() {
                    if ui.input_mut(|input| {
                        input.consume_key(Modifiers::NONE, Key::Delete)
                            || input.consume_key(Modifiers::NONE, Key::Backspace)
                    }) {
                        edit = Some(Edit::Delete(slot.id));
                    } else if ui.input_mut(|input| input.consume_key(Modifiers::COMMAND, Key::D)) {
                        edit = Some(Edit::Duplicate(slot.id, None, None));
                    }
                }

                let (fill, edge) = slot_colors(slot);
                let border = if selected { Color32::WHITE } else { edge };
                body_painter.rect_filled(slot_rect, 5.0, fill);
                body_painter.rect_stroke(
                    slot_rect,
                    5.0,
                    Stroke::new(if selected || active { 2.0 } else { 1.0 }, border),
                    StrokeKind::Inside,
                );
                body_painter.with_clip_rect(slot_rect.shrink(2.0)).text(
                    slot_rect.left_top() + vec2(7.0, 6.0),
                    Align2::LEFT_TOP,
                    label,
                    FontId::proportional(13.0),
                    edge,
                );
                let mut tip = format!(
                    "{} · #{}, tick {} · {} ticks",
                    slot.kind.label(),
                    slot.id.0,
                    slot.start.0,
                    slot.duration.0
                );
                if let Some(audio_clip) = audio_clip {
                    match self.editor.waveforms.get(audio_clip) {
                        Some(Preview::Ready(waveform)) => {
                            let seconds = waveform.frames as f64 / f64::from(waveform.sample_rate);
                            let ticks =
                                seconds * f64::from(project.bpm) * TICKS_PER_QUARTER as f64 / 60.0;
                            let width = (ticks * f64::from(bar) / meter.bar_ticks() as f64) as f32;
                            let waveform_painter = body_painter.with_clip_rect(slot_rect);
                            paint_waveform(&waveform_painter, slot_rect, waveform, width, edge);
                        }
                        Some(Preview::Failed(error)) => {
                            tip.push_str(&format!("\nWaveform unavailable: {error}"))
                        }
                        Some(Preview::Pending) | None => tip.push_str("\nWaveform loading"),
                    }
                }
                response
                    .on_hover_cursor(if can_edit {
                        egui::CursorIcon::Grab
                    } else {
                        egui::CursorIcon::PointingHand
                    })
                    .on_hover_text(tip);
            }
        }

        let (pointer, released, held, escape, shift) = ui.input(|input| {
            (
                input.pointer.interact_pos(),
                input.pointer.button_released(PointerButton::Primary),
                input.pointer.button_down(PointerButton::Primary),
                input.key_pressed(Key::Escape),
                input.modifiers.shift,
            )
        });
        if let Some(drag) = self.editor.drag {
            let source = project
                .slot(drag.slot)
                .map(|slot| (slot.track_id, slot.start));
            if escape
                || !can_edit
                || source != Some((drag.source_track, drag.source_tick))
                || (!held && !released)
            {
                self.editor.drag = None;
            } else if let Some(pointer) = pointer
                && clip.contains(pointer)
                && let Some(row) = row_at(pointer.y)
            {
                let start = snapped_tick(
                    pointer.x - drag.grab_x - rect.left(),
                    bar,
                    meter.bar_ticks(),
                    if shift { 1 } else { meter.beat_ticks() },
                    span.0.saturating_sub(drag.duration.0),
                );
                let ghost = slot_rect(
                    x_at(start),
                    x_at(Tick(start.0 + drag.duration.0)),
                    y_at(row),
                );
                body_painter.rect_filled(ghost, 5.0, CYAN.gamma_multiply(0.20));
                body_painter.rect_stroke(ghost, 5.0, Stroke::new(2.0, CYAN), StrokeKind::Inside);
                ui.ctx().set_cursor_icon(egui::CursorIcon::Grabbing);
                if released {
                    edit = Some(Edit::Move(drag.slot, Some(project.tracks[row].id), start));
                }
            }
            if released {
                self.editor.drag = None;
            }
        }

        let paste = paste_focus && self.editor.drag.is_none()
            && self.editor.copied_take.as_ref().is_some_and(|take| ui.input(|input| {
                input.events.iter().any(|event| matches!(event, egui::Event::Paste(text) if text == &take.clipboard_text))
            }));

        if edit.is_some() || selection.is_some() || ruler_response.clicked() || lane.clicked() {
            ui.ctx().request_repaint();
        }
        if paste {
            self.paste_take();
            if let Some(id) = self.editor.selected {
                let widget = ui.make_persistent_id(("slot", id.0));
                ui.memory_mut(|memory| memory.request_focus(widget));
            }
        } else if let Some(edit) = edit {
            self.edit_slot(edit);
            if let Some(id) = self.editor.selected {
                let widget = ui.make_persistent_id(("slot", id.0));
                ui.memory_mut(|memory| memory.request_focus(widget));
            }
        } else if let Some(id) = selection {
            self.select_slot(Some(id));
        } else if ruler_response.clicked()
            && let Some(pointer) = ruler_response.interact_pointer_pos()
        {
            let tick = snapped_tick(pointer.x - rect.left(), bar, meter.bar_ticks(), 1, span.0);
            ruler_response.request_focus();
            self.editor.paste_tick = tick;
            if let Err(error) = self.session.seek(tick) {
                self.notice = Some((error.to_string(), true));
            }
        } else if lane.clicked()
            && let Some(pointer) = lane.interact_pointer_pos()
            && let Some(row) = row_at(pointer.y)
        {
            let track = project.tracks[row].id;
            self.select_slot(None);
            self.track = Some(track);
            lane.request_focus();
            self.slot_start = (((pointer.x - rect.left()) / bar).floor() as u32 + 1).min(count);
            self.editor.paste_tick = snapped_tick(
                pointer.x - rect.left(),
                bar,
                meter.bar_ticks(),
                if shift { 1 } else { meter.beat_ticks() },
                span.0,
            );
            if can_edit && lane.double_clicked() {
                self.create_slot(track, self.editor.paste_tick);
            }
        }

        if let Some((clip, duration)) = copy {
            self.copy_take(ui.ctx(), clip, Some(duration));
        }

        let playhead = (rect.left() + playhead).clamp(rect.left(), rect.right() - 0.5);
        painter.vline(
            playhead,
            ruler.top()..=rect.bottom(),
            Stroke::new(1.5, CYAN),
        );
        painter.add(egui::Shape::convex_polygon(
            vec![
                pos2(playhead - 5.0, ruler.top()),
                pos2(playhead + 5.0, ruler.top()),
                pos2(playhead, ruler.top() + 7.0),
            ],
            CYAN,
            Stroke::NONE,
        ));
    }
}

fn playhead_x(project: &Project, status: &TransportStatus, bar_width: f32) -> f32 {
    let ticks = status.sample_frame as f64 * f64::from(project.bpm) * TICKS_PER_QUARTER as f64
        / (60.0 * f64::from(status.sample_rate));
    (ticks.min(project.end().0 as f64) * f64::from(bar_width)
        / project.time_signature.bar_ticks() as f64) as f32
}

fn snapped_tick(x: f32, bar_width: f32, bar_ticks: u64, step: u64, max: u64) -> Tick {
    let steps = f64::from(x) * bar_ticks as f64 / (f64::from(bar_width) * step as f64);
    Tick(
        (steps.round().max(0.0) as u64)
            .saturating_mul(step)
            .min(max),
    )
}

fn slot_rect(left: f32, right: f32, y: f32) -> Rect {
    Rect::from_min_max(
        pos2(left, y + 7.0),
        pos2(right.max(left + 1.0), y + ROW - 7.0),
    )
}

fn slot_colors(slot: &RecordingSlot) -> (Color32, Color32) {
    match slot.kind {
        SlotType::RecordingTarget => (Color32::from_rgb(66, 39, 23), ORANGE),
        SlotType::PlaybackSlot => (Color32::from_rgb(19, 57, 64), CYAN),
        SlotType::EmptySlot => (
            Color32::from_rgb(44, 49, 64),
            Color32::from_rgb(160, 174, 197),
        ),
    }
}

fn paint_waveform(
    painter: &egui::Painter,
    slot: Rect,
    waveform: &Waveform,
    playback_width: f32,
    color: Color32,
) {
    let plot = Rect::from_min_max(
        pos2(slot.left(), slot.top() + 27.0),
        pos2(
            slot.right().min(slot.left() + playback_width),
            slot.bottom() - 5.0,
        ),
    );
    let visible = plot.intersect(painter.clip_rect());
    if !visible.is_positive() || playback_width <= 0.0 {
        return;
    }
    let peak_width = playback_width * waveform.frames_per_peak as f32 / waveform.frames as f32;
    let mid = plot.center().y;
    let height = plot.height() * 0.46;
    painter.hline(
        visible.x_range(),
        mid,
        Stroke::new(1.0, color.gamma_multiply(0.35)),
    );
    let step = 2.0;
    let mut x = plot.left() + ((visible.left() - plot.left()) / step).floor() * step;
    while x < visible.right() {
        let fraction = (x - plot.left()) / peak_width;
        let first = (fraction.floor() as usize).min(waveform.peaks.len());
        let last =
            (((x + step - plot.left()) / peak_width).ceil() as usize).min(waveform.peaks.len());
        if let Some(peaks) = waveform.peaks.get(first..last)
            && !peaks.is_empty()
        {
            let [low, high] = peaks
                .iter()
                .fold([1.0_f32, -1.0_f32], |[low, high], [min, max]| {
                    [low.min(*min), high.max(*max)]
                });
            painter.vline(
                (x + 1.0).min(visible.right()),
                (mid - high * height)..=(mid - low * height + 1.0),
                Stroke::new(1.0, color.gamma_multiply(0.84)),
            );
        }
        x += step;
    }
}
fn track_controls(ui: &mut egui::Ui, track: &mut Track) -> (bool, Option<bool>, bool) {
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
    let mut armed = track.armed;
    let mut fx = false;
    ui.horizontal(|ui| {
        changed |= ui.toggle_value(&mut track.muted, "Mute").changed();
        changed |= ui.toggle_value(&mut track.solo, "Solo").changed();
        ui.toggle_value(&mut armed, "Arm");
        fx = ui
            .button(format!("FX ({})", track.effects.effects.len()))
            .clicked();
    });
    (changed, (armed != track.armed).then_some(armed), fx)
}

#[cfg(test)]
mod tests {
    use super::*;
    use egui::{Event, Pos2, RawInput};

    struct UiTest {
        window: Window,
        ctx: egui::Context,
        time: f64,
    }

    impl UiTest {
        fn frame(&mut self, events: Vec<Event>) -> egui::FullOutput {
            self.time += 0.02;
            let mut output = self.ctx.run_ui(
                RawInput {
                    screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(1200.0, 460.0))),
                    time: Some(self.time),
                    focused: true,
                    events,
                    ..Default::default()
                },
                |ui| self.window.arrangement(ui),
            );
            output.textures_delta.clear();
            output
        }

        fn point(&mut self, pos: Pos2, pressed: bool) {
            self.frame(vec![
                Event::PointerMoved(pos),
                Event::PointerButton {
                    pos,
                    button: PointerButton::Primary,
                    pressed,
                    modifiers: Modifiers::NONE,
                },
            ]);
        }

        fn key(&mut self, key: Key, modifiers: Modifiers) {
            self.frame(vec![Event::Key {
                key,
                physical_key: None,
                pressed: true,
                repeat: false,
                modifiers,
            }]);
            self.frame(vec![Event::Key {
                key,
                physical_key: None,
                pressed: false,
                repeat: false,
                modifiers,
            }]);
        }
    }

    #[test]
    fn clipboard_pastes_the_same_take_into_another_track() {
        let ctx = egui::Context::default();
        let mut window = Window::new(&ctx, None, super::super::brand::logo().unwrap());
        let target = window.session.project.add_track().unwrap();
        let track = TrackId(1);
        let id = ClipId(1);
        window
            .session
            .project
            .clips
            .push(loopforge::timeline::AudioClip {
                id,
                track_id: Some(track),
                name: "Take 1".into(),
                path: "media/take.wav".into(),
            });
        let source = window
            .session
            .paste_take(id, track, Tick(0), Some(Tick(3840)))
            .unwrap();
        let mut app = UiTest {
            window,
            ctx,
            time: 0.0,
        };
        let frame = app.frame(Vec::new());
        let lane = frame
            .shapes
            .iter()
            .find_map(|shape| match &shape.shape {
                egui::Shape::Rect(shape)
                    if shape.fill == Color32::from_rgb(25, 33, 39)
                        && shape.rect.height() == ROW =>
                {
                    Some(shape.rect)
                }
                _ => None,
            })
            .unwrap();
        let point = lane.left_top() + vec2(30., ROW / 2.);
        app.point(point, true);
        app.point(point, false);
        assert_eq!(app.window.editor.selected, Some(source));
        let copied = app
            .frame(vec![Event::Copy])
            .platform_output
            .commands
            .into_iter()
            .find_map(|command| match command {
                egui::OutputCommand::CopyText(text) => Some(text),
                _ => None,
            })
            .expect("copy places a take reference on the clipboard");

        let point = lane.left_top() + vec2(app.window.editor.bar_width + 12., ROW * 1.5);
        app.point(point, true);
        app.point(point, false);
        assert_eq!(app.window.track, Some(target));
        app.frame(vec![Event::Paste("unrelated clipboard text".into())]);
        assert!(app.window.session.project.tracks[1].slots.is_empty());
        app.frame(vec![Event::Paste(copied)]);
        let slot = &app.window.session.project.tracks[1].slots[0];
        assert_eq!(
            (slot.track_id, slot.start, slot.duration),
            (target, Tick(3840), Tick(3840))
        );
        assert_eq!(slot.clip_id, Some(id));
        assert_eq!(slot.kind, SlotType::PlaybackSlot);
        assert!(slot.pinned_take);
        assert_eq!(app.window.session.project.clips.len(), 1);
    }

    #[test]
    fn double_click_drag_duplicate_and_delete_operate_on_the_same_slot_model() {
        let ctx = egui::Context::default();
        let mut window = Window::new(&ctx, None, super::super::brand::logo().unwrap());
        let next_track = window.session.project.add_track().unwrap();
        let mut app = UiTest {
            window,
            ctx,
            time: 0.0,
        };
        let frame = app.frame(Vec::new());
        let lane = frame
            .shapes
            .iter()
            .find_map(|shape| match &shape.shape {
                egui::Shape::Rect(shape)
                    if shape.fill == Color32::from_rgb(25, 33, 39)
                        && shape.rect.height() == ROW =>
                {
                    Some(shape.rect)
                }
                _ => None,
            })
            .expect("first track lane is visible");
        let spot = lane.left_top() + vec2(6.0, ROW * 0.5);
        for _ in 0..2 {
            app.point(spot, true);
            app.point(spot, false);
        }
        let source = app
            .window
            .editor
            .selected
            .expect("double click creates and selects a slot");
        assert_eq!(
            app.window.session.project.slot(source).unwrap().start,
            Tick(0)
        );

        app.frame(Vec::new());
        let origin = lane.left_top() + vec2(50.0, ROW * 0.5);
        let target = origin + vec2(app.window.editor.bar_width, ROW);
        app.point(origin, true);
        app.frame(vec![Event::PointerMoved(origin + vec2(40.0, 20.0))]);
        app.frame(vec![Event::PointerMoved(target)]);
        app.point(target, false);
        app.frame(Vec::new());
        let moved = app.window.session.project.slot(source).unwrap();
        assert_eq!(moved.track_id, next_track);
        assert_eq!(moved.start, Tick(3840));

        app.key(Key::D, Modifiers::COMMAND);
        let copy = app
            .window
            .editor
            .selected
            .expect("keyboard duplicate selects the copy");
        assert_ne!(copy, source);
        assert_eq!(
            app.window.session.project.slot(copy).unwrap().start,
            Tick(7680)
        );
        app.key(Key::Delete, Modifiers::NONE);
        assert!(app.window.session.project.slot(copy).is_none());
        assert!(app.window.session.project.slot(source).is_some());

        app.window.session.play().unwrap();
        app.window.session.seek(Tick(3840 * 10)).unwrap();
        app.frame(Vec::new());
        assert!(
            app.window.editor.scroll_x > 0.0,
            "follow scrolls to the running playhead"
        );
    }
}
