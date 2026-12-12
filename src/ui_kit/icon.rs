#[path = "icon_draw.rs"]
mod draw;

pub use draw::app_rgba;

pub fn window_icon() -> eframe::egui::IconData {
    static LOGO: std::sync::OnceLock<eframe::egui::IconData> = std::sync::OnceLock::new();
    LOGO.get_or_init(|| match image::load_from_memory(include_bytes!("../../assets/logo.png")) {
        Ok(image) => {
            let image = image.to_rgba8();
            eframe::egui::IconData { rgba: image.as_raw().clone(), width: image.width(), height: image.height() }
        }
        Err(_) => eframe::egui::IconData { rgba: app_rgba(64), width: 64, height: 64 },
    })
    .clone()
}
