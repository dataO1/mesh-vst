//! Sending reports (crash.rs) to the report relay (`report-relay/`), which
//! files them as GitHub issues. Nothing leaves the machine without a click or
//! the user's "always send" choice. Without the relay (offline, not
//! deployed), `issue_url` gives a prefilled GitHub issue to open instead.

use std::path::{Path, PathBuf};
use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::crash::{self, Report};

/// The relay's endpoint; `MESH_VST_REPORT_URL` overrides it.
pub const RELAY_URL: &str = "https://mesh-vst-reports.datao1.workers.dev/report";
const ISSUES: &str = "https://github.com/dataO1/mesh-vst/issues/new";

#[derive(Default, Serialize, Deserialize)]
struct Prefs {
    auto_send: bool,
}

fn prefs_file() -> Option<PathBuf> {
    dirs::config_dir().map(|d| d.join("mesh-vst").join("report.json"))
}

/// Crash reports go out without asking.
pub fn auto_send() -> bool {
    prefs_file().and_then(|p| std::fs::read(p).ok()).and_then(|b| serde_json::from_slice::<Prefs>(&b).ok()).is_some_and(|p| p.auto_send)
}

pub fn set_auto_send(on: bool) {
    if let Some(p) = prefs_file() {
        if let Some(d) = p.parent() {
            let _ = std::fs::create_dir_all(d);
        }
        let _ = std::fs::write(p, serde_json::to_vec(&Prefs { auto_send: on }).unwrap_or_default());
    }
}

fn relay_url() -> String {
    std::env::var("MESH_VST_REPORT_URL").unwrap_or_else(|_| RELAY_URL.into())
}

#[derive(Deserialize)]
struct Filed {
    url: String,
}

/// Post one report; the issue's address on success.
pub fn send(r: &Report) -> Result<String, String> {
    let agent: ureq::Agent = ureq::Agent::config_builder().timeout_global(Some(Duration::from_secs(20))).build().into();
    let mut res = agent.post(relay_url()).send_json(r).map_err(|e| e.to_string())?;
    let filed: Filed = res.body_mut().read_json().map_err(|e| e.to_string())?;
    Ok(filed.url)
}

/// Move a handled report out of the waiting list.
fn shelve(p: &Path, into: &str) {
    if let (Some(dir), Some(name)) = (p.parent(), p.file_name()) {
        let d = dir.join(into);
        let _ = std::fs::create_dir_all(&d);
        let _ = std::fs::rename(p, d.join(name));
    }
}

/// Send every waiting report: (sent, failed, the last issue address or error).
pub fn send_files(files: &[PathBuf]) -> (usize, usize, String) {
    let (mut sent, mut failed, mut last) = (0, 0, String::new());
    for p in files {
        let Some(r) = crash::load(p) else {
            shelve(p, "unreadable");
            continue;
        };
        match send(&r) {
            Ok(url) => {
                crate::log::log!("report: sent {} as {url}", p.display());
                shelve(p, "sent");
                sent += 1;
                last = url;
            }
            Err(e) => {
                crate::log::log!("report: could not send {}: {e}", p.display());
                failed += 1;
                last = e;
            }
        }
    }
    (sent, failed, last)
}

pub fn dismiss(files: &[PathBuf]) {
    for p in files {
        shelve(p, "dismissed");
    }
}

/// A bug report with the user's words, saved to the waiting list.
pub fn bug(note: &str) -> Option<PathBuf> {
    let mut r = crash::new_report("bug", note.lines().next().unwrap_or("bug report").chars().take(120).collect());
    r.note = Some(note.to_string());
    crash::save(&r)
}

/// A prefilled "new issue" page for when the relay can't be reached: the
/// summary goes in the address, the full report stays in the file.
pub fn issue_url(r: &Report, file: &Path) -> String {
    let m = &r.meta;
    let body = format!(
        "{}\n\n**{}**: {}\n\n| | |\n|---|---|\n| plugin | {} ({}) |\n| OS | {} |\n| host | {} |\n\nFrames: `{}`\n\nFull report (please attach): `{}`\n",
        r.note.as_deref().unwrap_or(""),
        r.kind,
        r.message,
        m.plugin_version,
        m.format,
        m.os,
        m.host_exe,
        r.frames.iter().take(16).cloned().collect::<Vec<_>>().join(" "),
        file.display()
    );
    let title = format!("[{}] {}", r.kind, r.message.chars().take(100).collect::<String>());
    format!("{ISSUES}?labels=report&title={}&body={}", encode(&title), encode(&body.chars().take(5000).collect::<String>()))
}

fn encode(s: &str) -> String {
    let mut o = String::with_capacity(s.len() * 3);
    for b in s.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => o.push(b as char),
            _ => o.push_str(&format!("%{b:02X}")),
        }
    }
    o
}

/// Open an address or folder with the system's handler.
pub fn open(target: &str) {
    #[cfg(windows)]
    let r = std::process::Command::new("explorer").arg(target).spawn();
    #[cfg(target_os = "macos")]
    let r = std::process::Command::new("open").arg(target).spawn();
    #[cfg(all(unix, not(target_os = "macos")))]
    let r = std::process::Command::new("xdg-open").arg(target).spawn();
    if let Err(e) = r {
        crate::log::log!("report: could not open {target}: {e}");
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn issue_url_is_encoded() {
        let r = crate::crash::Report { kind: "bug".into(), message: "a b&c".into(), ..Default::default() };
        let u = super::issue_url(&r, std::path::Path::new("/x/y.json"));
        assert!(u.starts_with("https://github.com/dataO1/mesh-vst/issues/new?labels=report&title=%5Bbug%5D%20a%20b%26c&body="));
        assert!(!u.contains(' '));
    }
}
