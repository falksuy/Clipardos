use std::collections::HashMap;
use std::path::PathBuf;
use std::time::Instant;

use eframe::egui::{self, Align2, Color32, CursorIcon, FontId, Pos2, Rangef, Rect, Sense, Shape, Stroke};

use crate::ui_kit::theme::*;
use super::super::library;
use super::super::media::Curve;
use super::super::timeline::{Faded, Piece, TrackKind, Trimmed};
use super::super::EditorApp;
use super::{band_rows, fmt_len, fmt_ruler, lane_heights, AUTO_SCROLL, EDGE, FADE_GRIP, GRIP, GRIP_OUT, LANE_GAP, MARKER_W, PAD, RULER_H, SCROLLBAR_H, SEEK_EVERY, SNAP, ZOOM_MAX};

#[derive(Clone)]
pub(crate) enum Drag {
    None,

    Scrub,

    Trim { parts: Vec<Trimmed>, left: bool, press_x: f32, pps: f32, from: i64, snaps: Vec<i64> },

    Fade { parts: Vec<Faded>, out: bool, press_x: f32, pps: f32, from: i64, snaps: Vec<i64> },

    Move { id: u64, grab_dx: f32 },

    Marker { k: usize, before: Vec<i64> },
}

#[derive(Clone, Default)]
pub(crate) enum Menu {
    #[default]
    None,

    Clip { fades: Vec<(u64, bool)> },

    Marker(usize),

    Ruler(i64),
}

#[derive(Clone)]
pub(crate) struct LaneMap {
    pub x0: f32,
    pub pps: f32,
    pub rows: Vec<(usize, Rangef)>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Zone {

    Left,

    Body,

    Right,

    FadeIn,

    FadeOut,
}

impl Zone {

    fn grabs_edge(self) -> bool {
        self != Zone::Body
    }

    fn is_fade(self) -> bool {
        matches!(self, Zone::FadeIn | Zone::FadeOut)
    }

    fn right_side(self) -> bool {
        matches!(self, Zone::Right | Zone::FadeOut)
    }
}

impl EditorApp {

    pub(super) fn tracks_view(&mut self, ui: &mut egui::Ui, tracks_h: f32) -> f32 {
        let view_w = ui.available_width();
        let left = ui.cursor().min.x;
        let total = self.total();
        let total_s = (total as f32 / 1e7).max(1.0);

        let fit = ((view_w - 2.0 * PAD) / total_s).max(1.0);

        let frozen = match self.drag {
            Drag::Trim { pps, .. } | Drag::Fade { pps, .. } => Some(pps),
            _ => None,
        };

        let inside = ui.rect_contains_pointer(Rect::from_min_size(ui.cursor().min, egui::vec2(view_w, tracks_h + SCROLLBAR_H)));
        if inside {
            let (zoom_step, wheel, at) = ui.input(|i| (i.zoom_delta(), i.smooth_scroll_delta.y, i.pointer.hover_pos().map(|p| p.x)));
            if zoom_step != 1.0 {
                self.zoom_to = Some((self.zoom * zoom_step, at));
            } else if wheel != 0.0 {
                self.set_scroll = Some((self.scroll_x - wheel).max(0.0));
            }
        }

        if frozen.is_none() {
            if let Some((wanted, at)) = self.zoom_to.take() {
                self.apply_zoom(wanted.clamp(1.0, ZOOM_MAX), fit, at, left, view_w);
            }
        }

        let pps = frozen.unwrap_or(fit * self.zoom);
        let mut content_w = (total_s * pps + 2.0 * PAD).max(view_w);
        if frozen.is_some() {

            content_w = content_w.max(self.scroll_x + view_w);
        }

        let playhead_x = PAD + self.pos() as f32 / 1e7 * pps;
        let max_scroll = (content_w - view_w).max(0.0);
        if self.playing && max_scroll > 0.0 && (playhead_x > self.scroll_x + view_w - 60.0 || playhead_x < self.scroll_x) {
            self.set_scroll = Some((playhead_x - 80.0).clamp(0.0, max_scroll));
        }
        self.auto_scroll(ui, left, view_w, content_w);

        let mut area = egui::ScrollArea::horizontal().id_salt("tracks").auto_shrink([false, true]).vertical_scroll_offset(0.0);
        if let Some(x) = self.set_scroll.take() {
            area = area.horizontal_scroll_offset(x);
        }
        let out = area.show(ui, |ui| {
            let (rect, resp) = ui.allocate_exact_size(egui::vec2(content_w, tracks_h), Sense::click_and_drag());
            self.draw_lanes(ui, rect, &resp, pps);
            rect.top()
        });
        self.scroll_x = out.state.offset.x;
        out.inner
    }

    fn apply_zoom(&mut self, wanted: f32, fit: f32, at: Option<f32>, left: f32, view_w: f32) {
        let (before, after) = (fit * self.zoom, fit * wanted);
        let playhead_x = PAD + self.pos() as f32 / 1e7 * before - self.scroll_x;
        let focus = at.map_or(if (0.0..=view_w).contains(&playhead_x) { playhead_x } else { view_w / 2.0 }, |x| x - left);
        let seconds = (self.scroll_x + focus - PAD) / before;
        self.zoom = wanted;
        self.set_scroll = Some((PAD + seconds * after - focus).max(0.0));
    }

    fn auto_scroll(&mut self, ui: &egui::Ui, left: f32, view_w: f32, content_w: f32) {
        if matches!(self.drag, Drag::None) || !ui.input(|i| i.pointer.is_decidedly_dragging()) {
            return;
        }
        let Some(x) = ui.input(|i| i.pointer.interact_pos()).map(|p| p.x) else { return };

        let push = ((x - (left + view_w - EDGE)).max(0.0) - (left + EDGE - x).max(0.0)) / EDGE;
        let from = self.set_scroll.unwrap_or(self.scroll_x);
        let step = ui.input(|i| i.stable_dt).min(0.05);
        let to = (from + push.clamp(-1.0, 1.0) * AUTO_SCROLL * step).clamp(0.0, (content_w - view_w).max(0.0));
        if to != from {
            self.set_scroll = Some(to);
            ui.ctx().request_repaint();
        }
    }

