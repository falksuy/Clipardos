mod controls;
mod frame;
mod icon;
mod modal;
mod text;

#[allow(unused_imports)]
pub use controls::{
    button, button_fit, button_sized, chip, chip_colored, dot, gear_button, icon_button, icon_only_button, icon_toggle, image_button, keycap,
    play_button, seg, tab, toggle, Kind,
};
#[allow(unused_imports)]
pub use frame::{app_icon, caption, centered, field, hero_card, hint, hint_gap, note_box, panel, ring, row, row_label, stat};
#[allow(unused_imports)]
pub use icon::{glyph, Glyph};
#[allow(unused_imports)]
pub use modal::{modal, modal_body, modal_footer};
#[allow(unused_imports)]
pub use text::{fmt_bytes, fmt_clock, fmt_count, fmt_secs, fmt_time, one_line};

use std::sync::OnceLock;

use eframe::egui;
use eframe::egui::emath::TSTransform;
use eframe::egui::{Color32, FontFamily, FontId, Pos2, Shape, Stroke, TextStyle};

pub const BG: Color32 = Color32::from_rgb(13, 14, 16);

pub const BG_DEEP: Color32 = Color32::from_rgb(8, 9, 10);
pub const CARD: Color32 = Color32::from_rgb(21, 22, 25);

pub const CARD_HIGH: Color32 = Color32::from_rgb(29, 30, 34);
pub const LINE: Color32 = Color32::from_rgb(45, 48, 54);
pub const CONTROL: Color32 = Color32::from_rgb(35, 37, 42);
pub const CONTROL_HOVER: Color32 = Color32::from_rgb(48, 51, 58);
pub const TEXT: Color32 = Color32::from_rgb(236, 238, 242);
pub const MUTED: Color32 = Color32::from_rgb(150, 155, 164);
pub const WHITE: Color32 = Color32::from_rgb(250, 251, 253);
pub const BLACK: Color32 = Color32::from_rgb(13, 14, 16);

pub const DISABLED: Color32 = Color32::from_rgb(107, 113, 124);

pub const ACCENT: Color32 = Color32::from_rgb(124, 92, 245);
pub const ACCENT_STRONG: Color32 = Color32::from_rgb(146, 118, 255);
pub const ACCENT_TEXT: Color32 = Color32::from_rgb(200, 186, 255);

pub const ACCENT_SOFT: Color32 = Color32::from_rgb(44, 36, 74);

pub const ACCENT_SOFT_HOVER: Color32 = Color32::from_rgb(56, 46, 92);
pub const ACCENT_DIM: Color32 = Color32::from_rgb(30, 25, 46);

pub const DANGER: Color32 = Color32::from_rgb(236, 112, 112);
pub const DANGER_TEXT: Color32 = Color32::from_rgb(255, 143, 143);
pub const DANGER_SOFT: Color32 = Color32::from_rgb(82, 32, 32);
pub const DANGER_DIM: Color32 = Color32::from_rgb(55, 26, 26);
pub const GOOD: Color32 = Color32::from_rgb(102, 206, 152);
pub const WARN: Color32 = Color32::from_rgb(236, 186, 102);

pub const AUDIO: Color32 = Color32::from_rgb(78, 203, 190);
pub const AUDIO_TEXT: Color32 = Color32::from_rgb(140, 232, 222);
pub const AUDIO_SOFT: Color32 = Color32::from_rgb(22, 58, 56);
pub const AUDIO_DIM: Color32 = Color32::from_rgb(16, 40, 39);

pub const SELECTION: Color32 = Color32::from_rgb(44, 36, 74);

pub const BORDER: Color32 = Color32::from_rgb(86, 76, 112);

pub const ICON: Color32 = Color32::from_rgb(198, 204, 214);

pub const PRIMARY_HOVER: Color32 = Color32::from_rgb(142, 112, 255);
pub const PRIMARY_PRESSED: Color32 = Color32::from_rgb(104, 74, 226);

pub const SCRIM: Color32 = Color32::from_black_alpha(200);

pub const BADGE: Color32 = Color32::from_black_alpha(180);

pub const TRACK_VIDEO: Color32 = Color32::from_rgb(31, 34, 43);
pub const TRACK_AUDIO: Color32 = Color32::from_rgb(25, 27, 33);

pub const TRACK_LANE: Color32 = Color32::from_rgb(12, 13, 15);
pub const WAVE: Color32 = Color32::from_rgb(96, 198, 188);

pub const RULER_BG: Color32 = Color32::from_rgb(15, 16, 19);

pub const T_PRESS: f32 = 0.12;

pub const T_TOGGLE: f32 = 0.15;

pub const T_MODAL: f32 = 0.2;

pub const T_FADE: f32 = 0.15;

pub const T_SETTLE: f32 = 0.2;

pub const PRESS_DEPTH: f32 = 0.03;
pub const PRESS_DEPTH_ICON: f32 = 0.05;

pub fn ease_out(t: f32) -> f32 {
    egui::emath::easing::exponential_out(t)
}

