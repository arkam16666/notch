//! "USB plugged in / out" banners: IOKit tells us the moment a USB device
//! appears or goes away (no polling). We work out what it is from the USB
//! interface classes it reports (mass storage, HID keyboard / mouse, audio,
//! video, still-image / MTP …), its name and, for drives, the capacity.

use std::collections::HashMap;
use std::ffi::{c_char, c_void, CString};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use objc2::rc::Retained;
use objc2::runtime::AnyObject;
use objc2_foundation::{NSNumber, NSString};

type IoObject = u32;
type KernReturn = i32;

#[link(name = "IOKit", kind = "framework")]
unsafe extern "C" {
    fn IONotificationPortCreate(main_port: u32) -> *mut c_void;
    fn IONotificationPortGetRunLoopSource(port: *mut c_void) -> *mut c_void;
    fn IOServiceMatching(name: *const c_char) -> *mut c_void;
    fn IOServiceAddMatchingNotification(
        port: *mut c_void,
        kind: *const c_char,
        matching: *mut c_void,
        callback: extern "C" fn(*mut c_void, IoObject),
        refcon: *mut c_void,
        iterator: *mut IoObject,
    ) -> KernReturn;
    fn IOIteratorNext(it: IoObject) -> IoObject;
    fn IOServiceGetMatchingServices(main_port: u32, matching: *mut c_void, it: *mut IoObject) -> KernReturn;
    fn IOObjectRelease(o: IoObject) -> KernReturn;
    fn IOObjectConformsTo(o: IoObject, class: *const c_char) -> u32;
    fn IORegistryEntryGetRegistryEntryID(o: IoObject, id: *mut u64) -> KernReturn;
    fn IORegistryEntryCreateCFProperty(o: IoObject, key: *const c_void, alloc: *const c_void, opts: u32) -> *const c_void;
    fn IORegistryEntryCreateIterator(o: IoObject, plane: *const c_char, opts: u32, it: *mut IoObject) -> KernReturn;
}

#[link(name = "CoreFoundation", kind = "framework")]
unsafe extern "C" {
    fn CFRunLoopGetMain() -> *mut c_void;
    fn CFRunLoopAddSource(rl: *mut c_void, source: *mut c_void, mode: *const c_void);
    static kCFRunLoopCommonModes: *const c_void;
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    FlashDrive,
    ExternalDrive,
    CardReader,
    Phone,
    Camera,
    Keyboard,
    Mouse,
    Controller,
    Audio,
    Webcam,
    Ethernet,
    Printer,
    Wireless,
    Other,
}

