//! theia — a terminal browser for a homelab: every node, VM, container and
//! host in one live list, with a shell in any of them one key away.
//!
//! Nothing is installed on the machines it reads. It uses the system `ssh`
//! with the user's own keys and config, runs only read-only commands, and
//! remembers what it learned under the cache directory so the next start
//! is instant.

mod actions;
mod app;
mod collect;
mod config;
mod fmt;
mod model;
mod splash;
mod ssh;
mod tree;
mod ui;

use anyhow::{bail, Context, Result};
use app::{App, Outcome, Peek};
use collect::{Discovery, Outcome as Collected};
use config::Config;
use crossterm::event::{self, DisableMouseCapture, EnableMouseCapture, Event, KeyEventKind};
use crossterm::terminal::{disable_raw_mode, enable_raw_mode, EnterAlternateScreen, LeaveAlternateScreen};
use crossterm::{cursor, execute};
use model::Snapshot;
use ratatui::backend::CrosstermBackend;
use ratatui::Terminal;
use std::collections::HashSet;
use std::io::{stdout, Stdout, Write};
use std::path::PathBuf;
use std::sync::mpsc;
use std::time::{Duration, Instant};

pub const NAME: &str = "theia";
const VERSION: &str = env!("CARGO_PKG_VERSION");

const HELP: &str = "\
theia — every node, VM, container and host in your homelab, in one live list

usage: theia [options]      (th is the short name, as mn is for mnemosyne)

  (no options)     open the browser
  --check          read everything once and say what worked, machine by
                   machine: the way to set it up and to see why something
                   is missing
  --list           read everything and print it as a tree of TSV lines
  --json           read everything and print the snapshot as JSON
  --cached         with --list or --json: print the last snapshot instead
                   of reading again
  --rediscover     with the above: retry every guest discovery couldn't enter
  --write-config   write a commented config file, if there isn't one
  --config PATH    use this config file
  --no-mouse       start with mouse reporting off (toggle with M)
  --no-splash      skip the sunrise at start (or set THEIA_NO_SPLASH=1)
  -h, --help       this text
  -V, --version    version

Machines are read with your own ssh, so your keys, agent and ~/.ssh/config
apply. Only read-only commands are run. With no config file, theia reads
the machine it runs on; one Proxmox node in the config is enough for it to
find the whole cluster.

config:  ~/.config/theia/config.toml   (theia --write-config)
cache:   ~/.cache/theia/
";

struct Args {
    mode: Mode,
    cached: bool,
    rediscover: bool,
    config: Option<PathBuf>,
    mouse: bool,
    splash: bool,
}

#[derive(PartialEq)]
enum Mode {
    Browse,
    Check,
    List,
    Json,
    WriteConfig,
}

fn parse_args() -> Result<Option<Args>> {
    let mut a = Args {
        mode: Mode::Browse,
        cached: false,
        rediscover: false,
        config: None,
        mouse: true,
        splash: std::env::var_os("THEIA_NO_SPLASH").is_none_or(|v| v.is_empty() || v == "0"),
    };
    let mut it = std::env::args().skip(1);
    while let Some(arg) = it.next() {
        match arg.as_str() {
            "-h" | "--help" => {
                print!("{HELP}");
                return Ok(None);
            }
            "-V" | "--version" => {
                println!("{NAME} {VERSION}");
                return Ok(None);
            }
            "--check" => a.mode = Mode::Check,
            "--list" => a.mode = Mode::List,
            "--json" => a.mode = Mode::Json,
            "--write-config" => a.mode = Mode::WriteConfig,
            "--cached" => a.cached = true,
            "--rediscover" => a.rediscover = true,
            "--no-mouse" => a.mouse = false,
            "--no-splash" => a.splash = false,
            "--config" => a.config = Some(it.next().context("--config needs a path")?.into()),
            other => bail!("unknown option {other} (try --help)"),
        }
    }
    Ok(Some(a))
}

fn snapshot_path() -> PathBuf {
    config::cache_dir().join("snapshot.json")
}

fn state_path() -> PathBuf {
    config::cache_dir().join("state.json")
}

fn load_snapshot() -> Option<Snapshot> {
    serde_json::from_str(&std::fs::read_to_string(snapshot_path()).ok()?).ok()
}

