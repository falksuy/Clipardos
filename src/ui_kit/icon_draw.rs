#![allow(dead_code)]

pub fn status_rgba(size: u32, on: bool) -> Vec<u8> {
    let side = size as f32;
    let center = side / 2.0;
    let outer = side * 0.46;
    let edge = (side / 16.0).max(1.0);
    let dot = side * 0.17;
    let mut out = vec![0u8; (size * size * 4) as usize];
    for y in 0..size {
        for x in 0..size {
            let d = radius(x, y, center);
            let cover = |r: f32| (r - d + 0.5).clamp(0.0, 1.0);
            let (gray, alpha) = if on {

                let body = cover(outer - edge);
                let hole = cover(dot);
                (20.0 + 225.0 * body * (1.0 - hole), cover(outer))
            } else {

                let ring = cover(outer) * (1.0 - cover(outer - edge * 2.0));
                (150.0, ring)
            };
            set(&mut out, size, x, y, gray as u8, alpha);
        }
    }
    out
}

pub fn app_rgba(size: u32) -> Vec<u8> {
    let side = size as f32;
    let center = side / 2.0;
    let corner = side * 0.22;
    let half = side * 0.47;
    let ring = side * 0.30;
    let ring_width = (side * 0.065).max(1.2);
    let dot = side * 0.15;
    let mut out = vec![0u8; (size * size * 4) as usize];
    for y in 0..size {
        for x in 0..size {
            let px = x as f32 + 0.5 - center;
            let py = y as f32 + 0.5 - center;

            let dx = (px.abs() - (half - corner)).max(0.0);
            let dy = (py.abs() - (half - corner)).max(0.0);
            let to_edge = (dx * dx + dy * dy).sqrt() - corner;
            let tile = (0.5 - to_edge).clamp(0.0, 1.0);

            let inner_edge = (0.5 - (to_edge + (side / 64.0).max(1.0))).clamp(0.0, 1.0);
            let d = (px * px + py * py).sqrt();
            let cover = |r: f32| (r - d + 0.5).clamp(0.0, 1.0);

            let symbol = (cover(ring) * (1.0 - cover(ring - ring_width)) + cover(dot)).min(1.0);
            let base = 14.0 + (52.0 - 14.0) * (tile - inner_edge).max(0.0);
            set(&mut out, size, x, y, (base + (245.0 - base) * symbol) as u8, tile);
        }
    }
    out
}

fn radius(x: u32, y: u32, center: f32) -> f32 {
    let dx = x as f32 + 0.5 - center;
    let dy = y as f32 + 0.5 - center;
    (dx * dx + dy * dy).sqrt()
}

fn set(pixels: &mut [u8], size: u32, x: u32, y: u32, gray: u8, alpha: f32) {
    let at = ((y * size + x) * 4) as usize;
    pixels[at] = gray;
    pixels[at + 1] = gray;
    pixels[at + 2] = gray;
    pixels[at + 3] = (alpha * 255.0).round() as u8;
}
