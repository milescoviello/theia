//! Running commands on other machines, always through the system `ssh` so
//! that the user's keys, agent and ~/.ssh/config apply unchanged.
//!
//! Scripts are fed to `sh -s` on stdin rather than passed as an argument:
//! ssh hands its argument to the remote *login* shell, which may be fish or
//! zsh, and a script written for one shell's quoting breaks in another.
//! `sh -s` means the same thing to all of them.

use crate::config::cache_dir;
use crate::model::Via;
use anyhow::{anyhow, Result};
use std::io::{Read, Write};
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::time::{Duration, Instant};

pub struct Output {
    pub stdout: String,
}

/// Options shared by every ssh fleet starts. Connections are multiplexed, so
/// after the first read a host costs one round trip, and a shell opened from
/// the browser starts instantly.
fn ssh_opts(interactive: bool) -> Vec<String> {
    let ctl = cache_dir().join("ctl");
    let _ = std::fs::create_dir_all(&ctl);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&ctl, std::fs::Permissions::from_mode(0o700));
    }
    let mut v: Vec<String> = vec![
        "-o".into(),
        "ControlMaster=auto".into(),
        "-o".into(),
        format!("ControlPath={}/%C", ctl.display()),
        "-o".into(),
        "ControlPersist=300".into(),
        "-o".into(),
        "ConnectTimeout=6".into(),
    ];
    if interactive {
        v.push("-t".into());
    } else {
        // Never stop to ask for a password or a host key: a read that needs
        // a human is a read that fails, and says why.
        v.extend(
            ["-o", "BatchMode=yes", "-o", "ServerAliveInterval=5", "-o", "ServerAliveCountMax=2", "-T"]
                .map(String::from),
        );
    }
    v
}

/// Quote one word for a POSIX shell.
pub fn quote(s: &str) -> String {
    if !s.is_empty() && s.chars().all(|c| c.is_ascii_alphanumeric() || "-_./:@=+,%".contains(c)) {
        s.to_string()
    } else {
        format!("'{}'", s.replace('\'', r"'\''"))
    }
}

/// The argv that runs the POSIX command line `cmd` at `via`.
pub fn argv(via: &Via, cmd: &str, interactive: bool) -> Vec<String> {
    match via {
        Via::Local => vec!["sh".into(), "-c".into(), cmd.to_string()],
        Via::Ssh { target } => {
            let mut v = vec!["ssh".to_string()];
            v.extend(ssh_opts(interactive));
            // `sh -c` again, for the same reason as `sh -s`: the login shell
            // on the far side is not ours to assume.
            v.push(target.clone());
            v.push("--".into());
            v.push(format!("sh -c {}", quote(cmd)));
            v
        }
        Via::Pct { node, vmid } => {
            let inner = format!("pct exec {vmid} -- sh -c {}", quote(cmd));
            argv(&Via::Ssh { target: node.clone() }, &inner, interactive)
        }
    }
}

/// A human-readable form of what `argv` would run, for the preview.
pub fn describe(via: &Via, cmd: &str, interactive: bool) -> String {
    match via {
        Via::Local => cmd.to_string(),
        Via::Ssh { target } => format!("ssh{} {} {}", if interactive { " -t" } else { "" }, target, cmd),
        Via::Pct { node, vmid } => {
            format!("ssh{} {} pct exec {vmid} -- {}", if interactive { " -t" } else { "" }, node, cmd)
        }
    }
}

