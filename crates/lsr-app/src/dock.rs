//! Minimal docking layout: a left and a right column, each with an upper and
//! a lower area, a bottom and a centre area. Each area is a tab group. Tabs
//! are dragged between areas or reordered by dropping them on another tab;
//! all but the centre are resizable. An area without tabs takes no room and
//! shows as a drop target while a tab is dragged.
//!
//! This exists because `egui_dock` and `egui_tiles` do not yet support egui
//! 0.37 (PRD A5). The API mirrors `egui_dock`'s `DockState` + `TabViewer` so
//! the module can be swapped out once they catch up.

use egui::{Id, Sense, Ui};

/// A dock area. The order is that of the settings file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Area {
    Left,
    Right,
    Bottom,
    Center,
    LeftLower,
    RightLower,
}

/// How many areas there are.
pub const AREAS: usize = 6;
/// How many of them have a size of their own (all but the centre).
pub const SIZES: usize = 5;

impl Area {
    /// The order F6 walks in.
    pub const ALL: [Area; AREAS] = [
        Area::Left,
        Area::LeftLower,
        Area::Right,
        Area::RightLower,
        Area::Bottom,
        Area::Center,
    ];

    const fn index(self) -> usize {
        self as usize
    }

    /// Where the area's size is in [`DockState::sizes`].
    const fn size_index(self) -> Option<usize> {
        match self {
            Area::Left => Some(0),
            Area::Right => Some(1),
            Area::Bottom => Some(2),
            Area::LeftLower => Some(3),
            Area::RightLower => Some(4),
            Area::Center => None,
        }
    }

    /// The area under this one in its column.
    const fn lower(self) -> Option<Area> {
        match self {
            Area::Left => Some(Area::LeftLower),
            Area::Right => Some(Area::RightLower),
            _ => None,
        }
    }
}

/// Has the panel `salt` of `ui` take its size from [`DockState::sizes`].
/// egui keeps the size it drew last, which a small window or a reset of the
/// layout must not leave behind.
fn forget_size(ui: &Ui, salt: &'static str) {
    let id = ui.scope_id().with_salt(egui::IdSalt::new(salt));
    ui.data_mut(|d| d.remove::<egui::containers::panel::PanelState>(id));
}

/// Whether an area that was to be `size` and was drawn as `drawn` has a new
/// size, and is not only cut to the `room` there is.
fn chosen(size: f32, drawn: f32, room: f32) -> bool {
    size <= room || drawn < room - 1.0
}

/// Renders tab contents for a [`DockState`].
pub trait TabViewer {
    type Tab;
    fn title(&self, tab: &Self::Tab) -> String;
    fn ui(&mut self, ui: &mut Ui, tab: &mut Self::Tab);
}

/// Identifies a tab being dragged.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct TabRef {
    area: Area,
    index: usize,
}

/// A requested move, applied after the frame's layout is complete.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Move {
    from: TabRef,
    to: Area,
    /// Insert before this index in the target area; `None` appends.
    before: Option<usize>,
}

/// The widths of the left and right columns and the heights of the bottom,
/// lower left and lower right areas before the user resizes them.
pub const DEFAULT_SIZES: [f32; SIZES] = [260.0, 300.0, 220.0, 420.0, 400.0];
/// The least height the upper area of a column keeps.
const UPPER_MIN: f32 = 80.0;
/// The panel sizes a saved layout may set. The user can drag a panel
/// smaller than is useful; a saved size outside the range is brought into
/// it, not treated as damage.
const SIZE_RANGE: std::ops::RangeInclusive<f32> = 20.0..=4000.0;

/// Tabs per area plus the active tab of each area.
#[derive(Debug, Clone)]
pub struct DockState<Tab> {
    areas: [Vec<Tab>; AREAS],
    active: [usize; AREAS],
    /// The active tab button of each area last frame, for F6.
    tab_ids: [Option<Id>; AREAS],
    /// The area F6 moved focus to last, as an index into [`Area::ALL`].
    key_area: usize,
    /// The areas' outer sizes, as last drawn ([`DEFAULT_SIZES`]).
    sizes: [f32; SIZES],
    /// Counts changes to the tabs or the active ones (to save the layout).
    revision: u64,
}