    fn piece_positions(&mut self, ui: &egui::Ui, tx: impl Fn(i64) -> f32) -> Vec<Vec<(f32, f32)>> {
        let mut xs: Vec<Vec<(f32, f32)>> = self.tracks.iter().map(|t| t.clips.iter().map(|p| (tx(p.start), tx(p.end()))).collect()).collect();
        if let Drag::Trim { parts, left: true, .. } = &self.drag {
            if self.prefs.magnet {
                for part in parts {
                    let (ti, i) = part.at;
                    let shift = tx(self.tracks[ti].clips[i].src_in) - tx(part.orig.src_in);
                    for span in xs[ti].iter_mut().skip(i) {
                        span.0 += shift;
                        span.1 += shift;
                    }
                }
            }
        }
        if let Some((when, from)) = self.settle.take() {
            let progress = ((ui.input(|i| i.time) - when) as f32 / T_SETTLE).min(1.0);
            if progress < 1.0 {
                let left = 1.0 - ease_out(progress);
                for (track, spans) in self.tracks.iter().zip(xs.iter_mut()) {
                    for (piece, span) in track.clips.iter().zip(spans.iter_mut()) {
                        if let Some(&(_, offset)) = from.iter().find(|(id, _)| *id == piece.id) {
                            span.0 += offset * left;
                            span.1 += offset * left;
                        }
                    }
                }
                self.settle = Some((when, from));
                ui.ctx().request_repaint();
            }
        }
        xs
    }

