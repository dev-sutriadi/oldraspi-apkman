//! The package lists: what the repositories offer and what is installed. Everything here is read-only
//! and works without root rights.

use std::collections::{HashMap, HashSet};
use std::io::Read;
use std::process::Command;

/// Folders in which apk keeps the indexes that `apk update` downloaded.
const CACHES: [&str; 2] = ["/etc/apk/cache", "/var/cache/apk"];
const INSTALLED: [&str; 2] = ["/lib/apk/db/installed", "/usr/lib/apk/db/installed"];
/// Start of the DESCRIPTION in the index of the Ruztpi repository.
const RUZTPI: &str = "apkrepo.sutriadi.com";

#[derive(Clone, Default, Debug, PartialEq)]
pub struct Pkg {
    pub name: String,
    /// Version in the repository, or the installed one when no repository has the package.
    pub version: String,
    pub desc: String,
    pub url: String,
    pub license: String,
    pub depends: String,
    /// Bytes to download, and bytes on disk.
    pub size: u64,
    pub installed_size: u64,
    /// Comes from the Ruztpi repository.
    pub ruztpi: bool,
    /// Some repository offers it.
    pub offered: bool,
    pub installed: Option<String>,
    /// A newer version is available.
    pub upgrade: bool,
    /// Installed on request (listed in the world file), not only as a dependency.
    pub wanted: bool,
}

#[derive(Default)]
pub struct Data {
    /// Sorted by name.
    pub pkgs: Vec<Pkg>,
    /// The list of the Ruztpi repository was downloaded.
    pub has_ruztpi: bool,
    /// The Ruztpi repository is set up, also when its list was not downloaded yet.
    pub ruztpi_enabled: bool,
    pub has_index: bool,
}

/// Parse records of `K:value` lines that are separated by empty lines.
pub fn records(text: &str) -> Vec<Pkg> {
    let mut out = Vec::new();
    let mut p = Pkg::default();
    // The installed database lists files after the package fields; F: starts them.
    let mut files = false;
    for line in text.lines().chain([""]) {
        if line.is_empty() {
            if !p.name.is_empty() {
                out.push(std::mem::take(&mut p));
            }
            p = Pkg::default();
            files = false;
            continue;
        }
        let Some((k, v)) = line.split_once(':') else { continue };
        if files {
            continue;
        }
        match k {
            "P" => p.name = v.into(),
            "V" => p.version = v.into(),
            "T" => p.desc = v.into(),
            "U" => p.url = v.into(),
            "L" => p.license = v.into(),
            "D" => p.depends = v.into(),
            "S" => p.size = v.parse().unwrap_or(0),
            "I" => p.installed_size = v.parse().unwrap_or(0),
            "F" => files = true,
            _ => {}
        }
    }
    out
}

/// Contents of the regular files `names` in an uncompressed tar archive.
fn untar(tar: &[u8], names: [&str; 2]) -> [String; 2] {
    let mut out = [String::new(), String::new()];
    let mut at = 0;
    while let Some(h) = tar.get(at..at + 512) {
        if h[0] == 0 {
            // Padding between the signature and the index, or the end.
            at += 512;
            continue;
        }
        let text = |r: std::ops::Range<usize>| {
            let b = &h[r];
            String::from_utf8_lossy(&b[..b.iter().position(|&c| c == 0).unwrap_or(b.len())]).into_owned()
        };
        let size = usize::from_str_radix(text(124..136).trim(), 8).unwrap_or(0);
        let body = at + 512;
        if let Some(i) = names.iter().position(|n| *n == text(0..100)) {
            if let Some(b) = tar.get(body..body.saturating_add(size)) {
                out[i] = String::from_utf8_lossy(b).into_owned();
            }
        }
        at = body.saturating_add(size.div_ceil(512).saturating_mul(512));
    }
    out
}

/// The packages of one `APKINDEX.tar.gz`, marked when it is the Ruztpi repository.
pub fn index(gz: &[u8]) -> Option<(bool, Vec<Pkg>)> {
    let mut tar = Vec::new();
    // The signature and the index are separate gzip members.
    flate2::read::MultiGzDecoder::new(gz).read_to_end(&mut tar).ok()?;
    let [about, list] = untar(&tar, ["DESCRIPTION", "APKINDEX"]);
    drop(tar);
    let ruztpi = about.starts_with(RUZTPI);
    let mut pkgs = records(&list);
    for p in &mut pkgs {
        (p.ruztpi, p.offered) = (ruztpi, true);
    }
    Some((ruztpi, pkgs))
}

