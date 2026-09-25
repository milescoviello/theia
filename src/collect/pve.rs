//! Proxmox. One node's `pvesh` describes the whole cluster: every node,
//! every guest, what each is using. The guests' network cards (and so the
//! MACs that identify them) come from their config files, which every node
//! can read under /etc/pve. What *address* each MAC has is not written down
//! anywhere for DHCP guests, so it is taken from the nodes' ARP tables and,
//! where a guest runs the QEMU agent, from the guest itself.

use super::sections;
use crate::model::{is_ipv4, norm_mac};
use serde::Deserialize;
use std::collections::HashMap;

pub const MAIN_SCRIPT: &str = r#"
if ! command -v pvesh >/dev/null 2>&1; then echo '@@theia:not-proxmox'; exit 0; fi
echo '@@theia:resources'; pvesh get /cluster/resources --output-format json; echo
echo '@@theia:status'; pvesh get /cluster/status --output-format json; echo
for f in /etc/pve/nodes/*/qemu-server/*.conf /etc/pve/nodes/*/lxc/*.conf; do
  [ -f "$f" ] || continue
  echo "@@theia:conf $f"
  sed -n -e '/^\[/q' -e '/^\(net[0-9]*\|agent\|hostname\):/p' "$f"
done
"#;

/// Per node: its ARP table, and the agent's view of each agent-enabled VM on it.
/// Each agent query is capped: a guest whose agent is enabled in its config
/// but not running inside it makes `qm agent` wait a long time.
pub fn node_script(agent_vmids: &[u32]) -> String {
    let mut s = String::from(
        "echo '@@theia:neigh'; ip -j neigh 2>/dev/null || ip neigh\n\
         if command -v timeout >/dev/null 2>&1; then T='timeout 3'; else T=; fi\n",
    );
    for id in agent_vmids {
        s.push_str(&format!("echo '@@theia:agent {id}'; $T qm agent {id} network-get-interfaces 2>&1 || echo 'no answer from the guest agent'; echo\n"));
    }
    s
}

#[derive(Debug, Deserialize, Clone)]
pub struct Res {
    #[serde(rename = "type")]
    pub kind: String,
    pub node: Option<String>,
    pub status: Option<String>,
    pub name: Option<String>,
    pub vmid: Option<u32>,
    pub cpu: Option<f64>,
    pub maxcpu: Option<f64>,
    pub mem: Option<f64>,
    pub maxmem: Option<f64>,
    pub uptime: Option<f64>,
    pub template: Option<f64>,
    pub lock: Option<String>,
    pub tags: Option<String>,
    pub hastate: Option<String>,
}

#[derive(Debug, Deserialize)]
struct StatusEntry {
    #[serde(rename = "type")]
    kind: String,
    name: Option<String>,
    ip: Option<String>,
    online: Option<u8>,
    local: Option<u8>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct NodeInfo {
    pub name: String,
    pub ip: Option<String>,
    pub online: bool,
    /// The node that answered this read.
    pub local: bool,
}

#[derive(Debug, Default, Clone, PartialEq)]
pub struct Conf {
    pub node: String,
    pub lxc: bool,
    pub macs: Vec<String>,
    /// Addresses written into the config (LXC `ip=`), not DHCP.
    pub static_ips: Vec<String>,
    pub agent: bool,
    pub hostname: Option<String>,
}

#[derive(Debug, Default)]
pub struct Main {
    /// `None` for a standalone node, which has no cluster name.
    pub cluster: Option<String>,
    pub resources: Vec<Res>,
    pub nodes: Vec<NodeInfo>,
    pub confs: HashMap<u32, Conf>,
}

pub fn parse_main(out: &str) -> Result<Main, String> {
    let secs = sections(out);
    if secs.iter().any(|s| s.name == "not-proxmox") {
        return Err("not a Proxmox node (no pvesh)".into());
    }
    let mut m = Main::default();
    let mut saw_resources = false;
    for s in &secs {
        match s.name.as_str() {
            "resources" => {
                m.resources = serde_json::from_str(s.body.trim())
                    .map_err(|e| format!("pvesh /cluster/resources: {e}: {}", first_line(&s.body)))?;
                saw_resources = true;
            }
            "status" => {
                let entries: Vec<StatusEntry> = serde_json::from_str(s.body.trim())
                    .map_err(|e| format!("pvesh /cluster/status: {e}: {}", first_line(&s.body)))?;
                for e in entries {
                    match e.kind.as_str() {
                        "cluster" => m.cluster = e.name,
                        "node" => {
                            if let Some(name) = e.name {
                                m.nodes.push(NodeInfo {
                                    name,
                                    ip: e.ip,
                                    online: e.online == Some(1),
                                    local: e.local == Some(1),
                                });
                            }
                        }
                        _ => {}
                    }
                }
            }
            "conf" => {
                if let Some((vmid, conf)) = parse_conf(&s.arg, &s.body) {
                    m.confs.insert(vmid, conf);
                }
            }
            _ => {}
        }
    }
    if !saw_resources {
        return Err("pvesh gave no cluster resources".into());
    }
    Ok(m)
}

fn first_line(s: &str) -> &str {
    s.lines().map(str::trim).find(|l| !l.is_empty()).unwrap_or("(empty)")
}

/// `/etc/pve/nodes/<node>/<qemu-server|lxc>/<vmid>.conf` and its first section.
pub fn parse_conf(path: &str, body: &str) -> Option<(u32, Conf)> {
    let parts: Vec<&str> = path.trim().split('/').collect();
    let n = parts.len();
    if n < 3 {
        return None;
    }
    let vmid: u32 = parts[n - 1].strip_suffix(".conf")?.parse().ok()?;
    let mut conf = Conf { node: parts[n - 3].to_string(), lxc: parts[n - 2] == "lxc", ..Conf::default() };
    for line in body.lines() {
        let Some((key, value)) = line.split_once(':') else { continue };
        let value = value.trim();
        if key.starts_with("net") {
            for opt in value.split(',') {
                let Some((k, v)) = opt.split_once('=') else { continue };
                // qemu writes `virtio=<mac>` (or e1000=, vmxnet3=, …), lxc `hwaddr=<mac>`.
                if let Some(mac) = norm_mac(v) {
                    conf.macs.push(mac);
                } else if k == "ip" {
                    let ip = v.split('/').next().unwrap_or("");
                    if is_ipv4(ip) {
                        conf.static_ips.push(ip.to_string());
                    }
                }
            }
        } else if key == "agent" {
            conf.agent = value == "1" || value.starts_with("1,") || value.split(',').any(|o| o == "enabled=1");
        } else if key == "hostname" {
            conf.hostname = Some(value.to_string());
        }
    }
    Some((vmid, conf))
}

#[derive(Debug, Clone, PartialEq)]
pub struct Neigh {
    pub ip: String,
    pub mac: String,
    /// `REACHABLE` means confirmed moments ago; `STALE` means not recently.
    pub fresh: bool,
}

#[derive(Debug, Default)]
pub struct NodeExtra {
    pub neigh: Vec<Neigh>,
    /// vmid → (mac, ipv4) pairs the guest agent reported, or why it couldn't.
    pub agent: HashMap<u32, Result<Vec<(String, String)>, String>>,
}

#[derive(Deserialize)]
struct JsonNeigh {
    dst: String,
    lladdr: Option<String>,
    #[serde(default)]
    state: Vec<String>,
}

#[derive(Deserialize)]
struct AgentIface {
    #[serde(rename = "hardware-address")]
    mac: Option<String>,
    #[serde(rename = "ip-addresses", default)]
    ips: Vec<AgentIp>,
}

#[derive(Deserialize)]
struct AgentIp {
    #[serde(rename = "ip-address")]
    ip: String,
    #[serde(rename = "ip-address-type")]
    kind: String,
}

pub fn parse_node(out: &str) -> NodeExtra {
    let mut x = NodeExtra::default();
    for s in sections(out) {
        match s.name.as_str() {
            "neigh" => x.neigh = parse_neigh(&s.body),
            "agent" => {
                let Ok(vmid) = s.arg.parse::<u32>() else { continue };
                x.agent.insert(vmid, parse_agent(&s.body));
            }
            _ => {}
        }
    }
    x
}

fn usable_state(states: &[&str]) -> Option<bool> {
    if states.iter().any(|s| matches!(*s, "FAILED" | "INCOMPLETE" | "NOARP")) {
        return None;
    }
    Some(states.contains(&"REACHABLE"))
}

pub fn parse_neigh(body: &str) -> Vec<Neigh> {
    let body = body.trim();
    let mut v = Vec::new();
    if body.starts_with('[') {
        let Ok(entries) = serde_json::from_str::<Vec<JsonNeigh>>(body) else { return v };
        for e in entries {
            let (Some(mac), true) = (e.lladdr.as_deref().and_then(norm_mac), is_ipv4(&e.dst)) else { continue };
            let states: Vec<&str> = e.state.iter().map(String::as_str).collect();
            if let Some(fresh) = usable_state(&states) {
                v.push(Neigh { ip: e.dst, mac, fresh });
            }
        }
    } else {
        // `192.0.2.5 dev vmbr0 lladdr aa:bb:cc:dd:ee:ff REACHABLE`
        for line in body.lines() {
            let w: Vec<&str> = line.split_whitespace().collect();
            let Some(i) = w.iter().position(|t| *t == "lladdr") else { continue };
            let (Some(ip), Some(mac)) = (w.first(), w.get(i + 1).and_then(|m| norm_mac(m))) else { continue };
            if !is_ipv4(ip) {
                continue;
            }
            if let Some(fresh) = usable_state(&w[i + 2..]) {
                v.push(Neigh { ip: ip.to_string(), mac, fresh });
            }
        }
    }
    v
}

pub fn parse_agent(body: &str) -> Result<Vec<(String, String)>, String> {
    let body = body.trim();
    let ifaces: Vec<AgentIface> = serde_json::from_str(body).map_err(|_| first_line(body).to_string())?;
    let mut v = Vec::new();
    for i in ifaces {
        let Some(mac) = i.mac.as_deref().and_then(norm_mac) else { continue };
        for ip in i.ips {
            if ip.kind == "ipv4" && !ip.ip.starts_with("127.") {
                v.push((mac.clone(), ip.ip));
            }
        }
    }
    Ok(v)
}

#[cfg(test)]
mod tests {
    use super::*;

    const MAIN: &str = r#"@@theia:resources
[{"id":"node/alpha","type":"node","node":"alpha","status":"online","cpu":0.25,"maxcpu":8,"mem":4000000000,"maxmem":16000000000,"uptime":86400},
 {"id":"qemu/101","type":"qemu","node":"alpha","name":"web","status":"running","vmid":101,"cpu":0.5,"maxcpu":2,"mem":1073741824,"maxmem":2147483648,"uptime":3600,"template":0,"tags":"prod;web"},
 {"id":"lxc/102","type":"lxc","node":"alpha","name":"dns","status":"stopped","vmid":102,"cpu":0,"maxcpu":1,"mem":0,"maxmem":536870912,"uptime":0},
 {"id":"storage/alpha/local","type":"storage","node":"alpha","status":"available"}]
@@theia:status
[{"type":"cluster","name":"lab","nodes":2,"quorate":1},{"type":"node","name":"alpha","ip":"192.0.2.10","online":1,"local":1},{"type":"node","name":"beta","ip":"192.0.2.11","online":0}]
@@theia:conf /etc/pve/nodes/alpha/qemu-server/101.conf
agent: enabled=1,fstrim_cloned_disks=1
net0: virtio=BC:24:11:00:00:01,bridge=vmbr0,firewall=1
@@theia:conf /etc/pve/nodes/alpha/lxc/102.conf
hostname: dns
net0: name=eth0,bridge=vmbr0,gw=192.0.2.1,hwaddr=BC:24:11:00:00:02,ip=192.0.2.53/24,type=veth
"#;

    #[test]
    fn main_output() {
        let m = parse_main(MAIN).unwrap();
        assert_eq!(m.cluster.as_deref(), Some("lab"));
        assert_eq!(m.resources.len(), 4);
        assert_eq!(
            m.nodes,
            vec![
                NodeInfo { name: "alpha".into(), ip: Some("192.0.2.10".into()), online: true, local: true },
                NodeInfo { name: "beta".into(), ip: Some("192.0.2.11".into()), online: false, local: false },
            ]
        );
        let vm = &m.confs[&101];
        assert!(vm.agent && !vm.lxc);
        assert_eq!(vm.node, "alpha");
        assert_eq!(vm.macs, vec!["bc:24:11:00:00:01"]);
        let ct = &m.confs[&102];
        assert!(ct.lxc && !ct.agent);
        assert_eq!(ct.static_ips, vec!["192.0.2.53"]);
        assert_eq!(ct.hostname.as_deref(), Some("dns"));
    }

    #[test]
    fn not_proxmox() {
        assert!(parse_main("@@theia:not-proxmox\n").is_err());
        assert!(parse_main("").is_err());
    }

    #[test]
    fn agent_values() {
        for (v, want) in [
            ("1", true),
            ("0", false),
            ("enabled=1,fstrim_cloned_disks=1", true),
            ("1,type=virtio", true),
            ("enabled=0", false),
        ] {
            let (_, c) = parse_conf("/etc/pve/nodes/n/qemu-server/5.conf", &format!("agent: {v}\n")).unwrap();
            assert_eq!(c.agent, want, "{v}");
        }
    }

    #[test]
    fn neigh_json_and_text() {
        let j = r#"[{"dst":"192.0.2.5","dev":"vmbr0","lladdr":"AA:BB:CC:DD:EE:01","state":["REACHABLE"]},
                    {"dst":"192.0.2.6","dev":"vmbr0","lladdr":"aa:bb:cc:dd:ee:02","state":["STALE"]},
                    {"dst":"192.0.2.7","dev":"vmbr0","state":["FAILED"]},
                    {"dst":"fe80::1","dev":"vmbr0","lladdr":"aa:bb:cc:dd:ee:03","state":["REACHABLE"]}]"#;
        let n = parse_neigh(j);
        assert_eq!(n.len(), 2);
        assert_eq!(n[0], Neigh { ip: "192.0.2.5".into(), mac: "aa:bb:cc:dd:ee:01".into(), fresh: true });
        assert!(!n[1].fresh);
        let t = "192.0.2.5 dev vmbr0 lladdr aa:bb:cc:dd:ee:01 REACHABLE\n192.0.2.9 dev vmbr0 FAILED\n";
        assert_eq!(parse_neigh(t).len(), 1);
    }

    #[test]
    fn agent_output() {
        let ok = r#"[{"name":"lo","hardware-address":"00:00:00:00:00:00","ip-addresses":[{"ip-address":"127.0.0.1","ip-address-type":"ipv4","prefix":8}]},
                     {"name":"ens18","hardware-address":"bc:24:11:00:00:01","ip-addresses":[{"ip-address":"192.0.2.20","ip-address-type":"ipv4","prefix":24},{"ip-address":"fe80::1","ip-address-type":"ipv6","prefix":64}]}]"#;
        assert_eq!(parse_agent(ok).unwrap(), vec![("bc:24:11:00:00:01".into(), "192.0.2.20".into())]);
        assert_eq!(parse_agent("No QEMU guest agent configured\n").unwrap_err(), "No QEMU guest agent configured");
        let x = parse_node("@@theia:neigh\n[]\n@@theia:agent 101\nQEMU guest agent is not running\n");
        assert!(x.agent[&101].is_err());
    }
}