    fn draw_lanes(&mut self, ui: &mut egui::Ui, rect: Rect, resp: &egui::Response, pps: f32) {
        let x0 = rect.left() + PAD;
        let tx = |t: i64| x0 + t as f32 / 1e7 * pps;
        let xt = |x: f32| ((x - x0) / pps * 1e7) as i64;
        let ruler = Rect::from_min_size(rect.min, egui::vec2(rect.width(), RULER_H));
        let (videos, audios) = (self.count(TrackKind::Video), self.count(TrackKind::Audio));
        let mut rows = band_rows(self, rect.top(), rect.height());

        let divider = self.lane_divider(ui, rect, &mut rows, videos, audios);
        let on_divider = divider.as_ref().is_some_and(|r| r.hovered() || r.dragged());
        let lanes_bottom = rows.last().map_or(ruler.bottom(), |r| r.1.max);
        let row_of = |ti: usize| rows.iter().find(|r| r.0 == ti).map(|r| r.1);
        let xs = self.piece_positions(ui, tx);

        self.drop_lane = Some(LaneMap { x0, pps, rows: rows.clone() });
        self.drop_ghost(ui, pps);

        let pointer = resp.interact_pointer_pos().or(resp.hover_pos());
        let corners: Vec<Vec<(f32, f32)>> = (0..self.tracks.len())
            .map(|ti| (0..self.tracks[ti].clips.len()).map(|i| { let (a, b) = self.fade_handles(ti, i); (tx(a), tx(b)) }).collect())
            .collect();

        let hit = |x: f32, y: f32| -> Option<(usize, usize, Zone)> {
            let &(ti, yr) = rows.iter().find(|(_, yr)| yr.contains(y))?;
            let spans = &xs[ti];
            if y <= yr.min + FADE_GRIP {
                for i in (0..spans.len()).rev() {
                    let (fade_in, fade_out) = corners[ti][i];
                    if (x - fade_out).abs() <= FADE_GRIP / 2.0 && x <= spans[i].1 + 2.0 {
                        return Some((ti, i, Zone::FadeOut));
                    }
                    if (x - fade_in).abs() <= FADE_GRIP / 2.0 && x >= spans[i].0 - 2.0 {
                        return Some((ti, i, Zone::FadeIn));
                    }
                }
            }
            (0..spans.len()).rev().find_map(|i| {
                let (start, end) = spans[i];

                let left_edge = if i == 0 || spans[i - 1].1 < start - 1.0 { start - GRIP_OUT } else { start };
                let right_edge = if i + 1 == spans.len() || spans[i + 1].0 > end + 1.0 { end + GRIP_OUT } else { end };
                if x < left_edge || x > right_edge {
                    return None;
                }
                let grip = ((end - start) / 3.0).min(GRIP);
                let zone = if x <= start + grip {
                    Zone::Left
                } else if x >= end - grip {
                    Zone::Right
                } else {
                    Zone::Body
                };
                Some((ti, i, zone))
            })
        };
        let markers = self.markers.clone();
        let marker_at = |h: Pos2| -> Option<usize> {
            if !ruler.contains(h) {
                return None;
            }
            let near = |k: usize| (tx(markers[k]) - h.x).abs();
            (0..markers.len()).filter(|&k| near(k) <= MARKER_W).min_by_key(|&k| near(k) as i64)
        };

        let pressed = resp.is_pointer_button_down_on() && ui.input(|i| i.pointer.primary_pressed());

        if pressed && pointer.is_some_and(|h| hit(h.x, h.y).is_none() && marker_at(h).is_none()) {
            self.drag = Drag::Scrub;
        }

        if resp.drag_started() {
            if matches!(self.drag, Drag::Scrub) {
                self.pause();
            }
            if matches!(self.drag, Drag::None) {
                self.begin_drag(ui, rect, resp, pps, &xs, &hit, &marker_at);
            }
        }
        if resp.is_pointer_button_down_on() {
            if let Some(h) = pointer {
                self.drag_motion(ui, rect, h, pps, xt, pressed);
            }
        } else if !matches!(self.drag, Drag::None) {
            self.finish_drag(ui, pointer, &rows, &xs, tx, xt);
        }

        if let Some(icon) = cursor_for(&self.drag, resp, on_divider, &hit, &marker_at, ruler) {
            ui.ctx().set_cursor_icon(icon);
        }

        if resp.secondary_clicked() {
            self.menu = match pointer {
                Some(h) if marker_at(h).is_some() => Menu::Marker(marker_at(h).unwrap_or(0)),
                Some(h) if ruler.contains(h) => Menu::Ruler(xt(h.x).clamp(0, self.total())),
                Some(h) => match hit(h.x, h.y) {
                    Some((ti, i, _)) => {
                        self.selected = Some(self.tracks[ti].clips[i].id);
                        Menu::Clip { fades: self.fades_at(&rows, &xs, h, xt(h.x)) }
                    }
                    None => Menu::None,
                },
                None => Menu::None,
            };
        }
        if !matches!(self.menu, Menu::None) {
            self.lane_menu(resp);
        }
        if resp.clicked() {
            if let Some(h) = pointer {
                match hit(h.x, h.y) {
                    Some((ti, i, _)) => self.selected = Some(self.tracks[ti].clips[i].id),
                    None if !ruler.contains(h) => self.selected = None,
                    None => {}
                }

                let target = marker_at(h).and_then(|k| self.markers.get(k).copied()).unwrap_or(xt(h.x)).clamp(0, self.total());
                if target != self.clock.pos() {
                    self.seek(target);
                }
            }
        }

        let xs = self.piece_positions(ui, tx);
        let painter = ui.painter_at(rect);
        let step = ruler_step(pps);
        painter.rect_filled(ruler, 0.0, RULER_BG);
        let mut second = 0.0f32;
        let last = (rect.width() - PAD) / pps;
        while second <= last {
            let x = x0 + second * pps;
            painter.line_segment([Pos2::new(x, ruler.bottom() - 10.0), Pos2::new(x, ruler.bottom())], Stroke::new(1.0_f32, ACCENT.gamma_multiply(0.85)));
            painter.text(Pos2::new(x + 5.0, ruler.top() + 21.0), Align2::LEFT_TOP, fmt_ruler(second), FontId::new(10.5, mono()), MUTED);
            let half = x + step * pps / 2.0;
            painter.line_segment([Pos2::new(half, ruler.bottom() - 3.0), Pos2::new(half, ruler.bottom())], Stroke::new(1.0_f32, LINE));
            second += step;
        }
        painter.hline(rect.x_range(), ruler.bottom(), Stroke::new(1.0_f32, LINE));
        let empty = self.is_empty();
        if empty {
            let top = rows.first().map_or(ruler.bottom(), |r| r.1.min);
            let bottom = rows.last().map_or(ruler.bottom(), |r| r.1.max);
            painter.rect_filled(Rect::from_min_max(Pos2::new(rect.left(), top), Pos2::new(rect.right(), bottom)), 6.0, TRACK_LANE);
        } else {
            for (_, yr) in &rows {
                painter.rect_filled(Rect::from_x_y_ranges(rect.x_range(), *yr), 4.0, TRACK_LANE);
                painter.hline(rect.x_range(), yr.min, Stroke::new(1.0_f32, Color32::from_white_alpha(4)));
            }
        }

        if empty {
            let empty = Rect::from_min_max(Pos2::new(x0 + 2.0, ruler.bottom() + LANE_GAP + 2.0), Pos2::new(rect.right() - PAD - 2.0, lanes_bottom - 2.0));
            painter.rect_filled(empty, 8.0, CARD.gamma_multiply(0.55));
            painter.rect_stroke(empty, 8.0, Stroke::new(1.0_f32, LINE));
            let icon = Pos2::new(empty.center().x, empty.center().y - 22.0);
            for s in glyph(Glyph::Film, icon, 26.0, ACCENT.gamma_multiply(0.75)) {
                painter.add(s);
            }
            painter.text(Pos2::new(empty.center().x, empty.center().y + 10.0), Align2::CENTER_CENTER, "Tu línea de tiempo está vacía", FontId::new(14.0, bold()), TEXT);
            painter.text(Pos2::new(empty.center().x, empty.center().y + 30.0), Align2::CENTER_CENTER, "Arrastrá un clip desde la biblioteca, desde Windows o hacé doble clic en uno", FontId::proportional(11.5), MUTED);
            self.drop_payload(ui, rect, &rows, x0, pps, resp);
            return;
        }

        let hovered = resp.hover_pos().and_then(|h| hit(h.x, h.y)).map(|(ti, i, _)| self.tracks[ti].clips[i].id);
        let mut missing: HashMap<PathBuf, Vec<usize>> = HashMap::new();

        {
            let info = self.loader.info.clone();
            let mut info = library::lock(&info);
            let moving = if let Drag::Move { id, .. } = self.drag { self.group(id) } else { Vec::new() };
            for (ti, track) in self.tracks.iter().enumerate() {
                let Some(yr) = row_of(ti) else { continue };
                let row = Rect::from_x_y_ranges(rect.x_range(), yr);
                let video = track.kind == TrackKind::Video;

                let alpha = if track.hidden || track.muted { 0.4 } else { 1.0 };
                let overlaps = track.overlaps();
                for (i, (piece, span)) in track.clips.iter().zip(&xs[ti]).enumerate() {
                    if moving.contains(&(ti, i)) {
                        continue;
                    }
                    let cards = piece_card(&painter, piece, info.get(&piece.path), *span, row, video, pps, self.is_selected(piece), alpha, overlaps[i]);
                    missing.entry(piece.path.clone()).or_default().extend(cards);
                }
                draw_crossfades(&painter, track, &xs[ti], row, pps, &moving, ti);

                for (i, piece) in track.clips.iter().enumerate() {
                    if moving.contains(&(ti, i)) || !(self.is_selected(piece) || hovered == Some(piece.id)) {
                        continue;
                    }
                    let band = Rect::from_x_y_ranges(Rangef::new(xs[ti][i].0 + 1.0, xs[ti][i].1 - 1.0), yr);
                    corner_handles(&painter, corners[ti][i], band);
                }
            }

            if let (Some((id, grab_dx, (ti, i))), Some(h)) = (self.moving(), pointer) {
                let kind = self.tracks[ti].kind;
                let to = rows.iter().find(|(k, yr)| yr.contains(h.y) && self.tracks[*k].kind == kind).map_or(ti, |r| r.0);
                let dx = h.x - grab_dx - xs[ti][i].0;
                for &(tj, j) in &moving {
                    let piece = &self.tracks[tj].clips[j];
                    let dest = if piece.id == id { to } else { tj };
                    let (a, b) = (xs[tj][j].0 + dx, xs[tj][j].1 + dx);
                    let row = Rect::from_x_y_ranges(rect.x_range(), row_of(dest).unwrap_or(rows[0].1));
                    if self.prefs.magnet {

                        let center = xt((a + b) / 2.0);
                        let others: Vec<usize> = (0..self.tracks[dest].clips.len()).filter(|&k| !moving.contains(&(dest, k))).collect();
                        let index = others.iter().filter(|&&k| self.tracks[dest].clips[k].start + self.tracks[dest].clips[k].len / 2 < center).count();
                        let bar = match others.get(index) {
                            Some(&k) => xs[dest][k].0,
                            None => others.last().map_or(x0, |&k| xs[dest][k].1),
                        };
                        painter.rect_filled(Rect::from_center_size(Pos2::new(bar - 1.0, row.center().y), egui::vec2(3.0, row.height() + 6.0)), 1.5, ACCENT_STRONG);
                    }
                    let video = self.tracks[dest].kind == TrackKind::Video;
                    let lifted = row.translate(egui::vec2(0.0, -4.0));
                    let cards = piece_card(&painter, piece, info.get(&piece.path), (a, b), lifted, video, pps, true, 0.75, self.tracks[tj].overlaps()[j]);
                    missing.entry(piece.path.clone()).or_default().extend(cards);
                }
            }
            for (path, cards) in missing {
                if let Some(entry) = info.get_mut(&path) {
                    entry.wanted = cards;
                }
            }
        }

        if let Some(t) = self.snap {
            painter.vline(tx(t), Rangef::new(ruler.bottom(), lanes_bottom), Stroke::new(1.0_f32, ACCENT_STRONG.gamma_multiply(0.85)));
        }

        if let (Drag::Fade { parts, out, .. }, Some(h)) = (&self.drag, pointer) {
            let (crossed, length) = self.fade_len(&parts[0], *out);
            let what = if crossed {
                "Fundido"
            } else if *out {
                "Se va en"
            } else {
                "Aparece en"
            };
            let text = painter.layout_no_wrap(format!("{what} {}", fmt_len(length)), FontId::proportional(12.0), WHITE);
            let box_rect = Rect::from_min_size(Pos2::new(h.x + 12.0, h.y - text.size().y - 12.0), text.size() + egui::vec2(12.0, 6.0));
            painter.rect_filled(box_rect, 4.0, BADGE);
            painter.galley(box_rect.min + egui::vec2(6.0, 3.0), text, WHITE);
        }

        if let Some(divider) = divider.filter(|_| on_divider) {
            let y = rows[videos - 1].1.max + LANE_GAP / 2.0;
            painter.hline(rect.x_range(), y, Stroke::new(2.0_f32, if divider.dragged() { TEXT } else { BORDER }));
        }

        self.drop_payload(ui, rect, &rows, x0, pps, resp);
        draw_markers(&painter, &self.markers, tx, ruler, lanes_bottom);
        draw_playhead(&painter, tx(self.pos()), ruler, lanes_bottom, rect, self.pos());
    }

