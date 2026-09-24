//! What the keys do to an item: open a shell in it, follow its logs, open
//! its web UI, or peek at its recent log lines for the preview. Each is
//! built from the item's `Access`, and each can say exactly what it will
//! run before it runs it.

use crate::model::{Access, Item, Kind, Snapshot, Via};
use crate::ssh::{self, quote};
use std::time::Duration;

pub struct Action {
    pub argv: Vec<String>,
    /// The command as the preview shows it.
    pub shown: String,
}

fn login_shell() -> String {
    std::env::var("SHELL").ok().filter(|s| !s.is_empty()).unwrap_or_else(|| "sh".into())
}

/// A shell on the machine, or inside the container.
pub fn shell(it: &Item) -> Option<Action> {
    if it.skipped {
        return None;
    }
    match &it.access {
        Access::Machine { via, .. } => Some(match via {
            Via::Local => {
                let sh = login_shell();
                Action { argv: vec![sh.clone()], shown: sh }
            }
            Via::Ssh { target } => {
                let mut argv = ssh::argv(via, "", true);
                // No command at all: ssh then starts the user's login shell,
                // whatever that is, rather than our `sh -c`.
                argv.truncate(argv.len() - 2);
                Action { argv, shown: format!("ssh {target}") }
            }
            Via::Pct { node, vmid } => {
                let mut argv = ssh::argv(&Via::Ssh { target: node.clone() }, "", true);
                argv.truncate(argv.len() - 2);
                argv.push("--".into());
                argv.push(format!("pct enter {vmid}"));
                Action { argv, shown: format!("ssh -t {node} pct enter {vmid}") }
            }
        }),
        Access::Container { via, docker, container } => {
            let inner = "command -v bash >/dev/null 2>&1 && exec bash || exec sh";
            let cmd = format!("{docker} exec -it {} sh -c {}", quote(container), quote(inner));
            Some(Action { argv: ssh::argv(via, &cmd, true), shown: ssh::describe(via, &cmd, true) })
        }
        Access::None => None,
    }
}

/// Follow the logs: the container's own, or the machine's journal.
pub fn logs(it: &Item) -> Option<Action> {
    if it.skipped {
        return None;
    }
    let (via, cmd) = match &it.access {
        Access::Machine { via, .. } => (via, "journalctl -f -n 200".to_string()),
        Access::Container { via, docker, container } => {
            (via, format!("{docker} logs -f --tail 200 {}", quote(container)))
        }
        Access::None => return None,
    };
    Some(Action { argv: ssh::argv(via, &cmd, true), shown: ssh::describe(via, &cmd, true) })
}

/// The last lines of the same logs, for the preview. This runs by itself
/// whenever the cursor rests on an item, so it only ever goes where a read
/// has already succeeded: never to an address nobody has confirmed, which
/// might be a different machine, or one that refused every login already.
pub fn peek(it: &Item) -> Option<(Via, String, &'static str)> {
    if it.skipped {
        return None;
    }
    match &it.access {
        Access::Machine { via, verified: true } => {
            Some((via.clone(), "journalctl -n 40 -p warning --no-pager -o short 2>&1".into(), "recent warnings"))
        }
        Access::Container { via, docker, container } => {
            Some((via.clone(), format!("{docker} logs --tail 40 {} 2>&1", quote(container)), "recent log"))
        }
        _ => None,
    }
}

pub fn run_peek(via: &Via, cmd: &str) -> Result<Vec<String>, String> {
    let out = ssh::run(via, cmd, Duration::from_secs(8)).map_err(|e| e.to_string())?;
    Ok(out.stdout.lines().map(clean).collect())
}

/// Log lines are drawn into the terminal, so escape sequences in them must
/// not reach it: colour codes would bleed into the rest of the screen and
/// anything else could move the cursor.
pub fn clean(line: &str) -> String {
    let mut out = String::with_capacity(line.len());
    let mut chars = line.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\x1b' => {
                if chars.peek() == Some(&'[') {
                    chars.next();
                    // CSI: parameters, then one final byte in @..~
                    for d in chars.by_ref() {
                        if ('@'..='~').contains(&d) {
                            break;
                        }
                    }
                } else if chars.peek() == Some(&']') {
                    // OSC: up to BEL or ESC \
                    while let Some(d) = chars.next() {
                        if d == '\x07' {
                            break;
                        }
                        if d == '\x1b' && chars.peek() == Some(&'\\') {
                            chars.next();
                            break;
                        }
                    }
                } else {
                    chars.next();
                }
            }
            '\t' => out.push_str("    "),
            c if c.is_control() => {}
            c => out.push(c),
        }
    }
    out
}

