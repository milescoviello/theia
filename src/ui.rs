//! Drawing. No borders: structure comes from alignment and colour, so every
//! cell of a small terminal goes to data.

use crate::actions;
use crate::app::App;
use crate::collect::unix_now;
use crate::fmt;
use crate::model::{Access, Item, Kind, State};
use crate::tree::{self, Sort};
use crate::NAME;
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Clear, Paragraph, Wrap};
use ratatui::Frame;
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

pub struct Theme {
    pub accent: Color,
    pub text: Color,
    pub bright: Color,
    pub dim: Color,
    pub faint: Color,
    pub up: Color,
    pub warn: Color,
    pub bad: Color,
    pub sel: Color,
    pub panel: Color,
    pub reflection: Color,
}

/// Dawn, from the mark: gold is lit (seen directly, up), rose is the
/// horizon (down), and teal is the reflection: anything known only
/// secondhand, which here means not confirmed on this read.
pub const THEME: Theme = Theme {
    accent: Color::Rgb(255, 214, 110),
    text: Color::Rgb(216, 212, 204),
    bright: Color::Rgb(255, 246, 230),
    dim: Color::Rgb(138, 132, 121),
    faint: Color::Rgb(84, 80, 74),
    up: Color::Rgb(255, 204, 102),
    warn: Color::Rgb(255, 159, 90),
    bad: Color::Rgb(240, 96, 122),
    sel: Color::Rgb(33, 29, 52),
    panel: Color::Rgb(20, 18, 31),
    reflection: Color::Rgb(79, 179, 166),
};

fn st(c: Color) -> Style {
    Style::default().fg(c)
}

/// Write `s` at (x, y), cut to `w` cells with an ellipsis if it doesn't fit.
fn put(buf: &mut Buffer, x: u16, y: u16, s: &str, w: u16, style: Style) -> u16 {
    if w == 0 {
        return 0;
    }
    let text = fit(s, w as usize);
    buf.set_stringn(x, y, &text, w as usize, style);
    text.width() as u16
}

/// Right-align `s` in `w` cells.
fn put_right(buf: &mut Buffer, x: u16, y: u16, s: &str, w: u16, style: Style) {
    let t = fit(s, w as usize);
    let pad = (w as usize).saturating_sub(t.width()) as u16;
    buf.set_stringn(x + pad, y, &t, w as usize, style);
}

pub fn fit(s: &str, w: usize) -> String {
    if s.width() <= w {
        return s.to_string();
    }
    let mut out = String::new();
    let mut used = 0;
    for c in s.chars() {
        let cw = c.width().unwrap_or(0);
        if used + cw + 1 > w {
            break;
        }
        out.push(c);
        used += cw;
    }
    out.push('…');
    out
}

pub fn glyph(it: &Item, stale: bool) -> (&'static str, Color) {
    if stale {
        return ("◌", THEME.reflection);
    }
    match it.state {
        State::Up => ("●", THEME.up),
        State::Degraded => ("◐", THEME.warn),
        State::Down => ("○", THEME.bad),
        State::Stopped => ("·", THEME.faint),
        State::Unknown => ("?", THEME.warn),
    }
}

fn mem_text(it: &Item) -> String {
    match (it.mem, it.maxmem) {
        (Some(m), Some(x)) if it.kind != Kind::Container || x > 0 => format!("{}/{}", fmt::bytes(m), fmt::bytes(x)),
        (Some(m), _) => fmt::bytes(m),
        (None, Some(x)) if it.kind != Kind::Container => format!("-/{}", fmt::bytes(x)),
        _ => String::new(),
    }
}

fn addr_text(it: &Item) -> String {
    if it.kind == Kind::Container {
        let ports: Vec<String> = it.ports.iter().map(|p| format!(":{p}")).collect();
        return ports.join(" ");
    }
    it.primary_ip().unwrap_or("").to_string()
}

