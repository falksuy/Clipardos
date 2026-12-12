use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use super::export::Quality;
use super::shortcuts::Keys;
use crate::log::app_dir;

const NAME: &str = "editor.json";

const STAGING: &str = "editor.json.tmp";

#[derive(Clone, Serialize, Deserialize, Debug, PartialEq)]
#[serde(default)]
pub(super) struct Prefs {

    #[serde(alias = "editor_keys")]
    pub(super) keys: Keys,

    pub(super) export_height: u32,
    pub(super) export_fps: u32,
    pub(super) export_quality: Quality,
    pub(super) export_size_mb: u32,

    pub(super) library_w: f32,
    pub(super) props_w: f32,

    pub(super) timeline_h: f32,

    pub(super) lane_split: f32,

    pub(super) magnet: bool,

    pub(super) sort: super::library::SortMode,
}

impl Default for Prefs {
    fn default() -> Self {
        Self {
            keys: Keys::new(),
            export_height: 0,
            export_fps: 0,
            export_quality: Quality::Recommended,
            export_size_mb: 25,
            library_w: 320.0,
            props_w: 360.0,
            timeline_h: 268.0,
            lane_split: 0.6,
            magnet: true,
            sort: super::library::SortMode::Date,
        }
    }
}

impl Prefs {
    pub(super) fn load() -> Prefs {
        if let Some(saved) = read(&file()) {
            return saved;
        }

        let migrated = read(&crate::config::config_path()).unwrap_or_default();
        migrated.save();
        migrated
    }

    pub(super) fn save(&self) {
        let _ = std::fs::create_dir_all(app_dir());

        let Ok(text) = serde_json::to_string_pretty(self) else { return };
        let staging = app_dir().join(STAGING);
        if std::fs::write(&staging, text).is_ok() {
            let _ = std::fs::rename(&staging, file());
        }
    }
}

fn file() -> PathBuf {
    app_dir().join(NAME)
}

fn read(path: &Path) -> Option<Prefs> {
    let text = std::fs::read_to_string(path).ok()?;
    serde_json::from_str(text.trim_start_matches('\u{feff}')).ok()
}