impl Kind {
    /// What the banner calls it.
    pub fn label(self) -> &'static str {
        match self {
            Kind::FlashDrive => "แฟลชไดรฟ์",
            Kind::ExternalDrive => "ไดรฟ์ภายนอก",
            Kind::CardReader => "การ์ดรีดเดอร์",
            Kind::Phone => "มือถือ",
            Kind::Camera => "กล้อง",
            Kind::Keyboard => "คีย์บอร์ด",
            Kind::Mouse => "เมาส์",
            Kind::Controller => "จอยเกม / อุปกรณ์ควบคุม",
            Kind::Audio => "อุปกรณ์เสียง",
            Kind::Webcam => "เว็บแคม",
            Kind::Ethernet => "อะแดปเตอร์ LAN",
            Kind::Printer => "เครื่องพิมพ์",
            Kind::Wireless => "อุปกรณ์ไร้สาย",
            Kind::Other => "อุปกรณ์ USB",
        }
    }
    /// SF Symbol for the banner.
    pub fn symbol(self) -> &'static str {
        match self {
            Kind::FlashDrive | Kind::ExternalDrive => "externaldrive.fill",
            Kind::CardReader => "sdcard.fill",
            Kind::Phone => "iphone",
            Kind::Camera => "camera.fill",
            Kind::Keyboard => "keyboard.fill",
            Kind::Mouse => "computermouse.fill",
            Kind::Controller => "gamecontroller.fill",
            Kind::Audio => "headphones",
            Kind::Webcam => "web.camera.fill",
            Kind::Ethernet => "network",
            Kind::Printer => "printer.fill",
            Kind::Wireless => "antenna.radiowaves.left.and.right",
            Kind::Other => "cable.connector",
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Info {
    pub kind: Kind,
    /// product name ("Ultra USB 3.0"), may be empty
    pub name: String,
    /// "SanDisk · 64 GB · USB 3"
    pub detail: String,
}

pub enum Event {
    Plugged(Info),
    Unplugged(Info),
}

struct Pending {
    obj: IoObject,
    id: u64,
    since: Instant,
}

static PENDING: Mutex<Vec<Pending>> = Mutex::new(Vec::new());
static GONE: Mutex<Vec<u64>> = Mutex::new(Vec::new());
/// devices we announced, by registry id (so "unplugged" can say what it was)
static KNOWN: Mutex<Option<HashMap<u64, Info>>> = Mutex::new(None);

fn entry_id(o: IoObject) -> u64 {
    let mut id = 0;
    unsafe { IORegistryEntryGetRegistryEntryID(o, &mut id) };
    id
}

/// Arrivals: keep the device a moment so its interfaces / disks show up.
extern "C" fn on_added(_ctx: *mut c_void, it: IoObject) {
    let mut p = PENDING.lock().unwrap();
    loop {
        let o = unsafe { IOIteratorNext(it) };
        if o == 0 {
            break;
        }
        p.push(Pending { obj: o, id: entry_id(o), since: Instant::now() });
    }
}

extern "C" fn on_removed(_ctx: *mut c_void, it: IoObject) {
    let mut g = GONE.lock().unwrap();
    loop {
        let o = unsafe { IOIteratorNext(it) };
        if o == 0 {
            break;
        }
        g.push(entry_id(o));
        unsafe { IOObjectRelease(o) };
    }
}

/// Start listening (once, on the main thread). Devices already plugged in
/// are skipped — only new ones get a banner.
pub fn watch() {
    unsafe {
        let port = IONotificationPortCreate(0);
        if port.is_null() {
            return;
        }
        CFRunLoopAddSource(CFRunLoopGetMain(), IONotificationPortGetRunLoopSource(port), kCFRunLoopCommonModes);
        let class = CString::new("IOUSBHostDevice").unwrap();
        for (kind, cb) in [
            ("IOServiceFirstMatch", on_added as extern "C" fn(*mut c_void, IoObject)),
            ("IOServiceTerminate", on_removed),
        ] {
            let kind = CString::new(kind).unwrap();
            let mut it: IoObject = 0;
            if IOServiceAddMatchingNotification(port, kind.as_ptr(), IOServiceMatching(class.as_ptr()), cb, std::ptr::null_mut(), &mut it) == 0 {
                // drain = arm the notification; skip what's already there
                loop {
                    let o = IOIteratorNext(it);
                    if o == 0 {
                        break;
                    }
                    IOObjectRelease(o);
                }
            }
        }
    }
}

// ------------------------------------------------------------- properties

fn prop(o: IoObject, key: &str) -> Option<Retained<AnyObject>> {
    let k = NSString::from_str(key);
    let p = unsafe { IORegistryEntryCreateCFProperty(o, Retained::as_ptr(&k).cast(), std::ptr::null(), 0) };
    // Create rule: we own it
    unsafe { Retained::from_raw(p as *mut AnyObject) }
}

fn prop_str(o: IoObject, keys: &[&str]) -> String {
    for k in keys {
        if let Some(v) = prop(o, k) {
            if let Ok(s) = v.downcast::<NSString>() {
                let s = s.to_string().trim().to_string();
                if !s.is_empty() {
                    return s;
                }
            }
        }
    }
    String::new()
}

fn prop_num(o: IoObject, key: &str) -> Option<i64> {
    prop(o, key).and_then(|v| v.downcast::<NSNumber>().ok()).map(|n| n.as_i64())
}

struct Iface {
    class: i64,
    subclass: i64,
    protocol: i64,
    name: String,
}

/// Interfaces of the device and the size of any whole disk under it.
fn children(o: IoObject) -> (Vec<Iface>, Option<i64>) {
    let mut ifaces = Vec::new();
    let mut disk = None;
    let plane = CString::new("IOService").unwrap();
    let mut it: IoObject = 0;
    if unsafe { IORegistryEntryCreateIterator(o, plane.as_ptr(), 1 /* recursive */, &mut it) } != 0 {
        return (ifaces, disk);
    }
    let iface_class = CString::new("IOUSBHostInterface").unwrap();
    let media_class = CString::new("IOMedia").unwrap();
    loop {
        let c = unsafe { IOIteratorNext(it) };
        if c == 0 {
            break;
        }
        if unsafe { IOObjectConformsTo(c, iface_class.as_ptr()) } != 0 {
            ifaces.push(Iface {
                class: prop_num(c, "bInterfaceClass").unwrap_or(-1),
                subclass: prop_num(c, "bInterfaceSubClass").unwrap_or(-1),
                protocol: prop_num(c, "bInterfaceProtocol").unwrap_or(-1),
                name: prop_str(c, &["kUSBString", "USB Interface Name"]),
            });
        } else if disk.is_none() && unsafe { IOObjectConformsTo(c, media_class.as_ptr()) } != 0 {
            let whole = prop(c, "Whole").and_then(|v| v.downcast::<NSNumber>().ok()).is_some_and(|n| n.as_bool());
            if whole {
                disk = prop_num(c, "Size");
            }
        }
        unsafe { IOObjectRelease(c) };
    }
    unsafe { IOObjectRelease(it) };
    (ifaces, disk)
}

/// "64 GB" the way Finder counts (decimal).
fn human_size(bytes: i64) -> String {
    crate::drives::size(bytes.max(0) as u64)
}

/// Android phone makers' USB vendor ids (MTP often reports class 0xFF).
const PHONE_VENDORS: [i64; 10] = [0x04E8, 0x18D1, 0x2717, 0x22D9, 0x2D95, 0x12D1, 0x2A70, 0x22B8, 0x0BB4, 0x1004];

fn classify(name: &str, vendor_id: i64, dev_class: i64, ifaces: &[Iface], disk: Option<i64>) -> Option<Kind> {
    let n = name.to_lowercase();
    let has = |c: i64| ifaces.iter().any(|i| i.class == c);
    if dev_class == 9 || (ifaces.iter().all(|i| i.class == 9) && !ifaces.is_empty()) {
        return None; // hubs (incl. the ones inside docks): not worth a banner
    }
    if vendor_id == 0x05AC && (n.contains("iphone") || n.contains("ipad")) {
        return Some(Kind::Phone);
    }
    let mtp = ifaces.iter().any(|i| (i.class == 6 && i.subclass == 1) || i.name.contains("MTP") || i.name.contains("ADB"));
    if mtp && (PHONE_VENDORS.contains(&vendor_id) || n.contains("android") || n.contains("phone") || ifaces.iter().any(|i| i.name.contains("MTP") || i.name.contains("ADB"))) {
        return Some(Kind::Phone);
    }
    if PHONE_VENDORS.contains(&vendor_id) && !has(8) {
        return Some(Kind::Phone);
    }
    if has(8) {
        if n.contains("card") || n.contains("reader") || n.contains(" sd") || n.starts_with("sd") {
            return Some(Kind::CardReader);
        }
        let big = disk.is_some_and(|b| b > 300_000_000_000);
        let ssd = ["ssd", "hdd", "portable", "external", "expansion", "passport", "t7", "t9", "extreme"].iter().any(|k| n.contains(k));
        return Some(if big || ssd { Kind::ExternalDrive } else { Kind::FlashDrive });
    }
    if mtp || has(6) {
        return Some(Kind::Camera);
    }
    if has(0x0E) {
        return Some(Kind::Webcam);
    }
    if has(1) {
        return Some(Kind::Audio);
    }
    if has(3) {
        // boot-protocol HID: 1 = keyboard, 2 = mouse
        if ifaces.iter().any(|i| i.class == 3 && i.protocol == 1) {
            return Some(Kind::Keyboard);
        }
        if ifaces.iter().any(|i| i.class == 3 && i.protocol == 2) {
            return Some(Kind::Mouse);
        }
        if n.contains("keyboard") {
            return Some(Kind::Keyboard);
        }
        if n.contains("mouse") || n.contains("trackball") {
            return Some(Kind::Mouse);
        }
        return Some(Kind::Controller);
    }
    if n.contains("ethernet") || n.contains("lan") || ifaces.iter().any(|i| i.class == 2 && i.subclass == 6) {
        return Some(Kind::Ethernet);
    }
    if has(7) {
        return Some(Kind::Printer);
    }
    if has(0xE0) || n.contains("bluetooth") || n.contains("wireless") || n.contains("receiver") {
        return Some(Kind::Wireless);
    }
    Some(Kind::Other)
}

fn describe(o: IoObject) -> Option<Info> {
    let name = prop_str(o, &["USB Product Name", "kUSBProductString", "Product Name"]);
    let vendor = prop_str(o, &["USB Vendor Name", "kUSBVendorString", "Vendor Name"]);
    let vendor_id = prop_num(o, "idVendor").unwrap_or(0);
    let dev_class = prop_num(o, "bDeviceClass").unwrap_or(0);
    let (ifaces, disk) = children(o);
    let kind = classify(&name, vendor_id, dev_class, &ifaces, disk)?;
    let mut parts: Vec<String> = Vec::new();
    if !vendor.is_empty() && !name.to_lowercase().contains(&vendor.to_lowercase()) {
        parts.push(vendor);
    }
    if let Some(b) = disk.filter(|b| *b > 0) {
        parts.push(human_size(b));
    }
    Some(Info { kind, name, detail: parts.join(" · ") })
}

/// `notch --usb`: what's plugged in right now, as the banner would say it.
pub fn list() -> Vec<Info> {
    let class = CString::new("IOUSBHostDevice").unwrap();
    let mut it: IoObject = 0;
    let mut out = Vec::new();
    if unsafe { IOServiceGetMatchingServices(0, IOServiceMatching(class.as_ptr()), &mut it) } != 0 {
        return out;
    }
    loop {
        let o = unsafe { IOIteratorNext(it) };
        if o == 0 {
            break;
        }
        if let Some(i) = describe(o) {
            out.push(i);
        }
        unsafe { IOObjectRelease(o) };
    }
    unsafe { IOObjectRelease(it) };
    out
}

/// New arrivals / removals since the last call (call from the UI tick).
pub fn take_events() -> Vec<Event> {
    let mut out = Vec::new();
    let mut known = KNOWN.lock().unwrap();
    let known = known.get_or_insert_with(HashMap::new);
    {
        let mut p = PENDING.lock().unwrap();
        let mut keep = Vec::new();
        for d in p.drain(..) {
            let age = d.since.elapsed();
            // give interfaces ~1 s; a drive's disk can take a few seconds
            let (_, disk) = if age > Duration::from_millis(900) { children(d.obj) } else { (vec![], None) };
            let waiting_for_disk = disk.is_none() && age < Duration::from_secs(4) && {
                let (ifaces, _) = children(d.obj);
                ifaces.iter().any(|i| i.class == 8)
            };
            if age < Duration::from_millis(900) || waiting_for_disk {
                keep.push(d);
                continue;
            }
            if let Some(info) = describe(d.obj) {
                known.insert(d.id, info.clone());
                out.push(Event::Plugged(info));
            }
            unsafe { IOObjectRelease(d.obj) };
        }
        *p = keep;
    }
    for id in GONE.lock().unwrap().drain(..) {
        // unplugged before we even described it: drop the pending one
        let mut p = PENDING.lock().unwrap();
        if let Some(i) = p.iter().position(|d| d.id == id) {
            let d = p.remove(i);
            unsafe { IOObjectRelease(d.obj) };
            continue;
        }
        if let Some(info) = known.remove(&id) {
            out.push(Event::Unplugged(info));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn i(class: i64, subclass: i64, protocol: i64, name: &str) -> Iface {
        Iface { class, subclass, protocol, name: name.into() }
    }

    #[test]
    fn kinds() {
        assert_eq!(classify("Ultra", 0x0781, 0, &[i(8, 6, 80, "")], Some(64_000_000_000)), Some(Kind::FlashDrive));
        assert_eq!(classify("Portable SSD T7", 0x04E8, 0, &[i(8, 6, 98, "")], Some(1_000_000_000_000)), Some(Kind::ExternalDrive));
        assert_eq!(classify("SD Card Reader", 0x05E3, 0, &[i(8, 6, 80, "")], None), Some(Kind::CardReader));
        assert_eq!(classify("USB Keyboard", 0x046D, 0, &[i(3, 1, 1, ""), i(3, 0, 0, "")], None), Some(Kind::Keyboard));
        assert_eq!(classify("USB Optical Mouse", 0x046D, 0, &[i(3, 1, 2, "")], None), Some(Kind::Mouse));
        assert_eq!(classify("OPPO A79", 0x22D9, 0, &[i(0xFF, 0xFF, 0, "MTP")], None), Some(Kind::Phone));
        assert_eq!(classify("iPhone", 0x05AC, 0, &[i(6, 1, 1, "PTP")], None), Some(Kind::Phone));
        assert_eq!(classify("USB Audio", 0x0D8C, 0, &[i(1, 1, 0, ""), i(1, 2, 0, "")], None), Some(Kind::Audio));
        assert_eq!(classify("USB 10/100/1000 LAN", 0x0BDA, 0, &[i(0xFF, 0xFF, 0, "")], None), Some(Kind::Ethernet));
        assert_eq!(classify("USB2.0 Hub", 0x05E3, 9, &[i(9, 0, 0, "")], None), None);
    }

    #[test]
    fn sizes() {
        assert_eq!(human_size(63_863_521_280), "63.86 GB");
        assert_eq!(human_size(7_800_000_000), "7.80 GB");
        assert_eq!(human_size(2_000_398_934_016), "2.00 TB");
    }
}