impl<Tab> DockState<Tab> {
    pub fn new(left: Vec<Tab>, right: Vec<Tab>, bottom: Vec<Tab>, center: Vec<Tab>) -> Self {
        Self {
            areas: [left, right, bottom, center, Vec::new(), Vec::new()],
            active: [0; AREAS],
            tab_ids: [None; AREAS],
            key_area: AREAS - 1,
            sizes: DEFAULT_SIZES,
            revision: 0,
        }
    }

    /// The same with tabs under the left and the right area.
    pub fn with_lower(mut self, left: Vec<Tab>, right: Vec<Tab>) -> Self {
        self.areas[Area::LeftLower.index()] = left;
        self.areas[Area::RightLower.index()] = right;
        self
    }

    /// Goes up whenever a tab moves, opens or closes, or another becomes
    /// active.
    pub fn revision(&self) -> u64 {
        self.revision
    }

    /// The areas' sizes in points, in the order of [`DEFAULT_SIZES`].
    pub fn sizes(&self) -> [f32; SIZES] {
        self.sizes
    }

    /// The layout as tab ids, for the user settings.
    pub fn layout(&self, id: impl Fn(&Tab) -> &'static str) -> crate::settings::DockLayout {
        crate::settings::DockLayout {
            areas: self
                .areas
                .each_ref()
                .map(|tabs| tabs.iter().map(|t| id(t).to_owned()).collect()),
            active: self.active,
            sizes: self.sizes.map(f32::round),
        }
    }

    /// A saved layout, if it is whole: every id is a tab (`parse`), no tab
    /// is there twice, every tab in `required` is there, and the panel
    /// sizes are sane. Anything else is `None` (use the default layout).
    pub fn from_layout(
        layout: &crate::settings::DockLayout,
        parse: impl Fn(&str) -> Option<Tab>,
        required: &[Tab],
    ) -> Option<Self>
    where
        Tab: PartialEq,
    {
        let mut areas: [Vec<Tab>; AREAS] = Default::default();
        for (tabs, ids) in areas.iter_mut().zip(&layout.areas) {
            for id in ids {
                let tab = parse(id)?;
                if tabs.contains(&tab) {
                    return None;
                }
                tabs.push(tab);
            }
        }
        let count = |t: &Tab| areas.iter().flatten().filter(|x| *x == t).count();
        if areas.iter().flatten().any(|t| count(t) > 1) || required.iter().any(|t| count(t) != 1) {
            return None;
        }
        if !layout.sizes.iter().all(|s| s.is_finite()) {
            return None;
        }
        let active =
            std::array::from_fn(|i| layout.active[i].min(areas[i].len().saturating_sub(1)));
        Some(Self {
            areas,
            active,
            sizes: layout
                .sizes
                .map(|s| s.clamp(*SIZE_RANGE.start(), *SIZE_RANGE.end())),
            ..Self::new(Vec::new(), Vec::new(), Vec::new(), Vec::new())
        })
    }

    #[cfg(test)]
    pub fn tabs(&self, area: Area) -> &[Tab] {
        &self.areas[area.index()]
    }

    #[cfg(test)]
    pub fn active(&self, area: Area) -> Option<&Tab> {
        self.areas[area.index()].get(self.active[area.index()])
    }

    /// Makes the first tab matching `pred` active and returns whether one was found.
    pub fn focus(&mut self, mut pred: impl FnMut(&Tab) -> bool) -> bool {
        for area in Area::ALL {
            if let Some(i) = self.areas[area.index()].iter().position(&mut pred) {
                if self.active[area.index()] != i {
                    self.active[area.index()] = i;
                    self.revision += 1;
                }
                return true;
            }
        }
        false
    }

    /// Shows `tab`: makes it active where it is, or adds it to `area` (a
    /// panel that is closed by default).
    pub fn open(&mut self, area: Area, tab: Tab)
    where
        Tab: PartialEq,
    {
        if self.focus(|t| *t == tab) {
            return;
        }
        self.areas[area.index()].push(tab);
        self.active[area.index()] = self.areas[area.index()].len() - 1;
        self.revision += 1;
    }

