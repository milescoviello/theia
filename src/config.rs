//! The config file. Every field is optional: with no file at all fleet
//! still reads Docker on the machine it runs on, and a single Proxmox node
//! is enough for it to find the rest of a cluster by itself.

use crate::NAME;
use anyhow::{Context, Result};
use serde::Deserialize;
use std::path::PathBuf;

#[derive(Debug, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Config {
    /// Seconds between background refreshes; 0 refreshes only on request.
    pub refresh: u64,
    /// Seconds to wait on any one machine before calling it unreachable.
    pub timeout: u64,
    /// Machines to read directly, as ssh targets.
    pub hosts: Vec<String>,
    pub proxmox: Vec<Proxmox>,
    pub discover: Discover,
    pub guest: Vec<Guest>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Proxmox {
    /// Tried in order until one answers. The user of the first one is also
    /// used to reach the others.
    pub nodes: Vec<String>,
}

#[derive(Debug, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Discover {
    /// Try the user's ssh keys on running guests to find what runs inside.
    pub enabled: bool,
    /// Users to try, in order. Empty means the local login name, then root.
    pub users: Vec<String>,
    /// Guests never to touch, by name or VMID.
    pub skip: Vec<Skip>,
    /// Also read this machine.
    pub local: bool,
    /// Hours before a guest that could not be entered is tried again.
    pub retry_hours: u64,
}

#[derive(Debug, Deserialize, Clone, PartialEq)]
#[serde(untagged)]
pub enum Skip {
    Id(u32),
    Name(String),
}

/// A fixed way into one guest, for when discovery can't find it or finds
/// the wrong address first.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Guest {
    /// The guest's name or VMID.
    #[serde(rename = "match")]
    pub matches: Skip,
    pub ssh: String,
}

impl Default for Config {
    fn default() -> Config {
        Config {
            refresh: 30,
            timeout: 10,
            hosts: Vec::new(),
            proxmox: Vec::new(),
            discover: Discover::default(),
            guest: Vec::new(),
        }
    }
}

impl Default for Discover {
    fn default() -> Discover {
        Discover { enabled: true, users: Vec::new(), skip: Vec::new(), local: true, retry_hours: 6 }
    }
}

impl Discover {
    pub fn users(&self) -> Vec<String> {
        if !self.users.is_empty() {
            return self.users.clone();
        }
        let mut users = Vec::new();
        if let Ok(u) = std::env::var("USER") {
            if !u.is_empty() && u != "root" {
                users.push(u);
            }
        }
        users.push("root".to_string());
        users
    }

    pub fn skips(&self, name: &str, vmid: u32) -> bool {
        self.skip.iter().any(|s| s.matches(name, vmid))
    }
}

impl Skip {
    pub fn matches(&self, name: &str, vmid: u32) -> bool {
        match self {
            Skip::Id(id) => *id == vmid,
            Skip::Name(n) => n.eq_ignore_ascii_case(name) || n.parse::<u32>().ok() == Some(vmid),
        }
    }
}

fn home() -> PathBuf {
    std::env::var_os("HOME").map(PathBuf::from).unwrap_or_else(|| PathBuf::from("/"))
}

pub fn config_dir() -> PathBuf {
    std::env::var_os("XDG_CONFIG_HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| home().join(".config"))
        .join(NAME)
}

pub fn cache_dir() -> PathBuf {
    std::env::var_os("XDG_CACHE_HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| home().join(".cache"))
        .join(NAME)
}

pub fn default_path() -> PathBuf {
    config_dir().join("config.toml")
}

/// `Ok(None)` when there is no config file, which is a valid way to run.
pub fn load(path: &std::path::Path) -> Result<Option<Config>> {
    match std::fs::read_to_string(path) {
        Ok(text) => {
            let cfg: Config = toml::from_str(&text).with_context(|| format!("reading {}", path.display()))?;
            Ok(Some(cfg))
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e).with_context(|| format!("reading {}", path.display())),
    }
}

pub const TEMPLATE: &str = r#"# fleet config. Every setting is optional.
#
# fleet reads machines with your own `ssh`, so your keys, agent and
# ~/.ssh/config all apply: anything you can ssh into without a password
# prompt, fleet can read. It only ever runs read-only commands.

# Seconds between background refreshes. 0 refreshes only when you press r.
refresh = 30

# Seconds to wait on any one machine before calling it unreachable.
timeout = 10

# Machines to read directly, as ssh targets. If one turns out to be a
# Proxmox guest (its network card's MAC matches the VM's config), it is
# shown inside that guest rather than on its own.
hosts = [
  # "me@nas.lan",
  # "me@192.0.2.20",
]

# A Proxmox cluster. Any one node describes the whole cluster, so a single
# entry is enough; list more in case that node is down. The user of the node
# that answers is used to reach the others.
# [[proxmox]]
# nodes = ["root@pve1.lan", "root@pve2.lan"]

[discover]
# Look inside running guests for Docker. Containers (LXC) are read from
# their node with `pct exec`, which needs nothing inside the guest. VMs are
# entered with your ssh keys: each user below is tried once per address,
# the one that works is remembered, and a guest nobody can enter is left
# alone for `retry_hours` before being tried again.
enabled = true

# Users to try on each VM, in order. Default: your login name, then root.
# users = ["me", "root"]

# Guests never to touch at all, by name or VMID. Put anything here that
# would object to a login attempt, such as a honeypot.
# skip = ["honeypot", 200]

# Also read the machine fleet runs on.
local = true

retry_hours = 6

# A fixed way into one guest, if discovery can't find it by itself.
# [[guest]]
# match = "mailserver"     # name or VMID
# ssh = "me@192.0.2.30"
"#;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn template_parses_and_matches_defaults() {
        let cfg: Config = toml::from_str(TEMPLATE).unwrap();
        assert_eq!(cfg.refresh, 30);
        assert!(cfg.discover.enabled);
        assert!(cfg.proxmox.is_empty());
    }

    #[test]
    fn mixed_skip_list() {
        let cfg: Config = toml::from_str(
            "[discover]\nskip = [\"trap\", 200, \"301\"]\n[[proxmox]]\nnodes = [\"root@192.0.2.1\"]\n",
        )
        .unwrap();
        let d = &cfg.discover;
        assert!(d.skips("Trap", 1));
        assert!(d.skips("x", 200));
        assert!(d.skips("x", 301));
        assert!(!d.skips("x", 5));
        assert_eq!(cfg.proxmox[0].nodes, vec!["root@192.0.2.1"]);
    }

    #[test]
    fn unknown_keys_are_errors() {
        assert!(toml::from_str::<Config>("refersh = 5\n").is_err());
    }
}