/// The address to open a web UI on, if the item publishes one.
pub fn url(snap: &Snapshot, it: &Item) -> Option<String> {
    let port = *it.ports.first()?;
    let host = match &it.port_host {
        Some(h) => h.clone(),
        None if it.kind == Kind::Container => {
            // Published on every address of the machine it runs on.
            let mut cur = it.parent.as_deref();
            let mut found = None;
            while let Some(pid) = cur {
                let p = snap.items.iter().find(|i| i.id == pid)?;
                if let Some(ip) = p.primary_ip() {
                    found = Some(ip.to_string());
                    break;
                }
                if let Access::Machine { via: Via::Local, .. } = p.access {
                    found = Some("localhost".into());
                    break;
                }
                cur = p.parent.as_deref();
            }
            found?
        }
        None => it.primary_ip()?.to_string(),
    };
    let scheme = if matches!(port, 443 | 8443 | 9443 | 8006) { "https" } else { "http" };
    let host = if host.contains(':') { format!("[{host}]") } else { host };
    Some(format!("{scheme}://{host}:{port}"))
}

/// Hand a URL to the desktop, when there is one to hand it to.
pub fn open(url: &str) -> Result<(), String> {
    let opener = if cfg!(target_os = "macos") {
        "open"
    } else if std::env::var_os("DISPLAY").is_some() || std::env::var_os("WAYLAND_DISPLAY").is_some() {
        "xdg-open"
    } else {
        return Err("no desktop session here to open it in".into());
    };
    std::process::Command::new(opener)
        .arg(url)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .map(|_| ())
        .map_err(|e| format!("{opener}: {e}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{Addr, Item};

    #[test]
    fn cleans_escapes() {
        assert_eq!(clean("\x1b[31mred\x1b[0m plain"), "red plain");
        assert_eq!(clean("a\tb\x07c"), "a    bc");
        assert_eq!(clean("\x1b]0;title\x07after"), "after");
    }

    #[test]
    fn urls() {
        let mut host = Item::new("h", Kind::Vm, "h", "t", 0);
        host.addrs.push(Addr { ip: "192.0.2.9".into(), via: "guest eth0".into() });
        let mut c = Item::new("h/c", Kind::Container, "c", "t", 0);
        c.parent = Some("h".into());
        c.ports = vec![8443, 9000];
        let snap = Snapshot { taken: 0, items: vec![host, c.clone()], notes: vec![] };
        assert_eq!(url(&snap, &c).as_deref(), Some("https://192.0.2.9:8443"));
        c.port_host = Some("192.0.2.1".into());
        c.ports = vec![80];
        assert_eq!(url(&snap, &c).as_deref(), Some("http://192.0.2.1:80"));
    }

    #[test]
    fn shell_commands() {
        let mut c = Item::new("c", Kind::Container, "web", "t", 0);
        c.access = Access::Container {
            via: Via::Ssh { target: "me@192.0.2.9".into() },
            docker: "docker".into(),
            container: "web".into(),
        };
        let a = shell(&c).unwrap();
        assert_eq!(a.argv[0], "ssh");
        assert!(a.argv.contains(&"-t".to_string()));
        assert_eq!(
            a.argv.last().unwrap(),
            "sh -c 'docker exec -it web sh -c '\\''command -v bash >/dev/null 2>&1 && exec bash || exec sh'\\'''"
        );
        let mut m = Item::new("m", Kind::Vm, "m", "t", 0);
        m.access = Access::Machine { via: Via::Ssh { target: "me@192.0.2.9".into() }, verified: true };
        let a = shell(&m).unwrap();
        assert_eq!(a.argv.last().unwrap(), "me@192.0.2.9");
        assert_eq!(a.shown, "ssh me@192.0.2.9");
    }
}