    /// Removes the first tab matching `pred`, keeping its area's active
    /// index valid. Returns whether one was found.
    pub fn close(&mut self, mut pred: impl FnMut(&Tab) -> bool) -> bool {
        for area in Area::ALL {
            let tabs = &mut self.areas[area.index()];
            if let Some(i) = tabs.iter().position(&mut pred) {
                tabs.remove(i);
                let active = &mut self.active[area.index()];
                if *active > i {
                    *active -= 1;
                }
                *active = (*active).min(tabs.len().saturating_sub(1));
                self.revision += 1;
                return true;
            }
        }
        false
    }

    /// Moves a tab, keeping each area's active index valid. The moved tab
    /// becomes active in its new area.
    fn apply(&mut self, mv: Move) {
        let (from, to) = (mv.from.area.index(), mv.to.index());
        if mv.from.index >= self.areas[from].len() {
            return;
        }
        self.revision += 1;
        let tab = self.areas[from].remove(mv.from.index);
        let mut before = mv.before.unwrap_or(self.areas[to].len());
        if from == to && mv.from.index < before {
            before -= 1;
        }
        let before = before.min(self.areas[to].len());
        self.areas[to].insert(before, tab);
        self.active[to] = before;
        if from != to {
            let len = self.areas[from].len();
            self.active[from] = self.active[from].min(len.saturating_sub(1));
        }
    }

    /// Moves keyboard focus to the active tab of the next (or previous)
    /// area that has tabs (F6 / Shift+F6); Tab then walks into the panel.
    pub fn focus_next_area(&mut self, ctx: &egui::Context, forward: bool) {
        let n = Area::ALL.len();
        for step in 1..=n {
            let at = if forward {
                (self.key_area + step) % n
            } else {
                (self.key_area + n - step) % n
            };
            let i = Area::ALL[at].index();
            if !self.areas[i].is_empty()
                && let Some(id) = self.tab_ids[i]
            {
                self.key_area = at;
                ctx.memory_mut(|m| m.request_focus(id));
                return;
            }
        }
    }

    /// Lays out all areas into `ui` (normally the window's root `Ui`).
    pub fn show(&mut self, ui: &mut Ui, viewer: &mut impl TabViewer<Tab = Tab>) {
        let mut pending: Option<Move> = None;
        self.tab_ids = [None; AREAS];
        let dragging = egui::DragAndDrop::has_payload_of_type::<TabRef>(ui.ctx());

        // Side panels are laid out before the centre.
        for area in [Area::Left, Area::Right, Area::Bottom, Area::Center] {
            let has_tabs = |a: Area| !self.areas[a.index()].is_empty();
            let empty = !has_tabs(area) && !area.lower().is_some_and(has_tabs);
            if empty && !dragging && area != Area::Center {
                continue;
            }
            let size = area.size_index().map_or(0.0, |i| self.sizes[i]);
            let room = if area == Area::Bottom {
                ui.available_height()
            } else {
                ui.available_width()
            };
            let mut contents = |ui: &mut Ui| {
                if let Some(mv) = self.column_ui(ui, area, dragging, viewer) {
                    pending = Some(mv);
                }
            };
            let panel = match area {
                Area::Left => {
                    forget_size(ui, "dock_left");
                    egui::Panel::left("dock_left")
                }
                Area::Right => {
                    forget_size(ui, "dock_right");
                    egui::Panel::right("dock_right")
                }
                Area::Bottom => {
                    forget_size(ui, "dock_bottom");
                    egui::Panel::bottom("dock_bottom")
                }
                _ => {
                    egui::CentralPanel::default().show(ui, &mut contents);
                    continue;
                }
            };
            let drawn = panel
                .resizable(true)
                .default_size(size)
                .show(ui, &mut contents)
                .response
                .rect
                .size();
            let drawn = if area == Area::Bottom {
                drawn.y
            } else {
                drawn.x
            };
            // An empty area shown only as a drop target keeps its size.
            if let Some(i) = area.size_index()
                && !empty
                && drawn > 0.0
                && chosen(size, drawn, room)
            {
                self.sizes[i] = drawn;
            }
        }

        if let Some(mv) = pending {
            self.apply(mv);
        }
    }

