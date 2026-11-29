//! Storage page data: mounted volumes (capacity, can it be ejected) and
//! folder listings for the little file browser in the notch.

use std::path::{Path, PathBuf};
use std::time::SystemTime;

use objc2::rc::Retained;
use objc2_foundation::{NSArray, NSFileManager, NSNumber, NSString, NSURL};

#[derive(Clone, Debug, PartialEq)]
pub struct Volume {
    pub name: String,
    pub path: PathBuf,
    /// bytes
    pub total: u64,
    pub free: u64,
    /// external / removable (USB sticks, SD cards, external disks)
    pub ejectable: bool,
    pub internal: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Entry {
    pub name: String,
    pub path: PathBuf,
    pub is_dir: bool,
    pub size: u64,
    pub modified: Option<SystemTime>,
}

fn num(url: &NSURL, key: &str) -> Option<Retained<NSNumber>> {
    let k = NSString::from_str(key);
    let mut out: Option<Retained<objc2::runtime::AnyObject>> = None;
    unsafe { url.getResourceValue_forKey_error(&mut out, &k).ok()? };
    out?.downcast::<NSNumber>().ok()
}

fn string(url: &NSURL, key: &str) -> Option<String> {
    let k = NSString::from_str(key);
    let mut out: Option<Retained<objc2::runtime::AnyObject>> = None;
    unsafe { url.getResourceValue_forKey_error(&mut out, &k).ok()? };
    Some(out?.downcast::<NSString>().ok()?.to_string())
}

/// Volumes the user would see in Finder's sidebar (system snapshots and
/// hidden helper volumes skipped). Internal disk first.
pub fn volumes() -> Vec<Volume> {
    let fm = NSFileManager::defaultManager();
    let keys: Retained<NSArray<NSString>> = NSArray::from_retained_slice(&[]);
    // NSVolumeEnumerationSkipHiddenVolumes = 1 << 1
    let urls = fm.mountedVolumeURLsIncludingResourceValuesForKeys_options(Some(&keys), objc2_foundation::NSVolumeEnumerationOptions(1 << 1));
    let Some(urls) = urls else { return vec![] };
    let mut v: Vec<Volume> = urls
        .iter()
        .filter_map(|u| {
            let path = PathBuf::from(u.path()?.to_string());
            let p = path.to_string_lossy();
            // the system volume shows up as "/" — skip snapshot / recovery bits
            if p.starts_with("/System/Volumes") || p.starts_with("/private/var") {
                return None;
            }
            let internal = num(&u, "NSURLVolumeIsInternalKey").is_some_and(|n| n.as_bool());
            let ejectable = num(&u, "NSURLVolumeIsEjectableKey").is_some_and(|n| n.as_bool())
                || num(&u, "NSURLVolumeIsRemovableKey").is_some_and(|n| n.as_bool())
                || (!internal && p.starts_with("/Volumes/"));
            let total = num(&u, "NSURLVolumeTotalCapacityKey").map(|n| n.as_u64()).unwrap_or(0);
            let free = num(&u, "NSURLVolumeAvailableCapacityForImportantUsageKey")
                .map(|n| n.as_i64().max(0) as u64)
                .filter(|f| *f > 0)
                .or_else(|| num(&u, "NSURLVolumeAvailableCapacityKey").map(|n| n.as_u64()))
                .unwrap_or(0);
            let name = string(&u, "NSURLVolumeLocalizedNameKey")
                .or_else(|| string(&u, "NSURLVolumeNameKey"))
                .unwrap_or_else(|| path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| "/".into()));
            if total == 0 {
                return None;
            }
            Some(Volume { name, path, total, free, ejectable, internal })
        })
        .collect();
    v.sort_by_key(|x| (!(x.path == Path::new("/")), x.ejectable, x.name.to_lowercase()));
    v
}

/// Folder contents: folders first, then files, by name; hidden files out.
pub fn list(dir: &Path) -> Result<Vec<Entry>, String> {
    let rd = std::fs::read_dir(dir).map_err(|e| match e.kind() {
        std::io::ErrorKind::PermissionDenied => "ไม่มีสิทธิ์เปิดโฟลเดอร์นี้".to_string(),
        _ => format!("เปิดไม่ได้: {e}"),
    })?;
    let mut v: Vec<Entry> = rd
        .filter_map(|e| e.ok())
        .filter_map(|e| {
            let name = e.file_name().to_string_lossy().into_owned();
            if name.starts_with('.') || name == "$RECYCLE.BIN" || name == "System Volume Information" {
                return None;
            }
            let path = e.path();
            // follow symlinks for the kind (e.g. "Macintosh HD" → /)
            let md = std::fs::metadata(&path).ok()?;
            let is_bundle = md.is_dir() && path.extension().is_some_and(|x| matches!(x.to_str(), Some("app" | "bundle" | "photoslibrary" | "pkg")));
            Some(Entry { name, is_dir: md.is_dir() && !is_bundle, size: md.len(), modified: md.modified().ok(), path })
        })
        .collect();
    v.sort_by(|a, b| b.is_dir.cmp(&a.is_dir).then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase())));
    v.truncate(2000);
    Ok(v)
}

/// Exact size the way Finder writes it (decimal units): "63.86 GB",
/// "494.38 GB", "1.2 TB" stays "1.20 TB", files "2.4 MB" / "86 KB".
pub fn size(bytes: u64) -> String {
    let b = bytes as f64;
    if b >= 1e12 {
        format!("{:.2} TB", b / 1e12)
    } else if b >= 1e9 {
        format!("{:.2} GB", b / 1e9)
    } else if b >= 1e6 {
        format!("{:.1} MB", b / 1e6)
    } else if b >= 1e3 {
        format!("{} KB", (b / 1e3).round() as u64)
    } else {
        format!("{bytes} ไบต์")
    }
}

/// Eject in the background (Finder's way: `diskutil eject`). Ok(()) or the
/// message diskutil printed (e.g. a file is still open).
pub fn eject(path: &Path) -> Result<(), String> {
    let out = std::process::Command::new("/usr/sbin/diskutil").arg("eject").arg(path).output().map_err(|e| e.to_string())?;
    if out.status.success() {
        Ok(())
    } else {
        let msg = String::from_utf8_lossy(&out.stderr).trim().to_string();
        Err(if msg.is_empty() { "นำออกไม่ได้ (อาจมีไฟล์เปิดค้างอยู่)".into() } else { msg })
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn has_root_volume() {
        let v = super::volumes();
        println!("{v:#?}");
        assert!(v.iter().any(|x| x.path == std::path::Path::new("/")));
    }

    #[test]
    fn lists_folders_first() {
        let home = std::env::var("HOME").unwrap();
        let l = super::list(std::path::Path::new(&home)).unwrap();
        let first_file = l.iter().position(|e| !e.is_dir).unwrap_or(l.len());
        assert!(l[first_file..].iter().all(|e| !e.is_dir));
    }

    #[test]
    fn sizes() {
        assert_eq!(super::size(63_860_506_624), "63.86 GB");
        assert_eq!(super::size(1_500_000), "1.5 MB");
        assert_eq!(super::size(2_000_398_934_016), "2.00 TB");
        assert_eq!(super::size(86_000), "86 KB");
    }
}
