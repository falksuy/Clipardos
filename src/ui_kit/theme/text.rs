use std::sync::Arc;

use eframe::egui::text::{LayoutJob, TextWrapping};
use eframe::egui::{Color32, FontId, Galley};

pub fn one_line(painter: &eframe::egui::Painter, text: String, font: FontId, room: f32) -> Arc<Galley> {
    let mut job = LayoutJob::simple_singleline(text, font, Color32::PLACEHOLDER);
    job.wrap = TextWrapping::truncate_at_width(room);
    painter.layout_job(job)
}

fn clock(hours: u64, minutes: u64, seconds: u64) -> String {
    match hours {
        0 => format!("{minutes}:{seconds:02}"),
        _ => format!("{hours}:{minutes:02}:{seconds:02}"),
    }
}

pub fn fmt_time(t: i64) -> String {

    let hundredths = (t.max(0) / 100_000) as u64;
    let (seconds, rest) = (hundredths / 100, hundredths % 100);
    format!("{}.{:02}", clock(seconds / 3600, seconds / 60 % 60, seconds % 60), rest)
}

pub fn fmt_clock(s: u64) -> String {
    clock(s / 3600, s / 60 % 60, s % 60)
}

pub fn fmt_bytes(b: f64) -> String {
    if b >= 1e9 {
        format!("{:.2} GB", b / 1e9)
    } else {

        format!("{:.0} MB", (b / 1e6).max(1.0))
    }
}

pub fn fmt_count(n: usize) -> String {
    let digits = n.to_string();
    let mut out = String::with_capacity(digits.len() + digits.len() / 3);
    for (at, digit) in digits.chars().enumerate() {
        if at > 0 && (digits.len() - at).is_multiple_of(3) {
            out.push('.');
        }
        out.push(digit);
    }
    out
}

pub fn fmt_secs(s: u32) -> String {
    let (minutes, seconds) = (s / 60, s % 60);
    if minutes == 0 {
        return format!("{seconds} s");
    }
    if seconds == 0 {
        return format!("{minutes} min");
    }
    format!("{minutes} min {seconds} s")
}
