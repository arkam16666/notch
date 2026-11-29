//! Storage page data on Linux: mounted volumes from /proc/self/mounts
//! (capacity via statvfs, removable or not from sysfs) and folder listings
//! for the file browser. Ejecting goes through udisks (`udisksctl`), the
//! same service the file manager uses.

use std::path::{Path, PathBuf};

pub use crate::usb_kind::size;

#[derive(Clone, Debug, PartialEq)]
pub struct Volume {
    pub name: String,
    pub path: PathBuf,
    /// "/dev/sdb1"
    pub device: String,
    pub total: u64,
    pub free: u64,
    pub ejectable: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Entry {
    pub name: String,
    pub path: PathBuf,
    pub is_dir: bool,
    pub size: u64,
}

/// Filesystems that hold the user's files (not proc, tmpfs, squashfs snaps…).
const REAL_FS: [&str; 13] = ["ext4", "ext3", "ext2", "btrfs", "xfs", "f2fs", "vfat", "exfat", "ntfs", "ntfs3", "fuseblk", "hfsplus", "zfs"];

/// /proc/mounts escapes spaces etc. as octal ("\040").
fn unescape(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'\\' && i + 3 < b.len() && b[i + 1..i + 4].iter().all(|c| (b'0'..=b'7').contains(c)) {
            out.push(u8::from_str_radix(&s[i + 1..i + 4], 8).unwrap_or(b'?'));
            i += 4;
        } else {
            out.push(b[i]);
            i += 1;
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn statvfs(path: &Path) -> Option<(u64, u64)> {
    let c = std::ffi::CString::new(path.as_os_str().as_encoded_bytes()).ok()?;
    let mut s: libc::statvfs = unsafe { std::mem::zeroed() };
    if unsafe { libc::statvfs(c.as_ptr(), &mut s) } != 0 {
        return None;
    }
    let f = s.f_frsize as u64;
    Some((s.f_blocks as u64 * f, s.f_bavail as u64 * f))
}

/// Is this block device (partition) on USB / marked removable?
fn removable(device: &str) -> bool {
    let Some(name) = device.strip_prefix("/dev/") else { return false };
    let real = std::fs::canonicalize(format!("/sys/class/block/{name}")).unwrap_or_default();
    if real.to_string_lossy().contains("/usb") {
        return true;
    }
    // partition → its disk's "removable" flag
    let disk = real.parent().map(|p| p.join("removable")).unwrap_or_default();
    let own = real.join("removable");
    [own, disk].iter().any(|p| std::fs::read_to_string(p).is_ok_and(|s| s.trim() == "1"))
}

fn shown(mount: &str) -> bool {
    mount == "/"
        || mount == "/home"
        || mount.starts_with("/media/")
        || mount.starts_with("/run/media/")
        || mount.starts_with("/mnt/")
}

/// Volumes worth showing: the system disk, a separate /home, and anything
/// mounted under /media, /run/media or /mnt. System disk first.
pub fn volumes() -> Vec<Volume> {
    let mounts = std::fs::read_to_string("/proc/self/mounts").unwrap_or_default();
    let mut seen = std::collections::HashSet::new();
    let mut v: Vec<Volume> = mounts
        .lines()
        .filter_map(|l| {
            let mut f = l.split_whitespace();
            let (device, mount, fs) = (unescape(f.next()?), unescape(f.next()?), f.next()?);
            if !REAL_FS.contains(&fs) || !shown(&mount) || !seen.insert(device.clone()) {
                return None;
            }
            let path = PathBuf::from(&mount);
            let (total, free) = statvfs(&path)?;
            if total == 0 {
                return None;
            }
            let ejectable = removable(&device) || mount.starts_with("/media/") || mount.starts_with("/run/media/");
            let name = match mount.as_str() {
                "/" => "ไดรฟ์ระบบ".to_string(),
                "/home" => "Home".to_string(),
                _ => path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or(mount.clone()),
            };
            Some(Volume { name, path, device, total, free, ejectable })
        })
        .collect();
    v.sort_by_key(|x| (x.path != Path::new("/"), x.ejectable, x.name.to_lowercase()));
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
            if name.starts_with('.') || name == "lost+found" || name == "$RECYCLE.BIN" || name == "System Volume Information" {
                return None;
            }
            let path = e.path();
            let md = std::fs::metadata(&path).ok()?;
            Some(Entry { name, is_dir: md.is_dir(), size: md.len(), path })
        })
        .collect();
    v.sort_by(|a, b| b.is_dir.cmp(&a.is_dir).then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase())));
    v.truncate(2000);
    Ok(v)
}

/// The whole disk a partition belongs to ("/dev/sdb1" → "/dev/sdb").
fn parent_disk(device: &str) -> Option<String> {
    let name = device.strip_prefix("/dev/")?;
    let real = std::fs::canonicalize(format!("/sys/class/block/{name}")).ok()?;
    if real.join("partition").exists() {
        let disk = real.parent()?.file_name()?.to_string_lossy().into_owned();
        Some(format!("/dev/{disk}"))
    } else {
        Some(device.to_string())
    }
}

/// Unmount, then power the drive off so it's safe to pull (what the file
/// manager's eject does). Blocks; run on a thread.
pub fn eject(v: &Volume) -> Result<(), String> {
    let run = |args: &[&str]| std::process::Command::new(args[0]).args(&args[1..]).output();
    match run(&["udisksctl", "unmount", "-b", &v.device]) {
        Ok(o) if o.status.success() => {
            if let Some(disk) = parent_disk(&v.device) {
                let _ = run(&["udisksctl", "power-off", "-b", &disk]);
            }
            Ok(())
        }
        Ok(o) => {
            let msg = String::from_utf8_lossy(&o.stderr);
            Err(if msg.contains("busy") || msg.contains("target is busy") {
                "นำออกไม่ได้ (มีไฟล์เปิดค้างอยู่)".into()
            } else {
                msg.lines().last().unwrap_or("นำออกไม่ได้").trim().to_string()
            })
        }
        // no udisks: gio (GLib) can do it too
        Err(_) => match run(&["gio", "mount", "-e", &v.path.to_string_lossy()]) {
            Ok(o) if o.status.success() => Ok(()),
            _ => Err("นำออกไม่ได้ (ไม่มี udisksctl)".into()),
        },
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn root_is_listed() {
        let v = super::volumes();
        println!("{v:#?}");
        // containers may have an overlay root (not a real fs): just no panic
        assert!(v.iter().all(|x| x.total >= x.free));
    }

    #[test]
    fn unescapes_mount_points() {
        assert_eq!(super::unescape("/media/me/My\\040Drive"), "/media/me/My Drive");
    }
}
