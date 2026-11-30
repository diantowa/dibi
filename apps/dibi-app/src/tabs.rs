//! Tabs. Every open table, every SQL editor and every explorer list is a tab with its own result, staged
//! edits, selection and filter, so switching between them loses nothing.
//!
//! Only one tab is on screen. Its state lives in [`TabSet::cur`], where the app reads and writes it as plain
//! fields; the other tabs wait in `slots`. Switching swaps the two, which moves a struct and copies no rows.

use dibi_db::{Object, QueryResult};

use crate::grid::{Edits, GridView};
use crate::worker::PageInfo;

/// Open tabs are capped: each one keeps its own result in memory (a query result is up to
/// `MAX_RESULT_CELLS` cells), and the 150 MiB budget has to hold with all of them open.
pub const MAX_TABS: usize = 16;

/// What a query tab starts with, and what counts as "untouched".
pub const DEFAULT_SQL: &str = "SELECT 1;";

/// The "Columns" window of a table tab: which columns of a wide table to read.
#[derive(Default)]
pub struct Chooser {
    pub open: bool,
    pub filter: String,
    pub selected: std::collections::HashSet<String>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub enum Kind {
    /// The rows of a table or view.
    Table { object: Object, writable: bool },
    /// A SQL editor and the result of what it ran.
    #[default]
    Query,
    /// A folder of the explorer shown as a list (functions, procedures, ...).
    List { container: String, kind: String },
}

/// The text cursor of a query tab, as character indexes. Equal values mean no selection.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Cursor {
    pub primary: usize,
    pub secondary: usize,
}

#[derive(Default)]
pub struct Tab {
    /// Tags the worker commands of this tab, so an answer finds its tab even after the user moved on.
    /// Zero marks the empty stand-in for the tab that is on screen.
    pub id: u64,
    pub kind: Kind,
    pub title: String,
    /// The editor text (query tabs).
    pub sql: String,
    pub cursor: Cursor,
    pub result: Option<QueryResult>,
    pub page: Option<PageInfo>,
    pub edits: Edits,
    pub view: GridView,
    pub chooser: Chooser,
    /// The filter box text; applied with Enter or the Apply button.
    pub filter_text: String,
    /// The query result on screen has more rows on the server.
    pub more: bool,
    /// The last command of this tab that failed, shown in the tab until something succeeds.
    pub error: Option<String>,
}

impl Tab {
    fn new(id: u64, kind: Kind, title: String) -> Self {
        Self {
            id,
            kind,
            title,
            ..Self::default()
        }
    }

    /// A query tab nobody has used: opening a table may take its place instead of leaving it behind.
    pub fn is_pristine(&self) -> bool {
        self.id != 0
            && self.kind == Kind::Query
            && self.result.is_none()
            && self.error.is_none()
            && (self.sql.trim().is_empty() || self.sql == DEFAULT_SQL)
    }

    /// The table this tab shows, when it is a table tab.
    pub fn table(&self) -> Option<&Object> {
        match &self.kind {
            Kind::Table { object, .. } => Some(object),
            _ => None,
        }
    }
}

pub struct TabSet {
    /// The tab on screen.
    pub cur: Tab,
    /// All tabs in display order. The slot of the tab on screen holds an empty stand-in (id 0).
    slots: Vec<Tab>,
    index: usize,
    next_id: u64,
}

impl Default for TabSet {
    fn default() -> Self {
        Self::new()
    }
}

impl TabSet {
    /// One query tab, ready to type in.
    pub fn new() -> Self {
        let mut set = Self {
            cur: Tab::default(),
            slots: vec![Tab::default()],
            index: 0,
            next_id: 0,
        };
        set.cur = set.query_tab(DEFAULT_SQL.to_string());
        set
    }

    fn query_tab(&mut self, sql: String) -> Tab {
        self.next_id += 1;
        // The lowest number not in use, so closing "SQL Query 2" makes room for the next one.
        let used: Vec<&str> = (0..self.slots.len())
            .map(|i| self.get(i).title.as_str())
            .collect();
        let title = (1u32..)
            .map(|n| {
                if n == 1 {
                    "SQL Query".to_string()
                } else {
                    format!("SQL Query {n}")
                }
            })
            .find(|t| !used.contains(&t.as_str()))
            .expect("an unused number exists");
        Tab {
            sql,
            ..Tab::new(self.next_id, Kind::Query, title)
        }
    }

    pub fn len(&self) -> usize {
        self.slots.len()
    }

    pub fn index(&self) -> usize {
        self.index
    }

