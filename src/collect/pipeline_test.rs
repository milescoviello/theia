//! The whole refresh, end to end, against a fake `ssh` that answers from
//! fixtures. This is where the promises in `collect`'s module comment are
//! held to: identity by MAC only, a skipped guest never touched, and a
//! failed read shown as last seen rather than dropped or passed off as live.

use super::*;
use crate::config::{Config, Discover, Proxmox, Skip};
use std::path::{Path, PathBuf};

const MAIN: &str = r#"@@fleet:resources
[{"id":"node/alpha","type":"node","node":"alpha","status":"online","cpu":0.25,"maxcpu":8,"mem":4000000000,"maxmem":16000000000,"uptime":86400},
 {"id":"node/beta","type":"node","node":"beta","status":"offline"},
 {"id":"qemu/101","type":"qemu","node":"alpha","name":"web","status":"running","vmid":101,"cpu":0.5,"maxcpu":2,"mem":1073741824,"maxmem":2147483648,"uptime":3600},
 {"id":"lxc/102","type":"lxc","node":"alpha","name":"dns","status":"running","vmid":102,"cpu":0.01,"maxcpu":1,"mem":100000000,"maxmem":536870912,"uptime":7200},
 {"id":"qemu/103","type":"qemu","node":"alpha","name":"trap","status":"running","vmid":103,"cpu":0.01,"maxcpu":1,"mem":1,"maxmem":2,"uptime":5},
 {"id":"qemu/104","type":"qemu","node":"alpha","name":"moved","status":"running","vmid":104,"cpu":0.01,"maxcpu":1,"mem":1,"maxmem":2,"uptime":5},
 {"id":"qemu/105","type":"qemu","node":"beta","name":"island","status":"unknown","vmid":105}]
@@fleet:status
[{"type":"cluster","name":"lab"},{"type":"node","name":"alpha","ip":"192.0.2.10","online":1,"local":1},{"type":"node","name":"beta","ip":"192.0.2.11","online":0}]
@@fleet:conf /etc/pve/nodes/alpha/qemu-server/101.conf
net0: virtio=BC:24:11:00:00:01,bridge=vmbr0
@@fleet:conf /etc/pve/nodes/alpha/lxc/102.conf
hostname: dns
net0: name=eth0,bridge=vmbr0,hwaddr=BC:24:11:00:00:02,ip=192.0.2.53/24,type=veth
@@fleet:conf /etc/pve/nodes/alpha/qemu-server/103.conf
agent: 1
net0: virtio=BC:24:11:00:00:03,bridge=vmbr0
@@fleet:conf /etc/pve/nodes/alpha/qemu-server/104.conf
agent: 1
net0: virtio=BC:24:11:00:00:04,bridge=vmbr0
"#;

const NODE: &str = r#"@@fleet:neigh
[{"dst":"192.0.2.44","lladdr":"bc:24:11:00:00:04","state":["REACHABLE"]},
 {"dst":"192.0.2.33","lladdr":"bc:24:11:00:00:03","state":["REACHABLE"]}]
@@fleet:agent 104
No QEMU guest agent configured
"#;

fn report(host: &str, mac: &str, ip: &str, docker: &str) -> String {
    format!(
        "@@fleet:now\n1700000000\n@@fleet:hostname\n{host}\n@@fleet:uptime\n100.0 1.0\n@@fleet:nproc\n2\n\
         @@fleet:ifaces\nlo 00:00:00:00:00:00 127.0.0.1/8\neth0 {mac} {ip}/24\n{docker}\
         @@fleet:stat\ncpu 1 0 1 8 0 0 0 0\ncpu 2 0 2 16 0 0 0 0\n"
    )
}

