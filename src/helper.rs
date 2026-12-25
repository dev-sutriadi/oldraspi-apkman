//! Changes that need root. The window runs `sudo rapk --helper ...`, so only this file runs with root
//! rights. It accepts nothing but the few checked requests below and passes them on to apk.

use crate::data::{steps, Step};
use std::io::{Read, Write};
use std::process::{Command, Stdio};

/// First line of the output: sudo accepted the password.
pub const STARTED: &str = "@rapk";
/// Packages without which the system no longer starts or cannot be repaired from here.
const VITAL: [&str; 10] = [
    "alpine-base",
    "alpine-baselayout",
    "apk-tools",
    "busybox",
    "linux-rpi",
    "musl",
    "openrc",
    "raspberrypi-bootloader",
    "sudo",
    "xorg-server",
];

/// A package that `out` of a simulated run would remove although the system needs it.
pub fn vital(out: &str) -> Option<String> {
    steps(out).into_iter().find(|(s, n)| *s == Step::Remove && VITAL.contains(&n.as_str())).map(|s| s.1)
}

fn name_ok(n: &str) -> bool {
    n.starts_with(|c: char| c.is_ascii_alphanumeric() || c == '_' || c == '.')
        && n.bytes().all(|b| b.is_ascii_alphanumeric() || b"._+-".contains(&b))
}

fn names_ok(names: &[&str]) -> bool {
    !names.is_empty() && names.iter().all(|n| name_ok(n))
}

/// The apk command line of a request, or nothing when it is not allowed.
pub fn apk_args(req: &[String]) -> Option<Vec<&str>> {
    let r: Vec<&str> = req.iter().map(String::as_str).collect();
    Some(match r[..] {
        ["update"] => vec!["update"],
        ["upgrade"] => vec!["upgrade"],
        ["add", ref names @ ..] if names_ok(names) => [&["add", "--upgrade"], names].concat(),
        ["del", ref names @ ..] if names_ok(names) => [&["del"], names].concat(),
        _ => return None,
    })
}

/// What apk would do. Works without root.
pub fn simulate(req: &[String]) -> Result<String, String> {
    let args = apk_args(req).ok_or("invalid request")?;
    let o = Command::new("apk")
        .args(args)
        .arg("--simulate")
        .env("LC_ALL", "C")
        .stdin(Stdio::null())
        .output()
        .map_err(|e| format!("apk: {e}"))?;
    let out = String::from_utf8_lossy(&o.stdout).into_owned();
    if o.status.success() {
        return Ok(out);
    }
    let err = String::from_utf8_lossy(&o.stderr).into_owned();
    Err(format!("{err}{out}").trim().to_string())
}

pub fn main(req: &[String]) -> i32 {
    // Closing the window or logging out must not stop apk halfway; apk inherits this.
    for s in [libc::SIGHUP, libc::SIGINT, libc::SIGTERM] {
        // SAFETY: SIG_IGN is a valid disposition.
        unsafe { libc::signal(s, libc::SIG_IGN) };
    }
    let mut stdout = std::io::stdout();
    // Every write below may fail because the window is gone; the work goes on.
    let _ = writeln!(stdout, "{STARTED}").and_then(|()| stdout.flush());
    let Some(args) = apk_args(req) else {
        let _ = writeln!(stdout, "invalid request");
        return 2;
    };
    if req[0] != "update" {
        match simulate(req) {
            Ok(out) => {
                if let Some(n) = vital(&out) {
                    let _ = writeln!(stdout, "{n}: needed by the system");
                    return 1;
                }
            }
            Err(e) => {
                let _ = writeln!(stdout, "{e}");
                return 1;
            }
        }
    }
    // One pipe for both streams keeps the messages in order.
    let mut fds = [0; 2];
    // SAFETY: room for two descriptors.
    if unsafe { libc::pipe2(fds.as_mut_ptr(), libc::O_CLOEXEC) } != 0 {
        return 1;
    }
    use std::os::fd::FromRawFd;
    // SAFETY: both descriptors were just created and have no other owner.
    let (mut rd, wr) = unsafe { (std::fs::File::from_raw_fd(fds[0]), std::fs::File::from_raw_fd(fds[1])) };
    let Ok(wr2) = wr.try_clone() else { return 1 };
    let child = Command::new("apk").args(args).env("LC_ALL", "C").stdin(Stdio::null()).stdout(wr).stderr(wr2).spawn();
    let mut child = match child {
        Ok(c) => c,
        Err(e) => {
            let _ = writeln!(stdout, "apk: {e}");
            return 1;
        }
    };
    let mut buf = [0; 4096];
    while let Ok(n @ 1..) = rd.read(&mut buf) {
        let _ = stdout.write_all(&buf[..n]).and_then(|()| stdout.flush());
    }
    match child.wait() {
        Ok(s) if s.success() => 0,
        _ => 1,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn req(s: &str) -> Vec<String> {
        s.split(' ').map(String::from).collect()
    }

    #[test]
    fn only_known_requests_reach_apk() {
        assert_eq!(apk_args(&req("add gtk+3.0")), Some(vec!["add", "--upgrade", "gtk+3.0"]));
        assert_eq!(apk_args(&req("del rpad")), Some(vec!["del", "rpad"]));
        assert_eq!(apk_args(&req("add rpad nano")), Some(vec!["add", "--upgrade", "rpad", "nano"]));
        for bad in ["", "add", "add --root=/x", "add a;b", "add a --root=/x", "del", "del a ../b", "add ../x.apk/y", "del nano@edge", "fix", "update x"] {
            assert_eq!(apk_args(&req(bad)), None, "{bad}");
        }
    }

    #[test]
    fn vital_packages_stay() {
        assert_eq!(vital("(1/2) Purging nano (9-r0)\n(2/2) Purging musl (1.2-r0)\n").as_deref(), Some("musl"));
        assert_eq!(vital("(1/1) Upgrading musl (1.2-r0 -> 1.2-r1)\n"), None);
    }
}