/// Join the repositories and the installed database. `newer` names what `apk version` can upgrade.
pub fn merge(repos: Vec<Vec<Pkg>>, installed: Vec<Pkg>, world: &HashSet<String>, newer: &HashSet<String>) -> Vec<Pkg> {
    let mut map: HashMap<String, Pkg> = HashMap::new();
    for p in repos.into_iter().flatten() {
        match map.get(&p.name) {
            // The Ruztpi package wins over one with the same name in Alpine.
            Some(old) if old.ruztpi || !p.ruztpi => {}
            _ => {
                map.insert(p.name.clone(), p);
            }
        }
    }
    for mut i in installed {
        let version = std::mem::take(&mut i.version);
        let p = map.entry(i.name.clone()).or_insert_with(|| Pkg { version: version.clone(), ..i });
        p.installed = Some(version);
        p.upgrade = newer.contains(&p.name);
        p.wanted = world.contains(&p.name);
    }
    let mut out: Vec<Pkg> = map.into_values().collect();
    out.sort_unstable_by(|a, b| a.name.cmp(&b.name));
    out
}

/// `name-1.2-r0` without the version.
pub fn split_version(s: &str) -> Option<(&str, &str)> {
    let r = s.rfind("-r")?;
    let v = s[..r].rfind('-')?;
    Some((&s[..v], &s[v + 1..]))
}

/// Whether a repositories file of apk names the Ruztpi repository.
fn enables_ruztpi(text: &str) -> bool {
    text.lines().any(|l| !l.trim_start().starts_with('#') && l.contains(RUZTPI))
}

fn ruztpi_enabled() -> bool {
    let more = std::fs::read_dir("/etc/apk/repositories.d").into_iter().flatten().flatten().map(|e| e.path());
    std::iter::once("/etc/apk/repositories".into())
        .chain(more)
        .any(|p| std::fs::read_to_string(p).is_ok_and(|t| enables_ruztpi(&t)))
}

fn world() -> HashSet<String> {
    let text = std::fs::read_to_string("/etc/apk/world").unwrap_or_default();
    // Entries may carry a version (`nano=9.4-r0`, `nano>9`, `nano~9`) or a repository tag (`nano@edge`).
    text.split_whitespace().map(|w| w.split(['=', '<', '>', '~', '@']).next().unwrap_or(w).to_string()).collect()
}

/// Names of installed packages with a newer version in the repositories.
fn newer() -> HashSet<String> {
    let out = Command::new("apk").args(["version", "-l", "<"]).env("LC_ALL", "C").output();
    let text = out.map(|o| String::from_utf8_lossy(&o.stdout).into_owned()).unwrap_or_default();
    parse_newer(&text)
}

fn parse_newer(text: &str) -> HashSet<String> {
    text.lines()
        .filter(|l| l.contains(" < "))
        .filter_map(|l| Some(split_version(l.split_whitespace().next()?)?.0.to_string()))
        .collect()
}

/// Read everything. Takes seconds on a Pi 1, so call it from a thread.
pub fn load() -> Data {
    let mut d = Data { ruztpi_enabled: ruztpi_enabled(), ..Default::default() };
    let mut repos = Vec::new();
    for dir in CACHES {
        let files = std::fs::read_dir(dir).into_iter().flatten().flatten().map(|e| e.path()).filter(|p| {
            let n = p.file_name().unwrap_or_default().to_string_lossy();
            n.starts_with("APKINDEX.") && n.ends_with(".tar.gz")
        });
        for f in files {
            let Some((ruztpi, pkgs)) = std::fs::read(&f).ok().and_then(|b| index(&b)) else { continue };
            d.has_ruztpi |= ruztpi;
            repos.push(pkgs);
        }
        if !repos.is_empty() {
            // The other folder is a link to this one, or unused.
            break;
        }
    }
    d.has_index = !repos.is_empty();
    let installed = INSTALLED.iter().find_map(|p| std::fs::read(p).ok()).unwrap_or_default();
    let installed = records(&String::from_utf8_lossy(&installed));
    d.pkgs = merge(repos, installed, &world(), &newer());
    d
}

/// One step of a transaction, as apk announces it.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Step {
    Install,
    Upgrade,
    Remove,
}

/// Steps in the output of `apk --simulate`, such as `(1/3) Installing nano (9.4-r0)`.
pub fn steps(out: &str) -> Vec<(Step, String)> {
    out.lines()
        .filter_map(|l| {
            let l = l.trim_start().strip_prefix('(')?.split_once(") ")?.1;
            let (verb, rest) = l.split_once(' ')?;
            let step = match verb {
                "Installing" => Step::Install,
                "Upgrading" | "Downgrading" | "Reinstalling" | "Replacing" => Step::Upgrade,
                "Purging" => Step::Remove,
                _ => return None,
            };
            Some((step, rest.split(' ').next()?.to_string()))
        })
        .collect()
}