    /// An area and, in a side column, the one under it.
    fn column_ui(
        &mut self,
        ui: &mut Ui,
        area: Area,
        dragging: bool,
        viewer: &mut impl TabViewer<Tab = Tab>,
    ) -> Option<Move> {
        let has_tabs = |a: Area| !self.areas[a.index()].is_empty();
        let Some(lower) = area.lower().filter(|l| dragging || has_tabs(*l)) else {
            return self.area_ui(ui, area, viewer);
        };
        if !dragging && !has_tabs(area) {
            return self.area_ui(ui, lower, viewer);
        }
        let keep = has_tabs(area) && has_tabs(lower);
        let i = lower.size_index()?;
        let most = (ui.available_height() - UPPER_MIN).max(UPPER_MIN);
        let salt = ["dock_lower_left", "dock_lower_right"][usize::from(area == Area::Right)];
        forget_size(ui, salt);
        let below = egui::Panel::bottom(salt)
            .resizable(true)
            .default_size(self.sizes[i])
            .size_range(UPPER_MIN..=most)
            .frame(egui::Frame::NONE.inner_margin(egui::Margin {
                top: 4,
                ..Default::default()
            }))
            .show(ui, |ui| {
                // Its height is the user's, not that of what it shows now.
                ui.set_min_height(ui.available_height());
                self.area_ui(ui, lower, viewer)
            });
        if keep {
            let drawn = below.response.rect.height();
            if chosen(self.sizes[i], drawn, most) {
                self.sizes[i] = drawn;
            }
        }
        let above = egui::CentralPanel::default()
            .frame(egui::Frame::NONE)
            .show(ui, |ui| self.area_ui(ui, area, viewer));
        below.inner.or(above.inner)
    }

    fn area_ui(
        &mut self,
        ui: &mut Ui,
        area: Area,
        viewer: &mut impl TabViewer<Tab = Tab>,
    ) -> Option<Move> {
        let mut pending = None;
        let area_rect = ui.max_rect();

        // Tab bar.
        ui.horizontal(|ui| {
            for index in 0..self.areas[area.index()].len() {
                let title = viewer.title(&self.areas[area.index()][index]);
                let selected = self.active[area.index()] == index;
                // One widget senses both, so a click selects and a drag moves.
                let response = ui
                    .add(egui::Button::selectable(selected, title).sense(Sense::click_and_drag()));
                if response.drag_started() {
                    egui::DragAndDrop::set_payload(ui.ctx(), TabRef { area, index });
                }
                if response.dragged() {
                    ui.ctx().set_cursor_icon(egui::CursorIcon::Grabbing);
                }
                if response.clicked() && !selected {
                    self.active[area.index()] = index;
                    self.revision += 1;
                }
                if selected {
                    self.tab_ids[area.index()] = Some(response.id);
                }
                if let Some(from) = response.dnd_release_payload::<TabRef>() {
                    pending = Some(Move {
                        from: *from,
                        to: area,
                        before: Some(index),
                    });
                }
            }
        });
        ui.separator();

        // Active tab body.
        let active = self.active[area.index()];
        if let Some(tab) = self.areas[area.index()].get_mut(active) {
            viewer.ui(ui, tab);
        } else {
            ui.centered_and_justified(|ui| ui.weak("Drop a tab here"));
        }

        // Dropping anywhere else in the area appends.
        let drop = ui.interact(
            area_rect,
            Id::unique(("dock_area", area.index())),
            Sense::hover(),
        );
        if pending.is_none()
            && let Some(from) = drop.dnd_release_payload::<TabRef>()
        {
            pending = Some(Move {
                from: *from,
                to: area,
                before: None,
            });
        }
        pending
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn state() -> DockState<&'static str> {
        DockState::new(vec!["a", "b"], vec!["c"], vec![], vec!["d", "e", "f"])
    }

    fn mv(area: Area, index: usize, to: Area, before: Option<usize>) -> Move {
        Move {
            from: TabRef { area, index },
            to,
            before,
        }
    }

    #[test]
    fn move_between_areas_appends_and_activates() {
        let mut s = state();
        s.apply(mv(Area::Left, 1, Area::Bottom, None));
        assert_eq!(s.tabs(Area::Left), ["a"]);
        assert_eq!(s.tabs(Area::Bottom), ["b"]);
        assert_eq!(s.active(Area::Bottom), Some(&"b"));
    }