pub fn draw(f: &mut Frame, app: &mut App) {
    let area = f.area();
    if area.height < 5 || area.width < 30 {
        f.render_widget(Paragraph::new("terminal too small"), area);
        return;
    }
    let body = Rect { x: 0, y: 2, width: area.width, height: area.height - 3 };
    app.small = area.width < 110 && area.height < 30;
    if app.small && app.zoom && app.selected().is_some() {
        header(f, app, area);
        preview_pane(f, app, Rect { x: 0, y: 1, width: area.width, height: area.height - 2 });
        footer(f, app, area);
        return;
    }
    let (list, preview) = if !app.preview {
        (body, None)
    } else if area.width >= 110 {
        let pw = (area.width * 2 / 5).clamp(44, 76);
        (
            Rect { width: area.width - pw - 1, ..body },
            Some(Rect { x: area.width - pw, y: 1, width: pw, height: area.height - 2 }),
        )
    } else if area.height >= 30 {
        let ph = (area.height / 2).min(16);
        (
            Rect { height: body.height - ph, ..body },
            Some(Rect { x: 0, y: body.y + body.height - ph, width: area.width, height: ph }),
        )
    } else {
        (body, None)
    };
    app.list_area = list;
    app.scroll_into_view(list.height as usize);

    header(f, app, area);
    rows(f, app, list);
    if let Some(p) = preview {
        preview_pane(f, app, p);
    }
    footer(f, app, area);
    if app.help {
        help(f, area);
    }
}

fn header(f: &mut Frame, app: &App, area: Rect) {
    let buf = f.buffer_mut();
    let items = &app.snap.items;
    let count = |k: &[Kind]| {
        let all: Vec<&Item> = items.iter().filter(|i| k.contains(&i.kind)).collect();
        (all.iter().filter(|i| i.state == State::Up).count(), all.len())
    };
    let (nu, nt) = count(&[Kind::Node, Kind::Host]);
    let (gu, gt) = count(&[Kind::Vm, Kind::Lxc]);
    let (cu, ct) = count(&[Kind::Container]);
    let mut x = 1 + put(buf, 1, 0, "◓", 1, st(THEME.accent)) + 1;
    x += wordmark(buf, x, 0) + 3;
    let problems = items.iter().filter(|i| i.state.is_problem() && !app.snap.is_stale(i)).count();
    let stale = items.iter().filter(|i| app.snap.is_stale(i)).count();
    let age = fmt::age((unix_now() - app.snap.taken).max(0) as u64);
    let fresh = if app.snap.taken == 0 {
        "reading…".to_string()
    } else if app.from_cache {
        format!("from cache, {age} old · refreshing…")
    } else if app.refreshing {
        format!("read {age} ago · refreshing…")
    } else {
        format!("read {age} ago")
    };
    let mut right: Vec<(String, Color)> = Vec::new();
    if problems > 0 {
        right.push((format!("{problems} problem{}", if problems == 1 { "" } else { "s" }), THEME.bad));
    }
    if stale > 0 {
        right.push((format!("{stale} unconfirmed"), THEME.warn));
    }
    if !app.snap.notes.is_empty() {
        right.push((
            format!("{} note{}", app.snap.notes.len(), if app.snap.notes.len() == 1 { "" } else { "s" }),
            THEME.warn,
        ));
    }
    right.push((fresh, THEME.dim));
    // What is right of the name says how far to trust the rest, so it wins
    // any fight for space; the counts give way first, whole ones at a time.
    let total: u16 = right.iter().map(|(s, _)| s.width() as u16 + 2).sum();
    let right_x = area.width.saturating_sub(total).max(x);
    for (label, up, all) in [("machines", nu, nt), ("guests", gu, gt), ("containers", cu, ct)] {
        if all == 0 {
            continue;
        }
        let s = format!("{up}/{all} {label} up");
        if x + s.width() as u16 + 2 > right_x {
            break;
        }
        x += put(buf, x, 0, &s, right_x - x, st(THEME.text)) + 3;
    }
    let mut rx = right_x;
    for (s, c) in right {
        rx += put(buf, rx, 0, &s, area.width.saturating_sub(rx), st(c)) + 2;
    }
}

/// The name, lit letter by letter from gold down to rose, like the mark.
pub fn wordmark(buf: &mut Buffer, x: u16, y: u16) -> u16 {
    let n = NAME.chars().count().max(2) - 1;
    for (i, c) in NAME.chars().enumerate() {
        let t = i as f32 / n as f32;
        let mixc = |a: u8, b: u8| (a as f32 + (b as f32 - a as f32) * t).round() as u8;
        let col = Color::Rgb(mixc(255, 240), mixc(214, 112), mixc(110, 126));
        buf[(x + i as u16, y)].set_char(c).set_style(Style::default().fg(col).add_modifier(Modifier::BOLD));
    }
    NAME.chars().count() as u16
}