/// Run a script at `via` and give up after `timeout`, which covers the
/// whole exchange and not only connecting: a host whose disks have wedged
/// accepts the connection and then never answers.
pub fn run(via: &Via, script: &str, timeout: Duration) -> Result<Output> {
    let mut cmd = match via {
        Via::Local => {
            let mut c = Command::new("sh");
            c.arg("-s");
            c
        }
        Via::Ssh { target } => {
            let mut c = Command::new("ssh");
            c.args(ssh_opts(false)).arg(target).arg("--").arg("sh -s");
            c
        }
        Via::Pct { node, vmid } => {
            let mut c = Command::new("ssh");
            c.args(ssh_opts(false)).arg(node).arg("--").arg(format!("pct exec {vmid} -- sh -s"));
            c
        }
    };
    cmd.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped());
    let mut child = cmd.spawn().map_err(|e| anyhow!("could not start ssh: {e}"))?;

    {
        let mut stdin = child.stdin.take().expect("piped stdin");
        let script = script.to_string();
        // Written from a thread so a remote end that never reads can't block us.
        std::thread::spawn(move || {
            let _ = stdin.write_all(script.as_bytes());
        });
    }

    // Output is collected in chunks rather than read to EOF. The first ssh to
    // a host becomes the multiplexing master and lives on in the background;
    // on some OpenSSH versions it keeps our pipe open, so EOF can be minutes
    // away even though the command has long finished.
    let (tx, rx) = mpsc::channel::<(bool, Vec<u8>)>();
    for (is_err, mut pipe) in [
        (false, Box::new(child.stdout.take().unwrap()) as Box<dyn Read + Send>),
        (true, Box::new(child.stderr.take().unwrap()) as Box<dyn Read + Send>),
    ] {
        let tx = tx.clone();
        std::thread::spawn(move || {
            let mut buf = [0u8; 16384];
            loop {
                match pipe.read(&mut buf) {
                    Ok(0) | Err(_) => break,
                    Ok(n) => {
                        if tx.send((is_err, buf[..n].to_vec())).is_err() {
                            break;
                        }
                    }
                }
            }
        });
    }
    drop(tx);

    let deadline = Instant::now() + timeout;
    let mut out = Vec::new();
    let mut err = Vec::new();
    let mut take = |r: (bool, Vec<u8>)| if r.0 { err.extend(r.1) } else { out.extend(r.1) };
    let status = loop {
        while let Ok(chunk) = rx.try_recv() {
            take(chunk);
        }
        if let Some(status) = child.try_wait()? {
            break status;
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            return Err(anyhow!("no answer within {}s", timeout.as_secs()));
        }
        if let Ok(chunk) = rx.recv_timeout(Duration::from_millis(20)) {
            take(chunk);
        }
    };
    // The process has exited; whatever it wrote is at most a moment behind.
    let grace = Instant::now() + Duration::from_millis(150);
    while let Some(left) = grace.checked_duration_since(Instant::now()) {
        match rx.recv_timeout(left) {
            Ok(chunk) => take(chunk),
            Err(mpsc::RecvTimeoutError::Disconnected) => break,
            Err(mpsc::RecvTimeoutError::Timeout) => break,
        }
    }
    let stdout = String::from_utf8_lossy(&out).into_owned();
    let stderr = String::from_utf8_lossy(&err).into_owned();

    // 255 is ssh's own failure; anything else came from the script, whose
    // sections report their own errors.
    if !matches!(via, Via::Local) && status.code() == Some(255) {
        return Err(anyhow!("{}", last_line(&stderr).unwrap_or("ssh failed")));
    }
    if matches!(via, Via::Pct { .. }) && stdout.trim().is_empty() && !status.success() {
        return Err(anyhow!("{}", last_line(&stderr).unwrap_or("pct exec failed")));
    }
    Ok(Output { stdout })
}

pub fn last_line(s: &str) -> Option<&str> {
    s.lines().map(str::trim).rfind(|l| !l.is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quoting() {
        assert_eq!(quote("plain-word_1.2"), "plain-word_1.2");
        assert_eq!(quote("two words"), "'two words'");
        assert_eq!(quote("it's"), r"'it'\''s'");
        assert_eq!(quote(""), "''");
    }

    #[test]
    fn local_run_and_timeout() {
        let out = run(&Via::Local, "echo hi; echo err >&2", Duration::from_secs(5)).unwrap();
        assert_eq!(out.stdout, "hi\n");
        let t = Instant::now();
        assert!(run(&Via::Local, "sleep 5", Duration::from_secs(1)).is_err());
        assert!(t.elapsed() < Duration::from_secs(3));
    }
}