    fn drop_payload(&mut self, ui: &egui::Ui, rect: Rect, rows: &[(usize, Rangef)], x0: f32, pps: f32, resp: &egui::Response) {
        let hovering = resp.dnd_hover_payload::<Vec<PathBuf>>();
        let dropping = resp.dnd_release_payload::<Vec<PathBuf>>();
        if hovering.is_none() && dropping.is_none() {
            return;
        }
        let Some(at) = ui.input(|i| i.pointer.hover_pos()) else { return };
        let Some(&(track, row)) = rows.iter().find(|(_, row)| row.contains(at.y)) else { return };
        let start = self.snap_drop(((at.x - x0) / pps * 1e7) as i64, pps).max(0);
        if let Some(paths) = &hovering {
            let painter = ui.painter_at(rect);
            let len = paths.first().and_then(|path| self.loader.known(path)).map_or(1_000_000, |info| info.duration.max(1));
            let span = Rect::from_min_max(Pos2::new(x0 + start as f32 / 1e7 * pps, row.min + 3.0), Pos2::new(x0 + (start + len) as f32 / 1e7 * pps, row.max - 3.0));
            painter.rect_filled(span, 6.0, ACCENT.gamma_multiply(0.22));
            painter.rect_stroke(span, 6.0, Stroke::new(1.5_f32, ACCENT));
            if let Some(name) = paths.first().map(|path| library::pretty_name(path)) {
                crate::ui_kit::theme::ensure_fonts(ui.ctx(), &[name.as_str()]);
                let label = one_line(&painter, name, FontId::new(12.0, bold()), (span.width() - 16.0).max(10.0));
                painter.galley(span.left_top() + egui::vec2(8.0, 6.0), label, WHITE);
            }
        }
        if let Some(paths) = dropping {
            let start = if self.is_empty() { 0 } else { start };
            let before = self.snapshot();
            let mut cursor = start;
            for path in paths.iter() {
                let len = self.loader.probe(path).map_or(0, |info| info.duration.max(1));
                self.add_to_timeline_at(path, track, cursor);
                cursor += len;
            }
            self.record_added(before);
        }
    }

    fn lane_divider(&mut self, ui: &mut egui::Ui, rect: Rect, rows: &mut Vec<(usize, Rangef)>, videos: usize, audios: usize) -> Option<egui::Response> {
        if audios == 0 {
            return None;
        }
        let y = rows[videos - 1].1.max;
        let band = Rect::from_min_max(Pos2::new(rect.left(), y - 2.0), Pos2::new(rect.right(), y + LANE_GAP + 2.0));
        let drag = ui.interact(band, ui.id().with("lane_split"), Sense::click_and_drag());
        if let Some(at) = drag.interact_pointer_pos().filter(|_| drag.dragged()) {
            let room = (rect.height() - RULER_H - (videos + audios) as f32 * LANE_GAP).max(1.0);
            let video_part = at.y - (rect.top() + RULER_H) - videos as f32 * LANE_GAP - LANE_GAP / 2.0;
            let (each_video, each_audio) = lane_heights(rect.height(), video_part / room, videos, audios);
            let total = each_video * videos as f32 + each_audio * audios as f32;
            self.prefs.lane_split = each_video * videos as f32 / total.max(1.0);
            *rows = band_rows(self, rect.top(), rect.height());
        }
        if drag.drag_stopped() {
            self.prefs.save();
        }
        Some(drag)
    }

    fn moving(&self) -> Option<(u64, f32, (usize, usize))> {
        match self.drag {
            Drag::Move { id, grab_dx } => self.find(id).map(|at| (id, grab_dx, at)),
            _ => None,
        }
    }

