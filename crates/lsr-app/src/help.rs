//! The Help menu (audit F4): the manual, the keyboard shortcuts window and
//! About.
//!
//! The installers carry the examples and the licences but not the docs, so
//! Help > Manual asks the system to open the manual on the project's
//! website (from the workspace `repository` field) in the browser, only
//! when it is clicked. The app itself makes no request.
//!
//! The shortcuts window renders [`SHORTCUTS`], whose file and edit keys are
//! the very constants the app matches (so the list cannot drift from the
//! code), then the keyboard and canvas keys of View > Accessibility
//! ([`crate::accessibility::KEYS`]).

use std::path::{Path, PathBuf};

use egui::{Context, Key, KeyboardShortcut, Modifiers, Ui};

pub const NEW: KeyboardShortcut = KeyboardShortcut::new(Modifiers::COMMAND, Key::N);
pub const OPEN: KeyboardShortcut = KeyboardShortcut::new(Modifiers::COMMAND, Key::O);
pub const SAVE: KeyboardShortcut = KeyboardShortcut::new(Modifiers::COMMAND, Key::S);
pub const SAVE_AS: KeyboardShortcut =
    KeyboardShortcut::new(Modifiers::COMMAND.plus(Modifiers::SHIFT), Key::S);
pub const SETTINGS: KeyboardShortcut = KeyboardShortcut::new(Modifiers::COMMAND, Key::Comma);
pub const UNDO: KeyboardShortcut = KeyboardShortcut::new(Modifiers::COMMAND, Key::Z);
pub const REDO: KeyboardShortcut =
    KeyboardShortcut::new(Modifiers::COMMAND.plus(Modifiers::SHIFT), Key::Z);
pub const REDO_Y: KeyboardShortcut = KeyboardShortcut::new(Modifiers::COMMAND, Key::Y);
pub const PERFORM: KeyboardShortcut =
    KeyboardShortcut::new(Modifiers::COMMAND.plus(Modifiers::SHIFT), Key::P);

/// The manual's home on the project's website.
pub const MANUAL_URL: &str = concat!(env!("CARGO_PKG_REPOSITORY"), "/tree/main/docs/manual");
/// The project's source.
pub const SOURCE_URL: &str = env!("CARGO_PKG_REPOSITORY");
pub const LICENCE: &str = "MIT OR Apache-2.0";

/// Keys as the app matches them, or as words where several keys or a
/// place (the pointer over a panel) are involved.
#[derive(Debug, Clone, Copy)]
pub enum Keys {
    Shortcut(KeyboardShortcut),
    Text(&'static str),
}

/// One row of the shortcuts window: (where, keys, what they do).
pub type Row = (&'static str, Keys, &'static str);

/// The shortcuts besides those of View > Accessibility.
pub const SHORTCUTS: &[Row] = &[
    ("File", Keys::Shortcut(NEW), "New project"),
    ("File", Keys::Shortcut(OPEN), "Open a project"),
    ("File", Keys::Shortcut(SAVE), "Save"),
    (
        "File",
        Keys::Shortcut(SAVE_AS),
        "Save as a new project folder",
    ),
    ("File", Keys::Shortcut(SETTINGS), "Settings"),
    (
        "Edit",
        Keys::Shortcut(UNDO),
        "Undo (node edits, timeline, mappings)",
    ),
    ("Edit", Keys::Shortcut(REDO), "Redo"),
    ("Edit", Keys::Shortcut(REDO_Y), "Redo"),
    (
        "View",
        Keys::Shortcut(PERFORM),
        "Perform mode: the project's Panel alone, full screen",
    ),
    (
        "Perform mode",
        Keys::Text("Esc"),
        "Back to the editor (first leaves a field being typed into)",
    ),
    (
        "Canvas",
        Keys::Text("Tab or double-click"),
        "Search for an operator to add at the pointer",
    ),
    (
        "Timeline",
        Keys::Text("Space (pointer over the tracks)"),
        "Play / pause",
    ),
    (
        "Timeline",
        Keys::Text("Delete / Backspace"),
        "Delete the selected key",
    ),
    (
        "Parameters",
        Keys::Text("Esc"),
        "Leave a field without changing the value",
    ),
    (
        "Parameters",
        Keys::Text("Ctrl/Cmd+Enter"),
        "Apply a multi-line text or expression",
    ),
    (
        "Textport",
        Keys::Text("Enter, Shift+Enter"),
        "Run the line, new line",
    ),
    (
        "Textport",
        Keys::Text("Up / Down"),
        "Earlier / later commands",
    ),
];

/// The Help windows' state.
#[derive(Debug, Default)]
pub struct Help {
    shortcuts: bool,
    about: bool,
    /// The welcome is open, or waits for questions that come first.
    pub welcome: bool,
    /// Where the installed notices file is, found when About first opens.
    notices: Option<Option<PathBuf>>,
}

impl Help {
    /// With the welcome open or not.
    pub fn new(welcome: bool) -> Self {
        Self {
            welcome,
            ..Self::default()
        }
    }

