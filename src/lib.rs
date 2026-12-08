#![forbid(unsafe_code)]
// SPDX-License-Identifier: GPL-3.0-or-later
//! SigmaOS-service-isolation: per-service isolation audit.
//!
//! Parses sandbox/isolation directives from unit files and compares
//! them against the *live* namespace state of the unit's main PID
//! (`/proc/<pid>/ns/*` inode comparison vs our own process).
//!
//! Covered isolation knobs:
//! - PrivateTmp=, PrivateDevices=, PrivateNetwork= (network ns)
//! - ProtectSystem=, ProtectHome=, ProtectKernelTunables=
//! - NoNewPrivileges=, RestrictNamespaces=, RestrictAddressFamilies=
//! - CapabilityBoundingSet=, SystemCallFilter=
//!
//! Env: SIGMAOS_SYSTEMCTL (default "systemctl").

use std::collections::BTreeMap;
use std::fs;
use std::path::PathBuf;
use std::process::Command;

fn systemctl() -> String {
    std::env::var("SIGMAOS_SYSTEMCTL").unwrap_or_else(|_| "systemctl".into())
}

fn run(args: &[&str]) -> Option<String> {
    let out = Command::new(systemctl()).args(args).output().ok()?;
    out.status
        .success()
        .then(|| String::from_utf8_lossy(&out.stdout).to_string())
}

/// Isolation directives parsed from a unit file's [Service] section.
#[derive(Debug, Clone, Default)]
pub struct IsolationProfile {
    /// unit name.
    pub unit: String,
    /// key → raw value.
    pub settings: BTreeMap<String, String>,
}

/// Directives we track.
pub const TRACKED: &[&str] = &[
    "PrivateTmp",
    "PrivateDevices",
    "PrivateNetwork",
    "ProtectSystem",
    "ProtectHome",
    "ProtectKernelTunables",
    "ProtectKernelModules",
    "ProtectKernelLogs",
    "ProtectControlGroups",
    "ProtectClock",
    "ProtectHostname",
    "ProtectProc",
    "ProcSubset",
    "NoNewPrivileges",
    "RestrictNamespaces",
    "RestrictRealtime",
    "RestrictSUIDSGID",
    "LockPersonality",
    "MemoryDenyWriteExecute",
    "SystemCallFilter",
    "SystemCallArchitectures",
    "CapabilityBoundingSet",
    "AmbientCapabilities",
    "RestrictAddressFamilies",
    "PrivateUsers",
    "PrivateMounts",
    "MountFlags",
    "UMask",
    "KeyringMode",
    "RemoveIPC",
    "SystemCallErrorNumber",
];

/// Parse [Service] (and [Unit]/[Slice] where relevant) isolation keys.
pub fn parse_isolation(unit: &str, text: &str) -> IsolationProfile {
    let mut p = IsolationProfile {
        unit: unit.to_string(),
        settings: BTreeMap::new(),
    };
    let mut in_service = false;
    let mut pending: Option<(String, String)> = None;
    for raw in text.lines() {
        let line = raw.trim();
        if line.starts_with('[') {
            in_service =
                line == "[Service]" || line == "[Unit]" || line == "[Slice]" || line == "[Scope]";
            continue;
        }
        if !in_service || line.is_empty() || line.starts_with('#') || line.starts_with(';') {
            continue;
        }
        if let Some((key, mut acc)) = pending.take() {
            let cont = line.trim_end_matches('\\').trim();
            if !cont.is_empty() {
                acc.push(' ');
                acc.push_str(cont);
            }
            if !line.ends_with('\\') {
                if TRACKED.contains(&key.as_str()) {
                    p.settings.insert(key, acc);
                }
            } else {
                pending = Some((key, acc));
            }
            continue;
        }
        let Some((key, val)) = line.split_once('=') else {
            continue;
        };
        let key = key.trim().to_string();
        if !TRACKED.contains(&key.as_str()) {
            continue;
        }
        let val = val.trim().to_string();
        if val.ends_with('\\') {
            pending = Some((key, val.trim_end_matches('\\').trim().to_string()));
        } else {
            p.settings.insert(key, val);
        }
    }
    if let Some((key, acc)) = pending {
        if TRACKED.contains(&key.as_str()) {
            p.settings.insert(key, acc);
        }
    }
    p
}

/// Whether a boolean-ish directive is enabled.
pub fn is_enabled(profile: &IsolationProfile, key: &str) -> bool {
    match profile.settings.get(key).map(String::as_str) {
        Some("yes") | Some("true") | Some("1") => true,
        // Non-empty non-"no" values ("full", "strict", "~", lists) count
        // as enabled for hardening directives.
        Some(v) if !v.is_empty() && v != "no" && v != "false" && v != "0" => true,
        _ => false,
    }
}

/// Live namespace isolation state for a PID.
#[derive(Debug, Clone, Default)]
pub struct NsState {
    /// ns name → inode id (from readlink `type:[inode]`).
    pub namespaces: BTreeMap<String, u64>,
}

/// Read `/proc/<pid>/ns/*` and return inode ids.
pub fn read_ns(pid: u32) -> std::io::Result<NsState> {
    let dir = PathBuf::from(format!("/proc/{pid}/ns"));
    let mut namespaces = BTreeMap::new();
    for entry in fs::read_dir(&dir)? {
        let entry = entry?;
        let name = entry.file_name().to_string_lossy().to_string();
        if let Ok(target) = fs::read_link(entry.path()) {
            // target like "mnt:[4026531832]"
            let s = target.to_string_lossy().to_string();
            if let Some(open) = s.find('[') {
                if let Some(close) = s[open + 1..].find(']') {
                    if let Ok(inode) = s[open + 1..open + 1 + close].parse::<u64>() {
                        namespaces.insert(name, inode);
                    }
                }
            }
        }
    }
    Ok(NsState { namespaces })
}