struct Cols {
    name: u16,
    kind: u16,
    cpu: u16,
    mem: u16,
    up: u16,
    addr: u16,
}

fn columns(app: &App, width: u16) -> Cols {
    let want = app
        .rows
        .iter()
        .map(|r| {
            let it = &app.snap.items[r.idx];
            let vmid = it.vmid.map(|v| v.to_string().len() + 1).unwrap_or(0);
            (r.depth * 2 + 2 + vmid + it.name.width()) as u16
        })
        .max()
        .unwrap_or(10);
    let fixed = 2 + 4 + 2 + 4 + 2 + 11 + 2 + 4 + 2;
    if width < 64 {
        let name = width.saturating_sub(2 + 4 + 2 + 4 + 2);
        return Cols { name, kind: 4, cpu: 4, mem: 0, up: 0, addr: 0 };
    }
    let name = want.clamp(18, (width.saturating_sub(fixed + 14)).max(18));
    let addr = width.saturating_sub(fixed + name + 1);
    Cols { name, kind: 4, cpu: 4, mem: 11, up: 4, addr }
}

fn rows(f: &mut Frame, app: &App, area: Rect) {
    let c = columns(app, area.width);
    let filtering = !app.hits.is_empty() || !app.filter.is_empty() || app.problems_only;
    let buf = f.buffer_mut();

    // Column headings, with the sorted one lit.
    let hy = area.y - 1;
    let head = |on: bool| if on { st(THEME.accent) } else { st(THEME.faint) };
    let mut x = area.x + 2;
    put(buf, x, hy, "NAME", c.name, head(app.sort == Sort::Natural));
    x += c.name + 1;
    put(buf, x, hy, "KIND", c.kind, head(false));
    x += c.kind + 2;
    put_right(buf, x, hy, "CPU", c.cpu, head(app.sort == Sort::Cpu));
    x += c.cpu + 2;
    if c.mem > 0 {
        put_right(buf, x, hy, "MEMORY", c.mem, head(app.sort == Sort::Mem));
        x += c.mem + 2;
        put_right(buf, x, hy, "UP", c.up, head(false));
        x += c.up + 2;
        put(buf, x, hy, "ADDRESS", c.addr, head(false));
    }

    if app.rows.is_empty() {
        let msg = if app.snap.items.is_empty() {
            "nothing yet: reading…"
        } else if !app.filter.is_empty() {
            "nothing matches"
        } else if app.problems_only {
            "no problems: nothing is down, degraded or unconfirmed"
        } else {
            "nothing to show"
        };
        put(buf, area.x + 2, area.y, msg, area.width.saturating_sub(2), st(THEME.dim));
        return;
    }

    for (line, row) in app.rows.iter().enumerate().skip(app.offset).take(area.height as usize) {
        let y = area.y + (line - app.offset) as u16;
        let it = &app.snap.items[row.idx];
        let stale = app.snap.is_stale(it);
        let context = filtering && !app.hits.contains(&row.idx);
        let selected = line == app.cursor;
        let base = if selected { Style::default().bg(THEME.sel) } else { Style::default() };
        if selected {
            for cx in area.x..area.x + area.width {
                buf[(cx, y)].set_style(base);
            }
        }
        let (g, gc) = glyph(it, stale);
        let quiet = stale || context || it.state == State::Stopped;
        let text = if stale {
            THEME.reflection
        } else if quiet {
            THEME.dim
        } else if selected {
            THEME.bright
        } else {
            THEME.text
        };

        put(buf, area.x, y, g, 1, base.fg(gc));
        let mut x = area.x + 2;
        let indent = (row.depth * 2) as u16;
        let fold = if row.has_children {
            if app.collapsed.contains(&it.id) && !filtering {
                "▸ "
            } else {
                "▾ "
            }
        } else {
            "  "
        };
        let mut nx = x + indent;
        nx += put(buf, nx, y, fold, 2, base.fg(THEME.faint));
        if let Some(v) = it.vmid {
            nx += put(buf, nx, y, &format!("{v} "), (x + c.name).saturating_sub(nx), base.fg(THEME.dim));
        }
        let name_style = if selected && !quiet { base.fg(text).add_modifier(Modifier::BOLD) } else { base.fg(text) };
        put(buf, nx, y, &it.name, (x + c.name).saturating_sub(nx), name_style);
        x += c.name + 1;
        put(buf, x, y, it.kind.label(), c.kind, base.fg(THEME.dim));
        x += c.kind + 2;
        let cpu = it.cpu.map(fmt::pct).unwrap_or_default();
        let hot = it.cpu.unwrap_or(0.0) >= 0.85;
        put_right(buf, x, y, &cpu, c.cpu, base.fg(if hot && !quiet { THEME.warn } else { text }));
        x += c.cpu + 2;
        if c.mem > 0 {
            put_right(buf, x, y, &mem_text(it), c.mem, base.fg(text));
            x += c.mem + 2;
            let up = it.uptime.map(fmt::age).unwrap_or_default();
            put_right(buf, x, y, &up, c.up, base.fg(THEME.dim));
            x += c.up + 2;
            let mut ax = x;
            if let Some(r) = it.restarts.filter(|r| *r > 0) {
                ax += put(buf, ax, y, &format!("↻{r} "), c.addr, base.fg(THEME.warn));
            }
            put(buf, ax, y, &addr_text(it), (x + c.addr).saturating_sub(ax), base.fg(THEME.dim));
        }
    }
}

