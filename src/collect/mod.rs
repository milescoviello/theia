//! One refresh: read every source, decide which machine is which, and build
//! the snapshot the browser draws.
//!
//! Identity is settled by MAC address and nothing weaker. A guest's config
//! names the MACs of its network cards; a machine we log into lists the MACs
//! it actually has. Only when those overlap is the machine taken to be that
//! guest. A hostname that happens to match, or an address that a node's ARP
//! table once associated with it, is never enough on its own, because
//! addresses move: a guest that was at .20 yesterday may be something else
//! entirely today.
//!
//! Reads happen in two rounds. The first needs nothing but the config and
//! what earlier refreshes learned: the Proxmox clusters, the configured
//! hosts, this machine, and guests whose way in is already known. The second
//! needs the first: LXCs (entered from their node) and guests nobody has
//! found a way into yet.

pub mod pve;
pub mod report;

use crate::config::{cache_dir, Config, Proxmox};
use crate::model::*;
use crate::ssh;
use report::{Docker, Report};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::time::{Duration, Instant};

pub struct Section {
    pub name: String,
    pub arg: String,
    pub body: String,
}

/// Scripts mark their output with `@@fleet:<name> [arg]` lines.
pub fn sections(out: &str) -> Vec<Section> {
    let mut v: Vec<Section> = Vec::new();
    for line in out.split_inclusive('\n') {
        if let Some(h) = line.strip_prefix("@@fleet:") {
            let h = h.trim_end();
            let (name, arg) = h.split_once(' ').unwrap_or((h, ""));
            v.push(Section { name: name.to_string(), arg: arg.trim().to_string(), body: String::new() });
        } else if let Some(s) = v.last_mut() {
            s.body.push_str(line);
        }
    }
    v
}

pub fn unix_now() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs() as i64).unwrap_or(0)
}

/// One line of what a refresh did, for `--check`.
#[derive(Clone, Debug)]
pub struct Read {
    pub what: String,
    pub via: String,
    pub ok: bool,
    pub ms: u128,
    pub note: String,
}

/// What discovery has learned about getting into each guest. Kept between
/// runs so that each guest is tried once, not on every refresh.
#[derive(Serialize, Deserialize, Default, Debug)]
pub struct Discovery {
    /// Keyed `<cluster>/<vmid>`.
    pub guests: BTreeMap<String, Probe>,
}

#[derive(Serialize, Deserialize, Clone, Debug, Default)]
pub struct Probe {
    pub name: String,
    /// The ssh target that reached this guest and proved, by MAC, to be it.
    pub target: Option<String>,
    /// Set when a configured host (or this machine) turned out to be this
    /// guest, so it is read that way and not probed.
    pub covered_by: Option<String>,
    pub when: i64,
    /// Why nothing worked, when nothing did.
    pub why: String,
}

impl Discovery {
    fn path() -> std::path::PathBuf {
        cache_dir().join("discovery.json")
    }

    pub fn load() -> Discovery {
        std::fs::read_to_string(Self::path()).ok().and_then(|s| serde_json::from_str(&s).ok()).unwrap_or_default()
    }

    pub fn save(&self) {
        let _ = std::fs::create_dir_all(cache_dir());
        if let Ok(s) = serde_json::to_string_pretty(self) {
            let tmp = Self::path().with_extension("tmp");
            if std::fs::write(&tmp, s).is_ok() {
                let _ = std::fs::rename(tmp, Self::path());
            }
        }
    }
}

pub struct Outcome {
    pub snapshot: Snapshot,
    pub reads: Vec<Read>,
}

struct Cluster {
    /// Stable key for the items this cluster produced: the first node in the
    /// config, so it does not change when a different node answers.
    source: String,
    name: String,
    main: pve::Main,
    extra: BTreeMap<String, pve::NodeExtra>,
    /// node name → how to ssh to it.
    node_target: HashMap<String, String>,
}

impl Cluster {
    fn res(&self, vmid: u32) -> Option<&pve::Res> {
        self.main.resources.iter().find(|r| r.vmid == Some(vmid) && (r.kind == "qemu" || r.kind == "lxc"))
    }

    fn guest_id(&self, vmid: u32) -> String {
        format!("pve:{}:{}", self.name, vmid)
    }

    fn node_id(&self, node: &str) -> String {
        format!("pve:{}:node:{}", self.name, node)
    }

    /// Addresses each MAC is known by, and how: the guest agent first (the
    /// guest's own word), then the config, then ARP.
    fn candidates(&self, vmid: u32) -> Vec<(String, String)> {
        let Some(conf) = self.main.confs.get(&vmid) else { return Vec::new() };
        let mut v: Vec<(String, String)> = Vec::new();
        let mut push = |ip: &str, via: String| {
            if !v.iter().any(|(i, _)| i == ip) {
                v.push((ip.to_string(), via));
            }
        };
        if let Some(Ok(pairs)) = self.extra.get(&conf.node).and_then(|x| x.agent.get(&vmid)) {
            for (mac, ip) in pairs {
                if conf.macs.contains(mac) {
                    push(ip, "guest agent".into());
                }
            }
        }
        for ip in &conf.static_ips {
            push(ip, "static config".into());
        }
        // ARP: an address freshly confirmed somewhere comes before one only
        // remembered, and one that many nodes know before one that few do.
        let mut seen: BTreeMap<&str, (bool, usize, &str)> = BTreeMap::new();
        for (node, x) in &self.extra {
            for n in x.neigh.iter().filter(|n| conf.macs.contains(&n.mac)) {
                let e = seen.entry(n.ip.as_str()).or_insert((false, 0, node.as_str()));
                if n.fresh && !e.0 {
                    e.2 = node.as_str();
                }
                e.0 |= n.fresh;
                e.1 += 1;
            }
        }
        let mut arp: Vec<_> = seen.into_iter().collect();
        arp.sort_by(|(a_ip, a), (b_ip, b)| {
            b.0.cmp(&a.0).then(b.1.cmp(&a.1)).then_with(|| {
                let ip = |s: &str| s.parse::<std::net::Ipv4Addr>().map(u32::from).unwrap_or(u32::MAX);
                ip(a_ip).cmp(&ip(b_ip))
            })
        });
        for (ip, (fresh, _, node)) in arp {
            push(ip, if fresh { format!("arp on {node}") } else { format!("arp on {node}, stale") });
        }
        v
    }
}