    /// Tab `i`, whether it is on screen or waiting.
    pub fn get(&self, i: usize) -> &Tab {
        if i == self.index {
            &self.cur
        } else {
            &self.slots[i]
        }
    }

    pub fn select(&mut self, i: usize) {
        if i == self.index || i >= self.slots.len() {
            return;
        }
        std::mem::swap(&mut self.cur, &mut self.slots[self.index]);
        std::mem::swap(&mut self.cur, &mut self.slots[i]);
        self.index = i;
    }

    /// A new, empty query tab, on screen. `None` when the limit is reached.
    pub fn add_query(&mut self, sql: String) -> Option<u64> {
        if self.slots.len() >= MAX_TABS {
            return None;
        }
        let tab = self.query_tab(sql);
        self.attach(tab)
    }

    /// A table tab, on screen. The tab already showing that table is selected instead; the flag says
    /// whether the tab is new (and so needs its rows loaded).
    pub fn open_table(&mut self, object: Object, writable: bool) -> Option<(u64, bool)> {
        let existing = (0..self.slots.len()).find(|&i| {
            self.get(i)
                .table()
                .is_some_and(|o| o.container == object.container && o.name == object.name)
        });
        if let Some(i) = existing {
            self.select(i);
            return Some((self.cur.id, false));
        }
        if self.slots.len() >= MAX_TABS && !(self.slots.len() == 1 && self.cur.is_pristine()) {
            return None;
        }
        self.next_id += 1;
        let title = object.name.clone();
        let tab = Tab::new(self.next_id, Kind::Table { object, writable }, title);
        self.attach(tab).map(|id| (id, true))
    }

    /// An explorer folder as a list, on screen. The tab already showing that folder is reused.
    pub fn open_list(&mut self, container: &str, kind: &str, title: String) -> Option<u64> {
        let existing = (0..self.slots.len()).find(|&i| {
            matches!(&self.get(i).kind, Kind::List { container: c, kind: k } if c == container && k == kind)
        });
        if let Some(i) = existing {
            self.select(i);
            return Some(self.cur.id);
        }
        if self.slots.len() >= MAX_TABS && !(self.slots.len() == 1 && self.cur.is_pristine()) {
            return None;
        }
        self.next_id += 1;
        let tab = Tab::new(
            self.next_id,
            Kind::List {
                container: container.to_string(),
                kind: kind.to_string(),
            },
            title,
        );
        self.attach(tab).map(|_| self.cur.id)
    }

    /// Makes `tab` the one on screen, appended after the others.
    fn attach(&mut self, tab: Tab) -> Option<u64> {
        let id = tab.id;
        if self.slots.len() == 1 && self.cur.is_pristine() {
            self.cur = tab;
            return Some(id);
        }
        if self.slots.len() >= MAX_TABS {
            return None;
        }
        // The tab that was on screen goes back to its slot; the new one takes a fresh slot and the screen.
        let old = std::mem::replace(&mut self.cur, tab);
        self.slots[self.index] = old;
        self.slots.push(Tab::default());
        self.index = self.slots.len() - 1;
        Some(id)
    }

