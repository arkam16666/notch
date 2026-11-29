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

pub use crate::usb_kind::{Info, Kind};
use crate::usb_kind::{classify, Iface};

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

fn describe(o: IoObject) -> Option<Info> {
    let name = prop_str(o, &["USB Product Name", "kUSBProductString", "Product Name"]);
    let vendor = prop_str(o, &["USB Vendor Name", "kUSBVendorString", "Vendor Name"]);
    let vendor_id = prop_num(o, "idVendor").unwrap_or(0);
    let dev_class = prop_num(o, "bDeviceClass").unwrap_or(0);
    let (ifaces, disk) = children(o);
    let kind = classify(&name, vendor_id, dev_class, &ifaces, disk)?;
    let detail = crate::usb_kind::detail(&name, &vendor, disk);
    Some(Info { kind, name, detail })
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