fn read_cluster(
    p: &Proxmox,
    timeout: Duration,
    skip: &(dyn Fn(&str, u32) -> bool + Sync),
    reads: &mut Vec<Read>,
) -> Result<Cluster, String> {
    let source = format!("pve {}", p.nodes.first().map(String::as_str).unwrap_or("?"));
    let mut errors = Vec::new();
    for target in &p.nodes {
        let via = Via::Ssh { target: target.clone() };
        let t = Instant::now();
        let parsed = ssh::run(&via, pve::MAIN_SCRIPT, timeout)
            .map_err(|e| e.to_string())
            .and_then(|out| pve::parse_main(&out.stdout));
        let main = match parsed {
            Ok(m) => m,
            Err(e) => {
                reads.push(Read {
                    what: "proxmox".into(),
                    via: target.clone(),
                    ok: false,
                    ms: t.elapsed().as_millis(),
                    note: e.clone(),
                });
                errors.push(format!("{target}: {e}"));
                continue;
            }
        };
        let guests = main.resources.iter().filter(|r| r.kind == "qemu" || r.kind == "lxc").count();
        reads.push(Read {
            what: "proxmox".into(),
            via: target.clone(),
            ok: true,
            ms: t.elapsed().as_millis(),
            note: format!("{} nodes, {} guests", main.nodes.len(), guests),
        });
        let name =
            main.cluster.clone().or_else(|| main.nodes.first().map(|n| n.name.clone())).unwrap_or_else(|| "pve".into());
        let user = target_user(target);
        let mut node_target = HashMap::new();
        for n in &main.nodes {
            let t = if n.local {
                target.clone()
            } else if let Some(ip) = &n.ip {
                user.map_or(ip.clone(), |u| format!("{u}@{ip}"))
            } else {
                user.map_or(n.name.clone(), |u| format!("{u}@{}", n.name))
            };
            node_target.insert(n.name.clone(), t);
        }
        let extra = std::thread::scope(|s| {
            let handles: Vec<_> = main
                .nodes
                .iter()
                .filter(|n| n.online)
                .map(|n| {
                    let agent: Vec<u32> = main
                        .resources
                        .iter()
                        .filter(|r| {
                            r.kind == "qemu"
                                && r.node.as_deref() == Some(&n.name)
                                && r.status.as_deref() == Some("running")
                        })
                        .filter(|r| !skip(r.name.as_deref().unwrap_or(""), r.vmid.unwrap_or(0)))
                        .filter_map(|r| r.vmid)
                        .filter(|id| main.confs.get(id).is_some_and(|c| c.agent))
                        .collect();
                    let via = Via::Ssh { target: node_target[&n.name].clone() };
                    let name = n.name.clone();
                    s.spawn(move || {
                        let t = Instant::now();
                        let r = ssh::run(&via, &pve::node_script(&agent), timeout);
                        (name, via, t.elapsed().as_millis(), r)
                    })
                })
                .collect();
            let mut extra = BTreeMap::new();
            for h in handles {
                let (name, via, ms, r) = h.join().expect("node read");
                let target = match &via {
                    Via::Ssh { target } => target.clone(),
                    _ => String::new(),
                };
                match r {
                    Ok(out) => {
                        let x = pve::parse_node(&out.stdout);
                        reads.push(Read {
                            what: format!("node {name}"),
                            via: target,
                            ok: true,
                            ms,
                            note: format!("{} arp entries", x.neigh.len()),
                        });
                        extra.insert(name, x);
                    }
                    Err(e) => reads.push(Read {
                        what: format!("node {name}"),
                        via: target,
                        ok: false,
                        ms,
                        note: e.to_string(),
                    }),
                }
            }
            extra
        });
        return Ok(Cluster { source, name, main, extra, node_target });
    }
    Err(errors.join("; "))
}

/// Which read a report came from, which decides how its items are keyed
/// and what "this read failed" means for them.
#[derive(Clone, Debug)]
enum Who {
    Host(String),
    Local,
    Override { matches: crate::config::Skip, target: String },
    Cached { key: String, target: String },
}

fn source_of(who: &Who) -> String {
    match who {
        Who::Host(t) => format!("host {t}"),
        Who::Local => "local".into(),
        Who::Override { target, .. } => format!("guest {target}"),
        Who::Cached { key, .. } => format!("guest {key}"),
    }
}

fn via_of(who: &Who) -> Via {
    match who {
        Who::Host(t) | Who::Override { target: t, .. } | Who::Cached { target: t, .. } => {
            Via::Ssh { target: t.clone() }
        }
        Who::Local => Via::Local,
    }
}