fn kv<'a>(k: &str, v: impl Into<String>, vc: Color) -> Line<'a> {
    Line::from(vec![Span::styled(format!("{k:<10}"), st(THEME.dim)), Span::styled(v.into(), st(vc))])
}

fn preview_pane(f: &mut Frame, app: &App, area: Rect) {
    let Some(it) = app.selected() else { return };
    let snap = &app.snap;
    let stale = snap.is_stale(it);
    let mut lines: Vec<Line> = Vec::new();
    let (g, gc) = glyph(it, stale);
    lines.push(Line::from(vec![
        Span::styled(format!("{g} "), st(gc)),
        Span::styled(it.name.clone(), st(THEME.bright).add_modifier(Modifier::BOLD)),
        Span::styled(format!("  {}", it.kind.label()), st(THEME.dim)),
        Span::styled(it.vmid.map(|v| format!(" {v}")).unwrap_or_default(), st(THEME.dim)),
    ]));
    let idx = app.rows[app.cursor].idx;
    let path: Vec<String> =
        tree::path(snap, idx).iter().rev().skip(1).rev().map(|i| snap.items[*i].name.clone()).collect();
    if !path.is_empty() {
        lines.push(Line::styled(format!("in {}", path.join(" › ")), st(THEME.dim)));
    }
    lines.push(Line::default());

    let state_color = match it.state {
        State::Up => THEME.up,
        State::Degraded | State::Unknown => THEME.warn,
        State::Down => THEME.bad,
        State::Stopped => THEME.dim,
    };
    lines.push(kv("state", it.status.clone(), if stale { THEME.dim } else { state_color }));
    if stale {
        let ago = fmt::age_long((unix_now() - it.seen).max(0) as u64);
        lines.push(kv("seen", format!("{ago} ago; could not be read since, so this may be out of date"), THEME.warn));
    }
    if let Some(img) = &it.image {
        lines.push(kv("image", img.clone(), THEME.text));
    }
    if let Some(cpu) = it.cpu {
        let of = match (it.kind, it.cores) {
            (Kind::Container, Some(n)) => format!(" of the host's {n} cores"),
            (Kind::Vm | Kind::Lxc, Some(n)) => format!(" of {n} vCPU{}", if n == 1 { "" } else { "s" }),
            (_, Some(n)) => format!(" of {n} cores"),
            _ => String::new(),
        };
        lines.push(kv("cpu", format!("{:.1}%{of}", cpu * 100.0), THEME.text));
    }
    match (it.mem, it.maxmem) {
        (Some(m), Some(x)) => {
            let limit = if it.kind == Kind::Container { " limit" } else { "" };
            lines.push(kv("memory", format!("{} of {}{limit}", fmt::bytes(m), fmt::bytes(x)), THEME.text))
        }
        (Some(m), None) => lines.push(kv("memory", fmt::bytes(m), THEME.text)),
        (None, Some(x)) => lines.push(kv("memory", format!("{} allotted", fmt::bytes(x)), THEME.dim)),
        _ => {}
    }
    if let Some(u) = it.uptime {
        lines.push(kv("up", fmt::age_long(u), THEME.text));
    }
    if let Some(r) = it.restarts {
        lines.push(kv("restarts", r.to_string(), if r > 0 { THEME.warn } else { THEME.text }));
    }
    for (i, a) in it.addrs.iter().enumerate() {
        let k = if i == 0 { "address" } else { "" };
        lines.push(Line::from(vec![
            Span::styled(format!("{k:<10}"), st(THEME.dim)),
            Span::styled(format!("{:<16}", a.ip), st(THEME.text)),
            Span::styled(a.via.clone(), st(THEME.dim)),
        ]));
    }
    if !it.ports.is_empty() {
        let p: Vec<String> = it.ports.iter().map(|p| p.to_string()).collect();
        lines.push(kv("ports", p.join(", "), THEME.text));
    }
    for (k, v) in &it.detail {
        let c = if k == "inside" && v.starts_with("not") || k == "config" { THEME.warn } else { THEME.text };
        lines.push(kv(k, v.clone(), c));
    }
    lines.push(Line::default());
    let runs = !(matches!(it.kind, Kind::Container | Kind::Vm | Kind::Lxc) && it.state == State::Stopped);
    if let Some(a) = actions::shell(it).filter(|_| runs) {
        lines.push(kv("enter", a.shown, THEME.accent));
        if let Access::Machine { verified: false, .. } = it.access {
            lines.push(kv("", "(address not confirmed: nobody has logged in there yet)", THEME.warn));
        }
    }
    if let Some(a) = actions::logs(it) {
        lines.push(kv("l", a.shown, THEME.accent));
    }
    if let Some(u) = actions::url(snap, it) {
        lines.push(kv("o", u, THEME.accent));
    }

    f.render_widget(Clear, area);
    let buf = f.buffer_mut();
    for y in area.y..area.y + area.height {
        for x in area.x..area.x + area.width {
            buf[(x, y)].set_style(Style::default().bg(THEME.panel));
        }
    }
    let inner = Rect { x: area.x + 1, y: area.y, width: area.width.saturating_sub(2), height: area.height };
    let info = Paragraph::new(lines.clone()).wrap(Wrap { trim: false }).style(Style::default().bg(THEME.panel));
    let used = (info.line_count(inner.width) as u16).min(inner.height);
    f.render_widget(info, Rect { height: used, ..inner });

    // Recent log lines fill whatever is left, newest at the bottom.
    let left = inner.height.saturating_sub(used + 1);
    if left < 3 {
        return;
    }
    let y0 = inner.y + used + 1;
    let buf = f.buffer_mut();
    match app.peeks.get(&it.id) {
        Some(p) => {
            put(buf, inner.x, y0, p.title, inner.width, st(THEME.dim).bg(THEME.panel));
            let body: Vec<String> = match &p.lines {
                Ok(l) if l.iter().all(|s| s.trim().is_empty()) => vec!["(nothing)".into()],
                Ok(l) => l.clone(),
                Err(e) => vec![format!("could not read: {e}")],
            };
            let room = (left - 1) as usize;
            let start = body.len().saturating_sub(room);
            for (i, l) in body[start..].iter().enumerate() {
                put(buf, inner.x, y0 + 1 + i as u16, l, inner.width, st(THEME.text).bg(THEME.panel));
            }
        }
        None if actions::peek(it).is_some() => {
            put(buf, inner.x, y0, "reading log…", inner.width, st(THEME.faint).bg(THEME.panel));
        }
        None => {}
    }
}