    fn begin_drag(
        &mut self,
        ui: &egui::Ui,
        rect: Rect,
        resp: &egui::Response,
        pps: f32,
        xs: &[Vec<(f32, f32)>],
        hit: &impl Fn(f32, f32) -> Option<(usize, usize, Zone)>,
        marker_at: &impl Fn(Pos2) -> Option<usize>,
    ) {
        let press = ui.input(|i| i.pointer.press_origin()).or(resp.interact_pointer_pos()).unwrap_or_default();
        let press_x = press.x - rect.left();
        self.drag_before = Some(self.tracks.clone());
        self.pause();
        let at_marker = marker_at(press);
        let first = hit(press.x, press.y);
        self.drag = match (at_marker, first) {
            (Some(k), _) => Drag::Marker { k, before: self.markers.clone() },
            (None, Some((ti, i, zone))) if zone.grabs_edge() => {
                let group = self.dragged(ti, i, ui.input(|i| i.modifiers.alt));
                let snaps = if self.prefs.magnet { self.snap_points(&group) } else { Vec::new() };
                let corners = self.fade_handles(ti, i);
                if zone.is_fade() {
                    let out = zone.right_side();
                    let from = if out { corners.1 } else { corners.0 };
                    Drag::Fade { parts: group.iter().map(|&a| self.start_fade(a, out)).collect(), out, press_x, pps, from, snaps }
                } else {
                    let left = !zone.right_side();
                    let piece = &self.tracks[ti].clips[i];
                    let from = if left { piece.start } else { piece.end() };
                    Drag::Trim { parts: self.start_trim(&group), left, press_x, pps, from, snaps }
                }
            }
            (None, Some((ti, i, _))) => Drag::Move { id: self.tracks[ti].clips[i].id, grab_dx: press.x - xs[ti][i].0 },
            (None, None) => Drag::Scrub,
        };
        if let (None, Some((ti, i, _))) = (at_marker, hit(press.x, press.y)) {
            self.selected = Some(self.tracks[ti].clips[i].id);
        }
    }

    fn drag_motion(&mut self, ui: &egui::Ui, rect: Rect, at: Pos2, pps: f32, xt: impl Fn(f32) -> i64, pressed: bool) {
        let throttle = self.last_seek.elapsed() > SEEK_EVERY;
        match self.drag.clone() {

            Drag::Scrub => {
                let t = xt(at.x).clamp(0, self.total());
                if self.scrub_t != Some(t) {
                    self.scrub_t = Some(t);
                    ui.ctx().request_repaint();
                }
                if t != self.clock.pos() {
                    if pressed || throttle {
                        self.scrub_seek(t);
                        self.last_seek = Instant::now();
                    } else {
                        ui.ctx().request_repaint_after(SEEK_EVERY);
                    }
                }
            }
            Drag::Trim { parts, left, press_x, from, snaps, .. } => {
                let moved = ((at.x - rect.left() - press_x) / pps * 1e7) as i64;
                let wanted = self.snapped(from, moved, &snaps, pps);
                self.trim(&parts, left, wanted);
                if throttle {
                    let piece = &self.tracks[parts[0].at.0].clips[parts[0].at.1];
                    let edge = if left { piece.start } else { piece.end() - self.frame_len(&piece.path) };
                    self.seek(edge);
                    self.last_seek = Instant::now();
                }
            }
            Drag::Fade { parts, out, press_x, from, snaps, .. } => {
                let moved = ((at.x - rect.left() - press_x) / pps * 1e7) as i64;
                let wanted = self.snapped(from, moved, &snaps, pps);
                for fade in &parts {
                    self.fade(fade, out, wanted);
                }
                if throttle {
                    let (start, end) = self.fade_handles(parts[0].at.0, parts[0].at.1);
                    self.seek(if out { end - self.frame_at_cursor() } else { start });
                    self.last_seek = Instant::now();
                }
            }
            Drag::Marker { k, .. } => {

                let mut snaps = if self.prefs.magnet { self.snap_points(&[]) } else { Vec::new() };
                if let Some(m) = self.markers.get(k) {
                    snaps.retain(|s| s != m);
                }
                let t = xt(at.x).clamp(0, self.total());
                let t = t + self.snapped(t, 0, &snaps, pps);
                if let Some(m) = self.markers.get_mut(k) {
                    *m = t;
                }
                if throttle {
                    self.seek(t);
                    self.last_seek = Instant::now();
                }
            }
            Drag::Move { .. } | Drag::None => {}
        }
    }

    fn finish_drag(&mut self, ui: &egui::Ui, pointer: Option<Pos2>, rows: &[(usize, Rangef)], xs: &[Vec<(f32, f32)>], tx: impl Fn(i64) -> f32, xt: impl Fn(f32) -> i64) {
        let before = self.drag_before.take();
        self.snap = None;
        match std::mem::replace(&mut self.drag, Drag::None) {
            Drag::Trim { parts, left, .. } => {
                let piece = &self.tracks[parts[0].at.0].clips[parts[0].at.1];
                let edge = if left { piece.start } else { piece.end() - self.frame_len(&piece.path) };
                self.commit(before, edge);
            }
            Drag::Fade { parts, out, .. } => {
                let (start, end) = self.fade_handles(parts[0].at.0, parts[0].at.1);
                self.commit(before, if out { end - self.frame_at_cursor() } else { start });
            }
            Drag::Move { id, grab_dx } => {
                if let (Some(h), Some((ti, _))) = (pointer, self.find(id)) {
                    let landing = h.x - grab_dx;

                    let kind = self.tracks[ti].kind;
                    let to = rows.iter().find(|(k, yr)| yr.contains(h.y) && self.tracks[*k].kind == kind).map_or(ti, |r| r.0);

                    let mut appeared: Vec<(u64, f32)> = Vec::new();
                    for (track, row) in self.tracks.iter().zip(xs) {
                        appeared.extend(track.clips.iter().zip(row).map(|(p, span)| (p.id, span.0)));
                    }
                    if let Some(seen) = appeared.iter_mut().find(|seen| seen.0 == id) {
                        seen.1 = landing;
                    }
                    if self.drop_piece(id, to, xt(landing)) {
                        let start = self.find(id).map_or(0, |(ti, i)| self.tracks[ti].clips[i].start);
                        self.commit(before, start);
                    }
                    if !reduced_motion() {
                        let from: Vec<(u64, f32)> = self
                            .tracks
                            .iter()
                            .flat_map(|t| t.clips.iter())
                            .filter_map(|p| appeared.iter().find(|seen| seen.0 == p.id).map(|seen| (p.id, seen.1 - tx(p.start))))
                            .collect();
                        self.settle = Some((ui.input(|i| i.time), from));
                    }
                }
            }
            Drag::Marker { before, .. } => {
                self.markers.sort_unstable();
                self.record_markers(before);
            }
            Drag::Scrub | Drag::None => {
                let t = pointer.map_or(self.pos(), |h| xt(h.x)).clamp(0, self.total());
                self.scrub_t = None;
                if t != self.clock.pos() {
                    self.seek(t);
                }
            }
        }
    }