/// Namespaces relevant to service isolation.
pub const NS_OF_INTEREST: &[&str] = &["mnt", "net", "pid", "uts", "ipc", "user", "cgroup"];

/// Compare a unit's live PID namespaces against the current process.
/// Returns map ns-name → true if unshared (different inode).
pub fn live_isolation(pid: u32) -> std::io::Result<BTreeMap<String, bool>> {
    let svc = read_ns(pid)?;
    let me = read_ns(std::process::id() as u32)?;
    let mut out = BTreeMap::new();
    for ns in NS_OF_INTEREST {
        let unshared = match (svc.namespaces.get(*ns), me.namespaces.get(*ns)) {
            (Some(a), Some(b)) => a != b,
            (Some(_), None) => true,
            _ => false,
        };
        out.insert(ns.to_string(), unshared);
    }
    Ok(out)
}

/// Get MainPID of a unit via systemctl.
pub fn main_pid(unit: &str) -> Option<u32> {
    let out = run(&["show", unit, "-p", "MainPID", "--value"])?;
    out.trim().parse().ok().filter(|&p| p > 0)
}

/// Audit result: configured isolation vs live namespaces.
#[derive(Debug)]
pub struct AuditResult {
    pub unit: String,
    pub configured: IsolationProfile,
    pub pid: Option<u32>,
    /// ns → unshared (only when pid known and running).
    pub live: Option<BTreeMap<String, bool>>,
}

impl AuditResult {
    /// Configured-but-not-live mismatches worth flagging.
    pub fn findings(&self) -> Vec<String> {
        let mut v = Vec::new();
        let Some(live) = &self.live else {
            if self.pid.is_some() {
                return vec!["live namespace check unavailable (pid exists but /proc unreadable — cross-uid?)".into()];
            }
            return vec!["unit not running — live check unavailable".into()];
        };
        // PrivateNetwork → net ns should differ.
        if is_enabled(&self.configured, "PrivateNetwork") && live.get("net") == Some(&false) {
            v.push("PrivateNetwork=yes but net namespace shared".into());
        }
        // PrivateTmp → mnt ns should differ (tmp is a mount ns feature).
        if is_enabled(&self.configured, "PrivateTmp") && live.get("mnt") == Some(&false) {
            v.push("PrivateTmp=yes but mount namespace shared".into());
        }
        // PrivateDevices → mnt ns differs too.
        if is_enabled(&self.configured, "PrivateDevices") && live.get("mnt") == Some(&false) {
            v.push("PrivateDevices=yes but mount namespace shared".into());
        }
        if v.is_empty() {
            v.push("isolation consistent".into());
        }
        v
    }
}

/// Audit a running unit: parse its unit file + check live namespaces.
pub fn audit(unit: &str) -> Option<AuditResult> {
    // Find unit file for parsing.
    let fragment = run(&["show", unit, "-p", "FragmentPath", "--value"])
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    let text = fragment
        .as_ref()
        .and_then(|p| fs::read_to_string(p).ok())
        .unwrap_or_default();
    let configured = parse_isolation(unit, &text);
    let pid = main_pid(unit);
    let live = pid.and_then(|p| live_isolation(p).ok());
    Some(AuditResult {
        unit: unit.to_string(),
        configured,
        pid,
        live,
    })
}

/// Score isolation strength: count enabled hardening directives.
pub fn isolation_score(profile: &IsolationProfile) -> (usize, usize) {
    let mut on = 0;
    let mut total = 0;
    for key in TRACKED {
        total += 1;
        if is_enabled(profile, key) {
            on += 1;
        }
    }
    (on, total)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_service_isolation() {
        let text = "[Unit]\nDescription=x\n[Service]\nPrivateTmp=yes\n\
                    ProtectSystem=strict\nNoNewPrivileges=yes\n\
                    SystemCallFilter=@system-service ~@privileged\n\
                    CapabilityBoundingSet=CAP_NET_BIND_SERVICE\n";
        let p = parse_isolation("x.service", text);
        assert_eq!(p.settings["PrivateTmp"], "yes");
        assert_eq!(p.settings["ProtectSystem"], "strict");
        assert!(p.settings["SystemCallFilter"].contains("@system-service"));
        assert!(is_enabled(&p, "PrivateTmp"));
        assert!(is_enabled(&p, "ProtectSystem"));
        assert!(!is_enabled(&p, "PrivateDevices"));
    }

    #[test]
    fn continuation_in_isolation() {
        let text =
            "[Service]\nSystemCallFilter=@system-service \\\n    @clock \\\n    ~@privileged\n";
        let p = parse_isolation("x.service", text);
        let f = &p.settings["SystemCallFilter"];
        assert!(f.contains("@clock"));
        assert!(f.contains("@privileged"));
    }

    #[test]
    fn ns_state_self() {
        let me = read_ns(std::process::id() as u32).unwrap();
        assert!(me.namespaces.contains_key("mnt"));
        assert!(me.namespaces.contains_key("net"));
        assert!(me.namespaces.contains_key("pid"));
    }

    #[test]
    fn live_isolation_self_is_shared() {
        let live = live_isolation(std::process::id() as u32).unwrap();
        // Comparing process to itself: nothing unshared.
        assert!(live.values().all(|&u| !u));
    }

    #[test]
    fn score_counts() {
        let text = "[Service]\nPrivateTmp=yes\nNoNewPrivileges=yes\n";
        let p = parse_isolation("x.service", text);
        let (on, total) = isolation_score(&p);
        assert_eq!(on, 2);
        assert!(total > 10);
    }
}