pub fn ease_in_out(t: f32) -> f32 {
    egui::emath::easing::cubic_in_out(t)
}

pub fn reduced_motion() -> bool {
    use windows::Win32::Foundation::BOOL;
    use windows::Win32::UI::WindowsAndMessaging::{SystemParametersInfoW, SPI_GETCLIENTAREAANIMATION, SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS};
    static PREFERENCE: OnceLock<bool> = OnceLock::new();
    *PREFERENCE.get_or_init(|| {
        let mut animations = BOOL(1);
        let read = unsafe {
            SystemParametersInfoW(SPI_GETCLIENTAREAANIMATION, 0, Some(&mut animations as *mut BOOL as *mut _), SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0)).is_ok()
        };

        read && !animations.as_bool()
    })
}

pub fn press(ui: &egui::Ui, resp: &egui::Response) -> f32 {
    let down = ui.is_enabled() && resp.is_pointer_button_down_on() && !reduced_motion();
    ui.ctx().animate_bool_with_time_and_easing(resp.id.with("press"), down, T_PRESS, ease_out)
}

pub fn paint_pressed(ui: &egui::Ui, center: Pos2, pressed: f32, depth: f32, mut shapes: Vec<Shape>) {
    let scale = 1.0 - depth * pressed;
    if scale < 1.0 {
        let transform = scale_about(center, scale);
        for shape in &mut shapes {
            shape.transform(transform);
        }
    }
    ui.painter().extend(shapes);
}

pub fn scale_about(c: Pos2, scale: f32) -> TSTransform {
    TSTransform::from_translation(c.to_vec2()) * TSTransform::from_scaling(scale) * TSTransform::from_translation(-c.to_vec2())
}

pub fn bold() -> FontFamily {
    FontFamily::Name("bold".into())
}

pub fn mono() -> FontFamily {
    FontFamily::Name("mono".into())
}

pub fn setup(ctx: &egui::Context) {
    setup_style(ctx);
}

pub fn setup_style(ctx: &egui::Context) {
    ctx.set_fonts(fonts(&std::collections::HashSet::new()));
    ctx.set_style(style(ctx));

    ctx.options_mut(|options| options.zoom_with_keyboard = false);
}

const FALLBACKS: &[(&str, &str, u32)] = &[
    ("han", "C:\\Windows\\Fonts\\msyh.ttc", 0),
    ("kana", "C:\\Windows\\Fonts\\YuGothR.ttc", 0),
    ("hangul", "C:\\Windows\\Fonts\\malgun.ttf", 0),
    ("thai", "C:\\Windows\\Fonts\\LeelawUI.ttf", 0),
    ("devanagari", "C:\\Windows\\Fonts\\Nirmala.ttc", 0),
    ("arabic", "C:\\Windows\\Fonts\\tahoma.ttf", 0),
];

fn script_of(c: char) -> Option<&'static str> {
    let n = c as u32;
    match n {
        0x3040..=0x30FF | 0x31F0..=0x31FF => Some("kana"),
        0x1100..=0x11FF | 0x3130..=0x318F | 0xAC00..=0xD7AF => Some("hangul"),
        0x0E00..=0x0E7F => Some("thai"),
        0x0900..=0x097F | 0xA8E0..=0xA8FF => Some("devanagari"),
        0x0590..=0x05FF | 0x0600..=0x06FF | 0x0750..=0x077F | 0xFB50..=0xFDFF | 0xFE70..=0xFEFF => Some("arabic"),
        0x2E80..=0x9FFF | 0xF900..=0xFAFF | 0xFE30..=0xFE4F | 0x20000..=0x2FA1F => Some("han"),
        _ => None,
    }
}

pub fn ensure_fonts(ctx: &egui::Context, texts: &[&str]) {
    let mut want: Vec<&'static str> = Vec::new();
    for text in texts {
        for c in text.chars() {
            if let Some(key) = script_of(c) {
                if !want.contains(&key) {
                    want.push(key);
                }
            }
        }
    }
    if want.is_empty() {
        return;
    }
    let id = egui::Id::new("fuentes-extra");
    let mut have: std::collections::HashSet<&'static str> = ctx.data(|d| d.get_temp(id)).unwrap_or_default();
    if want.iter().all(|key| have.contains(key)) {
        return;
    }
    have.extend(want);
    ctx.data_mut(|d| d.insert_temp(id, have.clone()));
    ctx.set_fonts(fonts(&have));
    ctx.request_repaint();
}

