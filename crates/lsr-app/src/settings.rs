//! Per-user interface settings (not in any project), kept in `ui.toml` in
//! the app's config folder: the UI scale (Ctrl/Cmd +, -, 0), whether
//! wires carry their type as a label (docs/accessibility.md), the recent
//! projects (File > Open Recent), whether OSC mappings and OSCQuery
//! listen on this computer only (docs/mappings.md), and the window layout:
//! the main window's size, place and maximised state (`[window]`) and the
//! dock's tabs and panel sizes (`[dock]`). File > Settings changes them.
//!
//! A file from an older version, without some of these, loads with the
//! defaults for what is missing; a `[window]` or `[dock]` table that does
//! not parse is dropped whole (the default layout), never an error.

use std::path::{Path, PathBuf};

use toml_edit::{Array, DocumentMut, Item, Table, value};

use crate::dock::{AREAS, DEFAULT_SIZES, SIZES};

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
    /// A stepped mouse wheel pans the canvases instead of zooming them: for
    /// touchpads that report wheel steps (most on Windows).
    pub wheel_pans: bool,
    /// The welcome was shown (`crate::welcome`).
    pub welcomed: bool,
    /// The main window as last left; `None` opens it at the default size.
    pub window: Option<WindowGeometry>,
    /// The Panel window as last left (`crate::panel_window`).
    pub panel_window: Option<WindowGeometry>,
    /// The dock as last left; `None` is the default layout.
    pub dock: Option<DockLayout>,
    /// Where they are kept; `None` keeps them in memory (tests, smoke runs).
    path: Option<PathBuf>,
}

/// The main window's place, in the operating system's logical pixels
/// (points on macOS), whatever the interface scale.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct WindowGeometry {
    /// Inner size (without the title bar).
    pub size: [f32; 2],
    /// The outer top-left corner; `None` lets the system place it.
    pub position: Option<[f32; 2]>,
    pub maximized: bool,
}

/// The dock's tabs by area (left, right, bottom, centre, lower left, lower
/// right) as tab ids, the active tab of each, and the sizes of all but the
/// centre. Which
/// ids are known is the app's business (`crate::layout`).
#[derive(Debug, Clone, PartialEq, Default)]
pub struct DockLayout {
    pub areas: [Vec<String>; AREAS],
    pub active: [usize; AREAS],
    pub sizes: [f32; SIZES],
}

/// The `[dock]` keys of the areas, in [`DockLayout::areas`] order.
const AREA_KEYS: [&str; AREAS] = [
    "left",
    "right",
    "bottom",
    "center",
    "left_lower",
    "right_lower",
];
/// A file from before the side columns had a lower area has this many areas
/// and sizes.
const OLD_AREAS: usize = 4;
const OLD_SIZES: usize = 3;
/// The largest window or panel size kept, in points: anything bigger is
/// a damaged file.
const MAX_EXTENT: f64 = 100_000.0;

impl Default for UiSettings {
    fn default() -> Self {
        Self {
            scale: 1.0,
            wire_labels: false,
            ai_assist: None,
            recent: Vec::new(),
            osc_local: false,
            wheel_pans: false,
            welcomed: false,
            window: None,
            panel_window: None,
            dock: None,
            path: None,
        }
    }
}

/// A number written as a float or an integer.
fn number(item: &Item) -> Option<f64> {
    item.as_float()
        .or_else(|| item.as_integer().map(|i| i as f64))
        .filter(|v| v.is_finite())
}

fn read_window(t: &Table) -> Option<WindowGeometry> {
    let get = |k: &str| t.get(k).and_then(number);
    let (w, h) = (get("width")?, get("height")?);
    if !(1.0..=MAX_EXTENT).contains(&w) || !(1.0..=MAX_EXTENT).contains(&h) {
        return None;
    }
    let position = match (get("x"), get("y")) {
        (Some(x), Some(y)) if x.abs() <= MAX_EXTENT && y.abs() <= MAX_EXTENT => {
            Some([x as f32, y as f32])
        }
        (None, None) => None,
        _ => return None,
    };
    let maximized = match t.get("maximized") {
        None => false,
        Some(v) => v.as_bool()?,
    };
    Some(WindowGeometry {
        size: [w as f32, h as f32],
        position,
        maximized,
    })
}

fn read_dock(t: &Table) -> Option<DockLayout> {
    let mut d = DockLayout {
        sizes: DEFAULT_SIZES,
        ..Default::default()
    };
    for (i, key) in AREA_KEYS.iter().enumerate() {
        let tabs = match t.get(key) {
            None if i >= OLD_AREAS => continue,
            tabs => tabs?.as_array()?,
        };
        for v in tabs {
            d.areas[i].push(v.as_str()?.to_owned());
        }
    }
    let active = t.get("active")?.as_array()?;
    if ![OLD_AREAS, AREAS].contains(&active.len()) {
        return None;
    }
    for (slot, v) in d.active.iter_mut().zip(active) {
        *slot = usize::try_from(v.as_integer()?).ok()?;
    }
    let sizes = t.get("sizes")?.as_array()?;
    if ![OLD_SIZES, SIZES].contains(&sizes.len()) {
        return None;
    }
    for (slot, v) in d.sizes.iter_mut().zip(sizes) {
        let s = v.as_float().or_else(|| v.as_integer().map(|i| i as f64))?;
        if !(1.0..=MAX_EXTENT).contains(&s) {
            return None;
        }
        *slot = s as f32;
    }
    Some(d)
}