    /// Closes tab `i`. A tab with staged edits is refused: they would be lost silently.
    /// Closing the last tab leaves a fresh query tab.
    pub fn close(&mut self, i: usize) -> Result<(), &'static str> {
        if i >= self.slots.len() {
            return Ok(());
        }
        if self.get(i).edits.pending() > 0 {
            return Err("this tab has unsaved changes: commit or discard them first");
        }
        if self.slots.len() == 1 {
            let fresh = self.query_tab(DEFAULT_SQL.to_string());
            self.cur = fresh;
            return Ok(());
        }
        if i == self.index {
            let next = if i + 1 < self.slots.len() {
                i + 1
            } else {
                i - 1
            };
            self.select(next);
            // The closed tab now sits in slot `i`.
            self.slots.remove(i);
            self.index = if next > i { next - 1 } else { next };
        } else {
            self.slots.remove(i);
            if i < self.index {
                self.index -= 1;
            }
        }
        Ok(())
    }

    /// Closes every tab but `keep`, except tabs with staged edits, which stay.
    pub fn close_others(&mut self, keep: usize) {
        let keep_id = self.get(keep).id;
        let mut i = 0;
        while i < self.slots.len() {
            let tab = self.get(i);
            if tab.id != keep_id && tab.edits.pending() == 0 {
                let _ = self.close(i);
                // Closing can move the tabs; start again from the front, which is cheap with 16 tabs.
                i = 0;
            } else {
                i += 1;
            }
        }
    }

    /// The tab with this id, on screen or not, for reading. `None` once it was closed.
    pub fn find(&self, id: u64) -> Option<&Tab> {
        if id == 0 {
            return None;
        }
        (0..self.slots.len())
            .map(|i| self.get(i))
            .find(|t| t.id == id)
    }

    /// The tab with this id, on screen or not. `None` once it was closed.
    pub fn by_id(&mut self, id: u64) -> Option<&mut Tab> {
        if id == 0 {
            return None;
        }
        if self.cur.id == id {
            Some(&mut self.cur)
        } else {
            self.slots.iter_mut().find(|t| t.id == id)
        }
    }

    /// Forgets the failures shown in the tabs; they were about a connection that has been replaced.
    pub fn clear_errors(&mut self) {
        self.cur.error = None;
        for tab in &mut self.slots {
            tab.error = None;
        }
    }

    pub fn any_pending(&self) -> bool {
        (0..self.slots.len()).any(|i| self.get(i).edits.pending() > 0)
    }

    /// Every tab with staged edits except the one on screen: (index, title, how many), in strip order. The
    /// Changes panel lists them, so an edit left in another tab is never out of sight.
    pub fn pending_elsewhere(&self) -> Vec<(usize, &str, usize)> {
        (0..self.slots.len())
            .filter(|&i| i != self.index())
            .map(|i| (i, self.get(i)))
            .filter(|(_, t)| t.edits.pending() > 0)
            .map(|(i, t)| (i, t.title.as_str(), t.edits.pending()))
            .collect()
    }

    /// Staged edits in all tabs together, for the count on the Changes button.
    pub fn pending_total(&self) -> usize {
        (0..self.slots.len())
            .map(|i| self.get(i).edits.pending())
            .sum()
    }

    /// (container, name) of every table with staged edits, for the marks in the explorer.
    pub fn pending_tables(&self) -> Vec<(String, String)> {
        (0..self.slots.len())
            .filter(|&i| self.get(i).edits.pending() > 0)
            .filter_map(|i| {
                self.get(i)
                    .table()
                    .map(|o| (o.container.clone(), o.name.clone()))
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn table(name: &str) -> Object {
        Object {
            container: "public".into(),
            kind: "tables",
            name: name.into(),
            detail: String::new(),
            info: String::new(),
        }
    }

    fn titles(set: &TabSet) -> Vec<String> {
        (0..set.len()).map(|i| set.get(i).title.clone()).collect()
    }

    #[test]
    fn starts_with_one_query_tab() {
        let set = TabSet::new();
        assert_eq!(set.len(), 1);
        assert_eq!(set.cur.title, "SQL Query");
        assert_eq!(set.cur.sql, DEFAULT_SQL);
        assert!(set.cur.is_pristine());
    }

    #[test]
    fn the_first_table_takes_the_place_of_the_untouched_query_tab() {
        let mut set = TabSet::new();
        let (id, new) = set.open_table(table("a"), true).unwrap();
        assert!(new);
        assert_eq!(titles(&set), ["a"]);
        assert_eq!(set.cur.id, id);
    }

    #[test]
    fn a_used_query_tab_stays() {
        let mut set = TabSet::new();
        set.cur.sql = "SELECT 2".into();
        set.open_table(table("a"), true).unwrap();
        assert_eq!(titles(&set), ["SQL Query", "a"]);
        assert_eq!(set.index(), 1);
        assert_eq!(set.cur.title, "a");
        // The query tab kept its text while it waited.
        assert_eq!(set.get(0).sql, "SELECT 2");
    }

    #[test]
    fn opening_a_table_twice_selects_its_tab() {
        let mut set = TabSet::new();
        set.cur.sql = "x".into();
        set.open_table(table("a"), true).unwrap();
        set.open_table(table("b"), true).unwrap();
        let (_, new) = set.open_table(table("a"), true).unwrap();
        assert!(!new);
        assert_eq!(set.cur.title, "a");
        assert_eq!(set.len(), 3);
    }

    #[test]
    fn state_follows_its_tab_when_switching() {
        let mut set = TabSet::new();
        set.cur.sql = "keep me".into();
        set.open_table(table("a"), true).unwrap();
        set.cur.filter_text = "id > 1".into();
        set.select(0);
        assert_eq!(set.cur.sql, "keep me");
        assert_eq!(set.get(1).filter_text, "id > 1");
        set.select(1);
        assert_eq!(set.cur.filter_text, "id > 1");
        assert_eq!(set.get(0).sql, "keep me");
    }

    #[test]
    fn answers_find_their_tab_even_when_it_is_not_on_screen() {
        let mut set = TabSet::new();
        set.cur.sql = "x".into();
        let first = set.cur.id;
        set.open_table(table("a"), true).unwrap();
        set.by_id(first).unwrap().more = true;
        assert!(set.get(0).more);
        assert!(set.by_id(0).is_none());
        assert!(set.by_id(999).is_none());
    }

    #[test]
    fn closing_keeps_the_neighbour_on_screen() {
        let mut set = TabSet::new();
        set.cur.sql = "x".into();
        set.open_table(table("a"), true).unwrap();
        set.open_table(table("b"), true).unwrap();
        set.select(1);
        set.close(1).unwrap();
        assert_eq!(titles(&set), ["SQL Query", "b"]);
        assert_eq!(set.cur.title, "b");
        // Closing a tab before the one on screen shifts the index.
        set.close(0).unwrap();
        assert_eq!(titles(&set), ["b"]);
        assert_eq!(set.index(), 0);
        assert_eq!(set.cur.title, "b");
    }

    #[test]
    fn closing_the_last_tab_leaves_a_fresh_query() {
        let mut set = TabSet::new();
        set.open_table(table("a"), true).unwrap();
        set.close(0).unwrap();
        assert_eq!(set.len(), 1);
        assert_eq!(set.cur.kind, Kind::Query);
        assert!(set.cur.is_pristine());
    }

    #[test]
    fn a_tab_with_staged_edits_cannot_be_closed() {
        let mut set = TabSet::new();
        set.cur.sql = "x".into();
        set.open_table(table("a"), true).unwrap();
        let result = QueryResult {
            columns: vec!["id".into()],
            rows: vec![vec![Some("1".into())]],
            ..QueryResult::default()
        };
        set.cur.edits.set_text(&result, 0, 0, "2".into());
        assert!(set.any_pending());
        assert_eq!(set.pending_tables(), [("public".into(), "a".into())]);
        assert_eq!(set.pending_total(), 1);
        // The tab on screen is not "elsewhere"; once another is selected, it is.
        assert!(set.pending_elsewhere().is_empty());
        set.select(0);
        assert_eq!(set.pending_elsewhere(), [(1, "a", 1)]);
        set.select(1);
        assert!(set.close(1).is_err());
        assert_eq!(set.len(), 2);
        set.close_others(0);
        assert_eq!(set.len(), 2, "the tab with edits survives close_others");
    }

    #[test]
    fn there_is_a_limit_on_open_tabs() {
        let mut set = TabSet::new();
        set.cur.sql = "x".into();
        for i in 0..MAX_TABS - 1 {
            assert!(set.open_table(table(&format!("t{i}")), true).is_some());
        }
        assert_eq!(set.len(), MAX_TABS);
        assert!(set.open_table(table("one more"), true).is_none());
        assert!(set.add_query(String::new()).is_none());
        // A table that is open can still be selected.
        assert!(set.open_table(table("t0"), true).is_some());
    }

    #[test]
    fn a_closed_query_tab_gives_its_number_back() {
        let mut set = TabSet::new();
        set.cur.sql = "x".into();
        set.add_query(String::new()).unwrap();
        set.add_query(String::new()).unwrap();
        set.close(1).unwrap();
        assert_eq!(titles(&set), ["SQL Query", "SQL Query 3"]);
        set.add_query(String::new()).unwrap();
        assert_eq!(titles(&set), ["SQL Query", "SQL Query 3", "SQL Query 2"]);
    }

    #[test]
    fn query_tabs_are_numbered() {
        let mut set = TabSet::new();
        set.cur.sql = "x".into();
        set.add_query(String::new()).unwrap();
        set.add_query(String::new()).unwrap();
        assert_eq!(titles(&set), ["SQL Query", "SQL Query 2", "SQL Query 3"]);
    }

    #[test]
    fn errors_can_be_cleared_in_every_tab() {
        let mut set = TabSet::new();
        set.cur.sql = "x".into();
        set.cur.error = Some("connection closed".into());
        set.open_table(table("a"), true).unwrap();
        set.cur.error = Some("connection closed".into());
        set.clear_errors();
        assert!(set.cur.error.is_none());
        assert!(set.get(0).error.is_none());
    }

    #[test]
    fn a_list_tab_is_reused() {
        let mut set = TabSet::new();
        set.cur.sql = "x".into();
        set.open_list("public", "functions", "Functions (public)".into())
            .unwrap();
        set.add_query(String::new()).unwrap();
        set.open_list("public", "functions", "Functions (public)".into())
            .unwrap();
        assert_eq!(set.len(), 3);
        assert_eq!(set.cur.title, "Functions (public)");
    }
}
