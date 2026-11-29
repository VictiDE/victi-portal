//! The source dialog's logic, without Wayland or a scene: tabs (screens,
//! windows, and for screenshots a region), a grid of entries, the focus,
//! the selection, the options ("show the pointer", "remember this
//! choice") and the two buttons. Keys and presses go in; what to draw
//! ([`Dialog::view`]) and the outcome come out.
//!
//! The keyboard alone is enough, and the focus is always visible:
//!
//! - Tab / Shift+Tab move between the tab row, the grid, each option, Cancel
//!   and the confirm button; Ctrl+Tab / Ctrl+Shift+Tab (or Ctrl+PageDown /
//!   PageUp) switch tabs from anywhere;
//! - in the tab row, Left and Right switch tabs;
//! - in the grid, the arrows move (Up from the first row goes to the tabs,
//!   Down from the last to the options), Home and End go to the first and
//!   the last entry, PageUp and PageDown by a page; Space picks the focused
//!   entry (with `multiple`, adds it or takes it away);
//! - Space on an option toggles it; Space or Enter on Cancel cancels;
//!   Enter anywhere else confirms, if something is chosen;
//! - Escape cancels.
//!
//! Without `multiple` the entry with the focus is the chosen one: moving
//! the focus moves the choice. With it, the chosen ones are ticked, and
//! confirming with none ticked takes the focused one.

use crate::source::{SourceInfo, SourceKind};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tab {
    Screens,
    Windows,
    Region,
}

impl Tab {
    pub fn index(self) -> u32 {
        match self {
            Self::Screens => 0,
            Self::Windows => 1,
            Self::Region => 2,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Screens => "Screens",
            Self::Windows => "Windows",
            Self::Region => "Area",
        }
    }
}

/// One thing to choose.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Entry {
    /// `None` for the region entry.
    pub source: Option<SourceInfo>,
    /// The output's name, or the window's title.
    pub title: String,
    /// The output's size and description, or the window's app id.
    pub detail: String,
}

impl Entry {
    pub fn of(source: &SourceInfo) -> Self {
        match source.kind {
            SourceKind::Output => {
                let mut detail = match source.size {
                    Some((w, h)) => format!("{w} × {h}"),
                    None => String::new(),
                };
                if !source.title.is_empty() {
                    if !detail.is_empty() {
                        detail.push_str(" · ");
                    }
                    detail.push_str(&source.title);
                }
                Self {
                    source: Some(source.clone()),
                    title: source.id.clone(),
                    detail,
                }
            }
            SourceKind::Window => Self {
                source: Some(source.clone()),
                title: if source.title.is_empty() {
                    source.app_id.clone()
                } else {
                    source.title.clone()
                },
                detail: source.app_id.clone(),
            },
        }
    }