fn footer(f: &mut Frame, app: &App, area: Rect) {
    let y = area.height - 1;
    let w = area.width;
    let buf = f.buffer_mut();
    if app.typing {
        let n = app.hits.len();
        let s = format!("/{}█", app.filter);
        let x = put(buf, 1, y, &s, w - 1, st(THEME.bright));
        put(
            buf,
            1 + x + 2,
            y,
            &format!("{n} match{}   enter keeps it · esc clears", if n == 1 { "" } else { "es" }),
            w.saturating_sub(x + 3),
            st(THEME.dim),
        );
        return;
    }
    if let Some((msg, at)) = &app.status {
        if at.elapsed().as_secs() < 5 {
            put(buf, 1, y, msg, w - 1, st(THEME.warn));
            return;
        }
    }
    let mut x = 1;
    if !app.filter.is_empty() {
        x += put(buf, x, y, &format!("/{}", app.filter), w - x, st(THEME.accent)) + 3;
    }
    if app.problems_only {
        x += put(buf, x, y, "problems only", w - x, st(THEME.accent)) + 3;
    }
    if app.hide_stopped {
        x += put(buf, x, y, "hiding stopped", w - x, st(THEME.accent)) + 3;
    }
    let keys = [
        ("enter", "shell"),
        ("l", "logs"),
        ("o", "open"),
        ("/", "search"),
        ("!", "problems"),
        (".", "stopped"),
        ("s", "sort"),
        ("r", "refresh"),
        ("?", "help"),
        ("q", "quit"),
    ];
    for (k, v) in keys {
        let need = (k.width() + v.width() + 3) as u16;
        if x + need > w {
            break;
        }
        x += put(buf, x, y, k, w - x, st(THEME.text));
        x += put(buf, x + 1, y, v, w - x, st(THEME.faint)) + 3;
    }
}

