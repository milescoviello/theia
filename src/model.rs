//! What the browser shows: one flat list of things, each of which may sit
//! inside another. A container runs in a VM, a VM on a node; the tree is
//! nothing more than `parent` links, resolved when the snapshot is built.
//!
//! Every value here was observed, not inferred. Where two places disagree
//! the item records which one it believed (`Addr::via`), and anything that
//! could not be re-read this round keeps the time it was last seen instead
//! of pretending to be current.

use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    Node,
    Vm,
    Lxc,
    Host,
    Container,
}

impl Kind {
    pub fn label(self) -> &'static str {
        match self {
            Kind::Node => "node",
            Kind::Vm => "vm",
            Kind::Lxc => "lxc",
            Kind::Host => "host",
            Kind::Container => "ctr",
        }
    }
}

/// `Stopped` and `Down` both mean "not running", but only one is a problem.
/// A VM you switched off is quiet; a node that stopped answering is not.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum State {
    Up,
    Degraded,
    Down,
    Stopped,
    Unknown,
}

impl State {
    pub fn is_problem(self) -> bool {
        matches!(self, State::Down | State::Degraded)
    }
}

/// Where a command runs. Everything fleet reads, and every shell it opens,
/// goes through one of these.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(tag = "via", rename_all = "lowercase")]
pub enum Via {
    /// This machine.
    Local,
    /// Anything reached with the user's own `ssh`.
    Ssh { target: String },
    /// Inside a Proxmox container, from the node that runs it.
    Pct { node: String, vmid: u32 },
}

/// How to get a shell or logs for an item. Kept as data rather than a
/// ready-made command line so the preview can show what it is about to run.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "lowercase")]
pub enum Access {
    /// A machine: shell and journal.
    Machine {
        via: Via,
        verified: bool,
    },
    Container {
        via: Via,
        docker: String,
        container: String,
    },
    None,
}

/// An address, and how we know it belongs to this item.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Addr {
    pub ip: String,
    /// `guest ens18`, `guest agent`, `static config`, `arp on pve2`, `ssh target`.
    pub via: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Item {
    /// Stable across refreshes, so the cursor and collapsed branches survive one.
    pub id: String,
    pub kind: Kind,
    pub name: String,
    pub state: State,
    /// The source's own words for the state: `running`, `Up 3 hours (healthy)`.
    pub status: String,
    pub parent: Option<String>,
    /// Which read produced this item. When that read fails, the item is kept
    /// from the last snapshot and marked stale rather than dropped.
    pub source: String,
    /// Unix seconds when this item was last observed.
    pub seen: i64,
    pub vmid: Option<u32>,
    /// Busy fraction of what it has been given: its vCPUs, or the host's cores.
    pub cpu: Option<f64>,
    pub cores: Option<u32>,
    pub mem: Option<u64>,
    pub maxmem: Option<u64>,
    pub uptime: Option<u64>,
    pub restarts: Option<u32>,
    pub addrs: Vec<Addr>,
    /// Published TCP ports, reachable on `port_host` (or the parent's address).
    pub ports: Vec<u16>,
    pub port_host: Option<String>,
    pub image: Option<String>,
    /// Anything else worth a line in the preview, in display order.
    pub detail: Vec<(String, String)>,
    pub access: Access,
    /// Listed under `discover.skip`: fleet runs nothing there, not even when
    /// asked to from the browser.
    #[serde(default)]
    pub skipped: bool,
}

impl Item {
    pub fn new(id: impl Into<String>, kind: Kind, name: impl Into<String>, source: &str, seen: i64) -> Item {
        Item {
            id: id.into(),
            kind,
            name: name.into(),
            state: State::Unknown,
            status: String::new(),
            parent: None,
            source: source.to_string(),
            seen,
            vmid: None,
            cpu: None,
            cores: None,
            mem: None,
            maxmem: None,
            uptime: None,
            restarts: None,
            addrs: Vec::new(),
            ports: Vec::new(),
            port_host: None,
            image: None,
            detail: Vec::new(),
            access: Access::None,
            skipped: false,
        }
    }

    pub fn add_addr(&mut self, ip: &str, via: &str) {
        if !self.addrs.iter().any(|a| a.ip == ip) {
            self.addrs.push(Addr { ip: ip.to_string(), via: via.to_string() });
        }
    }

    pub fn primary_ip(&self) -> Option<&str> {
        self.addrs.first().map(|a| a.ip.as_str())
    }
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Snapshot {
    /// Unix seconds at which collection finished.
    pub taken: i64,
    pub items: Vec<Item>,
    /// Problems with sources as a whole, e.g. no Proxmox node answering.
    pub notes: Vec<String>,
}

impl Snapshot {
    pub fn is_stale(&self, item: &Item) -> bool {
        item.seen < self.taken
    }
}

/// Names differ in case and punctuation between the places that report them.
pub fn norm(name: &str) -> String {
    name.chars().filter(|c| c.is_ascii_alphanumeric()).map(|c| c.to_ascii_lowercase()).collect()
}

/// The host part of an ssh target: `root@10.0.0.5` → `10.0.0.5`.
pub fn target_host(target: &str) -> &str {
    target.rsplit('@').next().unwrap_or(target)
}

/// The user part of an ssh target, if it has one.
pub fn target_user(target: &str) -> Option<&str> {
    target.rsplit_once('@').map(|(u, _)| u)
}

pub fn is_ipv4(s: &str) -> bool {
    s.parse::<std::net::Ipv4Addr>().is_ok()
}

/// MACs are compared lowercase; the all-zero MAC of loopback and some
/// virtual links identifies nothing and is never used to match.
pub fn norm_mac(mac: &str) -> Option<String> {
    let m = mac.trim().to_ascii_lowercase();
    let valid = m.len() == 17
        && m.split(':').count() == 6
        && m.split(':').all(|b| b.len() == 2 && b.chars().all(|c| c.is_ascii_hexdigit()));
    if valid && m != "00:00:00:00:00:00" {
        Some(m)
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn targets_split() {
        assert_eq!(target_host("root@192.0.2.5"), "192.0.2.5");
        assert_eq!(target_host("pve1"), "pve1");
        assert_eq!(target_user("root@192.0.2.5"), Some("root"));
        assert_eq!(target_user("pve1"), None);
        assert_eq!(norm("Web-Server_01"), "webserver01");
    }

    #[test]
    fn macs_normalise() {
        assert_eq!(norm_mac("BC:24:11:AA:BB:CC").as_deref(), Some("bc:24:11:aa:bb:cc"));
        assert_eq!(norm_mac("00:00:00:00:00:00"), None);
        assert_eq!(norm_mac("garbage"), None);
    }
}