    fn id(&self) -> Option<&str> {
        self.source.as_ref().map(|s| s.id.as_str())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Focus {
    /// The tab row (the shown tab has the focus).
    Tabs,
    /// An entry of the shown tab.
    Item(usize),
    Pointer,
    Remember,
    Cancel,
    Confirm,
}

impl Focus {
    /// The scene's `focus_kind`.
    pub fn kind(self) -> u32 {
        match self {
            Self::Tabs => 0,
            Self::Item(_) => 1,
            Self::Pointer => 2,
            Self::Remember => 3,
            Self::Cancel => 4,
            Self::Confirm => 5,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Key {
    Left,
    Right,
    Up,
    Down,
    Tab,
    BackTab,
    NextTab,
    PrevTab,
    Home,
    End,
    PageUp,
    PageDown,
    Space,
    Enter,
    Escape,
}

/// A press the scene reports (`emit press_item(i)` and the others).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Press {
    Tab(usize),
    Item(usize),
    Pointer,
    Remember,
    Cancel,
    Confirm,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Choice {
    pub sources: Vec<SourceInfo>,
    /// The region entry was chosen: the area is selected next.
    pub region: bool,
    /// The pointer switch, if it was offered.
    pub pointer: Option<bool>,
    /// The remember switch (false if it was not offered).
    pub remember: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Outcome {
    Continue,
    Cancel,
    Confirm(Choice),
}

/// What the dialog is set up with.
#[derive(Debug, Clone)]
pub struct Setup {
    pub tabs: Vec<Tab>,
    pub multiple: bool,
    /// `Some(initial)` offers the pointer switch.
    pub pointer: Option<bool>,
    /// `Some(initial)` offers the remember switch.
    pub remember: Option<bool>,
    /// Entries per grid row, and rows shown at once.
    pub columns: usize,
    pub rows: usize,
}

#[derive(Debug, Clone)]
pub struct Dialog {
    tabs: Vec<Tab>,
    entries: Vec<Vec<Entry>>,
    tab: usize,
    focus: Focus,
    /// Without `multiple`: the chosen entry of each tab (its id).
    chosen: Option<(usize, String)>,
    /// With `multiple`: the ticked entries, (tab, id), in the order ticked.
    ticked: Vec<(usize, String)>,
    multiple: bool,
    pointer: Option<bool>,
    remember: Option<bool>,
    columns: usize,
    rows: usize,
    first_row: usize,
}

/// What the scene draws.
#[derive(Debug, Clone, PartialEq)]
pub struct View<'a> {
    pub tabs: &'a [Tab],
    pub tab: usize,
    pub entries: &'a [Entry],
    /// Per entry of the shown tab: chosen (ticked, or the one choice).
    pub chosen: Vec<bool>,
    pub focus: Focus,
    pub first_row: usize,
    /// Grid rows shown.
    pub rows: usize,
    pub multiple: bool,
    pub pointer: Option<bool>,
    pub remember: Option<bool>,
    pub can_confirm: bool,
    pub region_shown: bool,
}

impl Dialog {
    pub fn new(setup: Setup, entries: Vec<Vec<Entry>>) -> Self {
        assert_eq!(setup.tabs.len(), entries.len());
        assert!(!setup.tabs.is_empty());
        let mut d = Self {
            tabs: setup.tabs,
            entries,
            tab: 0,
            focus: Focus::Tabs,
            chosen: None,
            ticked: Vec::new(),
            multiple: setup.multiple,
            pointer: setup.pointer,
            remember: setup.remember,
            columns: setup.columns.max(1),
            rows: setup.rows.max(1),
            first_row: 0,
        };
        // Start on the first tab that has something, on its first entry.
        if let Some(t) = d.entries.iter().position(|e| !e.is_empty()) {
            d.show_tab(t);
        }
        d
    }

    pub fn tab(&self) -> Tab {
        self.tabs[self.tab]
    }

    pub fn focus(&self) -> Focus {
        self.focus
    }

    fn shown(&self) -> &[Entry] {
        &self.entries[self.tab]
    }

    fn show_tab(&mut self, t: usize) {
        self.tab = t.min(self.tabs.len() - 1);
        self.first_row = 0;
        if self.shown().is_empty() {
            if matches!(self.focus, Focus::Item(_)) {
                self.focus = Focus::Tabs;
            }
        } else {
            // The chosen entry of this tab, else the first.
            let at = self.chosen_index().unwrap_or(0);
            self.focus_item(at);
        }
    }

    fn chosen_index(&self) -> Option<usize> {
        let (t, id) = self.chosen.as_ref()?;
        if *t != self.tab {
            return None;
        }
        self.shown()
            .iter()
            .position(|e| e.id() == Some(id.as_str()))
    }

    fn key_of(&self, i: usize) -> (usize, String) {
        let id = self.shown()[i].id().unwrap_or("region").to_string();
        (self.tab, id)
    }

    fn focus_item(&mut self, i: usize) {
        let n = self.shown().len();
        if n == 0 {
            return;
        }
        let i = i.min(n - 1);
        self.focus = Focus::Item(i);
        if !self.multiple {
            self.chosen = Some(self.key_of(i));
        }
        let row = i / self.columns;
        if row < self.first_row {
            self.first_row = row;
        } else if row >= self.first_row + self.rows {
            self.first_row = row + 1 - self.rows;
        }
    }

    fn is_chosen(&self, i: usize) -> bool {
        let key = self.key_of(i);
        if self.multiple {
            self.ticked.contains(&key)
        } else {
            self.chosen.as_ref() == Some(&key)
        }
    }

    fn toggle(&mut self, i: usize) {
        let key = self.key_of(i);
        if !self.multiple {
            self.chosen = Some(key);
            return;
        }
        // The region is a choice of its own, never ticked with others.
        if self.tabs[self.tab] == Tab::Region {
            self.ticked.clear();
            self.ticked.push(key);
            return;
        }
        self.ticked.retain(|k| self.tabs[k.0] != Tab::Region);
        if let Some(at) = self.ticked.iter().position(|k| *k == key) {
            self.ticked.remove(at);
        } else {
            self.ticked.push(key);
        }
    }

    /// The order Tab walks.
    fn ring(&self) -> Vec<Focus> {
        let mut ring = vec![Focus::Tabs];
        if !self.shown().is_empty() {
            let at = match self.focus {
                Focus::Item(i) => i,
                _ => self.chosen_index().unwrap_or(0),
            };
            ring.push(Focus::Item(at.min(self.shown().len() - 1)));
        }
        if self.pointer.is_some() {
            ring.push(Focus::Pointer);
        }
        if self.remember.is_some() {
            ring.push(Focus::Remember);
        }
        ring.push(Focus::Cancel);
        ring.push(Focus::Confirm);
        ring
    }

    fn step_ring(&mut self, forward: bool) {
        let ring = self.ring();
        let here = ring
            .iter()
            .position(|f| match (f, self.focus) {
                (Focus::Item(_), Focus::Item(_)) => true,
                (a, b) => *a == b,
            })
            .unwrap_or(0);
        let next = if forward {
            (here + 1) % ring.len()
        } else {
            (here + ring.len() - 1) % ring.len()
        };
        match ring[next] {
            Focus::Item(i) => self.focus_item(i),
            other => self.focus = other,
        }
    }

    /// The first focus after the grid: an option, else Cancel.
    fn below_grid(&self) -> Focus {
        if self.pointer.is_some() {
            Focus::Pointer
        } else if self.remember.is_some() {
            Focus::Remember
        } else {
            Focus::Confirm
        }
    }

    /// Whether confirming now gives something.
    pub fn can_confirm(&self) -> bool {
        if self.multiple {
            !self.ticked.is_empty() || matches!(self.focus, Focus::Item(_))
        } else {
            self.chosen.is_some()
        }
    }

    fn confirm(&mut self) -> Outcome {
        if self.multiple
            && self.ticked.is_empty()
            && let Focus::Item(i) = self.focus
        {
            self.toggle(i);
        }
        let keys: Vec<(usize, String)> = if self.multiple {
            self.ticked.clone()
        } else {
            self.chosen.iter().cloned().collect()
        };
        if keys.is_empty() {
            return Outcome::Continue;
        }
        let region = keys.iter().any(|(t, _)| self.tabs[*t] == Tab::Region);
        let sources = keys
            .iter()
            .filter_map(|(t, id)| {
                self.entries[*t]
                    .iter()
                    .find(|e| e.id() == Some(id.as_str()))
                    .and_then(|e| e.source.clone())
            })
            .collect::<Vec<_>>();
        if !region && sources.is_empty() {
            return Outcome::Continue;
        }
        Outcome::Confirm(Choice {
            sources,
            region,
            pointer: self.pointer,
            remember: self.remember.unwrap_or(false),
        })
    }

    pub fn key(&mut self, key: Key) -> Outcome {
        match key {
            Key::Escape => return Outcome::Cancel,
            Key::Tab => self.step_ring(true),
            Key::BackTab => self.step_ring(false),
            Key::NextTab => {
                let had_item = matches!(self.focus, Focus::Item(_));
                self.show_tab((self.tab + 1) % self.tabs.len());
                if !had_item && self.focus != Focus::Tabs {
                    self.focus = Focus::Tabs;
                }
            }
            Key::PrevTab => {
                let had_item = matches!(self.focus, Focus::Item(_));
                self.show_tab((self.tab + self.tabs.len() - 1) % self.tabs.len());
                if !had_item && self.focus != Focus::Tabs {
                    self.focus = Focus::Tabs;
                }
            }
            _ => {}
        }
        match (self.focus, key) {
            (Focus::Tabs, Key::Left) if self.tab > 0 => {
                self.show_tab(self.tab - 1);
                self.focus = Focus::Tabs;
            }
            (Focus::Tabs, Key::Right) if self.tab + 1 < self.tabs.len() => {
                self.show_tab(self.tab + 1);
                self.focus = Focus::Tabs;
            }
            (Focus::Tabs, Key::Down) if !self.shown().is_empty() => {
                let at = self.chosen_index().unwrap_or(0);
                self.focus_item(at);
            }
            (Focus::Tabs, Key::Down) => self.focus = self.below_grid(),
            (Focus::Item(i), Key::Left) if i > 0 => self.focus_item(i - 1),
            (Focus::Item(i), Key::Right) if i + 1 < self.shown().len() => self.focus_item(i + 1),
            (Focus::Item(i), Key::Up) => {
                if i >= self.columns {
                    self.focus_item(i - self.columns);
                } else {
                    self.focus = Focus::Tabs;
                }
            }
            (Focus::Item(i), Key::Down) => {
                let n = self.shown().len();
                let last_row = (n - 1) / self.columns;
                if i / self.columns < last_row {
                    self.focus_item((i + self.columns).min(n - 1));
                } else {
                    self.focus = self.below_grid();
                }
            }
            (Focus::Item(_), Key::Home) => self.focus_item(0),
            (Focus::Item(_), Key::End) => self.focus_item(usize::MAX),
            (Focus::Item(i), Key::PageUp) => {
                self.focus_item(i.saturating_sub(self.columns * self.rows))
            }
            (Focus::Item(i), Key::PageDown) => self.focus_item(i + self.columns * self.rows),
            (Focus::Item(i), Key::Space) => self.toggle(i),
            (Focus::Pointer, Key::Space) => {
                self.pointer = self.pointer.map(|on| !on);
            }
            (Focus::Remember, Key::Space) => {
                self.remember = self.remember.map(|on| !on);
            }
            (Focus::Pointer | Focus::Remember, Key::Up) => {
                if !self.shown().is_empty() {
                    let at = match self.chosen_index() {
                        Some(i) => i,
                        None => self.shown().len() - 1,
                    };
                    self.focus_item(at);
                } else {
                    self.focus = Focus::Tabs;
                }
            }
            (Focus::Pointer, Key::Down | Key::Right) if self.remember.is_some() => {
                self.focus = Focus::Remember
            }
            (Focus::Pointer | Focus::Remember, Key::Down) => self.focus = Focus::Confirm,
            (Focus::Remember, Key::Left) if self.pointer.is_some() => self.focus = Focus::Pointer,
            (Focus::Cancel, Key::Right) => self.focus = Focus::Confirm,
            (Focus::Confirm, Key::Left) => self.focus = Focus::Cancel,
            (Focus::Cancel | Focus::Confirm, Key::Up) => {
                self.focus = if self.remember.is_some() {
                    Focus::Remember
                } else if self.pointer.is_some() {
                    Focus::Pointer
                } else if !self.shown().is_empty() {
                    let at = self.chosen_index().unwrap_or(0);
                    self.focus_item(at);
                    self.focus
                } else {
                    Focus::Tabs
                };
            }
            (Focus::Cancel, Key::Space | Key::Enter) => return Outcome::Cancel,
            (Focus::Tabs, Key::Space) => {}
            (_, Key::Enter) => return self.confirm(),
            (Focus::Confirm, Key::Space) => return self.confirm(),
            _ => {}
        }
        Outcome::Continue
    }

    pub fn press(&mut self, press: Press) -> Outcome {
        match press {
            Press::Tab(t) if t < self.tabs.len() => {
                self.show_tab(t);
                self.focus = Focus::Tabs;
            }
            Press::Item(i) if i < self.shown().len() => {
                self.focus_item(i);
                self.toggle(i);
            }
            Press::Pointer if self.pointer.is_some() => {
                self.focus = Focus::Pointer;
                self.pointer = self.pointer.map(|on| !on);
            }
            Press::Remember if self.remember.is_some() => {
                self.focus = Focus::Remember;
                self.remember = self.remember.map(|on| !on);
            }
            Press::Cancel => return Outcome::Cancel,
            Press::Confirm => {
                self.focus = Focus::Confirm;
                return self.confirm();
            }
            _ => {}
        }
        Outcome::Continue
    }

    /// The wheel over the grid: `rows` down (negative: up).
    pub fn scroll(&mut self, rows: i32) {
        let n = self.shown().len();
        let total_rows = n.div_ceil(self.columns);
        let max_first = total_rows.saturating_sub(self.rows);
        self.first_row =
            (self.first_row as i64 + i64::from(rows)).clamp(0, max_first as i64) as usize;
    }

    /// The sources changed while the dialog is open (a window came or
    /// went): the tab of that kind is replaced, keeping the choice and the
    /// focus where they still exist.
    pub fn set_entries(&mut self, tab: Tab, entries: Vec<Entry>) {
        let Some(t) = self.tabs.iter().position(|x| *x == tab) else {
            return;
        };
        let focused_id = match self.focus {
            Focus::Item(i) if t == self.tab => {
                self.shown().get(i).and_then(|e| e.id().map(String::from))
            }
            _ => None,
        };
        self.entries[t] = entries;
        let alive = |k: &(usize, String)| {
            k.0 != t || self.entries[t].iter().any(|e| e.id() == Some(k.1.as_str()))
        };
        self.ticked.retain(|k| alive(k));
        if self.chosen.as_ref().is_some_and(|k| !alive(k)) {
            self.chosen = None;
        }
        if t == self.tab
            && let Focus::Item(i) = self.focus
        {
            let at = focused_id
                .and_then(|id| {
                    self.shown()
                        .iter()
                        .position(|e| e.id() == Some(id.as_str()))
                })
                .unwrap_or(i);
            if self.shown().is_empty() {
                self.focus = Focus::Tabs;
            } else {
                self.focus_item(at);
            }
        }
    }

    pub fn view(&self) -> View<'_> {
        let chosen = (0..self.shown().len()).map(|i| self.is_chosen(i)).collect();
        View {
            tabs: &self.tabs,
            tab: self.tab,
            entries: self.shown(),
            chosen,
            focus: self.focus,
            first_row: self.first_row,
            rows: self.rows,
            multiple: self.multiple,
            pointer: self.pointer,
            remember: self.remember,
            can_confirm: self.can_confirm(),
            region_shown: self.tabs[self.tab] == Tab::Region,
        }
    }

    /// Every entry of every tab (for thumbnails).
    pub fn all_entries(&self) -> impl Iterator<Item = (Tab, usize, &Entry)> {
        self.tabs
            .iter()
            .zip(&self.entries)
            .flat_map(|(t, list)| list.iter().enumerate().map(move |(i, e)| (*t, i, e)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn outputs() -> Vec<Entry> {
        ["DP-1", "HDMI-A-1"]
            .iter()
            .map(|n| Entry::of(&SourceInfo::output(n)))
            .collect()
    }

    fn windows(n: usize) -> Vec<Entry> {
        (0..n)
            .map(|i| {
                Entry::of(&SourceInfo::window(
                    &format!("w{i}"),
                    "foot",
                    &format!("shell {i}"),
                ))
            })
            .collect()
    }

    fn setup(multiple: bool) -> Setup {
        Setup {
            tabs: vec![Tab::Screens, Tab::Windows],
            multiple,
            pointer: Some(true),
            remember: Some(false),
            columns: 3,
            rows: 2,
        }
    }

    fn ids(o: &Outcome) -> Vec<String> {
        match o {
            Outcome::Confirm(c) => c.sources.iter().map(|s| s.id.clone()).collect(),
            other => panic!("not confirmed: {other:?}"),
        }
    }

    #[test]
    fn single_choice_follows_the_focus_and_enter_confirms() {
        let mut d = Dialog::new(setup(false), vec![outputs(), windows(4)]);
        assert_eq!(d.focus(), Focus::Item(0));
        assert!(d.view().chosen[0]);
        d.key(Key::Right);
        assert_eq!(d.view().chosen, vec![false, true]);
        let o = d.key(Key::Enter);
        assert_eq!(ids(&o), ["HDMI-A-1"]);
        let Outcome::Confirm(c) = o else {
            unreachable!()
        };
        assert_eq!(c.pointer, Some(true));
        assert!(!c.remember);
    }

    #[test]
    fn escape_cancels_from_anywhere() {
        let mut d = Dialog::new(setup(false), vec![outputs(), windows(2)]);
        for k in [Key::Tab, Key::Tab, Key::Escape] {
            if d.key(k) == Outcome::Cancel {
                return;
            }
        }
        panic!("Escape did not cancel");
    }

    #[test]
    fn tab_walks_every_control_and_back() {
        let mut d = Dialog::new(setup(false), vec![outputs(), windows(2)]);
        let mut seen = vec![d.focus()];
        for _ in 0..6 {
            d.key(Key::Tab);
            seen.push(d.focus());
        }
        assert_eq!(
            seen,
            [
                Focus::Item(0),
                Focus::Pointer,
                Focus::Remember,
                Focus::Cancel,
                Focus::Confirm,
                Focus::Tabs,
                Focus::Item(0),
            ]
        );
        d.key(Key::BackTab);
        assert_eq!(d.focus(), Focus::Tabs);
    }

    #[test]
    fn switches_toggle_and_cancel_cancels() {
        let mut d = Dialog::new(setup(false), vec![outputs(), windows(2)]);
        d.key(Key::Tab);
        d.key(Key::Space);
        assert_eq!(d.view().pointer, Some(false));
        d.key(Key::Tab);
        d.key(Key::Space);
        assert_eq!(d.view().remember, Some(true));
        // Enter on a switch confirms, with the switches as they are.
        let mut e = d.clone();
        let Outcome::Confirm(c) = e.key(Key::Enter) else {
            panic!("Enter on a switch did not confirm")
        };
        assert_eq!((c.pointer, c.remember), (Some(false), true));
        d.key(Key::Tab);
        assert_eq!(d.focus(), Focus::Cancel);
        assert_eq!(d.key(Key::Enter), Outcome::Cancel);
    }

    #[test]
    fn tabs_switch_with_arrows_and_ctrl_tab() {
        let mut d = Dialog::new(setup(false), vec![outputs(), windows(5)]);
        d.key(Key::Up);
        assert_eq!(d.focus(), Focus::Tabs);
        d.key(Key::Right);
        assert_eq!(d.tab(), Tab::Windows);
        assert_eq!(d.focus(), Focus::Tabs);
        d.key(Key::Down);
        assert_eq!(d.focus(), Focus::Item(0));
        d.key(Key::PrevTab);
        assert_eq!(d.tab(), Tab::Screens);
        assert!(matches!(d.focus(), Focus::Item(_)));
        // A window chosen in the window tab is what Enter gives.
        d.key(Key::NextTab);
        d.key(Key::Right);
        assert_eq!(ids(&d.key(Key::Enter)), ["w1"]);
    }

    #[test]
    fn the_grid_moves_by_rows_and_scrolls() {
        let mut d = Dialog::new(
            Setup {
                tabs: vec![Tab::Windows],
                ..setup(false)
            },
            vec![windows(10)],
        );
        d.key(Key::Down);
        assert_eq!(d.focus(), Focus::Item(3));
        d.key(Key::Down);
        assert_eq!(d.focus(), Focus::Item(6));
        assert_eq!(d.view().first_row, 1, "the third row scrolled into view");
        d.key(Key::End);
        assert_eq!(d.focus(), Focus::Item(9));
        assert_eq!(d.view().first_row, 2);
        d.key(Key::Down);
        assert_eq!(d.focus(), Focus::Pointer, "down from the last row");
        d.key(Key::Up);
        assert_eq!(d.focus(), Focus::Item(9));
        d.key(Key::Home);
        assert_eq!(d.view().first_row, 0);
        d.key(Key::PageDown);
        assert_eq!(d.focus(), Focus::Item(6));
        d.scroll(5);
        assert_eq!(d.view().first_row, 2);
        d.scroll(-9);
        assert_eq!(d.view().first_row, 0);
    }

    #[test]
    fn multiple_ticks_across_tabs() {
        let mut d = Dialog::new(setup(true), vec![outputs(), windows(3)]);
        assert!(d.can_confirm(), "the focused entry counts");
        d.key(Key::Space);
        d.key(Key::NextTab);
        d.key(Key::Right);
        d.key(Key::Space);
        d.key(Key::Right);
        d.key(Key::Space);
        d.key(Key::Space);
        assert_eq!(ids(&d.key(Key::Enter)), ["DP-1", "w1"]);
        // Nothing ticked: Enter takes the focused one.
        let mut d = Dialog::new(setup(true), vec![outputs(), windows(3)]);
        d.key(Key::Right);
        assert_eq!(ids(&d.key(Key::Enter)), ["HDMI-A-1"]);
    }

    #[test]
    fn presses_choose_and_confirm() {
        let mut d = Dialog::new(setup(false), vec![outputs(), windows(3)]);
        d.press(Press::Tab(1));
        assert_eq!(d.tab(), Tab::Windows);
        d.press(Press::Item(2));
        assert_eq!(d.focus(), Focus::Item(2));
        d.press(Press::Remember);
        assert_eq!(d.view().remember, Some(true));
        let o = d.press(Press::Confirm);
        assert_eq!(ids(&o), ["w2"]);
        let Outcome::Confirm(c) = o else {
            unreachable!()
        };
        assert!(c.remember);
        assert_eq!(d.press(Press::Cancel), Outcome::Cancel);
    }

    #[test]
    fn nothing_to_choose_confirms_nothing() {
        let mut d = Dialog::new(
            Setup {
                tabs: vec![Tab::Windows],
                pointer: None,
                remember: None,
                ..setup(false)
            },
            vec![Vec::new()],
        );
        assert_eq!(d.focus(), Focus::Tabs);
        assert!(!d.can_confirm());
        assert_eq!(d.key(Key::Enter), Outcome::Continue);
        d.key(Key::Tab);
        assert_eq!(d.focus(), Focus::Cancel, "no grid, no options");
    }

    #[test]
    fn the_region_is_a_choice_of_its_own() {
        let region = vec![Entry {
            source: None,
            title: "Select an area".into(),
            detail: String::new(),
        }];
        let mut d = Dialog::new(
            Setup {
                tabs: vec![Tab::Screens, Tab::Windows, Tab::Region],
                pointer: None,
                remember: None,
                ..setup(false)
            },
            vec![outputs(), windows(1), region],
        );
        d.key(Key::NextTab);
        d.key(Key::NextTab);
        assert!(d.view().region_shown);
        let Outcome::Confirm(c) = d.key(Key::Enter) else {
            panic!()
        };
        assert!(c.region);
        assert!(c.sources.is_empty());
    }

    #[test]
    fn a_window_that_goes_away_leaves_the_choice() {
        let mut d = Dialog::new(setup(false), vec![outputs(), windows(3)]);
        d.press(Press::Tab(1));
        d.press(Press::Item(2));
        // w0 closes: the focus stays on w2, now the second entry.
        d.set_entries(Tab::Windows, windows(3).split_off(1));
        assert_eq!(d.focus(), Focus::Item(1));
        assert_eq!(ids(&d.key(Key::Enter)), ["w2"]);
        // The chosen window closes too: nothing chosen until the focus moves.
        let mut d = Dialog::new(setup(false), vec![outputs(), windows(3)]);
        d.press(Press::Tab(1));
        d.press(Press::Item(2));
        d.set_entries(Tab::Windows, windows(2));
        assert_eq!(d.focus(), Focus::Item(1));
        assert_eq!(ids(&d.key(Key::Enter)), ["w1"]);
    }
}