fn write_atomic(path: &PathBuf, data: &str) {
    let _ = std::fs::create_dir_all(config::cache_dir());
    let tmp = path.with_extension("tmp");
    if std::fs::write(&tmp, data).is_ok() {
        let _ = std::fs::rename(tmp, path);
    }
}

fn save_snapshot(s: &Snapshot) {
    if let Ok(j) = serde_json::to_string(s) {
        write_atomic(&snapshot_path(), &j);
    }
}

fn read_all(cfg: &Config, rediscover: bool) -> Collected {
    let mut disc = Discovery::load();
    let prev = load_snapshot();
    let out = collect::collect(cfg, &mut disc, prev.as_ref(), rediscover);
    disc.save();
    save_snapshot(&out.snapshot);
    out
}

fn main() {
    if let Err(e) = run() {
        eprintln!("{NAME}: {e:#}");
        std::process::exit(1);
    }
}

fn run() -> Result<()> {
    let Some(args) = parse_args()? else { return Ok(()) };
    let path = args.config.clone().unwrap_or_else(config::default_path);
    if args.mode == Mode::WriteConfig {
        if path.exists() {
            bail!("{} already exists; not overwriting it", path.display());
        }
        std::fs::create_dir_all(path.parent().unwrap_or(&PathBuf::from(".")))?;
        std::fs::write(&path, config::TEMPLATE)?;
        println!("wrote {}", path.display());
        return Ok(());
    }
    let cfg = match config::load(&path)? {
        Some(c) => c,
        None if args.config.is_some() => bail!("{} does not exist", path.display()),
        None => Config::default(),
    };
    match args.mode {
        Mode::Check => check(&cfg, args.rediscover),
        Mode::List | Mode::Json => {
            let snap = if args.cached {
                load_snapshot().context("no snapshot cached yet; run without --cached first")?
            } else {
                read_all(&cfg, args.rediscover).snapshot
            };
            if args.mode == Mode::Json {
                println!("{}", serde_json::to_string_pretty(&snap)?);
            } else {
                list(&snap);
            }
            Ok(())
        }
        Mode::Browse => browse(cfg, args.mouse, args.splash),
        Mode::WriteConfig => unreachable!(),
    }
}

fn check(cfg: &Config, rediscover: bool) -> Result<()> {
    if cfg.proxmox.is_empty() && cfg.hosts.is_empty() {
        println!("no Proxmox nodes or hosts configured; reading only this machine");
        println!("(theia --write-config writes a commented config to start from)\n");
    }
    let t = Instant::now();
    let out = read_all(cfg, rediscover);
    for r in &out.reads {
        let mark = if r.ok { "ok  " } else { "FAIL" };
        let via = if r.via.is_empty() { String::new() } else { format!("  [{}]", r.via) };
        println!("{mark} {:>6}  {}{via}\n              {}", format!("{}ms", r.ms), r.what, r.note);
    }
    let s = &out.snapshot;
    let n = |k: model::Kind| s.items.iter().filter(|i| i.kind == k).count();
    println!(
        "\n{} nodes, {} VMs, {} LXCs, {} hosts, {} containers in {:.1}s",
        n(model::Kind::Node),
        n(model::Kind::Vm),
        n(model::Kind::Lxc),
        n(model::Kind::Host),
        n(model::Kind::Container),
        t.elapsed().as_secs_f64()
    );
    let unentered: Vec<&model::Item> = s
        .items
        .iter()
        .filter(|i| matches!(i.kind, model::Kind::Vm | model::Kind::Lxc) && i.state == model::State::Up)
        .filter(|i| i.detail.iter().any(|(k, v)| k == "inside" && (v.starts_with("not") || v.starts_with("could"))))
        .collect();
    if !unentered.is_empty() {
        println!("\nrunning guests theia could not look inside:");
        for i in unentered {
            let why = i.detail.iter().find(|(k, _)| k == "inside").map(|(_, v)| v.as_str()).unwrap_or("");
            println!("  {:<24} {why}", i.name);
        }
    }
    for note in &s.notes {
        println!("\nnote: {note}");
    }
    Ok(())
}

