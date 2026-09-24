//! What a machine says about itself: who it is (hostname, network cards and
//! their MACs), how busy it is, and what Docker runs on it. The same script
//! is used for configured hosts, for guests found by discovery, for LXCs
//! entered with `pct exec`, and for the local machine.

use super::{sections, Section};
use crate::model::{is_ipv4, norm_mac};
use serde::Deserialize;

/// Everything read is read-only. CPU use is measured, not estimated from
/// load: /proc/stat is sampled at the start and again at the end, and the
/// Docker reads in between (or a one-second sleep, without Docker) make the
/// interval long enough to mean something.
pub const SCRIPT: &str = r#"
s1=$(head -n1 /proc/stat 2>/dev/null)
echo '@@fleet:now'; date +%s
echo '@@fleet:hostname'; hostname 2>/dev/null || cat /etc/hostname 2>/dev/null
echo '@@fleet:os'; ( . /etc/os-release 2>/dev/null && echo "$PRETTY_NAME" ) || uname -sr
echo '@@fleet:uptime'; cat /proc/uptime 2>/dev/null
echo '@@fleet:nproc'; nproc 2>/dev/null || getconf _NPROCESSORS_ONLN 2>/dev/null
echo '@@fleet:mem'; grep -E '^(MemTotal|MemAvailable):' /proc/meminfo 2>/dev/null
echo '@@fleet:ifaces'
for d in /sys/class/net/*; do
  [ -e "$d" ] || continue
  n=${d##*/}
  printf '%s %s' "$n" "$(cat "$d/address" 2>/dev/null)"
  ip -4 addr show dev "$n" 2>/dev/null | awk '$1 == "inet" {printf " %s", $2}'
  echo
done
D=
if command -v docker >/dev/null 2>&1; then
  if docker version -f '{{.Server.Version}}' >/dev/null 2>&1; then D=docker
  elif sudo -n docker version -f '{{.Server.Version}}' >/dev/null 2>&1; then D='sudo -n docker'
  else echo '@@fleet:docker-denied'; docker version -f '{{.Server.Version}}' 2>&1 | tail -n1
  fi
fi
if [ -n "$D" ]; then
  echo "@@fleet:docker $D"
  echo '@@fleet:ps'; $D ps -a --format '{{json .}}'
  echo '@@fleet:inspect'
  $D ps -aq --no-trunc | xargs -r $D inspect --format '{{json .Id}}|{{json .State}}|{{json .RestartCount}}|{{json .HostConfig.RestartPolicy.Name}}|{{json .HostConfig.NetworkMode}}'
  echo '@@fleet:stats'; $D stats --no-stream --format '{{json .}}'
else
  sleep 1
fi
echo '@@fleet:stat'; echo "$s1"; head -n1 /proc/stat 2>/dev/null
"#;

#[derive(Debug, Clone, PartialEq)]
pub struct Iface {
    pub name: String,
    pub mac: Option<String>,
    pub ips: Vec<String>,
}

impl Iface {
    /// Bridges and veths that exist only to wire up containers carry no
    /// address anyone would use to reach the machine.
    pub fn is_virtual(&self) -> bool {
        const PREFIXES: [&str; 17] = [
            "lo", "docker", "br-", "veth", "virbr", "cni", "flannel", "cali", "kube-", "vxlan", "weave", "podman",
            "lxcbr", "tap", "fwbr", "fwpr", "fwln",
        ];
        PREFIXES.iter().any(|p| self.name.starts_with(p))
    }
}

#[derive(Debug, Clone, Default)]
pub struct Container {
    pub name: String,
    pub image: String,
    pub state: String,
    /// Docker's own summary: `Up 3 hours (healthy)`, `Exited (0) 2 days ago`.
    pub status: String,
    pub ports: Vec<u16>,
    /// Set when every published port is bound to one specific address.
    pub port_host: Option<String>,
    pub started: Option<i64>,
    pub restarts: Option<u32>,
    pub exit_code: Option<i32>,
    pub oom_killed: bool,
    pub health: Option<String>,
    pub restart_policy: Option<String>,
    pub network_mode: Option<String>,
    pub compose_project: Option<String>,
    pub compose_dir: Option<String>,
    /// Fraction of the host's cores, from `docker stats`.
    pub cpu: Option<f64>,
    pub mem: Option<u64>,
    pub mem_limit: Option<u64>,
}

