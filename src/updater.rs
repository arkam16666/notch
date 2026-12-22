//! Self-update from GitHub Releases.
//!
//! Once a day (when "check for updates" is on) look at the latest release
//! of the project. If its version is newer than this build and it has a
//! `Notch.app.zip` attached, the notch offers it; clicking downloads it,
//! checks it really is Notch (bundle id), swaps the app in place and starts
//! the new one.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::mpsc::Sender;
use std::time::{Duration, SystemTime};

const REPO_API: &str = "https://api.github.com/repos/arkam16666/notch/releases/latest";
const BUNDLE_ID: &str = "local.notch";

#[derive(Clone, Debug, PartialEq)]
pub struct Update {
    /// "0.2.0"
    pub version: String,
    /// the Notch.app.zip asset
    pub zip_url: String,
    /// release page (notes)
    pub page: String,
}

pub fn current() -> &'static str {
    env!("CARGO_PKG_VERSION")
}

/// "v0.10.1" > "0.9" ?
pub fn newer(candidate: &str, than: &str) -> bool {
    let parse = |s: &str| -> Vec<u64> { s.trim().trim_start_matches(['v', 'V']).split(['.', '-']).map_while(|p| p.parse().ok()).collect() };
    let (a, b) = (parse(candidate), parse(than));
    for i in 0..a.len().max(b.len()) {
        let (x, y) = (a.get(i).copied().unwrap_or(0), b.get(i).copied().unwrap_or(0));
        if x != y {
            return x > y;
        }
    }
    false
}

fn api_url() -> String {
    std::env::var("NOTCH_UPDATE_URL").unwrap_or_else(|_| REPO_API.into())
}

/// The latest release (None: offline, no releases yet, or no app attached).
pub fn latest() -> Result<Option<Update>, String> {
    // body, then the HTTP status on the last line
    let out = Command::new("/usr/bin/curl")
        .args(["-sL", "-m", "15", "-H", "Accept: application/vnd.github+json", "-A", "notch-updater", "-w", "\n%{http_code}", &api_url()])
        .output()
        .map_err(|e| e.to_string())?;
    let text = String::from_utf8_lossy(&out.stdout);
    let (body, code) = text.rsplit_once('\n').unwrap_or(("", text.as_ref()));
    match code.trim() {
        "200" => {}
        // no release published yet
        "404" => return Ok(None),
        "000" | "" => return Err("ตรวจสอบไม่ได้ (ไม่ได้ต่อเน็ต?)".into()),
        c => return Err(format!("GitHub ตอบกลับ {c}")),
    }
    let v: serde_json::Value = serde_json::from_str(body).map_err(|_| "ข้อมูลจาก GitHub อ่านไม่ได้".to_string())?;
    let tag = v.get("tag_name").and_then(|t| t.as_str()).unwrap_or_default();
    let zip = v.get("assets").and_then(|a| a.as_array()).and_then(|assets| {
        assets.iter().find_map(|a| {
            let name = a.get("name")?.as_str()?;
            (name.ends_with(".zip") && name.to_lowercase().contains("notch")).then(|| a.get("browser_download_url")?.as_str().map(String::from))?
        })
    });
    let page = v.get("html_url").and_then(|t| t.as_str()).unwrap_or_default().to_string();
    Ok(zip.filter(|_| !tag.is_empty()).map(|zip_url| Update { version: tag.trim_start_matches(['v', 'V']).to_string(), zip_url, page }))
}

/// Newer than this build?
pub fn check() -> Result<Option<Update>, String> {
    Ok(latest()?.filter(|u| newer(&u.version, current())))
}

fn stamp() -> Option<PathBuf> {
    std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".claude/notch/update-check"))
}

/// Background loop: a check a minute after start, then once a day (the
/// last check time is kept in a file, so restarts don't ask again).
/// Sends each newer version once.
pub fn run(tx: Sender<Update>) {
    let mut told: Option<String> = None;
    let mut wait = Duration::from_secs(60);
    loop {
        std::thread::sleep(wait);
        wait = Duration::from_secs(3600);
        if !crate::config::get().auto_update {
            continue;
        }
        let last = stamp().and_then(|p| std::fs::metadata(p).ok()).and_then(|m| m.modified().ok());
        if last.is_some_and(|t| SystemTime::now().duration_since(t).unwrap_or_default() < Duration::from_secs(24 * 3600)) {
            continue;
        }
        if let Some(p) = stamp() {
            let _ = std::fs::write(p, current());
        }
        if let Ok(Some(u)) = check() {
            if told.as_deref() != Some(&u.version) {
                told = Some(u.version.clone());
                if tx.send(u).is_err() {
                    return;
                }
            }
        }
    }
}

