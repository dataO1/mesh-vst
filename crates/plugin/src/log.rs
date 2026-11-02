//! A log file for hosts that hide stderr: `<cache dir>/mesh-vst/mesh-vst.log`
//! (`%LOCALAPPDATA%\mesh-vst\mesh-vst.log` on Windows,
//! `~/.cache/mesh-vst/mesh-vst.log` on Linux). It starts over past 1 MB.
//! Not RT-safe: never write from the audio thread.

use std::io::Write;
use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};

const MAX_BYTES: u64 = 1 << 20;

pub fn path() -> Option<PathBuf> {
    dirs::cache_dir().map(|d| d.join("mesh-vst").join("mesh-vst.log"))
}

/// Append one line, stamped with the UTC time and the process id.
pub fn write(msg: std::fmt::Arguments) {
    let Some(p) = path() else { return };
    let _ = (|| -> std::io::Result<()> {
        if let Some(d) = p.parent() {
            std::fs::create_dir_all(d)?;
        }
        let mut f = if std::fs::metadata(&p).is_ok_and(|m| m.len() > MAX_BYTES) {
            std::fs::File::create(&p)?
        } else {
            std::fs::OpenOptions::new().create(true).append(true).open(&p)?
        };
        writeln!(f, "{} pid {} {msg}", stamp(), std::process::id())
    })();
}

/// `2026-10-28 14:50:03Z` (days to a civil date: Howard Hinnant's algorithm).
pub fn stamp() -> String {
    let secs = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs()) as i64;
    let (days, t) = (secs.div_euclid(86_400), secs.rem_euclid(86_400));
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    format!("{y:04}-{m:02}-{d:02} {:02}:{:02}:{:02}Z", t / 3600, t / 60 % 60, t % 60)
}

macro_rules! log {
    ($($t:tt)*) => {
        $crate::log::write(format_args!($($t)*))
    };
}
pub(crate) use log;

#[cfg(test)]
mod tests {
    #[test]
    fn stamp_is_a_utc_date() {
        let s = super::stamp();
        assert_eq!(s.len(), 20);
        assert!(s.starts_with("20") && s.ends_with('Z'));
    }
}