fn fonts(extra: &std::collections::HashSet<&'static str>) -> egui::FontDefinitions {
    let mut fonts = egui::FontDefinitions::default();
    let mut semibold = Vec::new();
    if let Ok(bytes) = std::fs::read("C:\\Windows\\Fonts\\seguisb.ttf") {
        fonts.font_data.insert("segoe-sb".into(), egui::FontData::from_owned(bytes).tweak(line_offset()));
        semibold.push("segoe-sb".to_owned());
    }
    if let Ok(bytes) = std::fs::read("C:\\Windows\\Fonts\\segoeui.ttf") {
        fonts.font_data.insert("segoe".into(), egui::FontData::from_owned(bytes).tweak(line_offset()));
        fonts.families.entry(FontFamily::Proportional).or_default().insert(0, "segoe".into());
    }

    semibold.extend(fonts.families.get(&FontFamily::Proportional).cloned().unwrap_or_default());
    fonts.families.insert(bold(), semibold);

    if let Ok(bytes) = std::fs::read("C:\\Windows\\Fonts\\consola.ttf") {
        fonts.font_data.insert("consola".into(), egui::FontData::from_owned(bytes).tweak(line_offset()));
        fonts.families.insert(mono(), vec!["consola".to_owned()]);
    } else {
        fonts.families.insert(mono(), vec!["Hack".to_owned()]);
    }
    for (key, file, index) in FALLBACKS {
        if !extra.contains(key) {
            continue;
        }
        let Ok(bytes) = std::fs::read(file) else { continue };
        let mut data = egui::FontData::from_owned(bytes);
        data.index = *index;
        fonts.font_data.insert((*key).to_owned(), data);
        for family in [FontFamily::Proportional, bold(), mono()] {
            fonts.families.entry(family).or_default().push((*key).to_owned());
        }
    }
    fonts
}

pub fn menu_style(ui: &mut egui::Ui) {
    ui.spacing_mut().interact_size.y = 24.0;
    ui.spacing_mut().item_spacing.y = 2.0;
    ui.spacing_mut().button_padding = egui::vec2(8.0, 2.0);
    let v = ui.visuals_mut();
    v.selection.bg_fill = ACCENT_SOFT;
    v.selection.stroke = Stroke::new(1.0_f32, ACCENT);
    v.widgets.hovered.weak_bg_fill = ACCENT_SOFT;
    v.widgets.hovered.bg_fill = ACCENT_SOFT;
    v.widgets.hovered.fg_stroke = Stroke::new(1.0_f32, ACCENT_TEXT);
    v.widgets.active.weak_bg_fill = ACCENT_SOFT;
    v.widgets.active.fg_stroke = Stroke::new(1.0_f32, ACCENT_TEXT);
}

pub fn slider_accent(ui: &mut egui::Ui) {
    let v = ui.visuals_mut();
    for w in [&mut v.widgets.inactive, &mut v.widgets.hovered, &mut v.widgets.active, &mut v.widgets.open] {
        w.fg_stroke = Stroke::new(1.5_f32, ACCENT_STRONG);
    }
}

fn line_offset() -> egui::FontTweak {
    egui::FontTweak { y_offset_factor: -0.11, ..Default::default() }
}

fn style(ctx: &egui::Context) -> egui::Style {
    let mut style = (*ctx.style()).clone();
    let v = &mut style.visuals;
    *v = egui::Visuals::dark();
    v.panel_fill = BG;
    v.window_fill = CARD_HIGH;
    v.window_stroke = Stroke::new(1.0_f32, LINE);

    v.popup_shadow = egui::epaint::Shadow { offset: egui::vec2(0.0, 8.0), blur: 26.0, spread: 0.0, color: Color32::from_black_alpha(160) };
    v.menu_rounding = 10.0.into();
    v.extreme_bg_color = CONTROL;
    v.faint_bg_color = CARD;
    v.selection.bg_fill = SELECTION;
    v.selection.stroke = Stroke::new(1.0_f32, ACCENT_STRONG);
    v.slider_trailing_fill = true;
    v.widgets.noninteractive.fg_stroke = Stroke::new(1.0_f32, TEXT);
    v.widgets.noninteractive.bg_stroke = Stroke::new(1.0_f32, LINE);
    for (widget, fill) in [
        (&mut v.widgets.inactive, CONTROL),
        (&mut v.widgets.hovered, CONTROL_HOVER),
        (&mut v.widgets.active, CONTROL_HOVER),
        (&mut v.widgets.open, CONTROL_HOVER),
    ] {
        widget.rounding = 6.0.into();
        widget.bg_stroke = Stroke::NONE;
        widget.weak_bg_fill = fill;
        widget.bg_fill = fill;
        widget.fg_stroke = Stroke::new(1.5_f32, TEXT);
        widget.expansion = 0.0;
    }

    v.handle_shape = egui::style::HandleShape::Circle;
    style.spacing.slider_width = 160.0;
    style.spacing.slider_rail_height = 5.0;
    style.spacing.button_padding = egui::vec2(12.0, 6.0);
    style.spacing.interact_size.y = 30.0;
    style.spacing.scroll.floating = true;
    style.spacing.scroll.bar_width = 8.0;
    style.spacing.scroll.bar_inner_margin = 2.0;
    style.text_styles.insert(TextStyle::Body, FontId::proportional(14.0));
    style.text_styles.insert(TextStyle::Button, FontId::proportional(13.5));
    style.text_styles.insert(TextStyle::Small, FontId::proportional(11.5));
    style
}