const DOCKER: &str = "@@fleet:docker docker\n@@fleet:ps\n\
    {\"ID\":\"aaaaaaaaaaaa\",\"Names\":\"app\",\"Image\":\"app:1\",\"State\":\"running\",\"Status\":\"Up 1 hour\",\"Ports\":\"0.0.0.0:8080->80/tcp\",\"Labels\":\"\"}\n\
    @@fleet:inspect\n\"aaaaaaaaaaaa00\"|{\"Status\":\"running\",\"StartedAt\":\"2023-11-14T21:13:20Z\",\"ExitCode\":0}|0|\"always\"|\"bridge\"\n";

/// A stand-in for ssh: finds the target and the remote command in its
/// arguments, logs the call, and answers with `<dir>/<target>[.<what>]`, or
/// fails the way ssh does when that file doesn't exist.
fn fake_ssh(dir: &Path) {
    let script = format!(
        r#"#!/bin/sh
dir='{dir}'
target=; cmd=
while [ $# -gt 0 ]; do
  case "$1" in
    -o) shift ;;
    -T|-t) ;;
    --) shift; cmd="$*"; break ;;
    *) [ -z "$target" ] && target="$1" ;;
  esac
  shift
done
input=$(cat)
echo "$target | $cmd | $(printf '%s' "$input" | grep -o 'agent [0-9]*' | tr '\n' ' ')" >> "$dir/calls.log"
case "$cmd" in
  pct\ exec*) what=".pct$(echo "$cmd" | awk '{{print $3}}')" ;;
  *) case "$input" in
       *pvesh*) what=.main ;;
       *@@fleet:neigh*) what=.node ;;
       *) what= ;;
     esac ;;
esac
f="$dir/$target$what"
if [ -f "$f" ]; then cat "$f"; exit 0; fi
echo "ssh: connect to host $target port 22: No route to host" >&2
exit 255
"#,
        dir = dir.display()
    );
    let p = dir.join("ssh");
    std::fs::write(&p, script).unwrap();
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).unwrap();
}

