//! "Screenshot taken" banner: watch the folder macOS saves screenshots to
//! (System Settings / ⌘⇧5 → Options → Save to; Desktop by default) and
//! report each new screenshot once it's fully written.
//!
//! macOS tags its screenshots with the `kMDItemIsScreenCapture` metadata
//! attribute, so we know it's a screenshot (and not any image saved to the
//! Desktop) whatever language the file name is in.

use std::collections::{HashMap, HashSet};
use std::ffi::{c_char, c_void, CString};
use std::path::{Path, PathBuf};
use std::sync::mpsc::Sender;
use std::time::{Duration, SystemTime};

unsafe extern "C" {
    fn getxattr(path: *const c_char, name: *const c_char, value: *mut c_void, size: usize, position: u32, options: i32) -> isize;
}

/// Where screenshots go: the user's choice, else ~/Desktop.
/// (NOTCH_SHOT_DIR overrides it, for tests.)
pub fn folder() -> PathBuf {
    if let Some(d) = std::env::var_os("NOTCH_SHOT_DIR") {
        return PathBuf::from(d);
    }
    let home = PathBuf::from(std::env::var("HOME").unwrap_or_default());
    let out = std::process::Command::new("/usr/bin/defaults").args(["read", "com.apple.screencapture", "location"]).output();
    if let Some(o) = out.ok().filter(|o| o.status.success()) {
        let s = String::from_utf8_lossy(&o.stdout).trim().to_string();
        let p = match s.strip_prefix("~") {
            Some(rest) => home.join(rest.trim_start_matches('/')),
            None => PathBuf::from(&s),
        };
        if p.is_dir() {
            return p;
        }
    }
    home.join("Desktop")
}

fn has_xattr(p: &Path, name: &str) -> bool {
    let (Ok(path), Ok(name)) = (CString::new(p.as_os_str().as_encoded_bytes()), CString::new(name)) else { return false };
    unsafe { getxattr(path.as_ptr(), name.as_ptr(), std::ptr::null_mut(), 0, 0, 0) >= 0 }
}

/// Is this file a screenshot? (metadata tag, or the usual file names)
pub fn is_screenshot(p: &Path) -> bool {
    let ext = p.extension().map(|e| e.to_string_lossy().to_lowercase()).unwrap_or_default();
    if !["png", "jpg", "jpeg", "heic", "tiff", "pdf"].contains(&ext.as_str()) {
        return false;
    }
    if has_xattr(p, "com.apple.metadata:kMDItemIsScreenCapture") {
        return true;
    }
    let n = p.file_name().map(|n| n.to_string_lossy().to_lowercase()).unwrap_or_default();
    ["screenshot", "screen shot", "ภาพหน้าจอ", "ภาพถ่ายหน้าจอ", "スクリーンショット", "截屏", "bildschirmfoto"].iter().any(|k| n.starts_with(k))
}

/// Background loop: send the path of each new screenshot (twice a second;
/// one directory listing). Only runs while the banner is switched on, so a
/// disabled banner never asks for access to the Desktop.
pub fn run(tx: Sender<PathBuf>) {
    let started = SystemTime::now();
    let mut seen: HashSet<PathBuf> = HashSet::new();
    // new files still being written: path → last size
    let mut growing: HashMap<PathBuf, u64> = HashMap::new();
    let mut dir = folder();
    for n in 0u64.. {
        std::thread::sleep(Duration::from_millis(500));
        if !crate::config::get().banner_screenshot {
            continue;
        }
        if n % 40 == 0 {
            dir = folder(); // the save location may have changed
        }
        let Ok(rd) = std::fs::read_dir(&dir) else { continue };
        for e in rd.filter_map(|e| e.ok()) {
            let p = e.path();
            if seen.contains(&p) || e.file_name().to_string_lossy().starts_with('.') {
                continue;
            }
            let Ok(md) = e.metadata() else { continue };
            let born = md.created().or_else(|_| md.modified()).unwrap_or(started);
            if born < started || !md.is_file() {
                seen.insert(p);
                continue;
            }
            // wait until the size stops changing (fully written)
            let size = md.len();
            match growing.insert(p.clone(), size) {
                Some(prev) if prev == size && size > 0 => {
                    growing.remove(&p);
                    seen.insert(p.clone());
                    if is_screenshot(&p) && tx.send(p).is_err() {
                        return;
                    }
                }
                _ => {}
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    /// The watcher reports a new tagged screenshot (and ignores other images).
    #[test]
    fn watcher_finds_new_screenshot() {
        unsafe extern "C" {
            fn setxattr(path: *const std::ffi::c_char, name: *const std::ffi::c_char, value: *const std::ffi::c_void, size: usize, position: u32, options: i32) -> i32;
        }
        let d = std::env::temp_dir().join(format!("notch-watch-{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        unsafe { std::env::set_var("NOTCH_SHOT_DIR", &d) };
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || super::run(tx));
        std::thread::sleep(std::time::Duration::from_millis(800));
        std::fs::write(d.join("photo.png"), b"not a screenshot").unwrap();
        let shot = d.join("a.png");
        std::fs::write(&shot, b"pretend png").unwrap();
        let (p, n) = (std::ffi::CString::new(shot.to_str().unwrap()).unwrap(), std::ffi::CString::new("com.apple.metadata:kMDItemIsScreenCapture").unwrap());
        let v = [1u8];
        unsafe { setxattr(p.as_ptr(), n.as_ptr(), v.as_ptr().cast(), 1, 0, 0) };
        let got = rx.recv_timeout(std::time::Duration::from_secs(4)).expect("screenshot not reported");
        assert_eq!(got, shot);
        assert!(rx.recv_timeout(std::time::Duration::from_millis(1500)).is_err(), "other image reported");
        let _ = std::fs::remove_dir_all(d);
    }

    #[test]
    fn names() {
        let d = std::env::temp_dir().join(format!("notch-shot-{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        let shot = d.join("ภาพหน้าจอ 2569-11-29 เวลา 21.50.00.png");
        let other = d.join("holiday.png");
        std::fs::write(&shot, b"x").unwrap();
        std::fs::write(&other, b"x").unwrap();
        assert!(super::is_screenshot(&shot));
        assert!(!super::is_screenshot(&other));
        assert!(!super::is_screenshot(Path::new("/tmp/Screenshot.txt")));
        let _ = std::fs::remove_dir_all(d);
    }
}