fn read_report(via: &Via, timeout: Duration) -> (Result<Report, String>, u128) {
    let t = Instant::now();
    let r = ssh::run(via, report::SCRIPT, timeout).map(|o| report::parse(&o.stdout)).map_err(|e| e.to_string());
    (r, t.elapsed().as_millis())
}

fn report_note(r: &Report) -> String {
    let who = r.hostname.clone().unwrap_or_else(|| "?".into());
    match &r.docker {
        Docker::Present { containers, .. } => format!("{who}, docker: {} containers", containers.len()),
        Docker::Denied(_) => format!("{who}, docker: permission denied"),
        Docker::Absent => who,
    }
}

/// A first-round read: who was asked, what came back, how long it took (ms).
type FirstRead = (Who, Result<Report, String>, u128);

/// A machine successfully entered: its report, the way in, and how it was found.
type Entered = (Report, Via, String);

/// A report attached to a guest or node, and how it was obtained.
struct Attached {
    report: Report,
    via: Via,
    source: String,
    how: String,
}

pub fn collect(cfg: &Config, disc: &mut Discovery, prev: Option<&Snapshot>, rediscover: bool) -> Outcome {
    let timeout = Duration::from_secs(cfg.timeout.max(1));
    let probe_timeout = timeout.min(Duration::from_secs(8));
    let now = unix_now();
    let mut reads: Vec<Read> = Vec::new();
    let mut notes: Vec<String> = Vec::new();
    let looking = cfg.discover.enabled;

    // ---- first round -------------------------------------------------
    let mut who: Vec<Who> = cfg.hosts.iter().map(|h| Who::Host(h.clone())).collect();
    if cfg.discover.local {
        who.push(Who::Local);
    }
    for g in &cfg.guest {
        who.push(Who::Override { matches: g.matches.clone(), target: g.ssh.clone() });
    }
    if looking {
        for (key, p) in &disc.guests {
            let vmid = key.rsplit('/').next().and_then(|v| v.parse().ok()).unwrap_or(0);
            if let (Some(t), None) = (&p.target, &p.covered_by) {
                if !cfg.discover.skips(&p.name, vmid) && !cfg.guest.iter().any(|g| g.matches.matches(&p.name, vmid)) {
                    who.push(Who::Cached { key: key.clone(), target: t.clone() });
                }
            }
        }
    }

    let (clusters, first): (Vec<Result<Cluster, String>>, Vec<FirstRead>) = std::thread::scope(|s| {
        let ch: Vec<_> = cfg
            .proxmox
            .iter()
            .map(|p| {
                s.spawn(move || {
                    let mut r = Vec::new();
                    let skip = |name: &str, vmid: u32| cfg.discover.skips(name, vmid);
                    let c = read_cluster(p, timeout, &skip, &mut r);
                    (c, r)
                })
            })
            .collect();
        let rh: Vec<_> = who
            .iter()
            .cloned()
            .map(|w| {
                s.spawn(move || {
                    let (r, ms) = read_report(&via_of(&w), timeout);
                    (w, r, ms)
                })
            })
            .collect();
        let arp = s.spawn(|| ssh::run(&Via::Local, "ip -j neigh 2>/dev/null || ip neigh", Duration::from_secs(3)));
        let mut clusters = Vec::new();
        for h in ch {
            let (c, r) = h.join().expect("cluster read");
            reads.extend(r);
            clusters.push(c);
        }
        let first: Vec<_> = rh.into_iter().map(|h| h.join().expect("report read")).collect();
        // This machine's own ARP table is one more witness for guests the
        // nodes haven't talked to lately.
        if let Ok(out) = arp.join().expect("arp") {
            let neigh = pve::parse_neigh(&out.stdout);
            for c in clusters.iter_mut().flatten() {
                c.extra.entry("this machine".into()).or_default().neigh.extend(neigh.iter().cloned());
            }
        }
        (clusters, first)
    });

    let mut ok: Vec<Cluster> = Vec::new();
    let mut failed: HashSet<String> = HashSet::new();
    for (p, c) in cfg.proxmox.iter().zip(clusters) {
        match c {
            Ok(c) => ok.push(c),
            Err(e) => {
                failed.insert(format!("pve {}", p.nodes.first().map(String::as_str).unwrap_or("?")));
                notes.push(format!("Proxmox: no node answered ({e})"));
            }
        }
    }

    // MAC → guest, across every cluster.
    let mut by_mac: HashMap<&str, Vec<(usize, u32)>> = HashMap::new();
    for (ci, c) in ok.iter().enumerate() {
        for (vmid, conf) in &c.main.confs {
            for m in &conf.macs {
                by_mac.entry(m.as_str()).or_default().push((ci, *vmid));
            }
        }
    }
    let find_guest = |r: &Report| -> Result<Option<(usize, u32)>, String> {
        let mut hits: Vec<(usize, u32)> =
            r.macs().iter().filter_map(|m| by_mac.get(m.as_str())).flatten().copied().collect();
        hits.sort_unstable();
        hits.dedup();
        match hits.len() {
            0 => Ok(None),
            1 => Ok(Some(hits[0])),
            _ => Err(format!("its MACs match {} guests, so it is shown on its own", hits.len())),
        }
    };
    let find_node = |r: &Report| -> Option<(usize, String)> {
        let host = norm(r.hostname.as_deref()?);
        let ips: Vec<String> = r.addresses().into_iter().map(|(ip, _)| ip).collect();
        for (ci, c) in ok.iter().enumerate() {
            for n in &c.main.nodes {
                if norm(&n.name) == host && n.ip.as_ref().is_some_and(|ip| ips.contains(ip)) {
                    return Some((ci, n.name.clone()));
                }
            }
        }
        None
    };

    let mut attached: HashMap<(usize, u32), Attached> = HashMap::new();
    let mut on_node: HashMap<(usize, String), Attached> = HashMap::new();
    let mut guest_notes: HashMap<(usize, u32), Vec<(String, String)>> = HashMap::new();
    let mut loose: Vec<(Who, Result<Report, String>)> = Vec::new();
    let mut cached_failed: HashSet<String> = HashSet::new();
    let key_of = |ci: usize, vmid: u32| format!("{}/{}", ok[ci].name, vmid);

    // Overrides first, then hosts and this machine, then what discovery
    // remembered: an explicit config always wins over something learned.
    let rank = |w: &Who| match w {
        Who::Override { .. } => 0,
        Who::Host(_) | Who::Local => 1,
        Who::Cached { .. } => 2,
    };
    let mut first = first;
    first.sort_by_key(|(w, _, _)| rank(w));
    for (w, r, ms) in first {
        let via = via_of(&w);
        let source = source_of(&w);
        let what = match &w {
            Who::Host(_) => "host".to_string(),
            Who::Local => "this machine".to_string(),
            Who::Override { .. } => "guest (config)".to_string(),
            Who::Cached { key, .. } => format!("guest {key}"),
        };
        reads.push(Read {
            what,
            via: target_desc(&via),
            ok: r.is_ok(),
            ms,
            note: match &r {
                Ok(rep) => report_note(rep),
                Err(e) => e.clone(),
            },
        });
        let rep = match r {
            Ok(rep) => rep,
            Err(e) => {
                failed.insert(source.clone());
                match &w {
                    Who::Cached { key, .. } => {
                        // Keep the way in: an unreachable guest is usually a
                        // guest that is down, not one that has moved.
                        cached_failed.insert(key.clone());
                        if let Some((ci, vmid)) = ok.iter().enumerate().find_map(|(ci, c)| {
                            let vmid: u32 = key.strip_prefix(&format!("{}/", c.name))?.parse().ok()?;
                            Some((ci, vmid))
                        }) {
                            guest_notes
                                .entry((ci, vmid))
                                .or_default()
                                .push(("inside".into(), format!("could not read this round: {e}")));
                        }
                    }
                    Who::Override { matches, target } => {
                        let wanted = ok.iter().enumerate().find_map(|(ci, c)| {
                            c.main.resources.iter().find_map(|r| {
                                let vmid = r.vmid?;
                                matches.matches(r.name.as_deref().unwrap_or(""), vmid).then_some((ci, vmid))
                            })
                        });
                        match wanted {
                            Some(g) => guest_notes
                                .entry(g)
                                .or_default()
                                .push(("inside".into(), format!("could not read {target}: {e}"))),
                            None => notes.push(format!("[[guest]] {target}: {e}")),
                        }
                    }
                    _ => {
                        // A host known to be a guest reports its failure on the
                        // guest, not as a separate machine.
                        let t = source.clone();
                        let covering = disc.guests.iter().find(|(_, p)| p.covered_by.as_deref() == Some(t.as_str()));
                        let placed = covering.and_then(|(key, _)| {
                            ok.iter().enumerate().find_map(|(ci, c)| {
                                let vmid: u32 = key.strip_prefix(&format!("{}/", c.name))?.parse().ok()?;
                                Some((ci, vmid))
                            })
                        });
                        match placed {
                            Some(g) => guest_notes
                                .entry(g)
                                .or_default()
                                .push(("inside".into(), format!("could not read {}: {e}", target_desc(&via)))),
                            None => loose.push((w, Err(e))),
                        }
                    }
                }
                continue;
            }
        };
        let hit = find_guest(&rep);
        match (&w, hit) {
            (_, Err(why)) => {
                notes.push(format!("{}: {why}", target_desc(&via)));
                loose.push((w, Ok(rep)));
            }
            (Who::Override { matches, target }, Ok(g)) => {
                let wanted = ok
                    .iter()
                    .enumerate()
                    .flat_map(|(ci, c)| {
                        c.main.resources.iter().filter(|r| r.kind == "qemu" || r.kind == "lxc").filter_map(move |r| {
                            let (vmid, name) = (r.vmid?, r.name.as_deref().unwrap_or(""));
                            matches.matches(name, vmid).then_some((ci, vmid))
                        })
                    })
                    .next();
                match (wanted, g) {
                    (Some(want), Some(got)) if want == got => {
                        attached.insert(
                            want,
                            Attached { report: rep, via, source, how: format!("over ssh as {target} (from config)") },
                        );
                    }
                    (Some(want), _) => guest_notes.entry(want).or_default().push((
                        "config".into(),
                        format!(
                            "{target} reached a different machine (its MACs don't match this guest), so it is not used"
                        ),
                    )),
                    (None, _) => notes.push(format!("[[guest]] {target}: no guest matches it")),
                }
            }
            (Who::Cached { key, target }, Ok(g)) => {
                let expected = ok.iter().enumerate().find_map(|(ci, c)| {
                    let vmid: u32 = key.strip_prefix(&format!("{}/", c.name))?.parse().ok()?;
                    Some((ci, vmid))
                });
                match (expected, g) {
                    (Some(e), Some(got)) if e == got => {
                        attached.entry(e).or_insert(Attached {
                            report: rep,
                            via,
                            source,
                            how: format!("over ssh as {target}"),
                        });
                    }
                    (Some(_), _) => {
                        // The address now belongs to something else. Forget it
                        // and look again this round.
                        if let Some(p) = disc.guests.get_mut(key) {
                            p.target = None;
                            p.when = 0;
                            p.why = format!("{target} is now a different machine");
                        }
                    }
                    (None, _) => {
                        // Its cluster didn't answer, so there is nothing to
                        // check the MACs against; don't guess.
                        failed.insert(source);
                    }
                }
            }
            (Who::Host(_) | Who::Local, Ok(Some(g))) => {
                // Already read through its [[guest]] entry.
                if attached.contains_key(&g) {
                    continue;
                }
                let key = key_of(g.0, g.1);
                let name = ok[g.0].res(g.1).and_then(|r| r.name.clone()).unwrap_or_default();
                let e = disc.guests.entry(key).or_default();
                e.name = name;
                e.covered_by = Some(source.clone());
                e.target = None;
                e.when = now;
                e.why.clear();
                let how = match &w {
                    Who::Local => "this machine".to_string(),
                    _ => format!("as configured host {}", target_desc(&via)),
                };
                attached.insert(g, Attached { report: rep, via, source, how });
            }
            (Who::Host(_) | Who::Local, Ok(None)) => {
                if let Some(n) = find_node(&rep) {
                    let how = format!("as configured host {}", target_desc(&via));
                    on_node.insert(n, Attached { report: rep, via, source, how });
                } else {
                    loose.push((w, Ok(rep)));
                }
            }
        }
    }

    // A guest stays covered only while something configured still covers it.
    let covering: HashSet<String> = attached.values().map(|a| a.source.clone()).chain(failed.iter().cloned()).collect();
    for p in disc.guests.values_mut() {
        if p.covered_by.as_ref().is_some_and(|c| !covering.contains(c)) {
            p.covered_by = None;
            p.when = 0;
        }
    }

    // ---- second round ------------------------------------------------
    enum Job {
        Lxc { g: (usize, u32), via: Via },
        Probe { g: (usize, u32), cands: Vec<(String, String)> },
    }
    let users = cfg.discover.users();
    let mut jobs = Vec::new();
    if looking {
        for (ci, c) in ok.iter().enumerate() {
            for r in c.main.resources.iter().filter(|r| r.kind == "qemu" || r.kind == "lxc") {
                let (Some(vmid), Some(node)) = (r.vmid, r.node.as_deref()) else { continue };
                let name = r.name.as_deref().unwrap_or("");
                let g = (ci, vmid);
                if r.status.as_deref() != Some("running") || r.template == Some(1.0) || attached.contains_key(&g) {
                    continue;
                }
                if cfg.discover.skips(name, vmid) {
                    guest_notes
                        .entry(g)
                        .or_default()
                        .push(("inside".into(), "not looked at: listed under discover.skip".into()));
                    continue;
                }
                if cfg.guest.iter().any(|x| x.matches.matches(name, vmid)) {
                    continue;
                }
                if r.kind == "lxc" {
                    let Some(t) = c.node_target.get(node) else { continue };
                    jobs.push(Job::Lxc { g, via: Via::Pct { node: t.clone(), vmid } });
                    continue;
                }
                let key = key_of(ci, vmid);
                if cached_failed.contains(&key) {
                    continue;
                }
                let due = match disc.guests.get(&key) {
                    None => true,
                    Some(p) if p.covered_by.is_some() => false,
                    Some(p) if p.target.is_some() => false,
                    Some(p) => rediscover || now - p.when >= cfg.discover.retry_hours as i64 * 3600,
                };
                if !due {
                    if let Some(p) = disc.guests.get(&key) {
                        if p.target.is_none() && p.covered_by.is_none() && !p.why.is_empty() {
                            guest_notes
                                .entry(g)
                                .or_default()
                                .push(("inside".into(), format!("not entered: {}", p.why)));
                        }
                    }
                    continue;
                }
                let cands = c.candidates(vmid);
                if cands.is_empty() {
                    guest_notes.entry(g).or_default().push((
                        "inside".into(),
                        "not entered: no address known (no node has it in ARP, and no guest agent answered)".into(),
                    ));
                    continue;
                }
                jobs.push(Job::Probe { g, cands });
            }
        }
    }

    let second: Vec<(Job, Result<Entered, String>, u128)> = std::thread::scope(|s| {
        let handles: Vec<_> = jobs
            .into_iter()
            .map(|job| {
                let users = &users;
                let ok = &ok;
                s.spawn(move || {
                    let t = Instant::now();
                    let r = match &job {
                        Job::Lxc { via, .. } => {
                            let (r, _) = read_report(via, timeout);
                            r.map(|rep| (rep, via.clone(), "with pct exec on its node".to_string()))
                        }
                        Job::Probe { g, cands } => {
                            let macs = &ok[g.0].main.confs[&g.1].macs;
                            probe(cands, users, macs, probe_timeout)
                        }
                    };
                    (job, r, t.elapsed().as_millis())
                })
            })
            .collect();
        handles.into_iter().map(|h| h.join().expect("guest read")).collect()
    });

    for (job, r, ms) in second {
        match job {
            Job::Lxc { g, via } => {
                let source = format!("guest {}", key_of(g.0, g.1));
                reads.push(Read {
                    what: format!("lxc {}", key_of(g.0, g.1)),
                    via: target_desc(&via),
                    ok: r.is_ok(),
                    ms,
                    note: match &r {
                        Ok((rep, _, _)) => report_note(rep),
                        Err(e) => e.clone(),
                    },
                });
                match r {
                    Ok((report, via, how)) => {
                        attached.insert(g, Attached { report, via, source, how });
                    }
                    Err(e) => {
                        failed.insert(source);
                        guest_notes
                            .entry(g)
                            .or_default()
                            .push(("inside".into(), format!("could not read with pct exec: {e}")));
                    }
                }
            }
            Job::Probe { g, .. } => {
                let key = key_of(g.0, g.1);
                let name = ok[g.0].res(g.1).and_then(|r| r.name.clone()).unwrap_or_default();
                let e = disc.guests.entry(key.clone()).or_default();
                e.name = name;
                e.when = now;
                e.covered_by = None;
                match r {
                    Ok((report, via, how)) => {
                        let target = target_desc(&via);
                        reads.push(Read {
                            what: format!("discover {key}"),
                            via: target.clone(),
                            ok: true,
                            ms,
                            note: report_note(&report),
                        });
                        e.target = Some(target);
                        e.why.clear();
                        attached.insert(g, Attached { report, via, source: format!("guest {key}"), how });
                    }
                    Err(why) => {
                        reads.push(Read {
                            what: format!("discover {key}"),
                            via: String::new(),
                            ok: false,
                            ms,
                            note: why.clone(),
                        });
                        e.target = None;
                        e.why = why.clone();
                        guest_notes.entry(g).or_default().push(("inside".into(), format!("not entered: {why}")));
                    }
                }
            }
        }
    }

    // ---- build items -------------------------------------------------
    let mut items: Vec<Item> = Vec::new();
    let mut children: Vec<Item> = Vec::new();
    for (ci, c) in ok.iter().enumerate() {
        for r in c.main.resources.iter().filter(|r| r.kind == "node") {
            let Some(node) = r.node.as_deref() else { continue };
            let mut it = Item::new(c.node_id(node), Kind::Node, node, &c.source, now);
            it.status = r.status.clone().unwrap_or_default();
            it.state = match it.status.as_str() {
                "online" => State::Up,
                "offline" => State::Down,
                _ => State::Unknown,
            };
            fill_usage(&mut it, r);
            if let Some(ip) = c.main.nodes.iter().find(|n| n.name == node).and_then(|n| n.ip.as_deref()) {
                it.add_addr(ip, "cluster status");
            }
            if let Some(t) = c.node_target.get(node) {
                it.access = Access::Machine { via: Via::Ssh { target: t.clone() }, verified: true };
                it.ports = vec![8006];
            }
            it.detail.push(("cluster".into(), c.name.clone()));
            if let Some(a) = on_node.remove(&(ci, node.to_string())) {
                describe_report(&mut it, &a);
                children.extend(containers(&it.id, &a, now));
            }
            items.push(it);
        }
        let mut guests: Vec<&pve::Res> = c
            .main
            .resources
            .iter()
            .filter(|r| (r.kind == "qemu" || r.kind == "lxc") && r.template != Some(1.0))
            .collect();
        guests.sort_by_key(|r| r.vmid);
        for r in guests {
            let Some(vmid) = r.vmid else { continue };
            let g = (ci, vmid);
            let kind = if r.kind == "lxc" { Kind::Lxc } else { Kind::Vm };
            let mut it =
                Item::new(c.guest_id(vmid), kind, r.name.clone().unwrap_or_else(|| vmid.to_string()), &c.source, now);
            it.vmid = Some(vmid);
            it.parent = r.node.as_deref().map(|n| c.node_id(n));
            let node_up = c.main.nodes.iter().any(|n| Some(n.name.as_str()) == r.node.as_deref() && n.online);
            it.status = r.status.clone().unwrap_or_default();
            it.state = match it.status.as_str() {
                "running" => State::Up,
                "stopped" => State::Stopped,
                "paused" | "suspended" | "prelaunch" => State::Degraded,
                _ => State::Unknown,
            };
            if !node_up {
                it.state = State::Unknown;
                it.status = format!("{} (its node is not answering)", it.status);
            }
            if r.hastate.as_deref() == Some("error") {
                it.state = State::Down;
            }
            fill_usage(&mut it, r);
            if let Some(n) = &r.node {
                it.detail.push(("node".into(), n.clone()));
            }
            if let Some(tags) = r.tags.as_deref().filter(|t| !t.is_empty()) {
                it.detail.push(("tags".into(), tags.replace(';', ", ")));
            }
            if let Some(lock) = r.lock.as_deref().filter(|l| !l.is_empty()) {
                it.detail.push(("lock".into(), lock.to_string()));
            }
            if let Some(ha) = r.hastate.as_deref().filter(|h| !h.is_empty()) {
                it.detail.push(("ha".into(), ha.to_string()));
            }
            let conf = c.main.confs.get(&vmid);
            if let Some(a) = attached.get(&g) {
                let conf_macs: &[String] = conf.map(|c| c.macs.as_slice()).unwrap_or(&[]);
                // The guest's own addresses, on the cards Proxmox gave it first.
                let mut own = Vec::new();
                let mut other = Vec::new();
                for i in &a.report.ifaces {
                    if i.is_virtual() {
                        continue;
                    }
                    let bucket =
                        if i.mac.as_ref().is_some_and(|m| conf_macs.contains(m)) { &mut own } else { &mut other };
                    for ip in &i.ips {
                        bucket.push((ip.clone(), format!("guest {}", i.name)));
                    }
                }
                for (ip, via) in own.into_iter().chain(other) {
                    it.add_addr(&ip, &via);
                }
                describe_report(&mut it, a);
                it.access = Access::Machine { via: a.via.clone(), verified: true };
                children.extend(containers(&it.id, a, now));
            }
            for (ip, via) in c.candidates(vmid) {
                let via = if attached.contains_key(&g) && via.starts_with("arp") {
                    format!("answers ARP ({via})")
                } else {
                    via
                };
                it.add_addr(&ip, &via);
            }
            // Not read this round, but a way in was proven before: keep it.
            if matches!(it.access, Access::None) {
                if let Some(p) = disc.guests.get(&key_of(ci, vmid)) {
                    let via = match (p.covered_by.as_deref(), p.target.as_deref()) {
                        (Some("local"), _) => Some(Via::Local),
                        (Some(c), _) => c.strip_prefix("host ").map(|t| Via::Ssh { target: t.to_string() }),
                        (None, Some(t)) => Some(Via::Ssh { target: t.to_string() }),
                        _ => None,
                    };
                    if let Some(via) = via {
                        it.access = Access::Machine { via, verified: true };
                    }
                }
            }
            if matches!(it.access, Access::None) && kind == Kind::Vm && it.state == State::Up {
                if let (Some(ip), Some(user)) = (it.primary_ip(), users.first()) {
                    it.access = Access::Machine { via: Via::Ssh { target: format!("{user}@{ip}") }, verified: false };
                }
            }
            if kind == Kind::Lxc && !attached.contains_key(&g) && it.state == State::Up {
                if let Some(t) = r.node.as_deref().and_then(|n| c.node_target.get(n)) {
                    it.access = Access::Machine { via: Via::Pct { node: t.clone(), vmid }, verified: true };
                }
            }
            // Last, so nothing above can have left a way in behind.
            if cfg.discover.skips(&it.name, vmid) {
                it.skipped = true;
                it.access = Access::None;
            }
            if let Some(n) = guest_notes.remove(&g) {
                it.detail.extend(n);
            }
            items.push(it);
        }
    }
    items.extend(children);

    for (w, r) in loose {
        let via = via_of(&w);
        let source = source_of(&w);
        let (id, fallback) = match &w {
            Who::Local => ("host:local".to_string(), "this machine".to_string()),
            Who::Host(t) | Who::Override { target: t, .. } | Who::Cached { target: t, .. } => {
                (format!("host:{t}"), t.clone())
            }
        };
        match r {
            Ok(rep) => {
                let mut it = Item::new(&id, Kind::Host, rep.hostname.clone().unwrap_or(fallback), &source, now);
                it.state = State::Up;
                it.status = "reachable".into();
                it.cpu = rep.cpu;
                it.cores = rep.cores;
                it.mem = rep.mem_total.zip(rep.mem_avail).map(|(t, a)| t.saturating_sub(a));
                it.maxmem = rep.mem_total;
                it.uptime = rep.uptime;
                for (ip, ifname) in rep.addresses() {
                    it.add_addr(&ip, &format!("{} {ifname}", if matches!(w, Who::Local) { "local" } else { "host" }));
                }
                if let Via::Ssh { target } = &via {
                    let h = target_host(target);
                    if is_ipv4(h) {
                        it.add_addr(h, "ssh target");
                    }
                }
                let a = Attached { report: rep, via: via.clone(), source, how: String::new() };
                describe_report(&mut it, &a);
                it.access = Access::Machine { via, verified: true };
                let kids = containers(&it.id, &a, now);
                items.push(it);
                items.extend(kids);
            }
            Err(e) => {
                // Keep the name it had when it last answered.
                let name =
                    prev.and_then(|p| p.items.iter().find(|i| i.id == id)).map(|i| i.name.clone()).unwrap_or(fallback);
                let mut it = Item::new(&id, Kind::Host, name, &source, now);
                it.state = State::Down;
                it.status = e;
                it.access = Access::Machine { via, verified: false };
                items.push(it);
            }
        }
    }

    // ---- carry forward ---------------------------------------------------
    // What couldn't be read this round is kept as it was last seen, marked
    // stale by its old `seen` time, rather than silently vanishing.
    if let Some(prev) = prev {
        let mut present: HashSet<String> = items.iter().map(|i| i.id.clone()).collect();
        for it in &prev.items {
            if failed.contains(&it.source)
                && !present.contains(&it.id)
                && it.parent.as_ref().is_none_or(|p| present.contains(p))
            {
                present.insert(it.id.clone());
                items.push(it.clone());
            }
        }
    }

    Outcome { snapshot: Snapshot { taken: now, items, notes }, reads }
}