    /// The menu's items.
    pub fn menu(&mut self, ui: &mut Ui) {
        if ui
            .button("Welcome")
            .on_hover_text("The first lesson, and the examples")
            .clicked()
        {
            self.welcome = true;
        }
        if ui
            .button("Manual")
            .on_hover_text(format!(
                "Open the manual in your browser ({MANUAL_URL}). The installers do not \
                 include it."
            ))
            .clicked()
        {
            crate::models_panel::open_url(MANUAL_URL);
        }
        if ui.button("Keyboard Shortcuts").clicked() {
            self.shortcuts = true;
        }
        ui.separator();
        if ui.button("About Lasair").clicked() {
            self.about = true;
        }
    }

    /// The windows; `adapter` is the GPU in use.
    pub fn windows(&mut self, ctx: &Context, adapter: Option<&lsr_gpu::AdapterReport>) {
        egui::Window::new("Keyboard Shortcuts")
            .open(&mut self.shortcuts)
            .resizable(true)
            .default_width(520.0)
            .show(ctx, |ui| {
                egui::ScrollArea::vertical().show(ui, shortcuts_ui);
            });
        if self.about && self.notices.is_none() {
            self.notices = Some(std::env::current_exe().ok().and_then(|e| notices_path(&e)));
        }
        let notices = self.notices.clone().flatten();
        egui::Window::new("About Lasair")
            .open(&mut self.about)
            .resizable(false)
            .show(ctx, |ui| about_ui(ui, adapter, notices.as_deref()));
    }
}

fn shortcuts_ui(ui: &mut Ui) {
    egui::Grid::new("lsr_help_shortcuts")
        .num_columns(3)
        .striped(true)
        .show(ui, |ui| {
            for (area, keys, what) in SHORTCUTS {
                ui.weak(*area);
                match keys {
                    Keys::Shortcut(s) => ui.monospace(ui.ctx().format_shortcut(s)),
                    Keys::Text(t) => ui.monospace(*t),
                };
                ui.label(*what);
                ui.end_row();
            }
        });
    ui.add_space(8.0);
    ui.strong("Moving around without a mouse, and the canvas");
    egui::Grid::new("lsr_help_keys")
        .num_columns(2)
        .striped(true)
        .show(ui, |ui| {
            for (keys, what) in crate::accessibility::KEYS {
                ui.monospace(*keys);
                ui.label(*what);
                ui.end_row();
            }
        });
}

fn about_ui(ui: &mut Ui, adapter: Option<&lsr_gpu::AdapterReport>, notices: Option<&Path>) {
    ui.heading(format!("Lasair {}", lsr_core::VERSION));
    ui.label("A real-time visual instrument.");
    ui.add_space(6.0);
    egui::Grid::new("lsr_help_about")
        .num_columns(2)
        .show(ui, |ui| {
            ui.weak("Licence");
            ui.label(LICENCE);
            ui.end_row();
            ui.weak("Source");
            ui.label(SOURCE_URL);
            ui.end_row();
            ui.weak("GPU");
            match adapter {
                Some(a) => ui.label(format!("{} ({}, {})", a.name, a.backend, a.device_type)),
                None => ui.label("none: the engine is unavailable"),
            };
            ui.end_row();
            if let Some(a) = adapter.filter(|a| !a.driver.is_empty() || !a.driver_info.is_empty()) {
                ui.weak("Driver");
                ui.label(format!("{} {}", a.driver, a.driver_info).trim().to_owned());
                ui.end_row();
            }
            ui.weak("Third-party notices");
            match notices {
                Some(p) => ui.label(p.display().to_string()),
                None => ui.label(
                    "THIRD-PARTY-NOTICES.txt beside the app in installed builds; a build from \
                 source has none (packaging/third-party-notices.sh writes it)",
                ),
            };
            ui.end_row();
            // NDI's licence asks for the notice and the link here.
            ui.weak("NDI\u{ae}");
            ui.horizontal_wrapped(|ui| {
                ui.label("NDI\u{ae} is a registered trademark of Vizrt NDI AB.");
                if ui.link("https://ndi.video").clicked() {
                    crate::models_panel::open_url("https://ndi.video");
                }
            });
            ui.end_row();
        });
    ui.add_space(6.0);
    ui.weak("Lasair sends nothing about you or your use of it anywhere.");
}

/// Where the installers put `THIRD-PARTY-NOTICES.txt`, for the app at
/// `exe`: beside it on Windows, in `Contents/Resources` on macOS, in
/// `usr/share/lasair` of the AppImage on Linux. The path is not checked
/// (no disk access while drawing); a build from source has no such file.
pub fn notices_path(exe: &Path) -> Option<PathBuf> {
    let dir = exe.parent()?;
    let file = "THIRD-PARTY-NOTICES.txt";
    Some(if cfg!(target_os = "macos") {
        dir.parent()?.join("Resources").join(file)
    } else if cfg!(windows) {
        dir.join(file)
    } else {
        dir.parent()?.join("share").join("lasair").join(file)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn no_two_rows_claim_the_same_shortcut() {
        let combos: Vec<KeyboardShortcut> = SHORTCUTS
            .iter()
            .filter_map(|(_, k, _)| match k {
                Keys::Shortcut(s) => Some(*s),
                Keys::Text(_) => None,
            })
            .collect();
        for (i, a) in combos.iter().enumerate() {
            assert!(!combos[i + 1..].contains(a), "{a:?} twice");
        }
        assert!(combos.contains(&SAVE) && combos.contains(&SETTINGS));
    }

    #[test]
    fn the_links_come_from_the_workspace_repository() {
        assert!(SOURCE_URL.starts_with("https://"), "{SOURCE_URL}");
        assert!(MANUAL_URL.starts_with(SOURCE_URL) && MANUAL_URL.ends_with("/docs/manual"));
    }

    #[test]
    fn the_notices_sit_where_the_installers_put_them() {
        let exe = if cfg!(target_os = "macos") {
            PathBuf::from("/Applications/Lasair.app/Contents/MacOS/lasair-app")
        } else if cfg!(windows) {
            PathBuf::from(r"C:\Program Files\Lasair\lasair-app.exe")
        } else {
            PathBuf::from("/tmp/.mount/usr/bin/lasair-app")
        };
        let p = notices_path(&exe).unwrap();
        assert!(p.ends_with("THIRD-PARTY-NOTICES.txt"));
        if cfg!(target_os = "macos") {
            assert!(p.starts_with("/Applications/Lasair.app/Contents/Resources"));
        }
    }
}