fn list(s: &Snapshot) {
    println!("depth\tkind\tstate\tname\tvmid\taddress\tcpu\tmem\tuptime\tstatus\tseen");
    for r in tree::rows(s, &HashSet::new(), tree::Sort::Natural, &|_| true) {
        let it = &s.items[r.idx];
        println!(
            "{}\t{}\t{:?}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}",
            r.depth,
            it.kind.label(),
            it.state,
            it.name,
            it.vmid.map(|v| v.to_string()).unwrap_or_default(),
            it.primary_ip().unwrap_or(""),
            it.cpu.map(|c| format!("{:.3}", c)).unwrap_or_default(),
            it.mem.map(|m| m.to_string()).unwrap_or_default(),
            it.uptime.map(|u| u.to_string()).unwrap_or_default(),
            it.status,
            if s.is_stale(it) { format!("stale since {}", it.seen) } else { "now".into() }
        );
    }
}

enum Ask {
    Refresh { rediscover: bool },
}

/// From the refresher, so the header says "refreshing" exactly while a read runs.
enum Progress {
    Started,
    Done(Snapshot),
}

#[derive(serde::Serialize, serde::Deserialize, Default)]
struct UiState {
    collapsed: HashSet<String>,
}

fn browse(cfg: Config, mouse: bool, splash: bool) -> Result<()> {
    let ui_state: UiState =
        std::fs::read_to_string(state_path()).ok().and_then(|s| serde_json::from_str(&s).ok()).unwrap_or_default();
    let cached = load_snapshot();
    let from_cache = cached.is_some();
    let mut app = App::new(cached.unwrap_or_default(), from_cache, mouse, ui_state.collapsed);

    // The refresher owns the config and discovery state; the browser only
    // ever sees finished snapshots.
    let (ask_tx, ask_rx) = mpsc::channel::<Ask>();
    let (snap_tx, snap_rx) = mpsc::channel::<Progress>();
    let every = cfg.refresh;
    std::thread::spawn(move || {
        let mut disc = Discovery::load();
        let mut prev = load_snapshot();
        let mut rediscover = false;
        loop {
            if snap_tx.send(Progress::Started).is_err() {
                return;
            }
            let out = collect::collect(&cfg, &mut disc, prev.as_ref(), rediscover);
            disc.save();
            save_snapshot(&out.snapshot);
            prev = Some(out.snapshot.clone());
            if snap_tx.send(Progress::Done(out.snapshot)).is_err() {
                return;
            }
            let wait = if every == 0 { Duration::from_secs(u64::MAX / 4) } else { Duration::from_secs(every) };
            rediscover = match ask_rx.recv_timeout(wait) {
                Ok(Ask::Refresh { rediscover }) => rediscover,
                Err(mpsc::RecvTimeoutError::Timeout) => false,
                Err(mpsc::RecvTimeoutError::Disconnected) => return,
            };
            // Several presses of r while a read runs are one refresh.
            while let Ok(Ask::Refresh { rediscover: r }) = ask_rx.try_recv() {
                rediscover |= r;
            }
        }
    });
    let (peek_tx, peek_rx) = mpsc::channel::<(String, &'static str, Result<Vec<String>, String>)>();

    let mut terminal = enter(app.mouse)?;
    let hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let _ = leave();
        hook(info);
    }));
    let mut mouse_on = app.mouse;
    if splash {
        sunrise(&mut terminal)?;
    }

    let result = (|| -> Result<()> {
        loop {
            terminal.draw(|f| ui::draw(f, &mut app))?;
            if event::poll(Duration::from_millis(120))? {
                let outcome = match event::read()? {
                    Event::Key(k) if k.kind == KeyEventKind::Press => app.key(k),
                    Event::Mouse(m) if app.mouse => app.mouse_event(m),
                    _ => Outcome::Continue,
                };
                match outcome {
                    Outcome::Continue => {}
                    Outcome::Quit => break,
                    Outcome::Refresh { rediscover } => {
                        let _ = ask_tx.send(Ask::Refresh { rediscover });
                    }
                    Outcome::Run(action) => {
                        run_interactive(&mut terminal, &action, app.mouse)?;
                        // The item may have changed while we were away.
                        app.peeks.clear();
                        let _ = ask_tx.send(Ask::Refresh { rediscover: false });
                    }
                }
            }
            if app.mouse != mouse_on {
                mouse_on = app.mouse;
                if mouse_on {
                    execute!(terminal.backend_mut(), EnableMouseCapture)?;
                } else {
                    execute!(terminal.backend_mut(), DisableMouseCapture)?;
                }
            }
            while let Ok(p) = snap_rx.try_recv() {
                match p {
                    Progress::Started => app.refreshing = true,
                    Progress::Done(s) => app.set_snapshot(s),
                }
            }
            while let Ok((id, title, lines)) = peek_rx.try_recv() {
                app.peeking.remove(&id);
                app.peeks.insert(id, Peek { title, lines, at: Instant::now() });
            }
            if let Some(id) = app.wanted_peek() {
                if let Some((via, cmd, title)) = app.selected().and_then(actions::peek) {
                    app.peeking.insert(id.clone());
                    let tx = peek_tx.clone();
                    std::thread::spawn(move || {
                        let r = actions::run_peek(&via, &cmd);
                        let _ = tx.send((id, title, r));
                    });
                }
            }
        }
        Ok(())
    })();
    leave()?;
    let state = UiState { collapsed: app.collapsed.clone() };
    if let Ok(j) = serde_json::to_string(&state) {
        write_atomic(&state_path(), &j);
    }
    result
}