fn temp_dir() -> PathBuf {
    let d = std::env::temp_dir().join(format!("fleet-pipeline-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

fn find<'a>(s: &'a Snapshot, id: &str) -> &'a Item {
    s.items
        .iter()
        .find(|i| i.id == id)
        .unwrap_or_else(|| panic!("no item {id}; have {:?}", s.items.iter().map(|i| &i.id).collect::<Vec<_>>()))
}

#[test]
fn pipeline() {
    let dir = temp_dir();
    fake_ssh(&dir);
    std::env::set_var("PATH", format!("{}:{}", dir.display(), std::env::var("PATH").unwrap_or_default()));
    std::env::set_var("XDG_CACHE_HOME", dir.join("cache"));
    let w = |name: &str, body: &str| std::fs::write(dir.join(name), body).unwrap();
    w("root@192.0.2.10.main", MAIN);
    w("root@192.0.2.10.node", NODE);
    // The configured host is really VM 101: same MAC as its config.
    w("me@192.0.2.20", &report("web", "bc:24:11:00:00:01", "192.0.2.20", DOCKER));
    // LXC 102, entered from its node.
    w("root@192.0.2.10.pct102", &report("dns", "bc:24:11:00:00:02", "192.0.2.53", ""));
    // ARP says VM 104's MAC is at .44, but the machine answering there is
    // something else entirely.
    w("me@192.0.2.44", &report("impostor", "de:ad:be:ef:00:01", "192.0.2.44", ""));

    let cfg = Config {
        hosts: vec!["me@192.0.2.20".into()],
        proxmox: vec![Proxmox { nodes: vec!["root@192.0.2.10".into()] }],
        discover: Discover {
            enabled: true,
            users: vec!["me".into(), "root".into()],
            skip: vec![Skip::Name("trap".into())],
            local: false,
            retry_hours: 6,
        },
        ..Config::default()
    };
    let mut disc = Discovery::default();

    // ---- round one: everything answers --------------------------------
    let one = collect(&cfg, &mut disc, None, false).snapshot;

    let web = find(&one, "pve:lab:101");
    assert_eq!(web.parent.as_deref(), Some("pve:lab:node:alpha"));
    assert_eq!(web.addrs[0].ip, "192.0.2.20");
    assert_eq!(web.addrs[0].via, "guest eth0");
    assert!(
        matches!(&web.access, Access::Machine { via: Via::Ssh { target }, verified: true } if target == "me@192.0.2.20")
    );
    let app = find(&one, "pve:lab:101/app");
    assert_eq!(app.parent.as_deref(), Some("pve:lab:101"), "the container sits in the VM its host turned out to be");
    assert_eq!(app.uptime, Some(3600));
    assert!(!one.items.iter().any(|i| i.id == "host:me@192.0.2.20"), "and the host is not also shown on its own");

    let dns = find(&one, "pve:lab:102");
    assert!(dns.detail.iter().any(|(k, v)| k == "read" && v.contains("pct exec")));
    assert_eq!(dns.addrs[0].via, "guest eth0");

    let moved = find(&one, "pve:lab:104");
    assert!(
        moved.detail.iter().any(|(k, v)| k == "inside" && v.contains("192.0.2.44 is a different machine")),
        "an address whose machine has other MACs is rejected: {:?}",
        moved.detail
    );
    assert!(disc.guests["lab/104"].target.is_none());

    let trap = find(&one, "pve:lab:103");
    assert!(trap.detail.iter().any(|(_, v)| v.contains("discover.skip")));
    // Its node knows its address from ARP, but the browser must not be able
    // to use it: no shell, no logs, and no automatic peek.
    assert!(trap.skipped);
    assert_eq!(trap.access, Access::None);
    assert!(crate::actions::shell(trap).is_none());
    assert!(crate::actions::logs(trap).is_none());
    assert!(crate::actions::peek(trap).is_none());
    // An address nobody has confirmed is no place for an automatic read.
    assert!(matches!(moved.access, Access::Machine { verified: false, .. }), "{:?}", moved.access);
    assert!(crate::actions::peek(moved).is_none());
    let island = find(&one, "pve:lab:105");
    assert_eq!(island.state, State::Unknown, "a guest on an offline node is not known to be anything");

    let calls = std::fs::read_to_string(dir.join("calls.log")).unwrap();
    assert!(!calls.contains("agent 103"), "no agent query for a skipped guest:\n{calls}");
    assert!(!calls.contains("pct exec 103"));
    assert!(!calls.contains("192.0.2.33"), "no login attempt at a skipped guest's address:\n{calls}");
    assert!(calls.contains("agent 104"));
    assert!(!calls.contains("root@192.0.2.44"), "one sshd answering with other MACs ends the probe of that address");

    // ---- round two: the configured host stops answering ---------------
    std::fs::remove_file(dir.join("me@192.0.2.20")).unwrap();
    std::thread::sleep(std::time::Duration::from_millis(1100));
    let two = collect(&cfg, &mut disc, Some(&one), false).snapshot;
    let app = find(&two, "pve:lab:101/app");
    assert!(two.is_stale(app), "kept, but marked as last seen");
    assert_eq!(app.seen, one.taken);
    let web = find(&two, "pve:lab:101");
    assert!(!two.is_stale(web), "the VM itself was read from Proxmox just now");
    assert!(
        web.detail.iter().any(|(k, v)| k == "inside" && v.contains("could not read me@192.0.2.20")),
        "{:?}",
        web.detail
    );
    assert!(!two.items.iter().any(|i| i.id == "host:me@192.0.2.20"), "a host known to be a guest fails as that guest");

    // ---- round three: Proxmox itself is gone --------------------------
    std::fs::remove_file(dir.join("root@192.0.2.10.main")).unwrap();
    std::thread::sleep(std::time::Duration::from_millis(1100));
    let three = collect(&cfg, &mut disc, Some(&two), false).snapshot;
    assert!(three.notes.iter().any(|n| n.starts_with("Proxmox: no node answered")));
    let web = find(&three, "pve:lab:101");
    assert!(three.is_stale(web));
    assert!(three.is_stale(find(&three, "pve:lab:node:alpha")));

    let _ = std::fs::remove_dir_all(&dir);
}
