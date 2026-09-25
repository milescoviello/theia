//! Browser state and what each key does to it. Drawing lives in `ui`.

use crate::actions::{self, Action};
use crate::model::{Item, Kind, Snapshot, State};
use crate::tree::{self, Row, Sort};
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use ratatui::layout::Rect;
use std::collections::{HashMap, HashSet};
use std::time::{Duration, Instant};

pub enum Outcome {
    Continue,
    Quit,
    Run(Action),
    Refresh { rediscover: bool },
}

pub struct Peek {
    pub title: &'static str,
    pub lines: Result<Vec<String>, String>,
    pub at: Instant,
}

pub struct App {
    pub snap: Snapshot,
    /// True until the first refresh of this run lands: what is on screen
    /// came from the cache and was not read just now.
    pub from_cache: bool,
    pub rows: Vec<Row>,
    pub cursor: usize,
    pub offset: usize,
    pub collapsed: HashSet<String>,
    pub sort: Sort,
    pub filter: String,
    pub typing: bool,
    pub problems_only: bool,
    pub hide_stopped: bool,
    pub preview: bool,
    /// Set by the renderer: too small for a preview beside or below the list.
    pub small: bool,
    /// On a small terminal, the preview shown instead of the list.
    pub zoom: bool,
    pub help: bool,
    pub mouse: bool,
    pub refreshing: bool,
    pub status: Option<(String, Instant)>,
    pub peeks: HashMap<String, Peek>,
    pub peeking: HashSet<String>,
    pub moved_at: Instant,
    /// Set by the renderer, so a click can be mapped back to a row.
    pub list_area: Rect,
    last_click: Option<(usize, Instant)>,
    /// Items the filter matched, as opposed to their ancestors shown for context.
    pub hits: HashSet<usize>,
}

impl App {
    pub fn new(snap: Snapshot, from_cache: bool, mouse: bool, collapsed: HashSet<String>) -> App {
        let mut app = App {
            snap,
            from_cache,
            rows: Vec::new(),
            cursor: 0,
            offset: 0,
            collapsed,
            sort: Sort::Natural,
            filter: String::new(),
            typing: false,
            problems_only: false,
            hide_stopped: false,
            preview: true,
            small: false,
            zoom: false,
            help: false,
            mouse,
            refreshing: false,
            status: None,
            peeks: HashMap::new(),
            peeking: HashSet::new(),
            moved_at: Instant::now(),
            list_area: Rect::default(),
            last_click: None,
            hits: HashSet::new(),
        };
        app.rebuild();
        app
    }

    pub fn selected(&self) -> Option<&Item> {
        self.rows.get(self.cursor).map(|r| &self.snap.items[r.idx])
    }

    pub fn say(&mut self, msg: impl Into<String>) {
        self.status = Some((msg.into(), Instant::now()));
    }

    pub fn set_snapshot(&mut self, snap: Snapshot) {
        let keep = self.selected().map(|i| i.id.clone());
        self.snap = snap;
        self.from_cache = false;
        self.refreshing = false;
        self.rebuild();
        if let Some(id) = keep {
            if let Some(pos) = self.rows.iter().position(|r| self.snap.items[r.idx].id == id) {
                self.cursor = pos;
            }
        }
        self.clamp();
    }

