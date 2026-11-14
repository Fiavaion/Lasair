//! Per-user interface settings (not in any project), kept in `ui.toml` in
//! the app's config folder: the UI scale (Ctrl/Cmd +, -, 0), whether
//! wires carry their type as a label (docs/accessibility.md), the recent
//! projects (File > Open Recent), and whether OSC mappings and OSCQuery
//! listen on this computer only (docs/mappings.md).

use std::path::{Path, PathBuf};

use toml_edit::{Array, DocumentMut, value};

const FILE: &str = "ui.toml";
/// How many project folders File > Open Recent lists.
pub const RECENT_MAX: usize = 10;
/// The UI scale range, as egui's keyboard zoom allows.
pub const MIN_SCALE: f32 = 0.2;
pub const MAX_SCALE: f32 = 5.0;

/// The app's per-user config folder: `%APPDATA%\Lasair` on Windows,
/// `~/Library/Application Support/Lasair` on macOS, else
/// `$XDG_CONFIG_HOME/lasair` (or `~/.config/lasair`). The storage list
/// and the uninstall use the same folder.
pub fn config_dir() -> Option<PathBuf> {
    lsr_ai::storage::config_dir()
}

#[derive(Debug, Clone, PartialEq)]
pub struct UiSettings {
    /// egui's zoom factor: 1.0 is 100%.
    pub scale: f32,
    /// Draw each wire's type (IMG, SIG, ...) at its middle.
    pub wire_labels: bool,
    /// The AI assist switch (PRD A70 b); `None` until the user sets it,
    /// which reads as on when AI Host extras are installed.
    pub ai_assist: Option<bool>,
    /// Project folders opened or saved, most recent first, as absolute
    /// paths without duplicates (at most [`RECENT_MAX`]).
    pub recent: Vec<PathBuf>,
    /// The Mappings window's OSC input and OSCQuery listen on 127.0.0.1
    /// ("this computer only") instead of every network interface.
    pub osc_local: bool,
    /// Where they are kept; `None` keeps them in memory (tests, smoke runs).
    path: Option<PathBuf>,
}

impl Default for UiSettings {
    fn default() -> Self {
        Self {
            scale: 1.0,
            wire_labels: false,
            ai_assist: None,
            recent: Vec::new(),
            osc_local: false,
            path: None,
        }
    }
}

impl UiSettings {
    /// The settings in `path`; a missing or damaged file gives the defaults.
    pub fn load(path: PathBuf) -> Self {
        let mut s = Self {
            path: Some(path.clone()),
            ..Self::default()
        };
        let Ok(text) = std::fs::read_to_string(&path) else {
            return s;
        };
        match text.parse::<DocumentMut>() {
            Ok(doc) => {
                if let Some(v) = doc.get("scale").and_then(|v| v.as_float()) {
                    s.scale = clamp_scale(v as f32);
                }
                if let Some(v) = doc.get("wire_labels").and_then(|v| v.as_bool()) {
                    s.wire_labels = v;
                }
                s.ai_assist = doc.get("ai_assist").and_then(|v| v.as_bool());
                if let Some(v) = doc.get("osc_local").and_then(|v| v.as_bool()) {
                    s.osc_local = v;
                }
                let recent = doc.get("recent").and_then(|v| v.as_array());
                for dir in recent.into_iter().flatten().filter_map(|v| v.as_str()) {
                    let dir = PathBuf::from(dir);
                    if s.recent.len() < RECENT_MAX && !s.recent.contains(&dir) {
                        s.recent.push(dir);
                    }
                }
            }
            Err(e) => log::warn!("settings: {}: {e}; using the defaults", path.display()),
        }
        s
    }

    /// The user's settings, or in-memory defaults without a config folder.
    pub fn user() -> Self {
        config_dir().map_or_else(Self::default, |d| Self::load(d.join(FILE)))
    }

    /// The file's text.
    pub fn to_toml(&self) -> String {
        let mut doc = DocumentMut::new();
        doc["scale"] = value(f64::from((self.scale * 100.0).round() / 100.0));
        doc["wire_labels"] = value(self.wire_labels);
        doc["osc_local"] = value(self.osc_local);
        if let Some(on) = self.ai_assist {
            doc["ai_assist"] = value(on);
        }
        if !self.recent.is_empty() {
            let dirs: Array = self
                .recent
                .iter()
                .map(|d| d.to_string_lossy().into_owned())
                .collect();
            doc["recent"] = value(dirs);
        }
        doc.to_string()
    }

    /// Writes the settings on a worker thread (the UI thread never waits
    /// for the disk). Does nothing for in-memory settings, or in a folder
    /// whose app data was removed this session ([`lsr_core::user_data`]).
    pub fn save(&self) {
        let Some(path) = self.path.clone() else {
            return;
        };
        if lsr_core::user_data::was_removed(&path) {
            return;
        }
        let text = self.to_toml();
        std::thread::spawn(move || {
            let written = path
                .parent()
                .map_or(Ok(()), std::fs::create_dir_all)
                .and_then(|()| std::fs::write(&path, text));
            if let Err(e) = written {
                log::warn!("settings: could not write {}: {e}", path.display());
            }
        });
    }

    /// Follows the context's zoom factor (changed by Ctrl/Cmd +, - and 0
    /// or the View menu); saves when it changed. Returns whether it did.
    pub fn follow_zoom(&mut self, zoom: f32) -> bool {
        let zoom = clamp_scale(zoom);
        if (zoom - self.scale).abs() < 1e-4 {
            return false;
        }
        self.scale = zoom;
        self.save();
        true
    }
}