fn target_desc(via: &Via) -> String {
    match via {
        Via::Local => "this machine".into(),
        Via::Ssh { target } => target.clone(),
        Via::Pct { node, vmid } => format!("pct {vmid} on {node}"),
    }
}

/// Try each address with each user until a machine answers whose MACs are
/// this guest's. A machine that answers with other MACs is somebody else:
/// its address is skipped, never believed.
fn probe(cands: &[(String, String)], users: &[String], macs: &[String], timeout: Duration) -> Result<Entered, String> {
    let mut why = Vec::new();
    'addrs: for (ip, _) in cands.iter().take(3) {
        let mut refused = 0;
        for user in users {
            let target = format!("{user}@{ip}");
            let via = Via::Ssh { target: target.clone() };
            match read_report(&via, timeout).0 {
                Ok(rep) => {
                    if rep.macs().iter().any(|m| macs.contains(m)) {
                        return Ok((rep, via, format!("over ssh as {target} (found by discovery)")));
                    }
                    why.push(format!("{ip} is a different machine"));
                    break;
                }
                Err(e) if e.contains("Permission denied") => {
                    why.push(format!("{target}: permission denied"));
                    refused += 1;
                }
                Err(e) => {
                    why.push(format!("{ip}: {e}"));
                    break;
                }
            }
        }
        // Its other addresses belong to the same network card, so they reach
        // the same ssh server, which has just refused every user.
        if refused == users.len() {
            break 'addrs;
        }
    }
    Err(why.join("; "))
}