    /// Recompute the visible rows after anything that changes them.
    pub fn rebuild(&mut self) {
        let keep_id = self.selected().map(|i| i.id.clone());
        self.hits.clear();
        let query = self.filter.trim().to_lowercase();
        let mut matched: HashSet<usize> = HashSet::new();
        if !query.is_empty() {
            // Every word must appear somewhere, as typed: no fuzzy matching,
            // because a search that finds things that aren't there is worse
            // than one that makes you type a little more.
            let words: Vec<&str> = query.split_whitespace().collect();
            for (i, it) in self.snap.items.iter().enumerate() {
                if words.iter().all(|w| matches_word(&self.snap, it, w)) {
                    matched.insert(i);
                }
            }
        }
        let filtering = !query.is_empty();
        let snap = &self.snap;
        let kept: Vec<bool> = snap
            .items
            .iter()
            .enumerate()
            .map(|(i, it)| {
                (!filtering || matched.contains(&i))
                    && (!self.problems_only || it.state.is_problem() || snap.is_stale(it))
                    && (!self.hide_stopped || it.state != State::Stopped)
            })
            .collect();
        let keep = |i: usize| kept[i];
        // While searching or filtering, everything is expanded: a hit hidden
        // inside a collapsed branch would look like no hit at all.
        let none = HashSet::new();
        let collapsed = if filtering || self.problems_only { &none } else { &self.collapsed };
        self.rows = tree::rows(snap, collapsed, self.sort, &keep);
        self.hits = if filtering || self.problems_only || self.hide_stopped {
            self.rows.iter().map(|r| r.idx).filter(|i| kept[*i]).collect()
        } else {
            HashSet::new()
        };
        if let Some(id) = keep_id {
            if let Some(pos) = self.rows.iter().position(|r| self.snap.items[r.idx].id == id) {
                self.cursor = pos;
            }
        }
        self.clamp();
    }

    fn clamp(&mut self) {
        if self.rows.is_empty() {
            self.cursor = 0;
        } else if self.cursor >= self.rows.len() {
            self.cursor = self.rows.len() - 1;
        }
    }

    fn move_to(&mut self, pos: usize) {
        if !self.rows.is_empty() {
            self.cursor = pos.min(self.rows.len() - 1);
            self.moved_at = Instant::now();
        }
    }

    fn step(&mut self, delta: isize) {
        let pos = (self.cursor as isize + delta).max(0) as usize;
        self.move_to(pos);
    }

    fn page(&self) -> isize {
        (self.list_area.height as isize - 1).max(1)
    }

    /// Keep the cursor on screen.
    pub fn scroll_into_view(&mut self, height: usize) {
        if height == 0 {
            return;
        }
        if self.cursor < self.offset {
            self.offset = self.cursor;
        } else if self.cursor >= self.offset + height {
            self.offset = self.cursor + 1 - height;
        }
        let max = self.rows.len().saturating_sub(height);
        self.offset = self.offset.min(max);
    }

    fn toggle_collapse(&mut self, collapse: Option<bool>) {
        let Some(row) = self.rows.get(self.cursor).cloned() else { return };
        let id = self.snap.items[row.idx].id.clone();
        let is = self.collapsed.contains(&id);
        let want = collapse.unwrap_or(!is);
        if row.has_children || is {
            if want {
                self.collapsed.insert(id);
            } else {
                self.collapsed.remove(&id);
            }
            self.rebuild();
        } else if want {
            // Collapsing a leaf means "go up to my parent", like a file tree.
            if let Some(pid) = self.snap.items[row.idx].parent.clone() {
                if let Some(pos) = self.rows.iter().position(|r| self.snap.items[r.idx].id == pid) {
                    self.move_to(pos);
                }
            }
        }
    }

    fn act(&mut self, which: char) -> Outcome {
        let Some(it) = self.selected() else { return Outcome::Continue };
        let name = it.name.clone();
        if it.skipped {
            self.say(format!("{name} is listed under discover.skip, so theia runs nothing there"));
            return Outcome::Continue;
        }
        if which == 's' && matches!(it.kind, Kind::Container | Kind::Vm | Kind::Lxc) && it.state == State::Stopped {
            let hint = if it.kind == Kind::Container { "; l shows its last logs" } else { "" };
            self.say(format!("{name} is not running{hint}"));
            return Outcome::Continue;
        }
        let action = match which {
            's' => actions::shell(it),
            _ => actions::logs(it),
        };
        match action {
            Some(a) => Outcome::Run(a),
            None => {
                self.say(format!("no way into {name} is known"));
                Outcome::Continue
            }
        }
    }