/// The .app this binary runs from (None when run from `cargo run` etc.).
pub fn this_app() -> Option<PathBuf> {
    let exe = std::env::current_exe().ok()?;
    let app = exe.parent()?.parent()?.parent()?.to_path_buf();
    (app.extension().is_some_and(|e| e == "app")).then_some(app)
}

fn bundle_id(app: &Path) -> Option<String> {
    let out = Command::new("/usr/bin/defaults").arg("read").arg(app.join("Contents/Info")).arg("CFBundleIdentifier").output().ok()?;
    out.status.success().then(|| String::from_utf8_lossy(&out.stdout).trim().to_string())
}

/// Download and unpack the update next to nothing important (a temp dir);
/// returns the new Notch.app, checked.
pub fn download(u: &Update) -> Result<PathBuf, String> {
    let dir = std::env::temp_dir().join(format!("notch-update-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let zip = dir.join("Notch.app.zip");
    let ok = Command::new("/usr/bin/curl").args(["-sfL", "-m", "300", "-A", "notch-updater", "-o"]).arg(&zip).arg(&u.zip_url).status().is_ok_and(|s| s.success());
    if !ok {
        return Err("ดาวน์โหลดไม่สำเร็จ".into());
    }
    let ok = Command::new("/usr/bin/ditto").args(["-x", "-k"]).arg(&zip).arg(&dir).status().is_ok_and(|s| s.success());
    if !ok {
        return Err("แตกไฟล์ไม่ได้".into());
    }
    let app = std::fs::read_dir(&dir)
        .map_err(|e| e.to_string())?
        .filter_map(|e| e.ok())
        .map(|e| e.path())
        .find(|p| p.extension().is_some_and(|e| e == "app"))
        .ok_or("ไม่พบ Notch.app ในไฟล์ที่ดาวน์โหลด")?;
    if bundle_id(&app).as_deref() != Some(BUNDLE_ID) {
        return Err("ไฟล์ที่ดาวน์โหลดไม่ใช่ Notch".into());
    }
    Ok(app)
}

/// Swap `new_app` in for `app` once process `pid` has quit, then open it.
/// Runs as a detached shell script so it outlives this process.
pub fn swap_after_exit(new_app: &Path, app: &Path, pid: u32, relaunch: bool) -> Result<(), String> {
    let q = |p: &Path| format!("'{}'", p.to_string_lossy().replace('\'', "'\\''"));
    let script = format!(
        "while kill -0 {pid} 2>/dev/null; do sleep 0.2; done\n\
         rm -rf {old}.old && mv {old} {old}.old && mv {new} {old} && rm -rf {old}.old || {{ [ -d {old}.old ] && [ ! -d {old} ] && mv {old}.old {old}; exit 1; }}\n\
         xattr -dr com.apple.quarantine {old} 2>/dev/null\n\
         {open}\n",
        old = q(app),
        new = q(new_app),
        open = if relaunch { format!("open {}", q(app)) } else { String::new() },
    );
    Command::new("/bin/sh").arg("-c").arg(script).spawn().map(|_| ()).map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn versions() {
        assert!(newer("v0.2.0", "0.1.0"));
        assert!(newer("0.10.0", "0.9.9"));
        assert!(newer("1.0", "0.9.9"));
        assert!(!newer("0.1.0", "0.1.0"));
        assert!(!newer("v0.1", "0.1.0"));
        assert!(!newer("0.0.9", "0.1.0"));
    }

    /// The swap: old app replaced by the new one after the process ends.
    #[test]
    fn swaps_app() {
        let d = std::env::temp_dir().join(format!("notch-swap-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        let (old, new) = (d.join("Apps/Notch.app"), d.join("dl/Notch.app"));
        std::fs::create_dir_all(old.join("Contents")).unwrap();
        std::fs::create_dir_all(new.join("Contents")).unwrap();
        std::fs::write(old.join("Contents/v"), "old").unwrap();
        std::fs::write(new.join("Contents/v"), "new").unwrap();
        let mut sleeper = Command::new("sleep").arg("0.5").spawn().unwrap();
        swap_after_exit(&new, &old, sleeper.id(), false).unwrap();
        // reap it, or it lingers as a zombie that `kill -0` still sees
        std::thread::spawn(move || sleeper.wait());
        std::thread::sleep(Duration::from_millis(1800));
        assert_eq!(std::fs::read_to_string(old.join("Contents/v")).unwrap(), "new");
        assert!(!new.exists());
        let _ = std::fs::remove_dir_all(d);
    }
}
