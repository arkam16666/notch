//! Internet speed on Linux: the live download / upload rate from
//! /proc/net/dev, and a speed test with `curl` (several connections at
//! once, like speedtest sites do) against the same servers macOS's
//! `networkQuality` uses — so Mac and Linux numbers agree — with
//! Cloudflare's speed-test service as the fallback.

use std::process::{Command, Stdio};
use std::sync::Mutex;
use std::time::Instant;

/// Interfaces that would count traffic twice (VPN tunnels, container
/// bridges and their veths) or aren't the internet.
fn skip(name: &str) -> bool {
    ["lo", "tun", "tap", "wg", "tailscale", "docker", "br-", "veth", "virbr", "vnet", "zt", "lxc", "lxd", "podman", "cni", "flannel"]
        .iter()
        .any(|p| name.starts_with(p))
}

/// (received, sent) bytes over the real interfaces.
fn counters() -> (u64, u64) {
    let s = std::fs::read_to_string("/proc/net/dev").unwrap_or_default();
    let (mut rx, mut tx) = (0u64, 0u64);
    for line in s.lines().skip(2) {
        let Some((name, rest)) = line.split_once(':') else { continue };
        if skip(name.trim()) {
            continue;
        }
        let f: Vec<u64> = rest.split_whitespace().filter_map(|x| x.parse().ok()).collect();
        if f.len() >= 9 {
            rx += f[0];
            tx += f[8];
        }
    }
    (rx, tx)
}

/// (download, upload) bytes per second since the previous call.
pub fn rates() -> (f64, f64) {
    static PREV: Mutex<Option<(u64, u64, Instant)>> = Mutex::new(None);
    let (rx, tx) = counters();
    let now = Instant::now();
    let mut prev = PREV.lock().unwrap();
    let r = match *prev {
        Some((prx, ptx, t)) => {
            let dt = now.duration_since(t).as_secs_f64().max(0.2);
            (rx.saturating_sub(prx) as f64 / dt, tx.saturating_sub(ptx) as f64 / dt)
        }
        None => (0.0, 0.0),
    };
    *prev = Some((rx, tx, now));
    r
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

/// Live rate in the same unit as the test: "19.4 Mbps", "850 Kbps".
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
    /// ms
    pub ping: Option<f64>,
}

const STREAMS: usize = 4;

/// Speed-test servers: (ping URL, download URL, upload URL).
const SERVERS: [(&str, &str, &str); 2] = [
    // Apple's networkQuality servers (nearest CDN edge)
    ("https://mensura.cdn-apple.com/api/v1/gm/small", "https://mensura.cdn-apple.com/api/v1/gm/large", "https://mensura.cdn-apple.com/api/v1/gm/slurp"),
    // Cloudflare (a single request must stay under 100 MB)
    ("https://speed.cloudflare.com/__down?bytes=0", "https://speed.cloudflare.com/__down?bytes=90000000", "https://speed.cloudflare.com/__up"),
];

/// `n` connections at once for `secs` seconds; each keeps issuing requests
/// (made by `make(seconds left)`, printing "<bytes> <seconds>" with `-w`)
/// until time is up. Returns total bytes and the time it took.
fn timed(n: usize, secs: f64, make: impl Fn(f64) -> Command + Sync) -> Option<(f64, f64)> {
    let start = Instant::now();
    let total: f64 = std::thread::scope(|sc| {
        let jobs: Vec<_> = (0..n)
            .map(|_| {
                let make = &make;
                sc.spawn(move || {
                    let mut bytes = 0.0;
                    loop {
                        let left = secs - start.elapsed().as_secs_f64();
                        if left < 0.3 {
                            break;
                        }
                        let Ok(out) = make(left).stdout(Stdio::piped()).stderr(Stdio::null()).output() else { break };
                        let got = String::from_utf8_lossy(&out.stdout).split_whitespace().next().and_then(|x| x.parse::<f64>().ok()).unwrap_or(0.0);
                        if got <= 0.0 {
                            break; // refused / offline: don't spin
                        }
                        bytes += got;
                    }
                    bytes
                })
            })
            .collect();
        jobs.into_iter().filter_map(|j| j.join().ok()).sum()
    });
    let took = start.elapsed().as_secs_f64();
    (total > 0.0).then_some((total, took))
}

fn ping(url: &str) -> Option<f64> {
    // fastest of a few tiny requests: TCP connect time ≈ one round trip
    (0..4)
        .filter_map(|_| {
            let o = Command::new("curl").args(["-s", "-o", "/dev/null", "--max-time", "3", "-w", "%{time_connect}", url]).output().ok()?;
            String::from_utf8_lossy(&o.stdout).trim().parse::<f64>().ok().filter(|t| *t > 0.0)
        })
        .fold(None, |m: Option<f64>, t| Some(m.map_or(t, |m| m.min(t))))
        .map(|s| s * 1000.0)
}

/// Full test (~20 s): ping, download, upload. Blocks; run it on a thread.
pub fn speed_test() -> Result<TestResult, String> {
    if Command::new("curl").arg("--version").stdout(Stdio::null()).status().is_err() {
        return Err("ต้องติดตั้ง curl ก่อน".into());
    }
    for (ping_url, down_url, up_url) in SERVERS {
        let Some(ping) = ping(ping_url) else { continue };
        // whatever arrives in 8 s counts (requests repeat until time's up)
        let down = timed(STREAMS, 8.0, |left| {
            let mut c = Command::new("curl");
            c.args(["-s", "-o", "/dev/null", "--max-time", &format!("{left:.1}"), "-w", "%{size_download} %{time_total}", down_url]);
            c
        });
        let Some((db, ds)) = down else { continue };
        // upload: 25 MB of zeros per request, for 8 s
        let up = timed(STREAMS, 8.0, |left| {
            let mut c = Command::new("sh");
            c.args([
                "-c",
                &format!("head -c 25000000 /dev/zero | curl -s -o /dev/null --max-time {left:.1} -w '%{{size_upload}} %{{time_total}}' -X POST -H 'Content-Type: application/octet-stream' --data-binary @- '{up_url}'"),
            ]);
            c
        });
        return Ok(TestResult { down: db * 8.0 / ds, up: up.map(|(b, s)| b * 8.0 / s).unwrap_or(0.0), ping: Some(ping) });
    }
    Err("ทดสอบไม่ได้ (ไม่ได้ต่อเน็ต?)".into())
}

#[cfg(test)]
mod tests {
    #[test]
    fn counts_bytes() {
        super::rates();
        std::thread::sleep(std::time::Duration::from_millis(300));
        let (d, u) = super::rates();
        assert!(d >= 0.0 && u >= 0.0);
    }

    /// Real test against the internet: `cargo test live_speed -- --ignored --nocapture`
    #[test]
    #[ignore]
    fn live_speed() {
        let r = super::speed_test();
        println!("{r:?}");
        let r = r.unwrap();
        assert!(r.down > 1e6 && r.up > 1e5);
    }

    #[test]
    fn units() {
        assert_eq!(super::mbps(312_400_000.0), "312 Mbps");
        assert_eq!(super::rate(2_400_000.0), "19.2 Mbps");
        assert_eq!(super::rate(11_000.0), "88 Kbps");
        assert!(super::skip("docker0") && super::skip("veth12ab") && !super::skip("wlp3s0") && !super::skip("enp0s1"));
    }
}
