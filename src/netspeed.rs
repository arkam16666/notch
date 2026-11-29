//! Internet speed: the live download / upload rate (interface byte
//! counters, sampled each second) and a full speed test with Apple's own
//! `networkQuality` tool.

use std::ffi::{c_char, c_void, CStr};
use std::sync::Mutex;
use std::time::Instant;

#[repr(C)]
struct IfAddrs {
    next: *mut IfAddrs,
    name: *const c_char,
    flags: u32,
    addr: *const SockAddr,
    netmask: *const c_void,
    dstaddr: *const c_void,
    data: *const IfData,
}

#[repr(C)]
struct SockAddr {
    len: u8,
    family: u8,
}

/// The start of `struct if_data` (net/if_var.h) up to the byte counters.
#[repr(C)]
struct IfData {
    head: [u8; 8],
    mtu: u32,
    metric: u32,
    baudrate: u32,
    ipackets: u32,
    ierrors: u32,
    opackets: u32,
    oerrors: u32,
    collisions: u32,
    ibytes: u32,
    obytes: u32,
}

unsafe extern "C" {
    fn getifaddrs(out: *mut *mut IfAddrs) -> i32;
    fn freeifaddrs(p: *mut IfAddrs);
}

const AF_LINK: u8 = 18;
const IFF_UP: u32 = 0x1;
const IFF_LOOPBACK: u32 = 0x8;

/// Interfaces whose traffic would be counted twice (VPN tunnels carry what
/// en0 already carries) or isn't internet (AirDrop's awdl, bridges).
fn skip(name: &str) -> bool {
    ["lo", "utun", "ipsec", "awdl", "llw", "bridge", "gif", "stf", "anpi", "ap"].iter().any(|p| name.starts_with(p))
}

/// Total (received, sent) bytes over the real interfaces. The kernel's
/// counters are 32-bit, so callers diff them with wrapping arithmetic.
fn counters() -> (u32, u32) {
    let mut head: *mut IfAddrs = std::ptr::null_mut();
    if unsafe { getifaddrs(&mut head) } != 0 {
        return (0, 0);
    }
    let (mut rx, mut tx) = (0u32, 0u32);
    let mut p = head;
    while !p.is_null() {
        let i = unsafe { &*p };
        if !i.addr.is_null() && !i.data.is_null() && unsafe { (*i.addr).family } == AF_LINK && i.flags & IFF_UP != 0 && i.flags & IFF_LOOPBACK == 0 {
            let name = unsafe { CStr::from_ptr(i.name) }.to_string_lossy();
            if !skip(&name) {
                let d = unsafe { &*i.data };
                rx = rx.wrapping_add(d.ibytes);
                tx = tx.wrapping_add(d.obytes);
            }
        }
        p = i.next;
    }
    unsafe { freeifaddrs(head) };
    (rx, tx)
}

/// (download, upload) in bytes per second since the previous call.
pub fn rates() -> (f64, f64) {
    static PREV: Mutex<Option<(u32, u32, Instant)>> = Mutex::new(None);
    let (rx, tx) = counters();
    let now = Instant::now();
    let mut prev = PREV.lock().unwrap();
    let r = match *prev {
        Some((prx, ptx, t)) => {
            let dt = now.duration_since(t).as_secs_f64().max(0.2);
            (rx.wrapping_sub(prx) as f64 / dt, tx.wrapping_sub(ptx) as f64 / dt)
        }
        None => (0.0, 0.0),
    };
    *prev = Some((rx, tx, now));
    r
}

/// Live rate in the same unit as the speed test: "19.4 Mbps", "850 Kbps".
pub fn rate(bytes_per_sec: f64) -> String {
    let bits = bytes_per_sec * 8.0;
    if bits >= 1e6 {
        mbps(bits)
    } else {
        format!("{:.0} Kbps", bits / 1e3)
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct TestResult {
    /// bits per second
    pub down: f64,
    pub up: f64,
    /// idle round-trip, ms
    pub ping: Option<f64>,
}

/// "312 Mbps", "45.2 Mbps", "1.20 Gbps".
pub fn mbps(bits: f64) -> String {
    let m = bits / 1e6;
    if m >= 1000.0 {
        format!("{:.2} Gbps", m / 1000.0)
    } else if m >= 100.0 {
        format!("{m:.0} Mbps")
    } else {
        format!("{m:.1} Mbps")
    }
}

/// Full test with macOS's `networkQuality` (Apple's servers, ~20 s).
/// Blocks; run it on a thread.
pub fn speed_test() -> Result<TestResult, String> {
    let out = std::process::Command::new("/usr/bin/networkQuality")
        // -s: download, then upload (at the same time, each looks slower)
        .args(["-s", "-c", "-M", "20"])
        .output()
        .map_err(|e| format!("เริ่มทดสอบไม่ได้: {e}"))?;
    parse(&String::from_utf8_lossy(&out.stdout)).ok_or_else(|| {
        let err = String::from_utf8_lossy(&out.stderr);
        if err.to_lowercase().contains("network") || out.stdout.is_empty() {
            "ทดสอบไม่ได้ (ไม่ได้ต่อเน็ต?)".to_string()
        } else {
            "ทดสอบไม่สำเร็จ".to_string()
        }
    })
}

fn parse(json: &str) -> Option<TestResult> {
    let v: serde_json::Value = serde_json::from_str(json.trim()).ok()?;
    let down = v.get("dl_throughput")?.as_f64()?;
    let up = v.get("ul_throughput").and_then(|x| x.as_f64()).unwrap_or(0.0);
    let ping = v.get("base_rtt").and_then(|x| x.as_f64());
    (down > 0.0).then_some(TestResult { down, up, ping })
}

#[cfg(test)]
mod tests {
    #[test]
    fn counts_bytes() {
        super::rates();
        std::thread::sleep(std::time::Duration::from_millis(300));
        let (d, u) = super::rates();
        println!("down {} up {}", super::rate(d), super::rate(u));
        assert!(d >= 0.0 && u >= 0.0);
    }

    #[test]
    fn parses_network_quality() {
        let r = super::parse(r#"{"dl_throughput":312456789,"ul_throughput":45210000,"base_rtt":17.6,"responsiveness":800}"#).unwrap();
        assert_eq!(super::mbps(r.down), "312 Mbps");
        assert_eq!(super::mbps(r.up), "45.2 Mbps");
        assert_eq!(r.ping.map(|p| p.round()), Some(18.0));
        assert!(super::parse("{}").is_none());
        assert_eq!(super::rate(2_400_000.0), "19.2 Mbps");
        assert_eq!(super::rate(11_000.0), "88 Kbps");
    }
}