const HELP: &[(&str, &str)] = &[
    ("enter", "open a shell on it (or in the container)"),
    ("l", "follow its logs; ctrl-c comes back here"),
    ("o", "open its web UI"),
    ("/", "search names, addresses, images; esc clears"),
    ("!", "only what is down, degraded or unconfirmed"),
    (".", "hide stopped guests and containers"),
    ("space  ← →", "fold and unfold; c folds everything with containers"),
    ("s", "sort by name, cpu, memory"),
    ("p", "details pane on or off (full screen on a small terminal)"),
    ("r  R", "refresh now; R also retries guests discovery couldn't enter"),
    ("M", "mouse on or off"),
    ("q  esc", "quit"),
    ("", ""),
    ("●", "up"),
    ("◐", "degraded: unhealthy, starting, paused"),
    ("○", "down: stopped answering, crash-looping, OOM-killed"),
    ("·", "stopped on purpose"),
    ("◌", "unconfirmed: not read this round, shown as last seen"),
    ("?", "unknown: its node is offline"),
];

fn help(f: &mut Frame, area: Rect) {
    let widest = HELP.iter().map(|(_, v)| v.width() + 14).max().unwrap_or(40) as u16 + 2;
    let w = widest.min(area.width.saturating_sub(2));
    // The mark heads the help when it fits; the keys always do.
    let mark_w = 22u16;
    let mark_h = crate::splash::height_for(mark_w);
    let with_mark = area.height >= HELP.len() as u16 + 6 + mark_h;
    let top = if with_mark { mark_h + 2 } else { 2 };
    let h = (HELP.len() as u16 + top + 2).min(area.height.saturating_sub(2));
    let r = Rect { x: (area.width - w) / 2, y: (area.height - h) / 2, width: w, height: h };
    f.render_widget(Clear, r);
    let mut lines: Vec<Line> = (0..top).map(|_| Line::default()).collect();
    for (k, v) in HELP {
        lines.push(Line::from(vec![
            Span::styled(format!(" {k:<12}"), st(THEME.bright)),
            Span::styled(*v, st(THEME.text)),
        ]));
    }
    f.render_widget(Paragraph::new(lines).style(Style::default().bg(THEME.panel)), r);
    let buf = f.buffer_mut();
    if with_mark {
        let panel = (20.0, 18.0, 31.0);
        let mark = Rect { x: r.x + (w - mark_w) / 2, y: r.y + 1, width: mark_w, height: mark_h };
        crate::splash::Eye::default().draw(buf, mark, 1.0, panel);
    } else {
        wordmark(buf, r.x + 1, r.y);
    }
}