    #[test]
    fn reorder_within_area() {
        let mut s = state();
        s.apply(mv(Area::Center, 0, Area::Center, Some(2)));
        assert_eq!(s.tabs(Area::Center), ["e", "d", "f"]);
        assert_eq!(s.active(Area::Center), Some(&"d"));
        s.apply(mv(Area::Center, 2, Area::Center, Some(0)));
        assert_eq!(s.tabs(Area::Center), ["f", "e", "d"]);
    }

    #[test]
    fn emptying_an_area_keeps_active_index_valid() {
        let mut s = state();
        s.apply(mv(Area::Right, 0, Area::Left, Some(0)));
        assert!(s.tabs(Area::Right).is_empty());
        assert_eq!(s.active(Area::Right), None);
        assert_eq!(s.tabs(Area::Left), ["c", "a", "b"]);
    }

    #[test]
    fn stale_move_is_ignored() {
        let mut s = state();
        s.apply(mv(Area::Bottom, 3, Area::Left, None));
        assert_eq!(s.tabs(Area::Left), ["a", "b"]);
    }

    #[test]
    fn open_adds_a_closed_tab_or_focuses_an_open_one() {
        let mut s = state();
        s.open(Area::Bottom, "t");
        assert_eq!(s.tabs(Area::Bottom), ["t"]);
        assert_eq!(s.active(Area::Bottom), Some(&"t"));
        // Already open: focused where it is, not added again.
        s.open(Area::Bottom, "e");
        assert_eq!(s.tabs(Area::Bottom), ["t"]);
        assert_eq!(s.active(Area::Center), Some(&"e"));
    }

    #[test]
    fn close_removes_a_tab_and_keeps_active_valid() {
        let mut s = state();
        s.focus(|t| *t == "f");
        assert!(s.close(|t| *t == "d"));
        assert_eq!(s.tabs(Area::Center), ["e", "f"]);
        assert_eq!(s.active(Area::Center), Some(&"f"));
        assert!(s.close(|t| *t == "f"));
        assert_eq!(s.active(Area::Center), Some(&"e"));
        assert!(s.close(|t| *t == "c"));
        assert_eq!(s.active(Area::Right), None);
        assert!(!s.close(|t| *t == "zzz"));
    }

