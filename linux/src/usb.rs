//! "USB plugged in / out" banners on Linux: watch /sys/bus/usb/devices
//! (a cheap directory listing once a second) and describe each new device
//! from its descriptors — the same classification as the macOS app
//! (`usb_kind.rs`).

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::mpsc::Sender;
use std::time::{Duration, Instant};

pub use crate::usb_kind::Info;
use crate::usb_kind::{classify, Iface, Kind};

pub enum Event {
    Plugged(Info),
    Unplugged(Info),
}

/// sysfs root (tests point this at a fake tree).
fn sys_root() -> PathBuf {
    PathBuf::from(std::env::var("NOTCH_SYSFS").unwrap_or_else(|_| "/sys".into()))
}

fn read(p: &Path) -> String {
    std::fs::read_to_string(p).map(|s| s.trim().to_string()).unwrap_or_default()
}

fn hex(p: &Path) -> i64 {
    i64::from_str_radix(&read(p), 16).unwrap_or(-1)
}

/// USB devices (not interfaces "1-2:1.0", not root hubs "usb1").
fn devices(root: &Path) -> Vec<PathBuf> {
    let Ok(rd) = std::fs::read_dir(root.join("bus/usb/devices")) else { return vec![] };
    let mut v: Vec<PathBuf> = rd
        .filter_map(|e| e.ok())
        .filter(|e| {
            let n = e.file_name().to_string_lossy().into_owned();
            !n.contains(':') && !n.starts_with("usb")
        })
        .map(|e| e.path())
        .filter(|p| p.join("idVendor").exists())
        .collect();
    v.sort();
    v
}

fn interfaces(dev: &Path) -> Vec<Iface> {
    let Some(name) = dev.file_name().map(|n| n.to_string_lossy().into_owned()) else { return vec![] };
    let Ok(rd) = std::fs::read_dir(dev) else { return vec![] };
    rd.filter_map(|e| e.ok())
        .filter(|e| e.file_name().to_string_lossy().starts_with(&format!("{name}:")))
        .map(|e| {
            let p = e.path();
            Iface {
                class: hex(&p.join("bInterfaceClass")),
                subclass: hex(&p.join("bInterfaceSubClass")),
                protocol: hex(&p.join("bInterfaceProtocol")),
                name: read(&p.join("interface")),
            }
        })
        .collect()
}

/// Size of the whole disk(s) this device provides (a card reader may have
/// several slots: take the biggest), bytes.
fn disk_size(root: &Path, dev: &Path) -> Option<i64> {
    let dev = std::fs::canonicalize(dev).ok()?;
    let mut best: Option<i64> = None;
    for e in std::fs::read_dir(root.join("block")).ok()?.filter_map(|e| e.ok()) {
        let Ok(real) = std::fs::canonicalize(e.path()) else { continue };
        if real.starts_with(&dev) {
            let sectors: i64 = read(&e.path().join("size")).parse().unwrap_or(0);
            if sectors > 0 {
                best = Some(best.unwrap_or(0).max(sectors * 512));
            }
        }
    }
    best
}

pub fn describe(root: &Path, dev: &Path) -> Option<Info> {
    let name = read(&dev.join("product"));
    let vendor = read(&dev.join("manufacturer"));
    let ifaces = interfaces(dev);
    let disk = disk_size(root, dev);
    let kind = classify(&name, hex(&dev.join("idVendor")), hex(&dev.join("bDeviceClass")), &ifaces, disk)?;
    let detail = crate::usb_kind::detail(&name, &vendor, disk);
    Some(Info { kind, name, detail })
}

/// Background loop: send an event for each device that comes or goes.
/// Devices already plugged in at start are remembered silently.
pub fn run(tx: Sender<Event>) {
    let root = sys_root();
    let mut known: HashMap<PathBuf, Option<Info>> = devices(&root).into_iter().map(|d| {
        let i = describe(&root, &d);
        (d, i)
    }).collect();
    // new arrivals: wait for their interfaces / disk to show up
    let mut pending: Vec<(PathBuf, Instant)> = Vec::new();
    loop {
        std::thread::sleep(Duration::from_millis(1000));
        let now: Vec<PathBuf> = devices(&root);
        for d in &now {
            if !known.contains_key(d) && !pending.iter().any(|(p, _)| p == d) {
                pending.push((d.clone(), Instant::now()));
            }
        }
        let mut still = Vec::new();
        for (d, since) in pending.drain(..) {
            if !d.exists() {
                continue; // in and out again before we looked
            }
            let age = since.elapsed().as_secs_f64();
            let ifaces = interfaces(&d);
            let storage = ifaces.iter().any(|i| i.class == 8);
            // storage: give the kernel a few seconds to create the disk
            let ready = age >= 0.9 && (!storage || disk_size(&root, &d).is_some() || age > 4.0);
            if !ready {
                still.push((d, since));
                continue;
            }
            let info = describe(&root, &d);
            if let Some(i) = info.clone() {
                if tx.send(Event::Plugged(i)).is_err() {
                    return;
                }
            }
            known.insert(d, info);
        }
        pending = still;
        let gone: Vec<PathBuf> = known.keys().filter(|k| !now.contains(k)).cloned().collect();
        for g in gone {
            if let Some(Some(i)) = known.remove(&g) {
                if tx.send(Event::Unplugged(i)).is_err() {
                    return;
                }
            }
        }
    }
}