fn fill_usage(it: &mut Item, r: &pve::Res) {
    let running = matches!(r.status.as_deref(), Some("running") | Some("online"));
    it.cores = r.maxcpu.map(|c| c as u32);
    it.maxmem = r.maxmem.map(|m| m as u64);
    if running {
        it.cpu = r.cpu;
        it.mem = r.mem.map(|m| m as u64);
        it.uptime = r.uptime.map(|u| u as u64);
    }
}

fn describe_report(it: &mut Item, a: &Attached) {
    let r = &a.report;
    if !a.how.is_empty() {
        it.detail.push(("read".into(), a.how.clone()));
    }
    if let Some(h) = &r.hostname {
        if norm(h) != norm(&it.name) {
            it.detail.push(("hostname".into(), h.clone()));
        }
    }
    if let Some(os) = &r.os {
        it.detail.push(("os".into(), os.clone()));
    }
    if matches!(it.kind, Kind::Vm | Kind::Lxc) {
        if let (Some(t), Some(av)) = (r.mem_total, r.mem_avail) {
            it.detail.push((
                "inside".into(),
                format!(
                    "{} used of {} ({} cores)",
                    crate::fmt::bytes(t.saturating_sub(av)),
                    crate::fmt::bytes(t),
                    r.cores.unwrap_or(0)
                ),
            ));
        }
    }
    match &r.docker {
        Docker::Present { cmd, containers } => {
            it.detail.push(("docker".into(), format!("{} containers ({cmd})", containers.len())));
        }
        Docker::Denied(msg) => it.detail.push(("docker".into(), format!("installed, but not readable: {msg}"))),
        Docker::Absent => {}
    }
}