    fn parse(id: &str) -> Option<&'static str> {
        ["a", "b", "c", "d", "e", "f", "t"]
            .into_iter()
            .find(|t| *t == id)
    }

    #[test]
    fn a_layout_round_trips_and_counts_changes() {
        let mut s = state();
        let r = s.revision();
        s.apply(mv(Area::Left, 1, Area::Bottom, None));
        s.open(Area::Right, "t");
        assert!(s.revision() > r);
        let layout = s.layout(|t| t);
        let back = DockState::from_layout(&layout, parse, &["a", "d"]).unwrap();
        for area in Area::ALL {
            assert_eq!(back.tabs(area), s.tabs(area));
            assert_eq!(back.active(area), s.active(area));
        }
        assert_eq!(back.sizes(), DEFAULT_SIZES);
        // Focusing the tab that is already active is no change.
        let r = s.revision();
        s.focus(|t| *t == "t");
        assert_eq!(s.revision(), r);
    }

    /// A malformed or unknown layout is not used: the caller keeps the default.
    #[test]
    fn a_bad_layout_is_refused() {
        let good = state().layout(|t| t);
        let with = |f: &dyn Fn(&mut crate::settings::DockLayout)| {
            let mut l = good.clone();
            f(&mut l);
            DockState::from_layout(&l, parse, &["a", "d"]).is_some()
        };
        assert!(with(&|_| {}));
        assert!(!with(&|l| l.areas[0].push("zzz".into())), "an unknown tab");
        assert!(!with(&|l| l.areas[2].push("a".into())), "a tab twice");
        assert!(
            !with(&|l| l.areas[3].retain(|t| t != "d")),
            "a required tab missing"
        );
        assert!(
            !with(&|l| l.sizes[1] = f32::NAN),
            "a size that is no number"
        );
        assert!(
            with(&|l| l.areas[0].retain(|t| t != "b")),
            "an optional tab may go"
        );
        // An active index past the end is pulled back, not refused, and so
        // is a panel dragged smaller than is useful (the user can do that).
        let mut l = good.clone();
        l.active = [9; AREAS];
        l.sizes = [5.0, 300.0, 90_000.0, 420.0, 400.0];
        let s = DockState::from_layout(&l, parse, &[]).unwrap();
        assert_eq!(s.sizes(), [20.0, 300.0, 4000.0, 420.0, 400.0]);
        assert_eq!(s.active(Area::Center), Some(&"f"));
        assert_eq!(s.active(Area::Bottom), None);
    }

    struct Rects(std::collections::BTreeMap<&'static str, egui::Rect>);

    impl TabViewer for Rects {
        type Tab = &'static str;
        fn title(&self, tab: &Self::Tab) -> String {
            (*tab).to_owned()
        }
        fn ui(&mut self, ui: &mut Ui, tab: &mut Self::Tab) {
            self.0.insert(tab, ui.max_rect());
            ui.take_available_space();
        }
    }

    /// The lower area of a column is under the upper one, both are drawn,
    /// and a column with only a lower area gives it the whole height.
    #[test]
    fn a_side_column_shows_two_areas_at_once() {
        let shown = |s: &mut DockState<&'static str>| {
            let ctx = egui::Context::default();
            let mut rects = Rects(Default::default());
            for _ in 0..2 {
                let input = egui::RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(
                        egui::Pos2::ZERO,
                        egui::vec2(1200.0, 900.0),
                    )),
                    ..Default::default()
                };
                rects.0.clear();
                ctx.run_ui(input, |ui| s.show(ui, &mut rects))
                    .textures_delta
                    .clear();
            }
            rects.0
        };
        let mut s =
            DockState::new(vec!["a"], vec!["c"], vec![], vec!["d"]).with_lower(vec![], vec!["e"]);
        let r = shown(&mut s);
        assert_eq!(r.len(), 4, "{r:?}");
        assert!(r["c"].bottom() < r["e"].top(), "{r:?}");
        assert!((r["c"].left() - r["e"].left()).abs() < 1.0, "{r:?}");
        assert!(r["c"].height() > 200.0 && r["e"].height() > 200.0, "{r:?}");
        assert!(r["d"].right() < r["e"].left(), "{r:?}");
        assert!(s.close(|t| *t == "c"));
        let r = shown(&mut s);
        assert!(r["e"].height() > 700.0, "{r:?}");
    }

    /// Sizes stay as they are from frame to frame, a window that was small
    /// for a while gives them back, and new sizes are taken at once.
    #[test]
    fn sizes_outlive_a_small_window() {
        let ctx = egui::Context::default();
        let draw = |s: &mut DockState<&'static str>, height: f32| {
            for _ in 0..10 {
                let input = egui::RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(
                        egui::Pos2::ZERO,
                        egui::vec2(1600.0, height),
                    )),
                    ..Default::default()
                };
                ctx.run_ui(input, |ui| s.show(ui, &mut Rects(Default::default())))
                    .textures_delta
                    .clear();
            }
        };
        let new = || {
            DockState::new(vec!["a"], vec!["c"], vec!["b"], vec!["d"])
                .with_lower(vec!["f"], vec!["e"])
        };
        let mut s = new();
        draw(&mut s, 1200.0);
        let sizes = s.sizes();
        for (i, (now, first)) in sizes.iter().zip(DEFAULT_SIZES).enumerate() {
            assert!((now - first).abs() < 1.0, "{i}: {now} for {first}");
        }
        draw(&mut s, 500.0);
        draw(&mut s, 1200.0);
        assert_eq!(s.sizes(), sizes);
        s.sizes = [200.0, 300.0, 120.0, 250.0, 260.0];
        draw(&mut s, 1200.0);
        assert_eq!(s.sizes(), [200.0, 300.0, 120.0, 250.0, 260.0]);
        s = new();
        draw(&mut s, 1200.0);
        assert_eq!(s.sizes(), sizes, "a reset");
    }

    #[test]
    fn focus_finds_tab() {
        let mut s = state();
        assert!(s.focus(|t| *t == "f"));
        assert_eq!(s.active(Area::Center), Some(&"f"));
        assert!(!s.focus(|t| *t == "zzz"));
    }
}