    fn open(&mut self) {
        let Some(it) = self.selected() else { return };
        match actions::url(&self.snap, it) {
            Some(url) => match actions::open(&url) {
                Ok(()) => self.say(format!("opening {url}")),
                Err(e) => self.say(format!("{url}  ({e})")),
            },
            None => {
                let msg = format!("{} publishes no web port", it.name);
                self.say(msg);
            }
        }
    }

    pub fn key(&mut self, k: KeyEvent) -> Outcome {
        if k.modifiers.contains(KeyModifiers::CONTROL) && matches!(k.code, KeyCode::Char('c')) {
            return Outcome::Quit;
        }
        if self.help {
            self.help = false;
            return Outcome::Continue;
        }
        if self.typing {
            match k.code {
                KeyCode::Esc => {
                    self.typing = false;
                    self.filter.clear();
                    self.rebuild();
                }
                KeyCode::Enter => self.typing = false,
                KeyCode::Backspace => {
                    self.filter.pop();
                    self.rebuild();
                }
                KeyCode::Up => self.step(-1),
                KeyCode::Down => self.step(1),
                KeyCode::Char(c) => {
                    self.filter.push(c);
                    self.cursor = 0;
                    self.rebuild();
                    self.move_to(self.first_hit());
                }
                _ => {}
            }
            return Outcome::Continue;
        }
        let ctrl = k.modifiers.contains(KeyModifiers::CONTROL);
        match k.code {
            KeyCode::Char('q') => return Outcome::Quit,
            KeyCode::Esc if self.small && self.zoom => self.zoom = false,
            KeyCode::Esc => {
                if !self.filter.is_empty() || self.problems_only {
                    self.filter.clear();
                    self.problems_only = false;
                    self.rebuild();
                } else {
                    return Outcome::Quit;
                }
            }
            KeyCode::Down | KeyCode::Char('j') => self.step(1),
            KeyCode::Up | KeyCode::Char('k') => self.step(-1),
            KeyCode::PageDown => self.step(self.page()),
            KeyCode::PageUp => self.step(-self.page()),
            KeyCode::Char('d') if ctrl => self.step(self.page() / 2),
            KeyCode::Char('u') if ctrl => self.step(-self.page() / 2),
            KeyCode::Home | KeyCode::Char('g') => self.move_to(0),
            KeyCode::End | KeyCode::Char('G') => self.move_to(usize::MAX),
            KeyCode::Left | KeyCode::Char('h') => self.toggle_collapse(Some(true)),
            KeyCode::Right => self.toggle_collapse(Some(false)),
            KeyCode::Char(' ') => self.toggle_collapse(None),
            KeyCode::Enter => return self.act('s'),
            KeyCode::Char('l') => return self.act('l'),
            KeyCode::Char('o') => self.open(),
            KeyCode::Char('/') => self.typing = true,
            KeyCode::Char('!') => {
                self.problems_only = !self.problems_only;
                self.rebuild();
                self.move_to(self.first_hit());
            }
            KeyCode::Char('.') => {
                self.hide_stopped = !self.hide_stopped;
                self.rebuild();
            }
            KeyCode::Char('s') => {
                self.sort = self.sort.next();
                self.rebuild();
                self.say(format!("sorted by {}", self.sort.label()));
            }
            KeyCode::Char('p') if self.small => self.zoom = !self.zoom,
            KeyCode::Char('p') => self.preview = !self.preview,
            KeyCode::Char('?') => self.help = true,
            KeyCode::Char('M') => {
                self.mouse = !self.mouse;
                self.say(if self.mouse { "mouse on" } else { "mouse off: the terminal can select text again" });
            }
            KeyCode::Char('r') => return Outcome::Refresh { rediscover: false },
            KeyCode::Char('R') => {
                self.say("looking again at every guest discovery couldn't enter");
                return Outcome::Refresh { rediscover: true };
            }
            KeyCode::Char('c') => {
                let collapse = self.collapsed.is_empty();
                self.collapsed.clear();
                if collapse {
                    // Everything that holds containers: guests and hosts, not nodes.
                    for r in &self.rows {
                        let it = &self.snap.items[r.idx];
                        if r.has_children && it.kind != Kind::Node {
                            self.collapsed.insert(it.id.clone());
                        }
                    }
                }
                self.rebuild();
            }
            _ => {}
        }
        Outcome::Continue
    }