fn containers(parent: &str, a: &Attached, now: i64) -> Vec<Item> {
    let Docker::Present { cmd, containers } = &a.report.docker else { return Vec::new() };
    let mut v: Vec<Item> = containers
        .iter()
        .map(|c| {
            let mut it = Item::new(format!("{parent}/{}", c.name), Kind::Container, &c.name, &a.source, now);
            it.parent = Some(parent.to_string());
            it.state = match c.state.as_str() {
                "running" => match c.health.as_deref() {
                    Some("unhealthy") | Some("starting") => State::Degraded,
                    _ => State::Up,
                },
                "restarting" | "dead" => State::Down,
                "paused" => State::Degraded,
                "exited" if c.oom_killed => State::Down,
                "exited" | "created" => State::Stopped,
                _ => State::Unknown,
            };
            it.status = c.status.clone();
            it.image = Some(c.image.clone());
            it.ports = c.ports.clone();
            it.port_host = c.port_host.clone();
            it.cpu = c.cpu;
            it.cores = a.report.cores;
            it.mem = c.mem;
            it.maxmem = c.mem_limit;
            it.restarts = c.restarts;
            if c.state == "running" {
                if let (Some(start), Some(t)) = (c.started, a.report.now) {
                    it.uptime = Some(t.saturating_sub(start).max(0) as u64);
                }
            }
            if let Some(p) = &c.compose_project {
                let dir = c.compose_dir.as_deref().map(|d| format!("  {d}")).unwrap_or_default();
                it.detail.push(("compose".into(), format!("{p}{dir}")));
            }
            if let Some(h) = &c.health {
                it.detail.push(("health".into(), h.clone()));
            }
            if let Some(p) = c.restart_policy.as_deref().filter(|p| !p.is_empty()) {
                it.detail.push(("restart".into(), p.to_string()));
            }
            if let Some(n) = c.network_mode.as_deref().filter(|n| !n.is_empty() && *n != "default" && *n != "bridge") {
                it.detail.push(("network".into(), n.to_string()));
            }
            if c.state == "exited" {
                if let Some(code) = c.exit_code {
                    it.detail.push(("exit code".into(), code.to_string()));
                }
            }
            if c.oom_killed {
                it.detail.push(("oom".into(), "the kernel killed it for using too much memory".into()));
            }
            it.access = Access::Container { via: a.via.clone(), docker: cmd.clone(), container: c.name.clone() };
            it
        })
        .collect();
    v.sort_by_key(|x| x.name.to_lowercase());
    v
}

#[cfg(test)]
mod pipeline_test;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn section_split() {
        let s = sections("junk\n@@fleet:a\n1\n2\n@@fleet:b x y\n3\n");
        assert_eq!(s.len(), 2);
        assert_eq!((s[0].name.as_str(), s[0].arg.as_str(), s[0].body.as_str()), ("a", "", "1\n2\n"));
        assert_eq!((s[1].name.as_str(), s[1].arg.as_str(), s[1].body.as_str()), ("b", "x y", "3\n"));
    }
}