    fn lane_menu(&mut self, resp: &egui::Response) {
        let menu = self.menu.clone();
        resp.context_menu(|ui| {
            menu_style(ui);
            match menu {
            Menu::Clip { fades } => self.clip_menu(ui, &fades),
            Menu::Marker(k) => {
                if ui.button("Saltar al marcador").clicked() {
                    if let Some(&m) = self.markers.get(k) {
                        self.seek(m);
                    }
                    ui.close_menu();
                }
                if ui.button("Borrar marcador").clicked() {
                    if k < self.markers.len() {
                        self.push_undo();
                        self.markers.remove(k);
                    }
                    ui.close_menu();
                }
            }
            Menu::Ruler(t) => {
                if ui.button("Poner un marcador acá").clicked() {
                    self.push_undo();
                    self.markers.push(t);
                    self.markers.sort_unstable();
                    ui.close_menu();
                }
            }
            Menu::None => {}
            }
        });
    }

    fn drop_ghost(&self, ui: &egui::Ui, pps: f32) {
        let Some(lane) = &self.drop_lane else { return };
        let Some(path) = ui.input(|i| i.raw.hovered_files.iter().find_map(|file| file.path.clone())) else { return };
        if !library::is_video(&path) || !path.is_file() {

            if let Some(at) = ui.input(|i| i.pointer.hover_pos()) {
                let name = path.file_name().map_or_else(String::new, |name| name.to_string_lossy().into_owned());
                let painter = ui.ctx().layer_painter(egui::LayerId::new(egui::Order::Tooltip, egui::Id::new("drop_ghost")));
                painter.text(at + egui::vec2(12.0, 10.0), Align2::LEFT_TOP, format!("«{name}» no es un video"), FontId::proportional(11.0), WARN);
            }
            return;
        }
        let Some(at) = ui.input(|i| i.pointer.hover_pos()) else { return };
        let Some((_, row)) = lane.rows.iter().find(|(_, row)| row.contains(at.y)) else { return };
        let duration = self.loader.probe(&path).map_or(5_000_000, |info| info.duration.max(1));
        let start = self.snap_drop(((at.x - lane.x0) / lane.pps * 1e7) as i64, pps);
        let from = lane.x0 + start as f32 / 1e7 * pps;
        let band = Rect::from_x_y_ranges(Rangef::new(from, from + (duration as f32 / 1e7_f32 * pps).max(6.0)), Rangef::new(row.min + 3.0, row.max - 3.0));
        let band = band.intersect(ui.clip_rect());
        if !band.is_positive() {
            return;
        }
        let painter = ui.ctx().layer_painter(egui::LayerId::new(egui::Order::Tooltip, egui::Id::new("drop_ghost")));
        painter.rect_filled(band, 6.0, ACCENT.gamma_multiply(0.22));
        painter.rect_stroke(band, 6.0, Stroke::new(1.0_f32, ACCENT));
        let name = path.file_name().map_or_else(String::new, |n| n.to_string_lossy().into_owned());
        painter.text(band.left_top() + egui::vec2(8.0, 5.0), Align2::LEFT_TOP, format!("{name} · {}", fmt_len(duration)), FontId::proportional(11.0), ACCENT_TEXT);
    }

    pub(super) fn snapped(&mut self, from: i64, dt: i64, snaps: &[i64], pps: f32) -> i64 {
        let limit = (SNAP / pps * 1e7) as i64;
        let gap = |s: &i64| (s - from - dt).abs();
        self.snap = snaps.iter().copied().filter(|s| gap(s) <= limit).min_by_key(gap);
        self.snap.map_or(dt, |s| s - from)
    }