/// `1.5 MB`, `320 KB`.
pub fn bytes(n: u64) -> String {
    if n >= 10 << 20 {
        format!("{} MB", n >> 20)
    } else if n >= 1 << 20 {
        format!("{:.1} MB", n as f64 / 1048576.0)
    } else {
        format!("{} KB", n.div_ceil(1024))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    fn tar_member(name: &str, body: &str) -> Vec<u8> {
        let mut t = vec![0u8; 512];
        t[..name.len()].copy_from_slice(name.as_bytes());
        t[124..135].copy_from_slice(format!("{:011o}", body.len()).as_bytes());
        t.extend(body.as_bytes());
        t.resize(t.len().div_ceil(512) * 512, 0);
        t
    }

    fn gz(b: &[u8]) -> Vec<u8> {
        let mut e = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
        e.write_all(b).unwrap();
        e.finish().unwrap()
    }

    #[test]
    fn reads_a_signed_index() {
        let mut f = gz(&tar_member(".SIGN.RSA.key.rsa.pub", "sig"));
        let list = "C:Q1x\nP:rpad\nV:0.5.0-r0\nS:2048\nI:4096\nT:Editor: teks\nD:font-dejavu\n\nP:rsol\nV:1-r1\n\n";
        f.extend(gz(&[tar_member("DESCRIPTION", "apkrepo.sutriadi.com 20261224"), tar_member("APKINDEX", list)].concat()));
        let (ruztpi, p) = index(&f).unwrap();
        assert!(ruztpi);
        assert_eq!(p.len(), 2);
        assert_eq!((p[0].name.as_str(), p[0].desc.as_str(), p[0].size), ("rpad", "Editor: teks", 2048));
        assert!(p[1].offered && p[1].ruztpi);
        assert!(index(b"not gzip").is_none());
    }

    #[test]
    fn installed_files_do_not_overwrite_fields() {
        let p = records("P:musl\nV:1.2.6-r7\nT:libc\nF:lib\nM:0:0:755\nR:ld.so\nS:9\n\n");
        assert_eq!((p.len(), p[0].size, p[0].desc.as_str()), (1, 0, "libc"));
    }

    #[test]
    fn merging_prefers_ruztpi_and_keeps_local_packages() {
        let p = |name: &str, version: &str, ruztpi| Pkg {
            name: name.into(),
            version: version.into(),
            ruztpi,
            offered: true,
            ..Default::default()
        };
        let own = Pkg { name: "local".into(), version: "1-r0".into(), ..Default::default() };
        let old = Pkg { name: "rpad".into(), version: "0.4-r0".into(), ..Default::default() };
        let set = |s: &str| s.split(' ').map(String::from).collect::<HashSet<_>>();
        let m = merge(
            vec![vec![p("rpad", "9-r0", false), p("nano", "9.4-r0", false)], vec![p("rpad", "0.5-r0", true)]],
            vec![own, old],
            &set("rpad"),
            &set("rpad"),
        );
        assert_eq!(m.iter().map(|p| p.name.as_str()).collect::<Vec<_>>(), ["local", "nano", "rpad"]);
        assert!(!m[0].offered && !m[0].wanted && m[0].installed.is_some());
        assert_eq!((m[2].version.as_str(), m[2].installed.as_deref()), ("0.5-r0", Some("0.4-r0")));
        assert!(m[2].upgrade && m[2].wanted && m[1].installed.is_none());
    }

    #[test]
    fn understands_apk_output() {
        let out = "( 1/27) Purging alpine-base (3.25.1-r0)\n(2/3) Installing nano (9.4-r0)\n\
                   (3/3) Upgrading rpad (0.4.0-r0 -> 0.5.0-r0)\nOK: 10 MiB in 3 packages\n";
        let want = [(Step::Remove, "alpine-base"), (Step::Install, "nano"), (Step::Upgrade, "rpad")];
        assert_eq!(steps(out), want.map(|(s, n)| (s, n.to_string())));
        let v = "Installed:                                Available:\nfont-dejavu-2.37-r5  < 2.37-r6 \n";
        assert_eq!(parse_newer(v), HashSet::from(["font-dejavu".to_string()]));
        assert_eq!(split_version("gtk+3.0-3.24.1-r2"), Some(("gtk+3.0", "3.24.1-r2")));
    }

    #[test]
    fn finds_the_ruztpi_repository() {
        let alpine = "https://dl-cdn.alpinelinux.org/alpine/v3.25/main\n";
        assert!(!enables_ruztpi(alpine));
        assert!(!enables_ruztpi(&format!("{alpine} # https://apkrepo.sutriadi.com/v3.25/main\n")));
        assert!(enables_ruztpi(&format!("{alpine}https://apkrepo.sutriadi.com/v3.25/main\n")));
        assert!(enables_ruztpi("@ruztpi https://apkrepo.sutriadi.com/v3.25/main"));
    }

    #[test]
    fn sizes() {
        assert_eq!(bytes(1), "1 KB");
        assert_eq!(bytes(3 << 19), "1.5 MB");
        assert_eq!(bytes(40 << 20), "40 MB");
    }
}