    fn first_hit(&self) -> usize {
        self.rows.iter().position(|r| self.hits.contains(&r.idx)).unwrap_or(0)
    }

    pub fn mouse_event(&mut self, m: MouseEvent) -> Outcome {
        let a = self.list_area;
        let inside = m.column >= a.x && m.column < a.x + a.width && m.row >= a.y && m.row < a.y + a.height;
        match m.kind {
            MouseEventKind::ScrollDown => self.step(3),
            MouseEventKind::ScrollUp => self.step(-3),
            MouseEventKind::Down(MouseButton::Left) if inside => {
                let pos = self.offset + (m.row - a.y) as usize;
                if pos < self.rows.len() {
                    // Clicking the row that a previous click selected opens it.
                    if pos == self.cursor && self.last_click.is_some_and(|(p, _)| p == pos) {
                        self.last_click = None;
                        return self.act('s');
                    }
                    self.move_to(pos);
                    self.last_click = Some((pos, Instant::now()));
                }
            }
            _ => {}
        }
        Outcome::Continue
    }

    /// The selected item's peek is wanted if the cursor has rested on it and
    /// what we have is missing or old.
    pub fn wanted_peek(&self) -> Option<String> {
        let shown = if self.small { self.zoom } else { self.preview };
        if !shown || self.moved_at.elapsed() < Duration::from_millis(250) {
            return None;
        }
        let it = self.selected()?;
        if self.peeking.contains(&it.id) {
            return None;
        }
        match self.peeks.get(&it.id) {
            Some(p) if p.at.elapsed() < Duration::from_secs(20) => None,
            _ => Some(it.id.clone()),
        }
    }
}

/// Whether one search word appears in any of the fields a search covers.
pub fn matches_word(snap: &Snapshot, it: &Item, w: &str) -> bool {
    let has = |s: &str| s.to_lowercase().contains(w);
    has(&it.name)
        || it.kind.label() == w
        || it.vmid.is_some_and(|v| v.to_string() == w)
        || it.image.as_deref().is_some_and(has)
        || it.addrs.iter().any(|a| a.ip.starts_with(w))
        || has(&it.status)
        || it.parent.as_deref().and_then(|p| snap.items.iter().find(|x| x.id == p)).is_some_and(|p| has(&p.name))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::Addr;

    #[test]
    fn search_is_literal() {
        let mut vm = Item::new("vm", Kind::Vm, "DockerHost", "t", 0);
        vm.vmid = Some(109);
        vm.addrs.push(Addr { ip: "192.0.2.195".into(), via: "guest".into() });
        let mut c = Item::new("vm/searxng", Kind::Container, "searxng", "t", 0);
        c.parent = Some("vm".into());
        c.image = Some("searxng/searxng:latest".into());
        let mut other = Item::new("vm/flaresolverr", Kind::Container, "flaresolverr-permissions", "t", 0);
        other.parent = Some("vm".into());
        other.image = Some("ixsystems/container-utils".into());
        let snap = Snapshot { taken: 0, items: vec![vm.clone(), c.clone(), other.clone()], notes: vec![] };
        assert!(matches_word(&snap, &c, "searx"));
        assert!(!matches_word(&snap, &other, "searx"), "letters in order are not a match");
        assert!(matches_word(&snap, &c, "dockerhost"), "matches by parent");
        assert!(matches_word(&snap, &vm, "109"));
        assert!(!matches_word(&snap, &vm, "10"), "a VMID matches whole");
        assert!(matches_word(&snap, &vm, "192.0.2.19"));
        assert!(matches_word(&snap, &c, "ctr"));
    }
}
