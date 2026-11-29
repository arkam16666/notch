//! What kind of USB device is this? Plain Rust, shared by the macOS app
//! (IOKit) and the Linux app (sysfs): both read the same USB descriptors
//! (device / interface classes, names, vendor id, disk size) and ask here.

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

/// One USB interface (class / subclass / protocol from the descriptor).
pub struct Iface {
    pub class: i64,
    pub subclass: i64,
    pub protocol: i64,
    pub name: String,
}

/// Android phone makers' USB vendor ids (MTP often reports class 0xFF).
const PHONE_VENDORS: [i64; 10] = [0x04E8, 0x18D1, 0x2717, 0x22D9, 0x2D95, 0x12D1, 0x2A70, 0x22B8, 0x0BB4, 0x1004];

pub fn classify(name: &str, vendor_id: i64, dev_class: i64, ifaces: &[Iface], disk: Option<i64>) -> Option<Kind> {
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

/// "vendor · size" under the device name.
pub fn detail(name: &str, vendor: &str, disk: Option<i64>) -> String {
    let mut parts: Vec<String> = Vec::new();
    if !vendor.is_empty() && !name.to_lowercase().contains(&vendor.to_lowercase()) {
        parts.push(vendor.to_string());
    }
    if let Some(b) = disk.filter(|b| *b > 0) {
        parts.push(size(b as u64));
    }
    parts.join(" · ")
}

/// Exact size the way Finder writes it (decimal units): "63.86 GB",
/// "494.38 GB", "2.00 TB", files "2.4 MB" / "86 KB".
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
        assert_eq!(size(63_863_521_280u64), "63.86 GB");
        assert_eq!(size(7_800_000_000), "7.80 GB");
        assert_eq!(size(2_000_398_934_016), "2.00 TB");
    }
}