/// Rounded to whole points: the file stays readable and steady.
fn whole(v: f32) -> f64 {
    f64::from(v.round())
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
                if let Some(v) = doc.get("wheel_pans").and_then(|v| v.as_bool()) {
                    s.wheel_pans = v;
                }
                if let Some(v) = doc.get("welcomed").and_then(|v| v.as_bool()) {
                    s.welcomed = v;
                }
                let recent = doc.get("recent").and_then(|v| v.as_array());
                for dir in recent.into_iter().flatten().filter_map(|v| v.as_str()) {
                    let dir = PathBuf::from(dir);
                    if s.recent.len() < RECENT_MAX && !s.recent.contains(&dir) {
                        s.recent.push(dir);
                    }
                }
                let window = |key: &str| {
                    let table = doc.get(key).and_then(Item::as_table);
                    table.and_then(read_window)
                };
                s.window = window("window");
                s.panel_window = window("panel_window");
                s.dock = doc.get("dock").and_then(Item::as_table).and_then(read_dock);
            }
            Err(e) => log::warn!("settings: {}: {e}; using the defaults", path.display()),
        }
        s
    }

    /// The file they are kept in (`None` in memory).
    pub fn path(&self) -> Option<&Path> {
        self.path.as_deref()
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
        doc["wheel_pans"] = value(self.wheel_pans);
        doc["welcomed"] = value(self.welcomed);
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
        let windows = [
            ("window", &self.window),
            ("panel_window", &self.panel_window),
        ];
        for (key, w) in windows {
            let Some(w) = w else { continue };
            let mut t = Table::new();
            t["width"] = value(whole(w.size[0]));
            t["height"] = value(whole(w.size[1]));
            if let Some([x, y]) = w.position {
                t["x"] = value(whole(x));
                t["y"] = value(whole(y));
            }
            t["maximized"] = value(w.maximized);
            doc[key] = Item::Table(t);
        }
        if let Some(d) = &self.dock {
            let mut t = Table::new();
            for (key, tabs) in AREA_KEYS.iter().zip(&d.areas) {
                t[*key] = value(tabs.iter().map(String::as_str).collect::<Array>());
            }
            t["active"] = value(d.active.iter().map(|&i| i as i64).collect::<Array>());
            t["sizes"] = value(d.sizes.iter().map(|&s| whole(s)).collect::<Array>());
            doc["dock"] = Item::Table(t);
        }
        doc.to_string()
    }

    /// Writes the settings on a worker thread (the UI thread never waits
    /// for the disk). Does nothing for in-memory settings, or in a folder
    /// whose app data was removed this session ([`lsr_core::user_data`]).
    pub fn save(&self) {
        if let Some((path, text)) = self.to_write() {
            std::thread::spawn(move || write(&path, &text));
        }
    }

    /// Writes the settings now, on this thread: only when the app is
    /// closing (no frame left to draw), where a worker could be cut off.
    pub fn save_now(&self) {
        if let Some((path, text)) = self.to_write() {
            write(&path, &text);
        }
    }

    fn to_write(&self) -> Option<(PathBuf, String)> {
        let path = self.path.clone()?;
        (!lsr_core::user_data::was_removed(&path)).then(|| (path, self.to_toml()))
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

fn write(path: &Path, text: &str) {
    let written = path
        .parent()
        .map_or(Ok(()), std::fs::create_dir_all)
        .and_then(|()| std::fs::write(path, text));
    if let Err(e) = written {
        log::warn!("settings: could not write {}: {e}", path.display());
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
        s.wheel_pans = true;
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
        assert!(back.wheel_pans);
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

    fn layout() -> (WindowGeometry, DockLayout) {
        let tabs = |t: &[&str]| t.iter().map(|s| (*s).to_owned()).collect::<Vec<_>>();
        (
            WindowGeometry {
                size: [1280.0, 760.0],
                position: Some([-1900.0, 40.0]),
                maximized: true,
            },
            DockLayout {
                areas: [
                    tabs(&["operators"]),
                    tabs(&["viewer", "parameters", "platform"]),
                    vec![],
                    tabs(&["patch", "stage", "outputs", "timeline"]),
                    tabs(&["learn"]),
                    vec![],
                ],
                active: [0, 2, 0, 1, 0, 0],
                sizes: [240.0, 410.0, 220.0, 300.0, 350.0],
            },
        )
    }

    /// Every setting, the window layout included, survives the file.
    #[test]
    fn the_whole_settings_text_round_trips() {
        let path = temp("whole");
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        let (window, dock) = layout();
        let mut s = UiSettings::load(path.clone());
        s.scale = 1.25;
        s.wire_labels = true;
        s.osc_local = true;
        s.wheel_pans = true;
        s.welcomed = true;
        s.ai_assist = Some(false);
        s.recent = vec![std::env::temp_dir().join("a.lasair")];
        s.window = Some(window);
        s.panel_window = Some(WindowGeometry {
            size: [640.0, 360.0],
            ..window
        });
        s.dock = Some(dock);
        let text = s.to_toml();
        std::fs::write(&path, &text).unwrap();
        let back = UiSettings::load(path.clone());
        assert_eq!(back, s, "{text}");
        assert_eq!(back.to_toml(), text, "the text is stable");
        // No position: the system places the window.
        s.window = Some(WindowGeometry {
            position: None,
            ..window
        });
        std::fs::write(&path, s.to_toml()).unwrap();
        assert_eq!(UiSettings::load(path.clone()).window, s.window);
        std::fs::remove_dir_all(path.parent().unwrap()).unwrap();
    }

    /// A file from before the layout was kept loads, with the default layout.
    #[test]
    fn an_old_settings_file_still_loads() {
        let path = temp("old");
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(
            &path,
            "scale = 1.5\nwire_labels = true\nosc_local = false\nrecent = [\"/p.lasair\"]\n",
        )
        .unwrap();
        let s = UiSettings::load(path.clone());
        assert_eq!(s.scale, 1.5);
        assert!(s.wire_labels);
        assert_eq!(s.recent, [PathBuf::from("/p.lasair")]);
        assert_eq!((s.window, s.dock), (None, None));
        std::fs::remove_dir_all(path.parent().unwrap()).unwrap();
    }

    /// A damaged `[window]` or `[dock]` is dropped whole (the defaults),
    /// and the rest of the file still counts.
    #[test]
    fn a_damaged_layout_falls_back_to_the_default() {
        let path = temp("bad-layout");
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        let (window, dock) = layout();
        let good = UiSettings {
            window: Some(window),
            dock: Some(dock),
            ..UiSettings::default()
        }
        .to_toml();
        for (from, to) in [
            ("width = 1280.0", "width = \"wide\""),
            ("height = 760.0", "height = -5.0"),
            ("y = 40.0\n", ""),
            ("maximized = true", "maximized = 1"),
            ("width = 1280.0", "width = 1e9"),
        ] {
            assert!(good.contains(from), "{from}");
            std::fs::write(&path, good.replace(from, to)).unwrap();
            let s = UiSettings::load(path.clone());
            assert_eq!(s.window, None, "{to}");
            assert!(s.dock.is_some(), "the dock is not affected by {to}");
        }
        for (from, to) in [
            ("active = [0, 2, 0, 1, 0, 0]", "active = [0, 2]"),
            ("active = [0, 2, 0, 1, 0, 0]", "active = [0, -2, 0, 1]"),
            (
                "sizes = [240.0, 410.0, 220.0, 300.0, 350.0]",
                "sizes = \"big\"",
            ),
            (
                "sizes = [240.0, 410.0, 220.0, 300.0, 350.0]",
                "sizes = [240.0, 0.0, 220.0]",
            ),
            ("left = [\"operators\"]", "left = [3]"),
            ("bottom = []\n", ""),
        ] {
            assert!(good.contains(from), "{from}");
            std::fs::write(&path, good.replace(from, to)).unwrap();
            let s = UiSettings::load(path.clone());
            assert_eq!(s.dock, None, "{to}");
            assert!(s.window.is_some(), "the window is not affected by {to}");
        }
        std::fs::write(&path, "scale = 2.0\nwindow = 3\ndock = \"x\"\n").unwrap();
        let s = UiSettings::load(path.clone());
        assert_eq!((s.scale, s.window, s.dock), (2.0, None, None));
        std::fs::remove_dir_all(path.parent().unwrap()).unwrap();
    }

    /// A layout from before the side columns had a lower area keeps its
    /// tabs and sizes.
    #[test]
    fn a_layout_without_lower_areas_still_loads() {
        let path = temp("four-areas");
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        let text = "[dock]\nleft = [\"operators\"]\nright = [\"viewer\", \"parameters\"]\n\
                    bottom = []\ncenter = [\"patch\"]\nactive = [0, 1, 0, 0]\n\
                    sizes = [240.0, 410.0, 200.0]\n";
        std::fs::write(&path, text).unwrap();
        let dock = UiSettings::load(path.clone()).dock.expect("kept");
        assert_eq!(dock.areas[1], ["viewer", "parameters"]);
        assert!(dock.areas[4].is_empty() && dock.areas[5].is_empty());
        assert_eq!(dock.active, [0, 1, 0, 0, 0, 0]);
        assert_eq!(dock.sizes[..3], [240.0, 410.0, 200.0]);
        assert_eq!(dock.sizes[3..], DEFAULT_SIZES[3..]);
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
