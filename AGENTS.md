# AGENTS.md

**Reread this file often and never drop a rule from it.** This repository is public: write everything (code,
comments, docs, commits, issues, PRs) as neutral project text for any reader. No personal names, private hosts or
IPs (examples use 192.0.2.0/24 and `.lan` names), tokens, local setup details, or "you" addressed to a maintainer.

theia is a terminal browser for a homelab: Proxmox nodes, guests and their Docker containers. See
[README.md](README.md).

## Check before every push

`./check.sh` (rustfmt, clippy `-D warnings`, tests) must pass. CI runs the same on Linux and macOS.

## Rules

- Read-only, always. Every command run on a remote machine is listed in the README's "What runs on the machines";
  adding one means adding it there in the same commit. Never read container environments or configs.
- Identity by MAC address only. A hostname or an address alone never makes a machine a guest.
- Nothing stale is shown as live: a failed read keeps the last state marked `?` with when it was seen.
- Skipped guests get no ssh, no `pct exec` and no agent query.
- Nothing is installed on the machines it reads; it uses the local `ssh` and its config.
- Tests run against a fake ssh; never test against a real cluster.

## Code

- Every function does what it says or returns a clear error. No fake success, no silent fallback.
- Short functions and files, clear names, comments only where useful. No dead code. No TODOs: open an issue.
- Every fixed bug gets a regression test.

## GitHub workflow

- An issue for every task and bug. One branch per topic, one PR per branch with `Fixes #N`.
- Label every issue and PR (type, area, priority p0-p2) and put it in a milestone.
- Conventional Commits for commits and PR titles. PR body: What, Tested, checklist.
- Merge your own PR once CI passes and the diff review is clean.
- Docs change in the same commit as the code. Few, short markdown files; notes and logs go in the PR or issue.
- Author `milescoviello`. No emojis.