    fn fades_at(&self, rows: &[(usize, Rangef)], xs: &[Vec<(f32, f32)>], at: Pos2, t: i64) -> Vec<(u64, bool)> {
        let Some(&(ti, _)) = rows.iter().find(|(_, yr)| yr.contains(at.y)) else { return Vec::new() };
        let track = &self.tracks[ti];
        let overlaps = track.overlaps();
        for i in (0..track.clips.len()).rev() {
            let piece = &track.clips[i];
            if at.x < xs[ti][i].0 || at.x > xs[ti][i].1 {
                continue;
            }
            if overlaps[i].0 > 0 && t < piece.start + overlaps[i].0 {
                return vec![(track.clips[i - 1].id, true), (piece.id, false)];
            }
            if t < piece.start + piece.fade_in.max(overlaps[i].0) {
                return vec![(piece.id, false)];
            }
            if t >= piece.end() - piece.fade_out {
                return vec![(piece.id, true)];
            }
            return Vec::new();
        }
        Vec::new()
    }
}

fn cursor_for(
    drag: &Drag,
    resp: &egui::Response,
    on_divider: bool,
    hit: &impl Fn(f32, f32) -> Option<(usize, usize, Zone)>,
    marker_at: &impl Fn(Pos2) -> Option<usize>,
    ruler: Rect,
) -> Option<CursorIcon> {
    match drag {
        _ if on_divider => Some(CursorIcon::ResizeVertical),
        Drag::Move { .. } | Drag::Marker { .. } => Some(CursorIcon::Grabbing),
        Drag::Trim { .. } | Drag::Fade { .. } => Some(CursorIcon::ResizeHorizontal),
        Drag::Scrub | Drag::None => resp.hover_pos().and_then(|h| {
            if marker_at(h).is_some() {
                return Some(CursorIcon::Grab);
            }
            match hit(h.x, h.y) {
                Some((_, _, Zone::Body)) => Some(CursorIcon::Grab),
                Some(_) => Some(CursorIcon::ResizeHorizontal),
                None => ruler.contains(h).then_some(CursorIcon::PointingHand),
            }
        }),
    }
}

fn ruler_step(pps: f32) -> f32 {
    [0.5f32, 1.0, 2.0, 5.0, 10.0, 15.0, 30.0, 60.0, 120.0, 300.0].into_iter().find(|s| s * pps >= 70.0).unwrap_or(600.0)
}

fn piece_card(
    painter: &egui::Painter,
    piece: &Piece,
    info: Option<&library::Info>,
    (start_x, end_x): (f32, f32),
    row: Rect,
    video: bool,
    pps: f32,
    selected: bool,
    alpha: f32,
    xfade: (i64, i64),
) -> Vec<usize> {
    let card = Rect::from_min_max(Pos2::new(start_x + 1.0, row.top() + 1.0), Pos2::new(end_x - 1.0, row.bottom() - 1.0));
    let tone = if video { ACCENT } else { AUDIO };
    painter.rect_filled(card, 6.0, (if video { TRACK_VIDEO } else { TRACK_AUDIO }).gamma_multiply(alpha));

    let rail = Rect::from_min_size(card.min + egui::vec2(1.0, 1.0), egui::vec2((card.width() - 2.0).max(1.0), 2.0));
    painter.rect_filled(rail, 1.0, tone.gamma_multiply(alpha));

    let mut missing = Vec::new();
    if video {
        missing = thumbnails(painter, piece, info, card, pps, alpha);
    } else {
        wave_shape(painter, piece, info, card, pps, alpha);
    }
    fades(painter, piece, card, pps, alpha, xfade);

    if (video || piece.link == 0) && card.width() > 76.0 && card.height() >= 34.0 {
        let extra = if piece.still() {
            "  ·  congelado".to_string()
        } else if piece.speed != 1.0 {
            format!("  ·  {}", super::fmt_speed(piece.speed))
        } else {
            String::new()
        };
        let band_h = 21.0_f32.min(card.height() * 0.42);
        let band = Rect::from_min_max(Pos2::new(card.left(), card.bottom() - band_h), card.max);
        painter.rect_filled(band, egui::Rounding { sw: 6.0, se: 6.0, ..Default::default() }, Color32::from_black_alpha(190).gamma_multiply(alpha));
        painter.hline(band.x_range(), band.top(), Stroke::new(1.0_f32, tone.gamma_multiply(0.55 * alpha)));
        let duration = painter.layout_no_wrap(fmt_len(piece.len), FontId::new(9.5, mono()), ACCENT_TEXT.gamma_multiply(alpha));
        let title_room = (band.width() - duration.size().x - 28.0).max(1.0);
        let full = format!("{}{extra}", library::pretty_name(&piece.path));
        crate::ui_kit::theme::ensure_fonts(painter.ctx(), &[full.as_str()]);
        let title = one_line(painter, full, FontId::new(11.0, bold()), title_room);
        painter.galley(Pos2::new(band.left() + 9.0, band.center().y - title.size().y / 2.0), title, WHITE.gamma_multiply(alpha.max(0.72)));
        painter.galley(Pos2::new(band.right() - duration.size().x - 9.0, band.center().y - duration.size().y / 2.0), duration, ACCENT_TEXT.gamma_multiply(alpha));
    }

    if selected {
        painter.rect_stroke(card, 6.0, Stroke::new(2.0_f32, ACCENT));

        for x in [card.left() + 2.0, card.right() - 2.0] {
            let handle = Rect::from_center_size(Pos2::new(x, card.center().y), egui::vec2(4.0, (card.height() - 8.0).max(8.0)));
            painter.rect_filled(handle, 2.0, ACCENT_STRONG);
        }
    } else {
        painter.rect_stroke(card, 6.0, Stroke::new(1.0_f32, LINE));
    }
    missing
}

fn thumbnails(painter: &egui::Painter, piece: &Piece, info: Option<&library::Info>, card: Rect, pps: f32, alpha: f32) -> Vec<usize> {
    let mut missing = Vec::new();
    let clipped = painter.with_clip_rect(card.shrink(1.0).intersect(painter.clip_rect()));
    let thumbs = info.map_or(&[][..], |i| &i.thumbs);
    let tile_w = (card.height() * 16.0 / 9.0).floor().max(8.0);
    let mut x = card.left();
    while x < card.right() {
        let tile = Rect::from_min_size(Pos2::new(x, card.top()), egui::vec2(tile_w, card.height()));
        x += tile_w;
        if !tile.intersects(clipped.clip_rect()) {
            continue;
        }

        let at_src = |x: f32| piece.src_at(piece.start + ((x - card.left()) / pps * 1e7) as i64);
        let Some(i) = library::thumb_for(thumbs, at_src(tile.left()), at_src(tile.right())) else { continue };
        match &thumbs[i].tex {
            Some(texture) => {
                clipped.image(texture.id(), tile, Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0)), Color32::WHITE.gamma_multiply(alpha));
            }
            None => {

                let inner = Rect::from_min_max(Pos2::new(tile.left(), tile.top() + 3.0), Pos2::new(tile.right() - 1.0, tile.bottom() - 1.0));
                clipped.rect_filled(inner, 2.0, CARD_HIGH.gamma_multiply(alpha));
                if inner.width() > 48.0 {
                    for s in glyph(Glyph::Film, inner.center(), 18.0, ACCENT_TEXT.gamma_multiply(0.35 * alpha)) {
                        clipped.add(s);
                    }
                }
                missing.push(i);
            }
        }
    }
    missing
}

fn wave_shape(painter: &egui::Painter, piece: &Piece, info: Option<&library::Info>, card: Rect, pps: f32, alpha: f32) {
    let clipped = painter.with_clip_rect(card.shrink(1.0).intersect(painter.clip_rect()));
    let middle = card.center().y;
    let half = (card.height() / 2.0 - 4.0).max(1.0);
    let note = |text: &str| {
        if card.width() > 80.0 && card.height() >= 18.0 {
            clipped.text(Pos2::new(card.left() + 8.0, middle), Align2::LEFT_CENTER, text, FontId::proportional(11.5), MUTED);
        }
    };
    let Some(wave) = info.and_then(|i| i.wave.as_ref()) else {
        note("Cargando audio…");
        return;
    };

    clipped.hline(card.x_range(), middle, Stroke::new(1.0_f32, WAVE.gamma_multiply(alpha * 0.18)));
    if piece.muted {
        clipped.hline(card.x_range(), middle, Stroke::new(1.0_f32, MUTED));
        note("Silenciado");
        return;
    }

    let gain = piece.gain.min(2.0);
    let peak_color = WAVE.gamma_multiply(alpha * 0.45);
    let rms_color = WAVE.gamma_multiply(alpha);
    let px = 1.0 / painter.ctx().pixels_per_point();
    let left = card.left().max(clipped.clip_rect().left());
    let right = card.right().min(clipped.clip_rect().right());
    let at_src = |x: f32| piece.src_at(piece.start + ((x - card.left()) / pps * 1e7) as i64);
    let height_of = |value: f32| {
        let value = value * gain;
        let db = if value > 0.0 { 20.0 * value.log10() } else { -100.0 };
        (((db + 48.0) / 48.0).clamp(0.0, 1.0) * half).max(px / 2.0)
    };
    let mut mesh = egui::Mesh::default();
    let mut loudest = 0.0f32;
    let mut x = (left / px).floor() * px;
    while x < right {
        let (peak, rms) = wave.range(at_src(x), at_src(x + px));
        loudest = loudest.max(peak);
        let (top, inner) = (height_of(peak), height_of(rms));
        mesh.add_colored_rect(Rect::from_min_max(Pos2::new(x, middle - top), Pos2::new(x + px, middle + top)), peak_color);
        mesh.add_colored_rect(Rect::from_min_max(Pos2::new(x, middle - inner), Pos2::new(x + px, middle + inner)), rms_color);
        x += px;
    }
    clipped.add(Shape::mesh(mesh));
    if loudest <= 0.0001 {
        note("Audio en silencio");
    }
}