impl UiSettings {
    /// Puts the project folder `dir` first in the recent projects (as an
    /// absolute path, once) and saves.
    pub fn add_recent(&mut self, dir: &Path) {
        let dir = std::path::absolute(dir).unwrap_or_else(|_| dir.to_owned());
        if self.recent.first() == Some(&dir) {
            return;
        }
        self.recent.retain(|d| *d != dir);
        self.recent.insert(0, dir);
        self.recent.truncate(RECENT_MAX);
        self.save();
    }

    /// Drops `dir` from the recent projects (a folder that is gone).
    pub fn remove_recent(&mut self, dir: &Path) {
        let before = self.recent.len();
        self.recent.retain(|d| d != dir);
        if self.recent.len() != before {
            self.save();
        }
    }

    /// Forgets the recent projects (File > Open Recent > Clear Recent).
    pub fn clear_recent(&mut self) {
        if !self.recent.is_empty() {
            self.recent.clear();
            self.save();
        }
    }
}

pub fn clamp_scale(s: f32) -> f32 {
    if s.is_finite() {
        s.clamp(MIN_SCALE, MAX_SCALE)
    } else {
        1.0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("lsr-settings-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        dir.join(FILE)
    }

    /// A zoom change after Remove app data… does not write `ui.toml` again.
    #[test]
    fn nothing_is_written_after_app_data_is_removed() {
        let path = temp("removed");
        let mut s = UiSettings::load(path.clone());
        lsr_core::user_data::mark_removed(path.parent().unwrap());
        assert!(s.follow_zoom(1.25));
        s.save();
        std::thread::sleep(std::time::Duration::from_millis(300));
        assert!(!path.exists());
    }

    #[test]
    fn scale_and_labels_round_trip_through_the_file() {
        let path = temp("round-trip");
        let mut s = UiSettings::load(path.clone());
        assert_eq!(s.scale, 1.0);
        assert!(!s.osc_local, "every interface by default");
        s.wire_labels = true;
        s.osc_local = true;
        assert!(s.follow_zoom(1.5));
        assert!(!s.follow_zoom(1.5), "unchanged zoom is not saved again");
        // The write runs on a thread.
        for _ in 0..100 {
            if UiSettings::load(path.clone()).scale == 1.5 {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        let back = UiSettings::load(path.clone());
        assert_eq!(back.scale, 1.5);
        assert!(back.wire_labels);
        assert!(back.osc_local);
        std::fs::remove_dir_all(path.parent().unwrap()).unwrap();
    }

    #[test]
    fn the_ai_assist_switch_round_trips_and_starts_unset() {
        let path = temp("ai-assist");
        let mut s = UiSettings::load(path.clone());
        assert_eq!(s.ai_assist, None);
        assert!(!s.to_toml().contains("ai_assist"), "unset is not written");
        s.ai_assist = Some(true);
        s.save();
        for _ in 0..100 {
            if UiSettings::load(path.clone()).ai_assist.is_some() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        assert_eq!(UiSettings::load(path.clone()).ai_assist, Some(true));
        std::fs::write(&path, "ai_assist = false\n").unwrap();
        assert_eq!(UiSettings::load(path.clone()).ai_assist, Some(false));
        std::fs::remove_dir_all(path.parent().unwrap()).unwrap();
    }

    #[test]
    fn recent_projects_are_newest_first_without_duplicates_and_round_trip() {
        // In memory while the list is built (no writes on threads).
        let mut s = UiSettings::default();
        let root = std::env::temp_dir().join("lsr-recent");
        for i in 0..12 {
            s.add_recent(&root.join(format!("p{i}.lasair")));
        }
        assert_eq!(s.recent.len(), RECENT_MAX, "the oldest go");
        assert_eq!(s.recent[0], root.join("p11.lasair"));
        assert_eq!(s.recent[9], root.join("p2.lasair"));
        // Opening one again moves it to the top, once.
        s.add_recent(&root.join("p5.lasair"));
        s.add_recent(&root.join(".").join("p5.lasair"));
        assert_eq!(s.recent.len(), RECENT_MAX);
        assert_eq!(s.recent[0], root.join("p5.lasair"));
        assert_eq!(
            s.recent.iter().filter(|d| d.ends_with("p5.lasair")).count(),
            1
        );
        // A relative folder is kept as an absolute path.
        s.add_recent(Path::new("relative.lasair"));
        assert!(s.recent[0].is_absolute());
        assert_eq!(s.recent.len(), RECENT_MAX);
        let path = temp("recent");
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, s.to_toml()).unwrap();
        assert_eq!(UiSettings::load(path.clone()).recent, s.recent);
        let gone = s.recent[3].clone();
        s.remove_recent(&gone);
        assert_eq!(s.recent.len(), RECENT_MAX - 1);
        assert!(!s.recent.contains(&gone));
        s.clear_recent();
        assert!(s.recent.is_empty());
        assert!(!s.to_toml().contains("recent"));
        std::fs::remove_dir_all(path.parent().unwrap()).unwrap();
    }

    #[test]
    fn damaged_or_out_of_range_files_give_safe_values() {
        let path = temp("damaged");
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, "scale = 40.0\nwire_labels = \"yes\"\n").unwrap();
        let s = UiSettings::load(path.clone());
        assert_eq!(s.scale, MAX_SCALE);
        assert!(!s.wire_labels);
        std::fs::write(&path, "not toml [[[").unwrap();
        assert_eq!(UiSettings::load(path.clone()).scale, 1.0);
        assert_eq!(clamp_scale(f32::NAN), 1.0);
        std::fs::remove_dir_all(path.parent().unwrap()).unwrap();
    }
}