#[derive(Debug, Clone, Default)]
pub enum Docker {
    #[default]
    Absent,
    /// Installed, but this user may not talk to it (and has no passwordless sudo).
    Denied(String),
    Present {
        cmd: String,
        containers: Vec<Container>,
    },
}

#[derive(Debug, Clone, Default)]
pub struct Report {
    pub now: Option<i64>,
    pub hostname: Option<String>,
    pub os: Option<String>,
    pub uptime: Option<u64>,
    pub cores: Option<u32>,
    pub mem_total: Option<u64>,
    pub mem_avail: Option<u64>,
    pub ifaces: Vec<Iface>,
    pub cpu: Option<f64>,
    pub docker: Docker,
}

impl Report {
    pub fn macs(&self) -> Vec<String> {
        self.ifaces.iter().filter_map(|i| i.mac.clone()).collect()
    }

    /// Addresses worth showing, with the interface each is on.
    pub fn addresses(&self) -> Vec<(String, String)> {
        let real: Vec<&Iface> = self.ifaces.iter().filter(|i| !i.is_virtual()).collect();
        let pick = if real.iter().any(|i| !i.ips.is_empty()) {
            real
        } else {
            self.ifaces.iter().filter(|i| i.name != "lo").collect()
        };
        pick.iter().flat_map(|i| i.ips.iter().map(move |ip| (ip.clone(), i.name.clone()))).collect()
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct PsLine {
    #[serde(rename = "ID")]
    id: String,
    names: String,
    // Older Docker leaves some of these out of `{{json .}}`; a missing field
    // must not make the whole container vanish from the list.
    #[serde(default)]
    image: String,
    #[serde(default)]
    state: String,
    #[serde(default)]
    status: String,
    #[serde(default)]
    ports: String,
    #[serde(default)]
    labels: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct StatsLine {
    #[serde(rename = "ID", default)]
    id: String,
    #[serde(default)]
    name: String,
    #[serde(rename = "CPUPerc", default)]
    cpu_perc: String,
    #[serde(default)]
    mem_usage: String,
}

pub fn parse(out: &str) -> Report {
    let mut r = Report::default();
    let mut stat_lines: Vec<String> = Vec::new();
    let mut docker_cmd: Option<String> = None;
    let mut ps: Vec<PsLine> = Vec::new();
    let mut inspect: Vec<Inspect> = Vec::new();
    let mut stats: Vec<StatsLine> = Vec::new();
    for Section { name, arg, body } in sections(out) {
        let one = body.lines().map(str::trim).find(|l| !l.is_empty()).map(str::to_string);
        match name.as_str() {
            "now" => r.now = one.and_then(|l| l.parse().ok()),
            "hostname" => r.hostname = one,
            "os" => r.os = one,
            "uptime" => r.uptime = one.and_then(|l| l.split_whitespace().next()?.parse::<f64>().ok()).map(|f| f as u64),
            "nproc" => r.cores = one.and_then(|l| l.parse().ok()),
            "mem" => {
                for line in body.lines() {
                    let kb = line.split_whitespace().nth(1).and_then(|v| v.parse::<u64>().ok()).map(|v| v * 1024);
                    if line.starts_with("MemTotal:") {
                        r.mem_total = kb;
                    } else if line.starts_with("MemAvailable:") {
                        r.mem_avail = kb;
                    }
                }
            }
            "ifaces" => {
                for line in body.lines() {
                    let mut w = line.split_whitespace();
                    let Some(n) = w.next() else { continue };
                    let rest: Vec<&str> = w.collect();
                    let mac = rest.first().and_then(|m| norm_mac(m));
                    let ips = rest
                        .iter()
                        .filter_map(|t| t.split('/').next())
                        .filter(|ip| is_ipv4(ip) && !ip.starts_with("127."))
                        .map(str::to_string)
                        .collect();
                    r.ifaces.push(Iface { name: n.to_string(), mac, ips });
                }
            }
            "docker-denied" => {
                r.docker = Docker::Denied(one.unwrap_or_else(|| "permission denied".into()));
            }
            "docker" => docker_cmd = Some(arg.clone()),
            "ps" => ps = body.lines().filter_map(|l| serde_json::from_str(l.trim()).ok()).collect(),
            "inspect" => inspect = body.lines().filter_map(parse_inspect).collect(),
            "stats" => stats = body.lines().filter_map(|l| serde_json::from_str(l.trim()).ok()).collect(),
            "stat" => stat_lines = body.lines().map(str::to_string).filter(|l| l.starts_with("cpu")).collect(),
            _ => {}
        }
    }
    if stat_lines.len() == 2 {
        r.cpu = cpu_between(&stat_lines[0], &stat_lines[1]);
    }
    if let Some(cmd) = docker_cmd {
        let containers = ps.into_iter().map(|p| container(p, &inspect, &stats, r.cores, r.mem_total)).collect();
        r.docker = Docker::Present { cmd, containers };
    }
    r
}

#[derive(Deserialize, Default)]
#[serde(rename_all = "PascalCase", default)]
struct DockerState {
    status: String,
    started_at: String,
    exit_code: i32,
    #[serde(rename = "OOMKilled")]
    oom_killed: bool,
    health: Option<DockerHealth>,
}

#[derive(Deserialize, Default)]
#[serde(rename_all = "PascalCase", default)]
struct DockerHealth {
    status: String,
}

struct Inspect {
    id: String,
    state: DockerState,
    restarts: u32,
    policy: String,
    network: String,
}

/// `"<id>"|<state json>|<restarts>|"<policy>"|"<network>"`. The state is
/// JSON rather than a list of template fields because `{{.State.Health}}`
/// is an error on current Docker for containers without a healthcheck, and
/// that error drops the whole line. It may itself contain `|` (in health
/// check output), so the fixed fields are taken from either end.
fn parse_inspect(line: &str) -> Option<Inspect> {
    let (id, rest) = line.trim().split_once('|')?;
    let mut tail = rest.rsplitn(4, '|');
    let network = tail.next()?;
    let policy = tail.next()?;
    let restarts = tail.next()?;
    let state = tail.next()?;
    let s = |j: &str| serde_json::from_str::<String>(j).unwrap_or_default();
    Some(Inspect {
        id: s(id),
        state: serde_json::from_str(state).ok()?,
        restarts: restarts.trim().parse().unwrap_or(0),
        policy: s(policy),
        network: s(network),
    })
}

/// Busy fraction between two `cpu ...` lines of /proc/stat.
pub fn cpu_between(a: &str, b: &str) -> Option<f64> {
    let nums = |l: &str| -> Vec<u64> { l.split_whitespace().skip(1).filter_map(|v| v.parse().ok()).collect() };
    let (x, y) = (nums(a), nums(b));
    if x.len() < 4 || x.len() != y.len() {
        return None;
    }
    // Guest time is already counted in user and nice; the kernel reports it
    // twice, so the columns after steal are left out of the total.
    let n = x.len().min(8);
    let total: u64 = (0..n).map(|i| y[i].saturating_sub(x[i])).sum();
    let idle = y[3].saturating_sub(x[3]) + if n > 4 { y[4].saturating_sub(x[4]) } else { 0 };
    if total == 0 {
        return None;
    }
    Some((total - idle) as f64 / total as f64)
}

fn container(
    p: PsLine,
    inspect: &[Inspect],
    stats: &[StatsLine],
    cores: Option<u32>,
    mem_total: Option<u64>,
) -> Container {
    let mut c = Container {
        name: p.names.split(',').next().unwrap_or(&p.names).to_string(),
        image: p.image,
        state: p.state,
        status: p.status,
        ..Container::default()
    };
    let (ports, host) = parse_ports(&p.ports);
    c.ports = ports;
    c.port_host = host;
    for kv in p.labels.split(',') {
        if let Some((k, v)) = kv.split_once('=') {
            match k {
                "com.docker.compose.project" => c.compose_project = Some(v.to_string()),
                "com.docker.compose.project.working_dir" => c.compose_dir = Some(v.to_string()),
                _ => {}
            }
        }
    }
    if let Some(f) = inspect.iter().find(|f| !p.id.is_empty() && f.id.starts_with(&p.id)) {
        if !f.state.status.is_empty() {
            c.state = f.state.status.clone();
        }
        c.started = parse_time(&f.state.started_at);
        c.restarts = Some(f.restarts);
        c.exit_code = Some(f.state.exit_code);
        c.oom_killed = f.state.oom_killed;
        c.health = f.state.health.as_ref().map(|h| h.status.clone()).filter(|s| !s.is_empty());
        c.restart_policy = Some(f.policy.clone()).filter(|s| !s.is_empty());
        c.network_mode = Some(f.network.clone()).filter(|s| !s.is_empty());
    }
    if let Some(s) = stats.iter().find(|s| (!s.id.is_empty() && p.id.starts_with(&s.id)) || s.name == c.name) {
        if let (Some(pct), Some(n)) = (s.cpu_perc.trim_end_matches('%').parse::<f64>().ok(), cores) {
            if n > 0 {
                c.cpu = Some(pct / 100.0 / n as f64);
            }
        }
        let mut parts = s.mem_usage.split('/');
        c.mem = parts.next().and_then(parse_size);
        // Without a limit Docker reports the host's memory as the limit;
        // that is not a limit, so it is not shown as one.
        c.mem_limit =
            parts.next().and_then(parse_size).filter(|lim| mem_total.is_none_or(|t| (*lim as f64) < t as f64 * 0.98));
    }
    c
}

/// Docker's timestamps: `2026-01-02T03:04:05.123456789Z`. A container that
/// never started reports the zero time, which is not a start.
fn parse_time(s: &str) -> Option<i64> {
    let t = chrono::DateTime::parse_from_rfc3339(s).ok()?.timestamp();
    (t > 0).then_some(t)
}

/// Published TCP ports from `docker ps`: `0.0.0.0:80->80/tcp, [::]:80->80/tcp,
/// 192.0.2.5:8080->8080/tcp, 9000/tcp`. Only `->` entries are published;
/// a bare `9000/tcp` is merely exposed and can't be reached from outside.
pub fn parse_ports(s: &str) -> (Vec<u16>, Option<String>) {
    let mut ports = Vec::new();
    let mut hosts: Vec<Option<String>> = Vec::new();
    for entry in s.split(',').map(str::trim) {
        let Some((host, target)) = entry.split_once("->") else { continue };
        if !target.ends_with("/tcp") {
            continue;
        }
        let (addr, port) = match host.rsplit_once(':') {
            Some((a, p)) => (a.trim_matches(|c| c == '[' || c == ']'), p),
            None => ("", host),
        };
        let Some(port) = port.split('-').next().and_then(|p| p.parse::<u16>().ok()) else { continue };
        // Bound to loopback, it can only be reached from the machine itself,
        // so it is no address to open from here.
        if addr.starts_with("127.") || addr == "::1" {
            continue;
        }
        if !ports.contains(&port) {
            ports.push(port);
        }
        let specific = !addr.is_empty() && addr != "0.0.0.0" && addr != "::";
        hosts.push(specific.then(|| addr.to_string()));
    }
    ports.sort_unstable();
    // Only claim a specific address if every binding agrees on it.
    let host = match hosts.first() {
        Some(Some(h)) if hosts.iter().all(|x| x.as_deref() == Some(h.as_str())) => Some(h.clone()),
        _ => None,
    };
    (ports, host)
}

/// `96.04MiB`, `1.5GB`, `0B`, `4.21kB`.
pub fn parse_size(s: &str) -> Option<u64> {
    let s = s.trim();
    let split = s.find(|c: char| !(c.is_ascii_digit() || c == '.'))?;
    let (num, unit) = s.split_at(split);
    let n: f64 = num.parse().ok()?;
    let mul: f64 = match unit.trim() {
        "B" => 1.0,
        "kB" | "KB" => 1e3,
        "KiB" => 1024.0,
        "MB" => 1e6,
        "MiB" => 1024.0 * 1024.0,
        "GB" => 1e9,
        "GiB" => 1024.0 * 1024.0 * 1024.0,
        "TB" => 1e12,
        "TiB" => 1024f64.powi(4),
        _ => return None,
    };
    Some((n * mul) as u64)
}

#[cfg(test)]
mod tests {
    use super::*;

    const OUT: &str = r#"@@fleet:now
1700000000
@@fleet:hostname
box
@@fleet:os
Debian GNU/Linux 13 (trixie)
@@fleet:uptime
86400.50 1000.00
@@fleet:nproc
4
@@fleet:mem
MemTotal:        8000000 kB
MemAvailable:    6000000 kB
@@fleet:ifaces
docker0 02:42:ac:11:00:01 172.17.0.1/16
eth0 bc:24:11:00:00:09 192.0.2.40/24
lo 00:00:00:00:00:00 127.0.0.1/8
veth1a2b 7e:00:00:00:00:01
@@fleet:docker sudo -n docker
@@fleet:ps
{"ID":"aaaaaaaaaaaa","Names":"web","Image":"nginx:1","State":"running","Status":"Up 2 hours (healthy)","Ports":"0.0.0.0:8080->80/tcp, [::]:8080->80/tcp","Labels":"com.docker.compose.project=site,com.docker.compose.project.working_dir=/srv/site"}
{"ID":"bbbbbbbbbbbb","Names":"job","Image":"busybox","State":"exited","Status":"Exited (1) 3 days ago","Ports":"","Labels":""}
@@fleet:inspect
"aaaaaaaaaaaa0000"|{"Status":"running","Running":true,"OOMKilled":false,"ExitCode":0,"StartedAt":"2023-11-14T20:13:20.123456789Z","Health":{"Status":"healthy","FailingStreak":0,"Log":[{"Output":"a|b"}]}}|2|"unless-stopped"|"bridge"
"bbbbbbbbbbbb0000"|{"Status":"exited","Running":false,"OOMKilled":true,"ExitCode":1,"StartedAt":"2023-11-11T00:00:00.5Z"}|0|"no"|"default"
@@fleet:stats
{"ID":"aaaaaaaaaaaa","Name":"web","CPUPerc":"50.00%","MemUsage":"100MiB / 7.629GiB"}
@@fleet:stat
cpu  100 0 100 800 0 0 0 0 0 0
cpu  150 0 150 900 0 0 0 0 0 0
"#;

    #[test]
    fn full_report() {
        let r = parse(OUT);
        assert_eq!(r.now, Some(1700000000));
        assert_eq!(r.hostname.as_deref(), Some("box"));
        assert_eq!(r.uptime, Some(86400));
        assert_eq!(r.cores, Some(4));
        assert_eq!(r.mem_total, Some(8_000_000 * 1024));
        assert_eq!(r.macs(), vec!["02:42:ac:11:00:01", "bc:24:11:00:00:09", "7e:00:00:00:00:01"]);
        assert_eq!(r.addresses(), vec![("192.0.2.40".to_string(), "eth0".to_string())]);
        // (50 + 50) busy of (50 + 50 + 100) total
        assert!((r.cpu.unwrap() - 0.5).abs() < 1e-9);
        let Docker::Present { cmd, containers } = &r.docker else { panic!("docker") };
        assert_eq!(cmd, "sudo -n docker");
        let web = &containers[0];
        assert_eq!(web.ports, vec![8080]);
        assert_eq!(web.port_host, None);
        assert_eq!(web.compose_project.as_deref(), Some("site"));
        assert_eq!(web.started, Some(1699992800));
        assert_eq!(web.restarts, Some(2));
        assert_eq!(web.health.as_deref(), Some("healthy"));
        assert!((web.cpu.unwrap() - 0.125).abs() < 1e-9);
        assert_eq!(web.mem, Some(100 * 1024 * 1024));
        assert_eq!(web.mem_limit, None, "a host-sized limit is not a limit");
        let job = &containers[1];
        assert_eq!(job.exit_code, Some(1));
        assert!(job.oom_killed);
        assert_eq!(job.started, Some(1699660800));
        assert_eq!(job.cpu, None);
    }

    #[test]
    fn docker_denied_and_absent() {
        let r = parse("@@fleet:docker-denied\npermission denied while trying to connect\n");
        assert!(matches!(r.docker, Docker::Denied(ref m) if m.starts_with("permission denied")));
        assert!(matches!(parse("@@fleet:hostname\nx\n").docker, Docker::Absent));
    }

    #[test]
    fn ports() {
        assert_eq!(parse_ports(""), (vec![], None));
        assert_eq!(parse_ports("9000/tcp"), (vec![], None));
        assert_eq!(parse_ports("192.0.2.5:8888->8080/tcp"), (vec![8888], Some("192.0.2.5".into())));
        assert_eq!(parse_ports("0.0.0.0:53->53/udp, 0.0.0.0:53->53/tcp, 127.0.0.1:81->80/tcp"), (vec![53], None));
        assert_eq!(parse_ports("127.0.0.1:81->80/tcp"), (vec![], None));
        assert_eq!(parse_ports("[2001:db8::5]:8080->80/tcp"), (vec![8080], Some("2001:db8::5".into())));
        assert_eq!(parse_ports("0.0.0.0:6881-6883->6881-6883/tcp"), (vec![6881], None));
    }

    #[test]
    fn sizes() {
        assert_eq!(parse_size("0B"), Some(0));
        assert_eq!(parse_size("4.5kB"), Some(4500));
        assert_eq!(parse_size("2GiB"), Some(2 * 1024 * 1024 * 1024));
        assert_eq!(parse_size("junk"), None);
    }
}