fn fades(painter: &egui::Painter, piece: &Piece, card: Rect, pps: f32, alpha: f32, xfade: (i64, i64)) {
    for (out, length, crossed) in [(false, piece.fade_in, xfade.0 > 0), (true, piece.fade_out, xfade.1 > 0)] {
        let curve = if out { piece.curves.1 } else { piece.curves.0 };
        let wide = length as f32 / 1e7 * pps;
        if crossed || wide < 1.0 {
            continue;
        }

        let at = |k: f32| {
            let x = if out { card.right() - wide * k } else { card.left() + wide * k };
            Pos2::new(x, card.bottom() - card.height() * curve.shape(k))
        };
        let corner = Pos2::new(if out { card.right() } else { card.left() }, card.top());
        let edge: Vec<Pos2> = (0..=16).map(|k| at(k as f32 / 16.0)).collect();
        let mut shade = egui::Mesh::default();
        let dark = BLACK.gamma_multiply(0.55 * alpha);
        shade.colored_vertex(corner, dark);
        for point in &edge {
            shade.colored_vertex(*point, dark);
        }
        for k in 1..edge.len() as u32 {
            shade.add_triangle(0, k, k + 1);
        }
        painter.with_clip_rect(card.intersect(painter.clip_rect())).add(Shape::mesh(shade));
        painter.add(Shape::line(edge, Stroke::new(1.0_f32, ACCENT_TEXT.gamma_multiply(0.8 * alpha))));
    }
}

fn draw_crossfades(painter: &egui::Painter, track: &super::super::timeline::Track, spans: &[(f32, f32)], row: Rect, pps: f32, moving: &[(usize, usize)], ti: usize) {
    for (i, &(incoming, _)) in track.overlaps().iter().enumerate() {
        if incoming <= 0 || moving.contains(&(ti, i)) {
            continue;
        }
        let start = spans[i].0;
        let area = Rect::from_min_max(Pos2::new(start, row.top() + 1.0), Pos2::new(start + incoming as f32 / 1e7 * pps, row.bottom() - 1.0));
        painter.rect_filled(area, 0.0, ACCENT.gamma_multiply(0.12));
        let stroke = Stroke::new(1.0_f32, ACCENT_STRONG.gamma_multiply(0.8));
        let curve_line = |curve: Curve, rising: bool| -> Vec<Pos2> {
            (0..=16)
                .map(|k| {
                    let x = k as f32 / 16.0;
                    let level = curve.shape(if rising { x } else { 1.0 - x });
                    Pos2::new(area.left() + area.width() * x, area.bottom() - area.height() * level)
                })
                .collect()
        };
        painter.add(Shape::line(curve_line(track.clips[i].curves.0, true), stroke));
        painter.add(Shape::line(curve_line(track.clips[i - 1].curves.1, false), stroke));
    }
}

fn corner_handles(painter: &egui::Painter, (fade_in, fade_out): (f32, f32), band: Rect) {
    let spots = [Pos2::new(fade_in.max(band.left()) + 4.0, band.top() + 4.0), Pos2::new(fade_out.min(band.right()) - 4.0, band.top() + 4.0)];
    for spot in spots {
        let handle = Rect::from_center_size(spot, egui::vec2(7.0, 7.0));
        painter.rect_filled(handle, 2.0, WHITE);
        painter.rect_stroke(handle, 2.0, Stroke::new(1.0_f32, BLACK));
    }
}

fn draw_markers(painter: &egui::Painter, markers: &[i64], tx: impl Fn(i64) -> f32, ruler: Rect, bottom: f32) {
    for &marker in markers {
        let x = tx(marker);
        painter.vline(x, Rangef::new(ruler.bottom(), bottom), Stroke::new(1.0_f32, WHITE.gamma_multiply(0.18)));
        let top = ruler.bottom() - 15.0;
        let ribbon = vec![
            Pos2::new(x - MARKER_W, top),
            Pos2::new(x + MARKER_W, top),
            Pos2::new(x + MARKER_W, top + 9.0),
            Pos2::new(x, top + 14.0),
            Pos2::new(x - MARKER_W, top + 9.0),
        ];
        painter.add(Shape::convex_polygon(ribbon, ICON, Stroke::new(1.0_f32, BLACK)));
    }
}

fn draw_playhead(painter: &egui::Painter, x: f32, ruler: Rect, bottom: f32, area: Rect, at: i64) {
    painter.vline(x, Rangef::new(ruler.top() + 3.0, bottom), Stroke::new(1.5_f32, ACCENT_STRONG));
    painter.circle_filled(Pos2::new(x, ruler.top() + 3.0), 3.0, ACCENT_STRONG);

    if x < area.left() + 24.0 || x > area.right() - 24.0 {
        return;
    }
    let text = painter.layout_no_wrap(fmt_time(at), FontId::new(10.0, mono()), ACCENT_TEXT);
    let size = text.size() + egui::vec2(14.0, 6.0);
    let pill = Rect::from_center_size(Pos2::new(x, ruler.top() + 10.0), size);
    painter.rect_filled(pill, 6.0, CARD_HIGH);
    painter.rect_stroke(pill, 6.0, Stroke::new(1.0_f32, ACCENT));
    painter.galley(pill.center() - text.size() / 2.0, text, ACCENT_TEXT);
}
