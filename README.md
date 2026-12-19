<p align="center">
  <img src="docs/logo/eye.svg" width="180" alt="theia: an eye made of a sunrise and its reflection">
</p>

# theia

A terminal browser for a homelab. Every Proxmox node, VM and container,
every Docker container inside them, and any other machine reachable over ssh,
in one live list: each thing nested under the thing it runs on, with a
shell, its logs or its web UI one key away.

```
 ◓ theia  6/6 machines up   17/32 guests up   53/75 containers up       read 4s ago
  NAME                          KIND   CPU      MEMORY    UP  ADDRESS
● ▾ pve1                        node    3%    44G/62G    34d  192.0.2.10
●   ▾ 109 docker-host           vm      1%   5.7G/8.0G   18d  192.0.2.195
●       immich_server           ctr    <1%        434M   18d  :2283
●       minecraft               ctr    <1%        613M    1d  ↻7 :25565
·       old-backup-job          ctr                               
●     126 dns                   lxc    <1%    37M/1.0G   34d  192.0.2.53
```

Nothing is installed on the machines it reads. It uses the local `ssh`, so
the usual keys, agent and `~/.ssh/config` all apply, and it only runs
read-only commands (listed [below](#what-runs-on-the-machines)).

## Install

```sh
curl -fsSL https://raw.githubusercontent.com/milescoviello/theia/main/install.sh | bash
```

That fetches a prebuilt static binary for Linux (x86_64, aarch64) or macOS,
checks its checksum, and installs it to `~/.local/bin`, along with `th` as
a short name for it (unless a `th` already exists). From a clone,
`./install.sh --build` builds it with cargo instead.

## Getting started

```sh
theia --write-config        # a commented config, at ~/.config/theia/config.toml
$EDITOR ~/.config/theia/config.toml
theia --check               # read everything once and say what worked
theia                       # the browser
```

With no config at all, theia shows the machine it runs on and its Docker
containers. For a Proxmox cluster, **one node is enough**:

```toml
[[proxmox]]
nodes = ["root@pve1.lan"]
```

From that one node theia finds every other node, every VM and LXC, and
then looks inside the running guests for Docker. Machines outside Proxmox
go in `hosts`:

```toml
hosts = ["me@nas.lan", "me@192.0.2.20"]
```

`theia --check` is the setup tool. It reads everything once and prints one
line per machine: what answered, how long it took, and for every running
guest it could not look inside, exactly why (no address known, which users
were refused, which address turned out to be a different machine).

## How it knows what is what

The part that has to be right is **which machine is which**. A container
is only useful in the list if it sits under the VM it really runs in.

theia settles identity by **MAC address and nothing weaker**. Proxmox
writes the MAC of every guest's network card into its config. When theia
logs into a machine, the machine lists the MACs it actually has. Only when
the two overlap is that machine taken to be that guest.

A matching hostname is never enough, and neither is an address. Addresses
move: the DHCP lease a guest had yesterday may belong to something else
today, and a node's ARP table can remember an address long after it
changed hands. If theia logs in at an address and finds a machine with
other MACs, it says so ("192.0.2.44 is a different machine") and does not
use it.

Every address in the details pane says where it came from:

| source | meaning |
|---|---|
| `guest eth0` | the machine itself reported it, on that interface |
| `guest agent` | the QEMU guest agent reported it for this VM's MAC |
| `static config` | written in the LXC's Proxmox config |
| `arp on pve2` | pve2's ARP table maps this VM's MAC to it |
| `arp on pve2, stale` | the same, but not confirmed recently |
| `answers ARP (…)` | an extra address the VM answers for, but doesn't hold itself (a load balancer VIP, typically) |

**Nothing stale is shown as live.** If a machine can't be read on a
refresh, what it showed last time is kept but marked `?` with the time it
was last seen, rather than disappearing (which would look like it had been
deleted) or keeping its old state (which would look current).

## Discovery

For each running guest, theia needs a way in:

- **LXC containers** are read from their node with `pct exec`. Nothing
  inside the container is needed, not even ssh.
- **VMs** are entered over ssh. theia takes the addresses Proxmox knows for
  the VM's MAC (guest agent first, then ARP), and tries each user in
  `discover.users` once (by default the local login name, then `root`). The one
  that works is remembered, so after the first run each guest costs one
  ssh round trip per refresh. A guest nobody could enter is left alone for
  `retry_hours` (6 by default), or until `R` is pressed.
- **Docker** is found inside whatever theia can enter. If the user can't
  reach the Docker socket but has passwordless sudo, `sudo -n docker` is
  used. Otherwise the guest says Docker is installed but not readable.

A machine listed in `hosts` that turns out to be a Proxmox guest is shown
as that guest, and is read the way it was configured rather than probed.

### Guests to leave alone

`discover.skip` takes names or VMIDs. A skipped guest gets no ssh
attempt, no `pct exec`, and no guest agent query. Put anything there that
would treat a login attempt as an event: a honeypot, a machine with an
aggressive fail2ban, anything off limits.

```toml
[discover]
skip = ["honeypot", 200]
```

## The browser

| key | |
|---|---|
| `enter` | a shell on it, or inside the container |
| `l` | follow its logs (the container's, or the machine's journal); `ctrl-c` comes back |
| `o` | open its web UI |
| `/` | search: every word must appear in the name, image, address, status, VMID or parent |
| `!` | only what is down, degraded or unconfirmed |
| `.` | hide stopped guests and containers |
| `space` `←` `→` | fold and unfold; `c` folds everything that has containers |
| `s` | sort by name, CPU or memory |
| `p` | details pane (full screen on a small terminal) |
| `r` / `R` | refresh now / also retry guests discovery couldn't enter |
| `M` | mouse on or off |
| `?` | help |
| `q` | quit |

Clicking a row selects it; clicking it again opens a shell.

The details pane shows the exact command each key will run, so nothing
happens that couldn't have been typed by hand.

| | |
|---|---|
| `●` | up |
| `◐` | degraded: unhealthy, health check still starting, paused |
| `○` | down: not answering, crash-looping, killed for memory |
| `·` | stopped on purpose |
| `?` | unconfirmed: not read this round (shown as last seen), or its node is offline so its state isn't known |

A container that exited is `·` whatever its exit code, because `docker
stop` itself often ends in 137 or 143; the code is in the details. A
container the kernel killed for memory is `○`.

## What runs on the machines

All of it is read-only.

On a **Proxmox node**: `pvesh get /cluster/resources` and
`/cluster/status`, the first section of each guest's config under
`/etc/pve/nodes` (network cards, agent flag, hostname), `ip neigh`, and
`qm agent <vmid> network-get-interfaces` for running VMs with the agent
enabled (capped at 3 seconds each).

On a **machine** theia enters: `hostname`, `/etc/os-release`,
`/proc/uptime`, `/proc/meminfo`, `/proc/stat` (twice, to measure CPU),
`nproc`, the interfaces under `/sys/class/net` and their addresses. If
Docker is there: `docker ps -a`, `docker stats --no-stream`, and `docker
inspect` for each container's state object (which includes its last few
health-check outputs), restart count, restart policy and network mode.
**Not** its environment or config, so container secrets never cross the
wire.

On **this machine**, also `ip neigh`: its ARP table is one more witness
for which address a VM's MAC currently has.

The preview pane additionally runs `docker logs --tail 40` or
`journalctl -n 40 -p warning` for the item under the cursor.

## Files

| | |
|---|---|
| `~/.config/theia/config.toml` | the config (`--write-config` makes one) |
| `~/.cache/theia/snapshot.json` | the last snapshot, so the browser opens instantly |
| `~/.cache/theia/discovery.json` | the way into each guest, and why not, where nothing worked |
| `~/.cache/theia/state.json` | which branches are folded |
| `~/.cache/theia/ctl/` | ssh connection sockets (`ControlMaster`), kept 5 minutes |

## Other ways to run it

```
theia --check         read everything once, one line per machine, and why
theia --list          read everything, print it as a tree of TSV lines
theia --json          read everything, print the snapshot as JSON
theia --cached        with --list/--json: the last snapshot, without reading
theia --rediscover    retry guests discovery couldn't enter
theia --no-splash     open the browser without the sunrise
```

## Limits

- Guests and hosts are expected to run Linux. A macOS host shows as
  reachable with its hostname, but without CPU or memory figures.
- Docker only; Podman and Kubernetes are not read yet.
- Proxmox is the only hypervisor it understands. Anything else can still
  be listed in `hosts`.

## The mark

Theia was the Titaness of sight, and of the shining light that lets eyes
see; she is Mnemosyne's sister. The mark is an eye made of a sunrise and
its reflection. Above the horizon is lit and seen directly. Below it is
only a reflection, known secondhand, so it is broken, which is the same
line the browser draws between what it read just now and what it last
saw. The iris is a ring around a core: a thing running inside a thing.

The browser opens with the eye rising, drawn from the same geometry as
[`docs/logo/eye.svg`](docs/logo/eye.svg) onto half-block cells. Any key
skips it; `--no-splash` or `THEIA_NO_SPLASH=1` turns it off. The colours
carry the same meaning throughout: gold is lit (up), rose is the horizon
(down), and teal is the reflection (`◌`, not confirmed on this read).

## License

MIT

More projects: [milescoviello.com](https://milescoviello.com)