type Term = Terminal<CrosstermBackend<Stdout>>;

/// The mark rising, once, while the first read runs behind it. Any key
/// skips it; a terminal too small to draw it in never shows it.
fn sunrise(terminal: &mut Term) -> Result<()> {
    let size = terminal.size()?;
    if size.width < 40 || size.height < 16 {
        return Ok(());
    }
    let eye = splash::Eye::default();
    let start = Instant::now();
    let rise = Duration::from_millis(1300);
    let hold = Duration::from_millis(450);
    loop {
        let t = (start.elapsed().as_secs_f32() / rise.as_secs_f32()).min(1.0);
        terminal.draw(|f| {
            let area = f.area();
            splash::frame(f.buffer_mut(), area, &eye, t);
        })?;
        if start.elapsed() >= rise + hold {
            break;
        }
        if event::poll(Duration::from_millis(33))? {
            if let Event::Key(k) = event::read()? {
                if k.kind == KeyEventKind::Press {
                    break;
                }
            }
        }
    }
    terminal.clear()?;
    Ok(())
}

fn enter(mouse: bool) -> Result<Term> {
    enable_raw_mode()?;
    let mut out = stdout();
    execute!(out, EnterAlternateScreen, cursor::Hide)?;
    if mouse {
        execute!(out, EnableMouseCapture)?;
    }
    Ok(Terminal::new(CrosstermBackend::new(out))?)
}

fn leave() -> Result<()> {
    disable_raw_mode()?;
    execute!(stdout(), DisableMouseCapture, LeaveAlternateScreen, cursor::Show)?;
    Ok(())
}

/// Hand the terminal to a shell or a log follower, and take it back after.
fn run_interactive(terminal: &mut Term, action: &actions::Action, mouse: bool) -> Result<()> {
    leave()?;
    println!("{NAME}: {}", action.shown);
    let _ = stdout().flush();
    // ctrl-c is for the child (to stop following logs), not for us.
    #[cfg(unix)]
    let old = unsafe { (libc::signal(libc::SIGINT, libc::SIG_IGN), libc::signal(libc::SIGQUIT, libc::SIG_IGN)) };
    let started = Instant::now();
    let status = std::process::Command::new(&action.argv[0]).args(&action.argv[1..]).status();
    #[cfg(unix)]
    unsafe {
        libc::signal(libc::SIGINT, old.0);
        libc::signal(libc::SIGQUIT, old.1);
    }
    // A command that failed straight away printed why; leave it on screen
    // until it has been read.
    let failed_fast = match &status {
        Ok(s) => !s.success() && started.elapsed() < Duration::from_secs(3),
        Err(_) => true,
    };
    if failed_fast {
        match &status {
            Ok(s) => println!(
                "\n{NAME}: exited with {} — press enter to go back",
                s.code().map_or("a signal".into(), |c| c.to_string())
            ),
            Err(e) => println!("\n{NAME}: could not run {}: {e} — press enter to go back", action.argv[0]),
        }
        let mut line = String::new();
        let _ = std::io::stdin().read_line(&mut line);
    }
    enable_raw_mode()?;
    execute!(terminal.backend_mut(), EnterAlternateScreen, cursor::Hide)?;
    if mouse {
        execute!(terminal.backend_mut(), EnableMouseCapture)?;
    }
    terminal.clear()?;
    Ok(())
}