/// `notch --usb`: what's plugged in now, as the banner would say it.
pub fn print_list() {
    let root = sys_root();
    let l: Vec<Info> = devices(&root).iter().filter_map(|d| describe(&root, d)).collect();
    if l.is_empty() {
        println!("(ไม่มีอุปกรณ์ USB เสียบอยู่ — ไม่นับ hub)");
    }
    for i in l {
        println!("{}  ·  {}  ·  {}", i.kind.label(), if i.name.is_empty() { "-" } else { &i.name }, i.detail);
    }
}

/// Drives, card readers: clicking their banner opens the storage page.
pub fn is_drive(k: Kind) -> bool {
    matches!(k, Kind::FlashDrive | Kind::ExternalDrive | Kind::CardReader)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A fake sysfs: one flash drive (with its disk), one keyboard, a hub.
    fn fake() -> PathBuf {
        let root = std::env::temp_dir().join(format!("notch-sysfs-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let real = root.join("devices/pci0000:00/usb1");
        let w = |p: PathBuf, s: &str| {
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(p, format!("{s}\n")).unwrap();
        };
        // flash drive 1-1, disk sdb (122,070,312 sectors = 62.5 GB)
        let d = real.join("1-1");
        w(d.join("idVendor"), "0781");
        w(d.join("bDeviceClass"), "00");
        w(d.join("product"), "Ultra Fit");
        w(d.join("manufacturer"), "SanDisk");
        w(d.join("1-1:1.0/bInterfaceClass"), "08");
        w(d.join("1-1:1.0/bInterfaceSubClass"), "06");
        w(d.join("1-1:1.0/bInterfaceProtocol"), "50");
        w(d.join("1-1:1.0/host0/target0/block/sdb/size"), "122070312");
        // keyboard 1-2
        let k = real.join("1-2");
        w(k.join("idVendor"), "046d");
        w(k.join("bDeviceClass"), "00");
        w(k.join("product"), "USB Keyboard");
        w(k.join("manufacturer"), "Logitech");
        w(k.join("1-2:1.0/bInterfaceClass"), "03");
        w(k.join("1-2:1.0/bInterfaceSubClass"), "01");
        w(k.join("1-2:1.0/bInterfaceProtocol"), "01");
        // hub 1-3
        let h = real.join("1-3");
        w(h.join("idVendor"), "05e3");
        w(h.join("bDeviceClass"), "09");
        w(h.join("product"), "USB2.0 Hub");
        // /sys/bus/usb/devices and /sys/block are symlinks into devices/
        let bus = root.join("bus/usb/devices");
        std::fs::create_dir_all(&bus).unwrap();
        std::fs::create_dir_all(root.join("block")).unwrap();
        for n in ["1-1", "1-2", "1-3"] {
            std::os::unix::fs::symlink(real.join(n), bus.join(n)).unwrap();
            std::os::unix::fs::symlink(real.join(n).join(format!("{n}:1.0")), bus.join(format!("{n}:1.0"))).unwrap_or(());
        }
        std::os::unix::fs::symlink(real.join("usb1"), bus.join("usb1")).ok();
        std::os::unix::fs::symlink(d.join("1-1:1.0/host0/target0/block/sdb"), root.join("block/sdb")).unwrap();
        root
    }

    #[test]
    fn reads_fake_sysfs() {
        let root = fake();
        let found: Vec<Info> = devices(&root).iter().filter_map(|d| describe(&root, d)).collect();
        assert_eq!(found.len(), 2, "hub skipped: {found:?}");
        assert_eq!(found[0].kind, Kind::FlashDrive);
        assert_eq!(found[0].name, "Ultra Fit");
        assert_eq!(found[0].detail, "SanDisk · 62.50 GB");
        assert_eq!(found[1].kind, Kind::Keyboard);
        assert_eq!(found[1].detail, "Logitech");
        let _ = std::fs::remove_dir_all(root);
    }
}
