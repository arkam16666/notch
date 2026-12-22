mod airplay;
mod ask;
mod audio;
mod claude;
mod claude_api;
mod clip;
mod config;
mod controls;
mod drives;
mod markdown;
mod nets;
mod netspeed;
mod player;
mod power;
mod privacy;
mod screenshot;
mod settings;
mod shelf;
mod status;
mod sysinfo;
mod tap;
mod updater;
mod usb;
mod usb_kind;
mod weather;

use std::cell::RefCell;
use std::collections::HashMap;
use std::f64::consts::PI;
use std::ptr::NonNull;
use std::sync::mpsc::{self, Receiver, Sender};
use std::time::Instant;

use block2::RcBlock;
use objc2::rc::Retained;
use objc2::runtime::{AnyObject, ProtocolObject};
use objc2::{define_class, msg_send, sel, Message, AllocAnyThread, ClassType, DefinedClass, MainThreadOnly};
use objc2_app_kit::{
    NSAffineTransformNSAppKitAdditions, NSAnimatablePropertyContainer, NSAnimationContext, NSApplication,
    NSApplicationActivationPolicy, NSBackingStoreType, NSBezierPath, NSBitmapImageRep, NSColor,
    NSCompositingOperation, NSDeviceRGBColorSpace, NSEvent, NSEventMask, NSEventModifierFlags, NSEventType,
    NSFont, NSFontAttributeName, NSFontWeightBold, NSFontWeightMedium, NSFontWeightSemibold,
    NSForegroundColorAttributeName, NSGradient, NSGradientDrawingOptions, NSGraphicsContext,
    NSImage, NSImageSymbolConfiguration, NSLineBreakMode, NSMutableParagraphStyle, NSPanel,
    NSBitmapImageFileType, NSParagraphStyleAttributeName, NSScreen, NSStringDrawing, NSTextAlignment, NSTrackingArea,
    NSTrackingAreaOptions, NSView, NSDragOperation, NSDraggingInfo, NSPasteboardReadingOptionKey,
    NSPasteboardTypeFileURL, NSPasteboardURLReadingFileURLsOnlyKey, NSSharingService,
    NSSharingServiceNameSendViaAirDrop, NSWindowCollectionBehavior, NSWindowStyleMask, NSWorkspace,
};
use objc2_core_graphics::{CGEvent, CGEventTapLocation};
use objc2_foundation::{
    MainThreadMarker, NSArray, NSURL, NSAffineTransform, NSAttributedStringKey, NSData, NSDictionary, NSNumber,
    NSPoint, NSRect, NSSize, NSString, NSTimer,
};
use objc2_quartz_core::{CABasicAnimation, CAGradientLayer, CALayer, CAMediaTiming, CAMediaTimingFunction, CAShapeLayer, CATransaction};
// CLGeocoder is deprecated in favour of MapKit but still works and keeps us
// off yet another framework; it's only used for the city name.
#[allow(deprecated)]
use objc2_core_location::{CLAuthorizationStatus, CLGeocoder, CLLocationManager, CLPlacemark};
use objc2_av_foundation::{
    AVAuthorizationStatus, AVCaptureDevice, AVCaptureDeviceInput, AVCaptureSession,
    AVCaptureVideoPreviewLayer, AVLayerVideoGravityResizeAspectFill, AVMediaTypeVideo,
};
use objc2_foundation::{NSError, NSObjectProtocol};
use objc2_app_kit::{NSImageInterpolation, NSFocusRingType, NSTextField, NSTextView, NSScrollView,
    NSDraggingItem, NSDraggingSession, NSMenu, NSMenuItem, NSDraggingSource, NSDraggingContext, NSModalResponse, NSModalResponseOK, NSOpenPanel, NSResponder, NSSecureTextField, NSWindow};

use chrono::Datelike;
use player::{App, Cmd, Msg, Track};

// ---------- layout constants ----------
const EAR: f64 = 8.0; // concave "flare" where the island meets the top edge
const WING: f64 = 42.0; // extra width on each side of the notch when collapsed
const EXP_W: f64 = 700.0;
const EXP_BODY_H: f64 = 144.0; // height below the notch when expanded
/// Controls page: tiles, two sliders and the internet speed row.
const CONTROLS_BODY_H: f64 = 188.0;
const PAD: f64 = 22.0;
/// Body height of the music page (taller: progress + transport + volume rows).
const MUSIC_BODY_H: f64 = 172.0;
const DEFAULT_ACCENT: (f64, f64, f64) = (0.92, 0.92, 0.95);

#[derive(Clone, Copy)]
struct Geometry {
    screen: NSRect,
    notch_w: f64,
    notch_h: f64,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Btn {
    Prev,
    Play,
    Next,
    Tab(Page),
    /// timer page: preset (index into TIMER_PRESETS), start/pause, reset, +1 min
    /// music page: choose the speaker
    Output,
    /// music page: up-next list
    Queue,
    TimerPreset(usize),
    TimerToggle,
    TimerReset,
    TimerPlus,
}

/// What the music page shows: the player alone, or with the up-next list.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum MView {
    Player,
    Queue,
}
/// Up-next list open: the player shrinks into the left part of the
/// island and the list fills the right part.
const SPLIT_BODY_H: f64 = 236.0;
static SPLIT: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
fn split_on() -> bool {
    SPLIT.load(std::sync::atomic::Ordering::Relaxed)
}
/// Width of the player column in split view (inner coords).
fn split_x(w: f64) -> f64 {
    (w * 0.4).round()
}
/// Right-hand panel in split view.
fn split_panel(w: f64, top: f64) -> NSRect {
    let x = split_x(w) + 18.0;
    rect(x, top, w - x - PAD + 6.0, SPLIT_BODY_H)
}
const Q_ROW_H: f64 = 36.0;

/// Pages of the open island, picked from the little menu in the top-left.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Page {
    Music,
    Claude,
    Clipboard,
    Timer,
    Weather,
    Camera,
    Controls,
    /// "ไฟล์": the shelf on top, drives and a file browser below
    Drives,
    History,
}

/// Every tab: page, icon, settings key (`config::TAB_KEYS`), name.
/// (The shelf has no tab of its own any more: it's the top of "files".)
const PAGES: [(Page, &str, &str, &str); 9] = [
    (Page::Music, "music.note", "music", "เพลง"),
    (Page::Claude, "sparkle", "claude", "Claude"),
    (Page::Drives, "folder.fill", "files", "ไฟล์"),
    (Page::Clipboard, "doc.on.clipboard", "clipboard", "คลิปบอร์ด"),
    (Page::Timer, "timer", "timer", "ตัวจับเวลา"),
    (Page::Weather, "cloud.sun.fill", "weather", "อากาศ"),
    (Page::Camera, "camera.fill", "camera", "กล้อง"),
    (Page::Controls, "switch.2", "controls", "ควบคุม"),
    (Page::History, "bell.fill", "history", "ประวัติแจ้งเตือน"),
];

/// Notification history (bell tab).
#[derive(Clone)]
struct HistItem {
    icon: &'static str,
    color: (f64, f64, f64),
    title: String,
    detail: String,
    /// "21:50"
    time: String,
    at: Instant,
    action: HistAction,
}

#[derive(Clone, PartialEq)]
enum HistAction {
    None,
    /// open this file (a screenshot)
    Open(std::path::PathBuf),
    /// show the files tab (a drive was plugged in)
    Files,
    /// install the offered update
    Update,
}

const HIST_BODY_H: f64 = 244.0;
const HIST_ROW: f64 = 40.0;
const HIST_MAX: usize = 30;

fn hist_rows(w: f64, top: f64, n: usize, scroll: f64) -> Vec<NSRect> {
    (0..n).map(|i| rect(PAD - 6.0, top + 32.0 + i as f64 * HIST_ROW - scroll, w - 2.0 * PAD + 12.0, HIST_ROW - 4.0)).collect()
}
fn hist_area(w: f64, top: f64) -> NSRect {
    rect(0.0, top + 30.0, w, HIST_BODY_H - 36.0)
}
fn hist_clear_rect(w: f64, top: f64) -> NSRect {
    rect(w - PAD - 100.0, top + 8.0, 100.0, 18.0)
}

/// Files page: the shelf part on top (with files / empty).
const SHELF_SEC: f64 = 118.0;
const SHELF_SEC_EMPTY: f64 = 36.0;

/// Files page: (top of the drives part, body height).
fn files_geom(notch_h: f64, shelf_n: usize, vol_n: usize, browsing: bool) -> (f64, f64) {
    if browsing {
        return (notch_h, DRIVES_BODY_H);
    }
    let sec = if shelf_n == 0 { SHELF_SEC_EMPTY } else { SHELF_SEC };
    let vols = 34.0 + vol_n.clamp(1, 3) as f64 * VOL_ROW + 8.0;
    (notch_h + sec, sec + vols)
}

/// Storage page: volumes, then a small file browser.
const DRIVES_BODY_H: f64 = 252.0;
const VOL_ROW: f64 = 50.0;
const FILE_ROW: f64 = 30.0;

/// What the storage page is browsing (shared cheaply with the frame).
struct Browse {
    root: std::path::PathBuf,
    root_name: String,
    path: std::path::PathBuf,
    entries: Result<Vec<drives::Entry>, String>,
}

fn vol_rows(w: f64, top: f64, n: usize, scroll: f64) -> Vec<NSRect> {
    (0..n).map(|i| rect(PAD - 6.0, top + 34.0 + i as f64 * VOL_ROW - scroll, w - 2.0 * PAD + 12.0, VOL_ROW - 4.0)).collect()
}
fn eject_rect(row: NSRect) -> NSRect {
    rect(row.origin.x + row.size.width - 36.0, row.origin.y + (row.size.height - 28.0) / 2.0, 28.0, 28.0)
}
fn file_rows(w: f64, top: f64, n: usize, scroll: f64) -> Vec<NSRect> {
    (0..n).map(|i| rect(PAD - 6.0, top + 44.0 + i as f64 * FILE_ROW - scroll, w - 2.0 * PAD + 12.0, FILE_ROW - 2.0)).collect()
}
/// Scrolling list area of the drives part; `bottom` = island body bottom − margin.
fn drives_area(w: f64, top: f64, bottom: f64, browsing: bool) -> NSRect {
    let y = top + if browsing { 41.0 } else { 30.0 };
    rect(0.0, y, w, (bottom - y).max(10.0))
}
fn browse_back_rect(top: f64) -> NSRect {
    rect(PAD - 10.0, top + 6.0, 30.0, 30.0)
}
fn finder_rect(w: f64, top: f64) -> NSRect {
    rect(w - PAD - 96.0, top + 9.0, 96.0, 24.0)
}
/// Claude page: usage bars + the "ask" field; taller once there's an answer.
const CLAUDE_BODY_H: f64 = 188.0;
const CLAUDE_CHAT_H: f64 = 390.0;
/// Ask capsule on the Claude page (inner coords).
fn ask_pill(w: f64, top: f64) -> NSRect {
    rect(PAD, top + 138.0, w - 2.0 * PAD, 36.0)
}
fn ask_send_rect(w: f64, top: f64) -> NSRect {
    let p = ask_pill(w, top);
    rect(p.origin.x + p.size.width - 32.0, p.origin.y + 4.0, 28.0, 28.0)
}
/// File shelf grid.
const SHELF_ITEM_W: f64 = 74.0;

/// Clipboard page: rows of recent copies.
const CLIP_ROWS: usize = 7;
const CLIP_ROW_H: f64 = 26.0;
const CLIP_BODY_H: f64 = 34.0 + CLIP_ROWS as f64 * CLIP_ROW_H + 10.0;
fn clip_rows(w: f64, top: f64, n: usize) -> Vec<NSRect> {
    (0..n.min(CLIP_ROWS))
        .map(|i| rect(PAD - 8.0, top + 32.0 + i as f64 * CLIP_ROW_H, w - 2.0 * PAD + 16.0, CLIP_ROW_H - 2.0))
        .collect()
}

/// Countdown timer (minutes presets on the timer page).
const TIMER_PRESETS: [u32; 5] = [1, 5, 10, 25, 45];
const TIMER_ORANGE: (f64, f64, f64) = (1.0, 0.62, 0.2);
/// Extra right-wing width for the countdown while the island is collapsed.
const TIMER_WING: f64 = 44.0;

#[derive(Clone, Copy, Debug)]
struct Timer {
    total: f64,
    /// seconds left when last paused / started
    left: f64,
    /// Some while running
    started: Option<Instant>,
}
impl Timer {
    fn new(secs: f64) -> Self {
        Timer { total: secs, left: secs, started: Some(Instant::now()) }
    }
    fn remaining(&self) -> f64 {
        match self.started {
            Some(s) => (self.left - s.elapsed().as_secs_f64()).max(0.0),
            None => self.left,
        }
    }
    fn running(&self) -> bool {
        self.started.is_some()
    }
}

struct TimerUi {
    presets: [NSRect; 5],
    toggle: NSRect,
    reset: NSRect,
    plus: NSRect,
    /// left column: big digits + progress
    clock: NSRect,
}
fn timer_ui(w: f64, top: f64) -> TimerUi {
    let (cw, gap) = (50.0, 6.0);
    let x0 = w - PAD - 5.0 * cw - 4.0 * gap;
    let presets = std::array::from_fn(|i| rect(x0 + i as f64 * (cw + gap), top + 22.0, cw, 30.0));
    TimerUi {
        presets,
        toggle: rect(x0, top + 66.0, 46.0, 46.0),
        reset: rect(x0 + 56.0, top + 70.0, 38.0, 38.0),
        plus: rect(x0 + 104.0, top + 74.0, 80.0, 30.0),
        clock: rect(PAD, top + 12.0, x0 - PAD - 28.0, 110.0),
    }
}

/// Extra right-wing width for the countdown (only next to other wing content;
/// on its own the timer uses the normal wings).
fn timer_wing(timer: bool, track: bool, claude: bool) -> f64 {
    if timer && (track || claude) { TIMER_WING } else { 0.0 }
}

/// Body height of the camera ("mirror") page.
const CAMERA_BODY_H: f64 = 230.0;
const WEATHER_REFRESH_SECS: f64 = 15.0 * 60.0;

/// AVCaptureSession handed to a worker thread (start/stopRunning block).
struct SendSession(Retained<AVCaptureSession>);
unsafe impl Send for SendSession {}
const CC_BLUE: (f64, f64, f64) = (0.04, 0.52, 1.0);
/// Body height when a Wi-Fi / Bluetooth list is open.
const DETAIL_BODY_H: f64 = 244.0;
const ROW_H: f64 = 32.0;

/// In-notch list opened by double-clicking a tile.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Detail {
    Wifi,
    Bluetooth,
    /// AirPlay receivers for screen mirroring
    Mirror,
}

/// Things you can click inside a detail list.
#[derive(Clone, PartialEq, Debug)]
enum Row {
    Net(String),
    Bt(String),
    AirPlay(String),
    /// "allow Location to see network names"
    LocationHint,
}

/// The panel only accepts key status while the password field is up, so it
/// never steals typing from the app you're using otherwise.
static WANT_KEY: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

define_class!(
    #[unsafe(super(NSPanel, NSWindow, NSResponder, objc2_foundation::NSObject))]
    #[thread_kind = MainThreadOnly]
    struct KeyPanel;

    impl KeyPanel {
        #[unsafe(method(canBecomeKeyWindow))]
        fn can_become_key(&self) -> bool {
            WANT_KEY.load(std::sync::atomic::Ordering::SeqCst)
        }
    }
);
const CHARGE_GREEN: (f64, f64, f64) = (0.3, 0.85, 0.45);
/// Extra width on each side while showing the "charging" banner.
const CHARGE_WING: f64 = 104.0;
const CHARGE_SECS: f64 = 3.2;
const LEVEL_WING: f64 = 140.0;
const LOW_RED: (f64, f64, f64) = (1.0, 0.36, 0.32);
/// Always-on battery readout on the right of the notch.
const BATT_W: f64 = 66.0;

const CAM_GREEN: (f64, f64, f64) = (0.2, 0.84, 0.3);

/// Short-lived banners that bulge out of the collapsed notch.
#[derive(Clone, Copy, PartialEq, Debug)]
enum Banner {
    Charging(u8),
    LowBattery(u8),
    /// volume 0..1, muted, direction (+1 louder / -1 quieter / 0)
    Volume(f64, bool, i8),
    /// brightness 0..1, direction
    Brightness(f64, i8),
    /// countdown finished (minutes it ran for)
    TimerDone(u32),
    /// USB device plugged in (true) / out (false) — details in `usb_info`
    Usb(bool),
    /// screenshot taken — details in `shot`; a card hanging under the notch
    Shot,
    /// new version: 0 offered, 1 installing, 2 failed, 3 already latest
    Update(u8),
}

impl Banner {
    /// How long it stays after the last update.
    fn secs(self) -> f64 {
        match self {
            Banner::Charging(_) => CHARGE_SECS,
            Banner::LowBattery(_) => 4.0,
            Banner::TimerDone(_) => 6.0,
            Banner::Usb(_) => 4.5,
            // stays until closed (✕) or deleted
            Banner::Shot => f64::INFINITY,
            Banner::Update(0) => 12.0,
            Banner::Update(1) => f64::INFINITY,
            Banner::Update(_) => 5.0,
            Banner::Volume(..) | Banner::Brightness(..) => 1.8,
        }
    }
    fn wing(self) -> f64 {
        match self {
            Banner::Charging(_) => CHARGE_WING,
            Banner::LowBattery(_) => CHARGE_WING + 22.0,
            Banner::TimerDone(_) => CHARGE_WING,
            Banner::Usb(_) => USB_WING,
            Banner::Shot => SHOT_WING,
            Banner::Update(_) => 170.0,
            Banner::Volume(..) | Banner::Brightness(..) => LEVEL_WING,
        }
    }
    fn is_level(self) -> bool {
        matches!(self, Banner::Volume(..) | Banner::Brightness(..))
    }
    /// glides out slowly instead of springing
    fn slow(self) -> bool {
        matches!(self, Banner::Usb(_) | Banner::Shot)
    }
}

/// Screenshot card: each side of the notch, and the part under it.
const SHOT_WING: f64 = 175.0;
const SHOT_BODY: f64 = 98.0;

/// The screenshot the card is showing.
#[derive(Clone)]
struct Shot {
    path: std::path::PathBuf,
    /// small copy for the card (and the drag image)
    thumb: Retained<NSImage>,
    /// pixels
    dims: (usize, usize),
    bytes: u64,
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum ShotBtn {
    Copy,
    Reveal,
    Trash,
    /// put the card away (the file stays)
    Close,
}

/// Card layout (inner coordinates): thumbnail, then the buttons.
fn shot_layout(w: f64, nh: f64, dims: (usize, usize)) -> (NSRect, [(ShotBtn, NSRect); 4]) {
    let th = SHOT_BODY - 20.0;
    let aspect = if dims.1 > 0 { dims.0 as f64 / dims.1 as f64 } else { 1.6 };
    let tw = (th * aspect).clamp(th * 0.6, 150.0);
    let thumb = rect(14.0, nh + 6.0, tw, th);
    let x0 = thumb.origin.x + tw + 14.0;
    let bw = ((w - 14.0 - x0) - 2.0 * 8.0) / 3.0;
    let by = nh + SHOT_BODY - 14.0 - 28.0;
    let btn = |i: usize| rect(x0 + i as f64 * (bw + 8.0), by, bw, 28.0);
    let close = rect(w - 14.0 - 22.0, (nh - 22.0) / 2.0, 22.0, 22.0);
    (thumb, [(ShotBtn::Copy, btn(0)), (ShotBtn::Reveal, btn(1)), (ShotBtn::Trash, btn(2)), (ShotBtn::Close, close)])
}

/// Load a screenshot for the card (decodes the full image once).
fn load_shot(path: &std::path::Path) -> Option<Shot> {
    let img = NSImage::initWithContentsOfFile(NSImage::alloc(), &NSString::from_str(&path.to_string_lossy()))?;
    let reps = img.representations();
    let dims = reps.firstObject().map(|r| (r.pixelsWide().max(0) as usize, r.pixelsHigh().max(0) as usize)).unwrap_or((0, 0));
    let thumb = downscale(&img, 420.0).unwrap_or(img);
    let bytes = std::fs::metadata(path).map(|m| m.len()).unwrap_or(0);
    Some(Shot { path: path.to_path_buf(), thumb, dims, bytes })
}
/// Each side of the USB banner: as wide as its text needs, within limits.
const USB_WING: f64 = 120.0;
const USB_WING_MAX: f64 = 180.0;

/// A light "bump" on Force Touch trackpads — like Apple's sliders when they
/// hit the end. (Not on clicks: the trackpad already clicks, a second tap
/// feels like a double click.)
fn bump() {
    if config::get().haptics {
        use objc2_app_kit::NSHapticFeedbackPerformer;
        objc2_app_kit::NSHapticFeedbackManager::defaultPerformer().performFeedbackPattern_performanceTime(
            objc2_app_kit::NSHapticFeedbackPattern::Alignment,
            objc2_app_kit::NSHapticFeedbackPerformanceTime::Now,
        );
    }
}

/// Did a slider just reach 0 or 100 %?
fn hit_end(old: f64, new: f64) -> bool {
    let end = |v: f64| v <= 0.0001 || v >= 0.9999;
    end(new) && !end(old)
}

/// SF Symbol sized for small buttons (11 pt).
fn small_symbol(name: &str) -> Option<Retained<NSImage>> {
    let img = NSImage::imageWithSystemSymbolName_accessibilityDescription(&NSString::from_str(name), None)?;
    let cfg = NSImageSymbolConfiguration::configurationWithPointSize_weight(11.0, unsafe { NSFontWeightMedium });
    img.imageWithSymbolConfiguration(&cfg)
}

/// Width of `text` in `font`.
fn text_width(text: &str, font: &NSFont) -> f64 {
    unsafe {
        let keys: [&NSAttributedStringKey; 1] = [NSFontAttributeName];
        let vals: [&AnyObject; 1] = [font];
        NSString::from_str(text).sizeWithAttributes(Some(&NSDictionary::from_slices(&keys, &vals))).width
    }
}

/// How wide each side of the USB banner must be for this device.
fn usb_wing(info: &usb::Info, plugged: bool) -> f64 {
    let label = if plugged { info.kind.label().to_string() } else { format!("ถอด{}แล้ว", info.kind.label()) };
    let left = 44.0 + text_width(&label, &font(13.0, unsafe { NSFontWeightSemibold })) + 10.0;
    let name = text_width(&info.name, &font(12.0, unsafe { NSFontWeightSemibold }));
    let detail = text_width(&info.detail, &font(10.5, 0.0));
    let right = 26.0 + name.max(detail);
    left.max(right).clamp(96.0, USB_WING_MAX).ceil()
}
/// How far the collapsed island bulges out on each side while hovered.
const HOVER_GROW: f64 = 14.0;

/// Things you can grab on the controls page.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Ctl {
    Wifi,
    Bluetooth,
    Dark,
    AirDrop,
    Mirror,
    Mute,
    Volume,
    Brightness,
}

struct CtlLayout {
    tiles: [(Ctl, NSRect); 5],
    vol_icon: NSRect,
    vol_track: NSRect,
    bri_icon: NSRect,
    bri_track: NSRect,
}

fn ctl_layout(w: f64, top: f64) -> CtlLayout {
    let gap = 10.0;
    let tw = (w - 2.0 * PAD - 4.0 * gap) / 5.0;
    let tile = |i: usize| rect(PAD + i as f64 * (tw + gap), top + 10.0, tw, 58.0);
    let row = |y: f64| {
        (
            rect(PAD - 2.0, y, 26.0, 24.0),
            rect(PAD + 34.0, y + 9.5, w - 2.0 * PAD - 34.0 - 46.0, 5.0),
        )
    };
    let (vol_icon, vol_track) = row(top + 80.0);
    let (bri_icon, bri_track) = row(top + 110.0);
    CtlLayout {
        tiles: [
            (Ctl::Wifi, tile(0)),
            (Ctl::Bluetooth, tile(1)),
            (Ctl::Dark, tile(2)),
            (Ctl::AirDrop, tile(3)),
            (Ctl::Mirror, tile(4)),
        ],
        vol_icon,
        vol_track,
        bri_icon,
        bri_track,
    }
}

/// Internet speed row under the sliders: (whole row, "test" button).
fn speed_row(w: f64, top: f64) -> (NSRect, NSRect) {
    let row = rect(PAD - 6.0, top + 142.0, w - 2.0 * PAD + 12.0, 32.0);
    let btn = rect(row.origin.x + row.size.width - 128.0, row.origin.y + 4.0, 122.0, 24.0);
    (row, btn)
}

/// Do we know (and can we set) the player's own volume?
fn has_player_volume(st: &State) -> bool {
    st.page == Page::Music && !st.out_open && st.mview == MView::Player && st.track.as_ref().is_some_and(|t| t.full && t.volume.is_some())
}

/// Is the song seekable right now (we know position + can command it)?
fn seekable(st: &State) -> bool {
    st.page == Page::Music && !st.out_open && st.track.as_ref().is_some_and(|t| t.full && t.duration > 0.0)
}

/// Generous hit box around a slider track.
fn slider_hit(track: NSRect) -> NSRect {
    rect(track.origin.x - 8.0, track.origin.y - 10.0, track.size.width + 16.0, track.size.height + 20.0)
}

fn slider_value(track: NSRect, x: f64) -> f64 {
    ((x - track.origin.x) / track.size.width).clamp(0.0, 1.0)
}
const CLAUDE_ORANGE: (f64, f64, f64) = (0.85, 0.47, 0.34);
/// Claude Code's own spinner glyphs, played forwards then backwards.
const SPINNER: [&str; 10] = ["·", "✢", "✳", "✶", "✻", "✽", "✻", "✶", "✳", "✢"];

fn ease_out_cubic(t: f64) -> f64 {
    1.0 - (1.0 - t).powi(3)
}

fn fmt_elapsed(secs: f64) -> String {
    let s = secs.max(0.0) as u64;
    match s {
        0..60 => format!("{s}s"),
        60..3600 => format!("{}m", s / 60),
        _ => format!("{}h", s / 3600),
    }
}

struct State {
    geo: Geometry,
    page: Page,
    page_changed: Instant,
    usage: Option<claude::Usage>,
    usage_rx: Receiver<claude::Usage>,
    /// Claude Code sessions that are working / waiting / just finished.
    sessions: Vec<status::Session>,
    status_rx: Receiver<Vec<status::Session>>,
    spin_frame: usize,
    controls: Option<controls::Controls>,
    controls_rx: Receiver<controls::Controls>,
    action_tx: Sender<controls::Action>,
    /// last time the user changed a control (ignore stale polls for a bit)
    controls_touched: Option<Instant>,
    dragging: Option<Ctl>,
    detail: Option<Detail>,
    nets: Vec<nets::Net>,
    wifi_err: Option<String>,
    scanning: bool,
    next_scan: Option<Instant>,
    mview: MView,
    queue: Option<Result<player::Queue, String>>,
    queue_loading: bool,
    queue_scroll: f64,
    queue_hover: Option<usize>,
    queue_refetch: Option<Instant>,
    /// speaker picker on the music page
    out_open: bool,
    outputs: Vec<audio::Output>,
    out_hover: Option<usize>,
    /// paired Bluetooth speakers that aren't connected (picker: tap → connect)
    out_bt: Vec<nets::BtDev>,
    /// after connecting a Bluetooth speaker: switch to it once it shows up
    out_switch_to: Option<(String, Instant)>,
    airplay: Vec<String>,
    airplay_rx: Option<Receiver<Vec<String>>>,
    mirroring: bool,
    joining: Option<String>,
    join_failed: Option<String>,
    password_for: Option<String>,
    pw_field: Option<Retained<NSSecureTextField>>,
    bt_devs: Vec<nets::BtDev>,
    bt_busy: Option<String>,
    list_scroll: f64,
    req_tx: Sender<nets::Req>,
    resp_rx: Receiver<nets::Resp>,
    location: Option<Retained<CLLocationManager>>,
    // weather
    weather: Option<weather::Weather>,
    weather_err: Option<String>,
    weather_at: Option<Instant>,
    place: Option<String>,
    coords: Option<(f64, f64)>,
    locating: bool,
    wx_tx: Sender<(f64, f64)>,
    wx_rx: Receiver<Result<weather::Weather, String>>,
    #[allow(deprecated)]
    geocoder: Option<Retained<CLGeocoder>>,
    // camera mirror
    cam_session: Option<Retained<AVCaptureSession>>,
    cam_view: Option<Retained<NSView>>,
    cam_on: bool,
    cam_denied: bool,
    cam_asked: bool,
    /// Dragging the player's volume slider (0..1)
    vol_drag: Option<f64>,
    /// Just set the player volume — trust this over stale polls briefly
    vol_target: Option<(f64, Instant)>,
    vol_hover: bool,
    /// Volume before muting via the speaker icon
    vol_before_mute: f64,
    /// Heavily blurred artwork for the music page background
    art_blur: Option<Retained<NSImage>>,
    /// Dragging the song's progress bar: fraction 0..1
    seek_drag: Option<f64>,
    /// Just seeked to (seconds, when) — trust this over stale polls briefly
    seek_target: Option<(f64, Instant)>,
    bar_hover: bool,
    /// clickCount of the mouseDown being handled (2 = double-click)
    click_count: isize,
    /// A tile toggle waiting to see whether a double-click follows.
    pending_tile: Option<(Ctl, Instant)>,
    /// files are being dragged over the island
    drop_hover: bool,
    /// Collapsed island currently shows the side "wings" (vs. just the notch).
    wings: bool,
    // ask Claude
    ask_tx: Sender<ask::Question>,
    ask_rx: Receiver<Result<ask::Answer, String>>,
    ask_session: Option<String>,
    ask_q: Option<String>,
    ask_answer: Option<String>,
    ask_pending: bool,
    ask_field: Option<Retained<NSTextField>>,
    ask_view: Option<Retained<NSScrollView>>,
    /// "copy the answer" button over the answer's top-right corner
    ask_copy: Option<Retained<objc2_app_kit::NSButton>>,
    // file shelf
    shelf: Vec<std::path::PathBuf>,
    /// while dragging files over the island: true = the shelf half
    drop_to_shelf: bool,
    /// mouse went down on a shelf item (index, where)
    shelf_press: Option<(usize, NSPoint)>,
    shelf_hover: Option<usize>,
    /// file being dragged out of the shelf
    shelf_dragging: Option<std::path::PathBuf>,
    /// Real plan limits from the Claude account (week / 5h %).
    limits: Option<Result<claude_api::Limits, String>>,
    limits_rx: Receiver<Result<claude_api::Limits, String>>,
    limits_poke: Sender<()>,
    limits_poked: Option<Instant>,
    /// CPU / RAM / temperature for the strip next to the battery.
    sys: Option<sysinfo::Stats>,
    sys_rx: Receiver<sysinfo::Stats>,
    /// last speed test: result or error
    speed: Option<Result<netspeed::TestResult, String>>,
    /// a test is running since…
    speed_since: Option<Instant>,
    speed_rx: Option<Receiver<Result<netspeed::TestResult, String>>>,
    /// Live system-audio tap for the equaliser (only while music plays).
    tap: Option<tap::Tap>,
    tap_failed_at: Option<Instant>,
    tap_idle_since: Option<Instant>,
    /// logged once when real audio first arrives (diagnostics)
    tap_heard: bool,
    /// smoothed bar heights and per-band auto-gain peaks
    eq_levels: [f64; 4],
    eq_peak: [f64; 4],
    /// Cursor is over the collapsed island (it bulges out a little).
    hovering: bool,
    /// Apps using the microphone / whether a camera is on.
    privacy: privacy::Privacy,
    privacy_rx: Receiver<privacy::Privacy>,
    /// Last time something was happening (music playing / Claude working).
    last_active: Instant,
    /// "Charging" banner: when it started + battery percent
    /// (banner, shown since, last updated)
    banner: Option<(Banner, Instant, Instant)>,
    on_ac: bool,
    /// last seen output volume / mute, display brightness (for the HUD)
    last_volume: Option<(f32, bool)>,
    last_brightness: Option<f64>,
    hud_poll: u32,
    /// RGB border: (container masked to a ring, the ring mask, rotating rainbow)
    border: Option<GlowLayers>,
    /// screen-edge glow: a click-through window over the whole display
    edge: Option<(Retained<NSWindow>, Vec<GlowLayers>)>,
    /// style+colour currently on the border layer (to skip re-setting it)
    border_key: String,
    timer: Option<Timer>,
    /// last preset used (minutes) — what ▶ starts with
    timer_last: u32,
    timer_shown: i64,
    timer_done: Option<Instant>,
    /// the USB device the current USB banner is about
    usb_info: Option<usb::Info>,
    usb_wing: f64,
    /// when the last USB banner ended (to fold it away slowly)
    usb_until: Option<Instant>,
    shot: Option<Shot>,
    shot_rx: Receiver<std::path::PathBuf>,
    /// thumbnail pressed (drag it out, or click to open)
    shot_press: Option<NSPoint>,
    shot_hover: Option<ShotBtn>,
    shot_msg: Option<(String, Instant)>,
    /// screen choice the island was placed with (config "display")
    display: String,
    /// offered update, and what the update banner says
    update: Option<updater::Update>,
    update_msg: String,
    update_rx: Receiver<updater::Update>,
    /// manual "check for updates" result
    update_check_rx: Option<Receiver<Result<Option<updater::Update>, String>>>,
    /// download in progress → the new Notch.app
    update_job: Option<Receiver<Result<std::path::PathBuf, String>>>,
    /// newest first
    history: Vec<HistItem>,
    hist_unseen: usize,
    hist_scroll: f64,
    hist_hover: Option<usize>,
    /// clipboard history, newest first (memory only)
    clip: Vec<(String, Instant)>,
    clip_change: isize,
    clip_hover: Option<usize>,
    clip_copied: Option<Instant>,
    drives: Vec<drives::Volume>,
    browse: Option<std::rc::Rc<Browse>>,
    drive_scroll: f64,
    drive_hover: Option<usize>,
    /// last volume refresh (every 2 s while the page is open)
    drives_at: Option<Instant>,
    drive_msg: Option<(String, Instant)>,
    ejecting: Option<std::path::PathBuf>,
    eject_rx: Option<Receiver<Result<(), String>>>,
    /// USB-drive banner was clicked: open the new drive once it's listed
    open_drive_next: bool,
    /// lowest battery level we've already warned about (100 = none)
    low_warned: u8,
    expanded: bool,
    track: Option<Track>,
    track_at: Instant,
    art: Option<Retained<NSImage>>,
    accent: (f64, f64, f64),
    app_icon: Option<(App, Retained<NSImage>)>,
    hover: Option<Btn>,
    pressed: Option<(Btn, Instant)>,
    /// After a play/pause click, show this state until the player catches up
    /// (Chrome keeps its audio running for a moment after pausing).
    optimistic: Option<(bool, Instant)>,
    /// Play-state the button currently shows + when it last changed (morph).
    shown_playing: bool,
    glyph_changed: Option<(bool, Instant)>,
    /// When the island last opened (for click debounce / animation grace).
    expanded_at: Instant,
    symbols: HashMap<String, Retained<NSImage>>,
    started: Instant,
    cmd_tx: Sender<Cmd>,
    msg_rx: Receiver<Msg>,
    window: Option<Retained<NSPanel>>,
}

struct Ivars {
    state: RefCell<State>,
}

define_class!(
    #[unsafe(super = NSView)]
    #[thread_kind = MainThreadOnly]
    #[ivars = Ivars]
    struct NotchView;

    unsafe impl NSObjectProtocol for NotchView {}

    // dragging files *out* of the shelf
    unsafe impl NSDraggingSource for NotchView {
        #[unsafe(method(draggingSession:sourceOperationMaskForDraggingContext:))]
        fn source_mask(&self, _session: &NSDraggingSession, _ctx: NSDraggingContext) -> NSDragOperation {
            NSDragOperation::Copy | NSDragOperation::Move | NSDragOperation::Generic
        }

        #[unsafe(method(draggingSession:endedAtPoint:operation:))]
        fn drag_ended(&self, _session: &NSDraggingSession, _at: NSPoint, op: NSDragOperation) {
            let done = self.ivars().state.borrow_mut().shelf_dragging.take();
            if let Some(path) = done.filter(|_| op != NSDragOperation::None) {
                // dropped somewhere → it's off the shelf now
                let mut st = self.ivars().state.borrow_mut();
                st.shelf.retain(|p| *p != path);
                shelf::save(&st.shelf);
                drop(st);
                self.setNeedsDisplay(true);
            }
        }
    }

    impl NotchView {
        #[unsafe(method(isFlipped))]
        fn is_flipped(&self) -> bool {
            true
        }

        #[unsafe(method(acceptsFirstMouse:))]
        fn accepts_first_mouse(&self, _e: Option<&NSEvent>) -> bool {
            true
        }

        #[unsafe(method(drawRect:))]
        fn draw_rect(&self, dirty: NSRect) {
            self.draw(dirty);
        }

        #[unsafe(method(mouseDown:))]
        fn mouse_down(&self, event: &NSEvent) {
            let p = self.inner_point(event);
            self.ivars().state.borrow_mut().click_count = event.clickCount();
            self.clicked(p);
        }

        #[unsafe(method(mouseDragged:))]
        fn mouse_dragged(&self, event: &NSEvent) {
            let p = self.inner_point(event);
            let seeking = self.ivars().state.borrow().seek_drag.is_some();
            let vol = self.ivars().state.borrow().vol_drag.is_some();
            let shot_press = self.ivars().state.borrow().shot_press;
            if let Some(start) = shot_press {
                if (p.x - start.x).abs() + (p.y - start.y).abs() > 4.0 {
                    self.ivars().state.borrow_mut().shot_press = None;
                    self.shot_drag_out(event);
                }
                return;
            }
            let press = self.ivars().state.borrow().shelf_press;
            if let Some((idx, start)) = press {
                if (p.x - start.x).abs() + (p.y - start.y).abs() > 4.0 {
                    self.ivars().state.borrow_mut().shelf_press = None;
                    self.shelf_drag_out(idx, event);
                }
                return;
            }
            if vol {
                let l = layout(self.inner_width(), self.ivars().state.borrow().geo.notch_h);
                let v = slider_value(l.vol_track, p.x);
                let mut st = self.ivars().state.borrow_mut();
                if st.vol_drag.is_some_and(|old| hit_end(old, v)) {
                    bump();
                }
                st.vol_drag = Some(v);
                let _ = st.cmd_tx.send(Cmd::SetVolume(v));
                drop(st);
                self.setNeedsDisplay(true);
            } else if seeking {
                let l = layout(self.inner_width(), self.ivars().state.borrow().geo.notch_h);
                self.ivars().state.borrow_mut().seek_drag = Some(slider_value(l.bar, p.x));
                self.setNeedsDisplay(true);
            } else {
                self.drag_to(p);
            }
        }

        #[unsafe(method(mouseUp:))]
        fn mouse_up(&self, _event: &NSEvent) {
            // a click (no drag) on the screenshot opens it
            let shot = self.ivars().state.borrow_mut().shot_press.take();
            if shot.is_some() {
                let path = self.ivars().state.borrow().shot.as_ref().map(|s| s.path.clone());
                if let Some(path) = path {
                    NSWorkspace::sharedWorkspace().openURL(&NSURL::fileURLWithPath(&NSString::from_str(&path.to_string_lossy())));
                }
                return;
            }
            // a click (no drag) on a shelf item opens it
            let press = self.ivars().state.borrow_mut().shelf_press.take();
            if let Some((idx, _)) = press {
                let path = self.ivars().state.borrow().shelf.get(idx).cloned();
                if let Some(path) = path {
                    let url = NSURL::fileURLWithPath(&NSString::from_str(&path.to_string_lossy()));
                    NSWorkspace::sharedWorkspace().openURL(&url);
                }
                return;
            }
            let mut st = self.ivars().state.borrow_mut();
            st.dragging = None;
            if let Some(v) = st.vol_drag.take() {
                if let Some(t) = st.track.as_mut() {
                    t.volume = Some(v);
                }
                st.vol_target = Some((v, Instant::now()));
            }
            if let Some(frac) = st.seek_drag.take() {
                let dur = st.track.as_ref().map(|t| t.duration).unwrap_or(0.0);
                let secs = frac * dur;
                if let Some(t) = st.track.as_mut() {
                    t.position = secs;
                }
                st.track_at = Instant::now();
                st.seek_target = Some((secs, Instant::now()));
                let _ = st.cmd_tx.send(Cmd::Seek(secs));
                drop(st);
                self.setNeedsDisplay(true);
            }
        }

        // ----- drag files onto the notch → AirDrop -----
        #[unsafe(method(draggingEntered:))]
        fn dragging_entered(&self, sender: &ProtocolObject<dyn NSDraggingInfo>) -> NSDragOperation {
            if dragged_files(sender).is_empty() {
                return NSDragOperation::None;
            }
            if self.ivars().state.borrow().shelf_dragging.is_some() {
                return NSDragOperation::None; // our own drag-out passing over
            }
            let expanded = {
                let mut st = self.ivars().state.borrow_mut();
                st.drop_hover = true;
                st.expanded
            };
            if !expanded {
                self.set_expanded(true);
            }
            self.update_drop_side(sender);
            self.setNeedsDisplay(true);
            NSDragOperation::Copy
        }

        #[unsafe(method(draggingUpdated:))]
        fn dragging_updated(&self, sender: &ProtocolObject<dyn NSDraggingInfo>) -> NSDragOperation {
            if self.ivars().state.borrow().shelf_dragging.is_some() {
                return NSDragOperation::None;
            }
            self.update_drop_side(sender);
            NSDragOperation::Copy
        }

        #[unsafe(method(draggingExited:))]
        fn dragging_exited(&self, _sender: Option<&ProtocolObject<dyn NSDraggingInfo>>) {
            self.ivars().state.borrow_mut().drop_hover = false;
            self.setNeedsDisplay(true);
        }

        #[unsafe(method(performDragOperation:))]
        fn perform_drag(&self, sender: &ProtocolObject<dyn NSDraggingInfo>) -> bool {
            self.ivars().state.borrow_mut().drop_hover = false;
            self.setNeedsDisplay(true);
            let files = dragged_files(sender);
            // (no early `return` here: define_class! rewrites bool returns)
            if files.is_empty() {
                false
            } else if self.ivars().state.borrow().drop_to_shelf {
                self.add_to_shelf(&files);
                true
            } else {
                airdrop(self.mtm(), &files)
            }
        }

        /// Return in the "ask Claude" field.
        #[unsafe(method(copyAnswer:))]
        fn copy_answer_action(&self, _sender: Option<&AnyObject>) {
            self.copy_answer();
        }

        #[unsafe(method(askSubmit:))]
        fn ask_submit_action(&self, _sender: Option<&AnyObject>) {
            self.ask_submit();
        }

        #[unsafe(method(scrollWheel:))]
        fn scroll_wheel(&self, event: &NSEvent) {
            let k = if event.hasPreciseScrollingDeltas() { 1.0 } else { 10.0 };
            let dy = event.scrollingDeltaY() * k;
            if self.ivars().state.borrow().detail.is_some() {
                self.scroll_list(dy);
            } else {
                let page = self.ivars().state.borrow().page;
                if page == Page::History {
                    let mut st = self.ivars().state.borrow_mut();
                    let max = (st.history.len() as f64 * HIST_ROW + 8.0 - (HIST_BODY_H - 36.0)).max(0.0);
                    st.hist_scroll = (st.hist_scroll - dy).clamp(0.0, max);
                    drop(st);
                    self.setNeedsDisplay(true);
                } else if page == Page::Drives {
                    self.scroll_drives(dy);
                } else {
                    self.scroll_mview(dy);
                }
            }
        }

        /// Return in the password field.
        #[unsafe(method(submitPassword:))]
        fn submit_password_action(&self, _sender: Option<&AnyObject>) {
            self.submit_password();
        }

        /// Esc while typing → cancel.
        #[unsafe(method(cancelOperation:))]
        fn cancel_operation(&self, _sender: Option<&AnyObject>) {
            if self.ivars().state.borrow().password_for.is_some() {
                self.hide_password_field();
                self.ivars().state.borrow_mut().password_for = None;
            } else {
                // Esc in the ask field → start a new conversation
                self.ask_reset();
            }
            self.setNeedsDisplay(true);
        }

        #[unsafe(method(rightMouseDown:))]
        fn right_mouse_down(&self, event: &NSEvent) {
            // Right-click → small menu: Settings… / Quit
            let mtm = self.mtm();
            let menu = NSMenu::new(mtm);
            let item = |title: &str, action, target: Option<&AnyObject>| {
                let i = unsafe {
                    NSMenuItem::initWithTitle_action_keyEquivalent(
                        NSMenuItem::alloc(mtm), &NSString::from_str(title), Some(action), &NSString::from_str(""))
                };
                unsafe { i.setTarget(target) };
                i
            };
            menu.addItem(&item("ตั้งค่า Notch…", sel!(openSettings:), Some(self)));
            menu.addItem(&item(&format!("ตรวจหาอัปเดต (ตอนนี้ v{})", updater::current()), sel!(checkUpdate:), Some(self)));
            menu.addItem(&NSMenuItem::separatorItem(mtm));
            menu.addItem(&item("ออกจาก Notch", sel!(quitApp:), Some(self)));
            NSMenu::popUpContextMenu_withEvent_forView(&menu, event, self);
        }

        #[unsafe(method(quitApp:))]
        fn quit_app_action(&self, _sender: Option<&AnyObject>) {
            settings::quit_app(self.mtm());
        }

        #[unsafe(method(checkUpdate:))]
        fn check_update(&self, _sender: Option<&AnyObject>) {
            let (tx, rx) = mpsc::channel();
            std::thread::spawn(move || {
                let _ = tx.send(updater::check());
            });
            self.ivars().state.borrow_mut().update_check_rx = Some(rx);
        }

        #[unsafe(method(openSettings:))]
        fn open_settings(&self, _sender: Option<&AnyObject>) {
            settings::show(self.mtm());
        }

        #[unsafe(method(mouseMoved:))]
        fn mouse_moved(&self, event: &NSEvent) {
            let p = self.inner_point(event);
            let on_bar = {
                let st = self.ivars().state.borrow();
                st.expanded && seekable(&st) && contains(slider_hit(layout(self.inner_width(), st.geo.notch_h).bar), p)
            };
            let on_vol = {
                let st = self.ivars().state.borrow();
                let l = layout(self.inner_width(), st.geo.notch_h);
                st.expanded && has_player_volume(&st) && (contains(slider_hit(l.vol_track), p) || contains(l.vol_icon, p))
            };
            if on_vol != self.ivars().state.borrow().vol_hover {
                self.ivars().state.borrow_mut().vol_hover = on_vol;
                self.setNeedsDisplay(true);
            }
            if on_bar != self.ivars().state.borrow().bar_hover {
                self.ivars().state.borrow_mut().bar_hover = on_bar;
                self.setNeedsDisplay(true);
            }
            let sh = {
                let st = self.ivars().state.borrow();
                if st.expanded && st.page == Page::Drives && st.browse.is_none() {
                    shelf_rects(self.inner_width(), st.geo.notch_h, st.shelf.len()).iter().position(|r| contains(*r, p))
                } else {
                    None
                }
            };
            if sh != self.ivars().state.borrow().shelf_hover {
                self.ivars().state.borrow_mut().shelf_hover = sh;
                self.setNeedsDisplay(true);
            }
            let qh = {
                let st = self.ivars().state.borrow();
                if st.expanded && st.page == Page::Music && st.mview == MView::Queue && !st.out_open && p.y > st.geo.notch_h + 44.0 {
                    let n = st.queue.as_ref().and_then(|q| q.as_ref().ok()).map(|q| q.items.len()).unwrap_or(0);
                    queue_rows(self.inner_width(), st.geo.notch_h, n, st.queue_scroll).iter().position(|r| contains(*r, p))
                } else {
                    None
                }
            };
            if qh != self.ivars().state.borrow().queue_hover {
                self.ivars().state.borrow_mut().queue_hover = qh;
                self.setNeedsDisplay(true);
            }
            let oh = {
                let st = self.ivars().state.borrow();
                if st.expanded && st.page == Page::Music && st.out_open {
                    out_rows(self.inner_width(), st.geo.notch_h, st.outputs.len() + st.out_bt.len()).iter().position(|r| contains(*r, p))
                } else {
                    None
                }
            };
            if oh != self.ivars().state.borrow().out_hover {
                self.ivars().state.borrow_mut().out_hover = oh;
                self.setNeedsDisplay(true);
            }
            let hh = {
                let st = self.ivars().state.borrow();
                if st.expanded && st.page == Page::History && contains(hist_area(self.inner_width(), st.geo.notch_h), p) {
                    hist_rows(self.inner_width(), st.geo.notch_h, st.history.len(), st.hist_scroll)
                        .iter()
                        .position(|r| contains(*r, p))
                        .filter(|i| st.history[*i].action != HistAction::None)
                } else {
                    None
                }
            };
            if hh != self.ivars().state.borrow().hist_hover {
                self.ivars().state.borrow_mut().hist_hover = hh;
                self.setNeedsDisplay(true);
            }
            let sh = {
                let st = self.ivars().state.borrow();
                match (&st.shot, st.expanded, st.banner) {
                    (Some(shot), false, Some((Banner::Shot, ..))) => {
                        let (_, btns) = shot_layout(self.inner_width(), st.geo.notch_h, shot.dims);
                        btns.iter().find(|(_, r)| contains(*r, p)).map(|(b, _)| *b)
                    }
                    _ => None,
                }
            };
            if sh != self.ivars().state.borrow().shot_hover {
                self.ivars().state.borrow_mut().shot_hover = sh;
                self.setNeedsDisplay(true);
            }
            let dh = {
                let st = self.ivars().state.borrow();
                if st.expanded && st.page == Page::Drives {
                    let w = self.inner_width();
                    let (top, body) = files_geom(st.geo.notch_h, st.shelf.len(), st.drives.len(), st.browse.is_some());
                    let area = drives_area(w, top, st.geo.notch_h + body - 6.0, st.browse.is_some());
                    match &st.browse {
                        _ if !contains(area, p) => None,
                        Some(b) => {
                            let n = b.entries.as_ref().map(|e| e.len()).unwrap_or(0);
                            file_rows(w, top, n, st.drive_scroll).iter().position(|r| contains(*r, p))
                        }
                        None => vol_rows(w, top, st.drives.len(), st.drive_scroll).iter().position(|r| contains(*r, p)),
                    }
                } else {
                    None
                }
            };
            if dh != self.ivars().state.borrow().drive_hover {
                self.ivars().state.borrow_mut().drive_hover = dh;
                self.setNeedsDisplay(true);
            }
            let ch = {
                let st = self.ivars().state.borrow();
                if st.expanded && st.page == Page::Clipboard {
                    clip_rows(self.inner_width(), st.geo.notch_h, st.clip.len()).iter().position(|r| contains(*r, p))
                } else {
                    None
                }
            };
            if ch != self.ivars().state.borrow().clip_hover {
                self.ivars().state.borrow_mut().clip_hover = ch;
                self.setNeedsDisplay(true);
            }
            let hover = self.button_at(p);
            let changed = {
                let mut st = self.ivars().state.borrow_mut();
                let c = st.hover != hover;
                st.hover = hover;
                c
            };
            if changed {
                self.setNeedsDisplay(true);
            }
        }

        #[unsafe(method(mouseExited:))]
        fn mouse_exited(&self, _event: &NSEvent) {
            // Only clear hover here. Collapsing is decided in `tick` from the
            // real cursor position: tracking-area exit events fire spuriously
            // while the window is resizing, and when the cursor is pinned to
            // the very top edge of the screen (exactly on the window's edge).
            self.ivars().state.borrow_mut().hover = None;
            self.setNeedsDisplay(true);
        }
    }
);

// ---------- small helpers ----------
fn rect(x: f64, y: f64, w: f64, h: f64) -> NSRect {
    NSRect::new(NSPoint::new(x, y), NSSize::new(w, h))
}

fn contains(r: NSRect, p: NSPoint) -> bool {
    p.x >= r.origin.x
        && p.x <= r.origin.x + r.size.width
        && p.y >= r.origin.y
        && p.y <= r.origin.y + r.size.height
}

fn center(r: NSRect) -> NSPoint {
    NSPoint::new(r.origin.x + r.size.width / 2.0, r.origin.y + r.size.height / 2.0)
}

fn white(alpha: f64) -> Retained<NSColor> {
    NSColor::colorWithWhite_alpha(1.0, alpha)
}

fn rgb((r, g, b): (f64, f64, f64), alpha: f64) -> Retained<NSColor> {
    NSColor::colorWithSRGBRed_green_blue_alpha(r, g, b, alpha)
}

fn fill_round(r: NSRect, radius: f64, color: &NSColor) {
    color.setFill();
    NSBezierPath::bezierPathWithRoundedRect_xRadius_yRadius(r, radius, radius).fill();
}

fn fill_circle(c: NSPoint, radius: f64, color: &NSColor) {
    color.setFill();
    NSBezierPath::bezierPathWithOvalInRect(rect(
        c.x - radius,
        c.y - radius,
        2.0 * radius,
        2.0 * radius,
    ))
    .fill();
}

fn draw_image(img: &NSImage, dst: NSRect, src: NSRect, alpha: f64) {
    unsafe {
        img.drawInRect_fromRect_operation_fraction_respectFlipped_hints(
            dst,
            src,
            NSCompositingOperation::SourceOver,
            alpha,
            true,
            None,
        );
    }
}

/// Draw an image centred in `r` at its natural size × `scale`.
fn draw_centered(img: &NSImage, r: NSRect, alpha: f64, scale: f64) {
    let s = img.size();
    let (w, h) = (s.width * scale, s.height * scale);
    let c = center(r);
    draw_image(img, rect(c.x - w / 2.0, c.y - h / 2.0, w, h), NSRect::ZERO, alpha);
}

/// Source rect that crops the image to a centred square ("aspect fill").
fn square_crop(img: &NSImage) -> NSRect {
    let s = img.size();
    let side = s.width.min(s.height);
    rect((s.width - side) / 2.0, (s.height - side) / 2.0, side, side)
}

fn draw_artwork(img: &NSImage, dst: NSRect, radius: f64, alpha: f64) {
    NSGraphicsContext::saveGraphicsState_class();
    NSBezierPath::bezierPathWithRoundedRect_xRadius_yRadius(dst, radius, radius).addClip();
    draw_image(img, dst, square_crop(img), alpha);
    NSGraphicsContext::restoreGraphicsState_class();
    // hairline border so dark artwork doesn't melt into the black body
    white(0.12 * alpha).setStroke();
    let border = NSBezierPath::bezierPathWithRoundedRect_xRadius_yRadius(
        rect(
            dst.origin.x + 0.25,
            dst.origin.y + 0.25,
            dst.size.width - 0.5,
            dst.size.height - 0.5,
        ),
        radius,
        radius,
    );
    border.setLineWidth(0.5);
    border.stroke();
}

fn draw_text(text: &str, r: NSRect, font: &NSFont, color: &NSColor, align: NSTextAlignment) {
    let para = NSMutableParagraphStyle::new();
    para.setLineBreakMode(NSLineBreakMode::ByTruncatingTail);
    para.setAlignment(align);
    unsafe {
        let keys: [&NSAttributedStringKey; 3] = [
            NSFontAttributeName,
            NSForegroundColorAttributeName,
            NSParagraphStyleAttributeName,
        ];
        let vals: [&AnyObject; 3] = [font, color, &para];
        let attrs = NSDictionary::from_slices(&keys, &vals);
        NSString::from_str(text).drawInRect_withAttributes(r, Some(&attrs));
    }
}

fn font(size: f64, weight: f64) -> Retained<NSFont> {
    NSFont::systemFontOfSize_weight(size, weight)
}

fn fmt_time(secs: f64) -> String {
    let s = secs.max(0.0) as u64;
    format!("{}:{:02}", s / 60, s % 60)
}

/// Soft, Apple-Music-like backdrop: sample the artwork down to 12×12, then
/// rebuild a wide image with smooth (smoothstep-bilinear) interpolation so
/// it reads as a blurred colour field with no visible pixels.
/// Redraw `img` so its longer side is at most `max_px` pixels (None if it
/// already is).
fn downscale(img: &NSImage, max_px: f64) -> Option<Retained<NSImage>> {
    let s = img.size();
    let longest = s.width.max(s.height);
    if longest <= max_px || longest <= 0.0 {
        return None;
    }
    let k = max_px / longest;
    let (w, h) = ((s.width * k).round() as usize, (s.height * k).round() as usize);
    let rep = unsafe {
        NSBitmapImageRep::initWithBitmapDataPlanes_pixelsWide_pixelsHigh_bitsPerSample_samplesPerPixel_hasAlpha_isPlanar_colorSpaceName_bytesPerRow_bitsPerPixel(
            NSBitmapImageRep::alloc(), std::ptr::null_mut(), w as isize, h as isize, 8, 4, true, false,
            NSDeviceRGBColorSpace, (w * 4) as isize, 32,
        )
    }?;
    let ctx = NSGraphicsContext::graphicsContextWithBitmapImageRep(&rep)?;
    NSGraphicsContext::saveGraphicsState_class();
    NSGraphicsContext::setCurrentContext(Some(&ctx));
    ctx.setImageInterpolation(NSImageInterpolation::High);
    img.drawInRect_fromRect_operation_fraction(rect(0.0, 0.0, w as f64, h as f64), NSRect::ZERO, NSCompositingOperation::Copy, 1.0);
    ctx.flushGraphics();
    NSGraphicsContext::restoreGraphicsState_class();
    let out = NSImage::initWithSize(NSImage::alloc(), NSSize::new(w as f64, h as f64));
    out.addRepresentation(&rep);
    Some(out)
}

fn blurred(img: &NSImage) -> Option<Retained<NSImage>> {
    const N: usize = 12;
    const W: usize = 192;
    const H: usize = 80;
    let make_rep = |w: usize, h: usize| unsafe {
        NSBitmapImageRep::initWithBitmapDataPlanes_pixelsWide_pixelsHigh_bitsPerSample_samplesPerPixel_hasAlpha_isPlanar_colorSpaceName_bytesPerRow_bitsPerPixel(
            NSBitmapImageRep::alloc(), std::ptr::null_mut(), w as isize, h as isize, 8, 4, true, false,
            NSDeviceRGBColorSpace, (w * 4) as isize, 32,
        )
    };
    // 1. tiny sample
    let small = make_rep(N, N)?;
    let ctx = NSGraphicsContext::graphicsContextWithBitmapImageRep(&small)?;
    NSGraphicsContext::saveGraphicsState_class();
    NSGraphicsContext::setCurrentContext(Some(&ctx));
    ctx.setImageInterpolation(NSImageInterpolation::High);
    img.drawInRect_fromRect_operation_fraction(rect(0.0, 0.0, N as f64, N as f64), square_crop(img), NSCompositingOperation::Copy, 1.0);
    ctx.flushGraphics();
    NSGraphicsContext::restoreGraphicsState_class();
    let src = small.bitmapData();
    if src.is_null() {
        return None;
    }
    let src = unsafe { std::slice::from_raw_parts(src, N * N * 4) };

    // 2. smooth upscale into a wide image
    let big = make_rep(W, H)?;
    let dst = big.bitmapData();
    if dst.is_null() {
        return None;
    }
    let dst = unsafe { std::slice::from_raw_parts_mut(dst, W * H * 4) };
    let smooth = |t: f64| t * t * (3.0 - 2.0 * t);
    for y in 0..H {
        // use the middle band of the (square) artwork for the wide backdrop
        let sy = (0.2 + 0.6 * y as f64 / (H - 1) as f64) * (N - 1) as f64;
        let (y0, fy) = (sy.floor() as usize, smooth(sy.fract()));
        let y1 = (y0 + 1).min(N - 1);
        for x in 0..W {
            let sx = x as f64 / (W - 1) as f64 * (N - 1) as f64;
            let (x0, fx) = (sx.floor() as usize, smooth(sx.fract()));
            let x1 = (x0 + 1).min(N - 1);
            for c in 0..4 {
                let p = |xx: usize, yy: usize| src[(yy * N + xx) * 4 + c] as f64;
                let top = p(x0, y0) * (1.0 - fx) + p(x1, y0) * fx;
                let bot = p(x0, y1) * (1.0 - fx) + p(x1, y1) * fx;
                dst[(y * W + x) * 4 + c] = (top * (1.0 - fy) + bot * fy).round() as u8;
            }
        }
    }
    let out = NSImage::initWithSize(NSImage::alloc(), NSSize::new(W as f64, H as f64));
    out.addRepresentation(&big);
    Some(out)
}

/// Pick a vivid accent colour from the artwork (like Apple Music does).
fn accent_from(img: &NSImage) -> Option<(f64, f64, f64)> {
    const N: isize = 16;
    let rep = unsafe {
        NSBitmapImageRep::initWithBitmapDataPlanes_pixelsWide_pixelsHigh_bitsPerSample_samplesPerPixel_hasAlpha_isPlanar_colorSpaceName_bytesPerRow_bitsPerPixel(
            NSBitmapImageRep::alloc(),
            std::ptr::null_mut(),
            N,
            N,
            8,
            4,
            true,
            false,
            NSDeviceRGBColorSpace,
            0,
            0,
        )
    }?;
    let ctx = NSGraphicsContext::graphicsContextWithBitmapImageRep(&rep)?;
    NSGraphicsContext::saveGraphicsState_class();
    NSGraphicsContext::setCurrentContext(Some(&ctx));
    img.drawInRect_fromRect_operation_fraction(
        rect(0.0, 0.0, N as f64, N as f64),
        square_crop(img),
        NSCompositingOperation::Copy,
        1.0,
    );
    ctx.flushGraphics();
    NSGraphicsContext::restoreGraphicsState_class();

    let data = rep.bitmapData();
    if data.is_null() {
        return None;
    }
    let row = rep.bytesPerRow() as usize;
    let (mut sr, mut sg, mut sb, mut sw) = (0.0, 0.0, 0.0, 0.0);
    for y in 0..N as usize {
        for x in 0..N as usize {
            let p = unsafe { std::slice::from_raw_parts(data.add(y * row + x * 4), 4) };
            let (r, g, b) = (p[0] as f64 / 255.0, p[1] as f64 / 255.0, p[2] as f64 / 255.0);
            let max = r.max(g).max(b);
            let min = r.min(g).min(b);
            let sat = if max > 0.0 { (max - min) / max } else { 0.0 };
            // favour saturated, not-too-dark pixels
            let w = 0.02 + (sat * max).powi(2);
            sr += r * w;
            sg += g * w;
            sb += b * w;
            sw += w;
        }
    }
    let (r, g, b) = (sr / sw, sg / sw, sb / sw);
    let max = r.max(g).max(b).max(1e-3);
    let min = r.min(g).min(b);
    if (max - min) / max < 0.12 {
        return Some(DEFAULT_ACCENT); // greyscale art → soft white accent
    }
    // normalise brightness so the accent always reads on black
    let k = 0.95 / max;
    let lift = |c: f64| (c * k) * 0.85 + 0.15;
    Some((lift(r), lift(g), lift(b)))
}

/// Pick an SF Symbol from a Bluetooth device's name.
fn bt_icon(name: &str) -> &'static str {
    let n = name.to_lowercase();
    if n.contains("airpods") {
        "airpods"
    } else if n.contains("ipad") {
        "ipad"
    } else if n.contains("iphone") {
        "iphone"
    } else if n.contains("keyboard") || n.contains("คีย์บอร์ด") {
        "keyboard"
    } else if n.contains("mouse") || n.contains("เมาส์") {
        "computermouse"
    } else if n.contains("trackpad") {
        "rectangle.and.hand.point.up.left"
    } else if n.contains("watch") {
        "applewatch"
    } else if n.contains("speaker") || n.contains("homepod") || n.contains("bose") || n.contains("jbl") {
        "hifispeaker"
    } else if n.contains("buds") || n.contains("headphone") || n.contains("wh-") || n.contains("wf-") {
        "headphones"
    } else {
        "dot.radiowaves.left.and.right"
    }
}

/// Width of the mic / camera indicator group on the left wing.
fn privacy_width(p: &privacy::Privacy) -> f64 {
    if p.is_empty() {
        return 0.0;
    }
    if p.camera { 28.0 } else { 0.0 }
}

/// Item rects of the shelf grid (one row; extra items are summarised).
fn shelf_rects(w: f64, top: f64, n: usize) -> Vec<NSRect> {
    let cols = ((w - 2.0 * PAD + 6.0) / (SHELF_ITEM_W + 6.0)).floor().max(1.0) as usize;
    (0..n.min(cols))
        .map(|i| rect(PAD + i as f64 * (SHELF_ITEM_W + 6.0), top + 34.0, SHELF_ITEM_W, 76.0))
        .collect()
}

fn shelf_clear_rect(w: f64, top: f64) -> NSRect {
    rect(w - PAD - 120.0, top + 10.0, 120.0, 16.0)
}

/// Up-next rows (music page), before clipping.
fn queue_rows(w: f64, top: f64, n: usize, scroll: f64) -> Vec<NSRect> {
    let p = split_panel(w, top);
    (0..n).map(|i| rect(p.origin.x - 8.0, top + 46.0 + i as f64 * Q_ROW_H - scroll, p.size.width + 8.0, Q_ROW_H - 3.0)).collect()
}
fn queue_area(w: f64, top: f64) -> NSRect {
    let p = split_panel(w, top);
    rect(p.origin.x - 10.0, top + 42.0, p.size.width + 14.0, SPLIT_BODY_H - 50.0)
}
/// × in the split panel's header.
fn panel_close_rect(w: f64, top: f64) -> NSRect {
    let p = split_panel(w, top);
    rect(p.origin.x + p.size.width - 26.0, top + 8.0, 26.0, 26.0)
}

/// Speaker picker rows (music page, inner coords).
const OUT_ROW_H: f64 = 34.0;
fn out_rows(w: f64, top: f64, n: usize) -> Vec<NSRect> {
    (0..n).map(|i| rect(PAD - 6.0, top + 44.0 + i as f64 * OUT_ROW_H, w - 2.0 * PAD + 12.0, OUT_ROW_H - 3.0)).collect()
}
/// Paired Bluetooth speakers / headphones that aren't connected and so
/// aren't Core Audio outputs yet.
fn idle_bt_speakers(devs: &[nets::BtDev], outputs: &[audio::Output]) -> Vec<nets::BtDev> {
    devs.iter()
        .filter(|d| d.audio && !d.connected && !outputs.iter().any(|o| o.name == d.name))
        .cloned()
        .collect()
}
fn out_back_rect(top: f64) -> NSRect {
    rect(PAD - 8.0, top + 6.0, 200.0, 30.0)
}
fn out_icon(k: audio::Kind, name: &str) -> &'static str {
    let n = name.to_lowercase();
    if n.contains("airpods max") {
        return "airpodsmax";
    }
    if n.contains("airpods pro") {
        return "airpodspro";
    }
    if n.contains("airpods") {
        return "airpods";
    }
    if n.contains("homepod") {
        return "homepod.fill";
    }
    if ["headphone", "buds", "beats", "wh-", "wf-", "หูฟัง"].iter().any(|h| n.contains(h)) {
        return "headphones";
    }
    match k {
        audio::Kind::BuiltIn => "laptopcomputer",
        audio::Kind::Headphones => "headphones",
        audio::Kind::Bluetooth => "hifispeaker.fill",
        audio::Kind::AirPlay => "airplayaudio",
        audio::Kind::Display => "display",
        audio::Kind::Usb => "cable.connector",
        audio::Kind::Other => "speaker.wave.2.fill",
    }
}

/// Displays settings: its "+" menu is where AirPlay mirroring is started.
const DISPLAYS_PANE: &str = "x-apple.systempreferences:com.apple.Displays-Settings.extension";

/// System Settings pane opened by double-clicking a tile.
fn settings_pane(ctl: Ctl) -> Option<&'static str> {
    match ctl {
        Ctl::Wifi => Some("x-apple.systempreferences:com.apple.wifi-settings-extension"),
        Ctl::Bluetooth => Some("x-apple.systempreferences:com.apple.BluetoothSettings"),
        Ctl::AirDrop => Some("x-apple.systempreferences:com.apple.AirDrop-Handoff-Settings.extension"),
        _ => None,
    }
}

fn open_url(url: &str) {
    if let Some(u) = NSURL::URLWithString(&NSString::from_str(url)) {
        NSWorkspace::sharedWorkspace().openURL(&u);
    }
}

/// AirDrop button: choose files, then Apple's AirDrop device picker.
fn pick_files_for_airdrop(mtm: MainThreadMarker) {
    let app = NSApplication::sharedApplication(mtm);
    app.activate(); // accessory app: bring the panel to the front
    let panel = NSOpenPanel::openPanel(mtm);
    panel.setCanChooseFiles(true);
    panel.setCanChooseDirectories(true);
    panel.setAllowsMultipleSelection(true);
    panel.setMessage(Some(&NSString::from_str("เลือกไฟล์ที่จะส่งผ่าน AirDrop")));
    panel.setPrompt(Some(&NSString::from_str("ส่ง AirDrop")));
    let p = panel.clone();
    let done = RcBlock::new(move |resp: NSModalResponse| {
        if resp == NSModalResponseOK {
            let files: Vec<Retained<NSURL>> = p.URLs().iter().collect();
            if !files.is_empty() {
                airdrop(mtm, &files);
            }
        }
    });
    panel.beginWithCompletionHandler(&done);
}

/// File URLs being dragged.
fn dragged_files(sender: &ProtocolObject<dyn NSDraggingInfo>) -> Vec<Retained<NSURL>> {
    let pb = sender.draggingPasteboard();
    let classes = NSArray::from_slice(&[NSURL::class()]);
    let keys: [&NSPasteboardReadingOptionKey; 1] = [unsafe { NSPasteboardURLReadingFileURLsOnlyKey }];
    let yes = NSNumber::new_bool(true);
    let vals: [&AnyObject; 1] = [&yes];
    let opts = NSDictionary::from_slices(&keys, &vals);
    let Some(items) = (unsafe { pb.readObjectsForClasses_options(&classes, Some(&opts)) }) else {
        return vec![];
    };
    items.iter().filter_map(|o| o.downcast::<NSURL>().ok()).collect()
}

/// Hand files to the system AirDrop picker.
fn airdrop(mtm: MainThreadMarker, files: &[Retained<NSURL>]) -> bool {
    let Some(service) = NSSharingService::sharingServiceNamed(unsafe { NSSharingServiceNameSendViaAirDrop })
    else {
        return false;
    };
    let items: Retained<NSArray> = NSArray::from_retained_slice(
        &files.iter().map(|u| Retained::into_super(Retained::into_super(u.clone()))).collect::<Vec<_>>(),
    );
    if !unsafe { service.canPerformWithItems(Some(&items)) } {
        return false;
    }
    // bring our (accessory) app forward so the AirDrop sheet appears on top
    NSApplication::sharedApplication(mtm).activate();
    unsafe { service.performWithItems(&items) };
    true
}

fn app_icon(app: App) -> Option<Retained<NSImage>> {
    let ws = NSWorkspace::sharedWorkspace();
    let url = ws.URLForApplicationWithBundleIdentifier(&NSString::from_str(app.bundle_id()))?;
    let path = url.path()?;
    Some(ws.iconForFile(&path))
}

// ---------- media keys (fallback control for browser tabs without JS) ----------
#[link(name = "ApplicationServices", kind = "framework")]
unsafe extern "C" {
    fn AXIsProcessTrustedWithOptions(options: *const AnyObject) -> bool;
    static kAXTrustedCheckOptionPrompt: &'static NSString;
}

/// Posting key events needs the Accessibility permission; this shows the
/// system prompt the first time.
fn ensure_accessibility() -> bool {
    unsafe {
        let keys: [&NSString; 1] = [kAXTrustedCheckOptionPrompt];
        let yes = NSNumber::new_bool(true);
        let vals: [&AnyObject; 1] = [&yes];
        let dict = NSDictionary::from_slices(&keys, &vals);
        AXIsProcessTrustedWithOptions(Retained::as_ptr(&dict).cast())
    }
}

/// Simulate a hardware media key (⏯ ⏮ ⏭). macOS routes it to the
/// "Now Playing" app — e.g. Chrome when YouTube was the last thing playing.
fn media_key(cmd: Cmd) {
    const NX_KEYTYPE_PLAY: isize = 16;
    const NX_KEYTYPE_NEXT: isize = 17;
    const NX_KEYTYPE_PREVIOUS: isize = 18;
    let key = match cmd {
        Cmd::PlayPause => NX_KEYTYPE_PLAY,
        Cmd::Next => NX_KEYTYPE_NEXT,
        Cmd::Previous => NX_KEYTYPE_PREVIOUS,
        _ => return,
    };
    if !ensure_accessibility() {
        return;
    }
    for flags in [0xa00usize, 0xb00] {
        let ev = NSEvent::otherEventWithType_location_modifierFlags_timestamp_windowNumber_context_subtype_data1_data2(
            NSEventType::SystemDefined,
            NSPoint::ZERO,
            NSEventModifierFlags(flags),
            0.0,
            0,
            None,
            8,
            (key << 16) | flags as isize,
            -1,
        );
        if let Some(cg) = ev.and_then(|e| e.CGEvent()) {
            CGEvent::post(CGEventTapLocation::HIDEventTap, Some(&cg));
        }
    }
}

// ---------- layout ----------
struct Layout {
    art: NSRect,
    title: NSRect,
    artist: NSRect,
    eq: NSRect,
    prev: NSRect,
    play: NSRect,
    next: NSRect,
    bar: NSRect,
    vol_icon: NSRect,
    vol_track: NSRect,
    vol_max: NSRect,
    /// speaker picker button (bottom-right)
    out_btn: NSRect,
    queue_btn: NSRect,
}

/// Music page, Apple-Music style:
///
///   ┌──────┐  Title                         ▮▮▮
///   │ art  │  Artist
///   │      │  ━━━━━━━━━━●───────────────────
///   │      │  1:25                      -1:08
///   └──────┘        ⏮     ( ⏸ )     ⏭
///             🔈 ━━━━━━━━━━━━──────────── 🔊
///
/// `w` is the inner width (without the ears), `top` the notch height.
fn layout(w: f64, top: f64) -> Layout {
    if split_on() {
        return layout_split(w, top);
    }
    let art_s = 124.0;
    let art = rect(PAD, top + 18.0, art_s, art_s);
    let tx = PAD + art_s + 22.0;
    let tw = w - tx - PAD;
    let col_c = tx + tw / 2.0;
    let ctrl_cy = top + 112.0;
    let btn = |cx: f64| rect(cx - 24.0, ctrl_cy - 22.0, 48.0, 44.0);
    let vol_y = top + 148.0;
    Layout {
        art,
        title: rect(tx, top + 20.0, tw - 30.0, 22.0),
        artist: rect(tx, top + 43.0, tw - 30.0, 18.0),
        eq: rect(w - PAD - 18.0, top + 25.0, 18.0, 13.0),
        prev: btn(col_c - 64.0),
        play: btn(col_c),
        next: btn(col_c + 64.0),
        bar: rect(tx, top + 74.0, tw, 4.0),
        vol_icon: rect(tx - 4.0, vol_y - 10.0, 20.0, 20.0),
        vol_track: rect(tx + 22.0, vol_y - 2.0, tw - 46.0 - 66.0, 4.0),
        vol_max: rect(tx + tw - 20.0 - 66.0, vol_y - 10.0, 22.0, 20.0),
        queue_btn: rect(tx + tw - 58.0, vol_y - 14.0, 28.0, 28.0),
        out_btn: rect(tx + tw - 26.0, vol_y - 14.0, 28.0, 28.0),
    }
}

/// Compact player for the left column of the split view:
///
///   ┌────┐ Title
///   │art │ Artist
///   └────┘
///   ━━━━━━━●──────────
///   1:25          -1:08
///     ⏮    ( ⏸ )    ⏭
///      ☰  ⌁
fn layout_split(w: f64, top: f64) -> Layout {
    let lw = split_x(w);
    let art_s = 76.0;
    let art = rect(PAD, top + 14.0, art_s, art_s);
    let tx = PAD + art_s + 14.0;
    let tw = lw - tx;
    let cx = PAD + (lw - PAD) / 2.0;
    let ctrl_cy = top + 150.0;
    let btn = |cx: f64| rect(cx - 24.0, ctrl_cy - 22.0, 48.0, 44.0);
    let icons_y = top + 196.0;
    let off = rect(-500.0, -500.0, 0.0, 0.0);
    Layout {
        art,
        title: rect(tx, top + 26.0, tw - 22.0, 22.0),
        artist: rect(tx, top + 49.0, tw, 18.0),
        eq: rect(lw - 18.0, top + 31.0, 18.0, 13.0),
        prev: btn(cx - 60.0),
        play: btn(cx),
        next: btn(cx + 60.0),
        bar: rect(PAD, top + 104.0, lw - PAD, 4.0),
        vol_icon: off,
        vol_track: off,
        vol_max: off,
        queue_btn: rect(cx - 38.0, icons_y - 14.0, 28.0, 28.0),
        out_btn: rect(cx + 10.0, icons_y - 14.0, 28.0, 28.0),
    }
}

/// Pages switched on in the settings app (never empty: falls back to Music).
fn enabled_pages() -> Vec<(Page, &'static str)> {
    let c = config::get();
    let on = |p: Page| match p {
        Page::Music => c.tab_music,
        Page::Claude => c.tab_claude,
        Page::Clipboard => c.tab_clipboard,
        Page::Drives => c.tab_files,
        Page::Timer => c.tab_timer,
        Page::Weather => c.tab_weather,
        Page::Camera => c.tab_camera,
        Page::Controls => c.tab_controls,
        Page::History => c.tab_history,
    };
    // in the order chosen in the settings
    let v: Vec<_> = c
        .tab_order
        .iter()
        .filter_map(|k| PAGES.iter().find(|(_, _, key, _)| key == k))
        .filter(|(p, ..)| on(*p))
        .map(|(p, icon, ..)| (*p, *icon))
        .collect();
    if v.is_empty() { vec![(PAGES[0].0, PAGES[0].1)] } else { v }
}

/// What goes into the history for a banner (levels don't).
fn hist_item(b: Banner, st: &State) -> Option<HistItem> {
    let (icon, color, title, detail, action) = match b {
        Banner::Charging(p) => ("bolt.fill", CHARGE_GREEN, "เริ่มชาร์จ".to_string(), format!("แบต {p}%"), HistAction::None),
        Banner::LowBattery(p) => ("battery.25", LOW_RED, "แบตเหลือน้อย".to_string(), format!("เหลือ {p}%"), HistAction::None),
        Banner::TimerDone(m) => ("timer", TIMER_ORANGE, "หมดเวลา".to_string(), format!("ตั้งไว้ {m} นาที"), HistAction::None),
        Banner::Usb(plugged) => {
            let i = st.usb_info.as_ref()?;
            let name = if i.name.is_empty() { i.detail.clone() } else if i.detail.is_empty() { i.name.clone() } else { format!("{} · {}", i.name, i.detail) };
            let drive = matches!(i.kind, usb::Kind::FlashDrive | usb::Kind::ExternalDrive | usb::Kind::CardReader);
            (
                i.kind.symbol(),
                if plugged { (0.45, 0.72, 1.0) } else { (0.7, 0.7, 0.7) },
                if plugged { format!("เสียบ{}", i.kind.label()) } else { format!("ถอด{}แล้ว", i.kind.label()) },
                name,
                if plugged && drive { HistAction::Files } else { HistAction::None },
            )
        }
        Banner::Shot => {
            let shot = st.shot.as_ref()?;
            let name = shot.path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
            ("camera.viewfinder", (0.85, 0.85, 0.9), "แคปหน้าจอ".to_string(), name, HistAction::Open(shot.path.clone()))
        }
        Banner::Update(0) => {
            let u = st.update.as_ref()?;
            ("arrow.down.circle.fill", (0.45, 0.72, 1.0), format!("Notch เวอร์ชันใหม่ {}", u.version), "คลิกเพื่ออัปเดต".to_string(), HistAction::Update)
        }
        Banner::Update(_) | Banner::Volume(..) | Banner::Brightness(..) => return None,
    };
    let time = chrono::Local::now().format("%H:%M").to_string();
    Some(HistItem { icon, color, title, detail, time, at: Instant::now(), action })
}

fn page_name(p: Page) -> &'static str {
    PAGES.iter().find(|(q, ..)| *q == p).map(|(_, _, _, n)| *n).unwrap_or("ชั้นวาง")
}

/// Menu pills in the strip left of the hardware notch (inner coords).
fn tab_rects(notch_h: f64) -> Vec<(Page, NSRect)> {
    let pages = enabled_pages();
    // 7–8 tabs only fit left of the notch when a bit narrower
    let (pw, gap) = if pages.len() > 8 {
        (22.0, 2.0)
    } else if pages.len() > 6 {
        (24.0, 2.0)
    } else {
        (28.0, 3.0)
    };
    let ph = 22.0_f64.min(notch_h - 6.0);
    let y = (notch_h - ph) / 2.0;
    pages
        .iter()
        .enumerate()
        .map(|(i, (page, _))| (*page, rect(PAD - 8.0 + i as f64 * (pw + gap), y, pw, ph)))
        .collect()
}

/// A colour ring: `container` (masked to `ring`, an even-odd path) holding a
/// big conic gradient `grad` that spins forever on the GPU.
type GlowLayers = (Retained<CALayer>, Retained<CAShapeLayer>, Retained<CAGradientLayer>);

fn glow_layers() -> GlowLayers {
    let container = CALayer::new();
    let ring = CAShapeLayer::new();
    unsafe { ring.setFillRule(objc2_quartz_core::kCAFillRuleEvenOdd) };
    ring.setFillColor(Some(&NSColor::blackColor().CGColor()));
    unsafe { container.setMask(Some(&ring)) };
    let grad = CAGradientLayer::new();
    unsafe { grad.setType(objc2_quartz_core::kCAGradientLayerConic) };
    grad.setStartPoint(NSPoint::new(0.5, 0.5).into());
    grad.setEndPoint(NSPoint::new(0.5, 0.0).into());
    grad.setBounds(rect(0.0, 0.0, 4000.0, 4000.0).into());
    let spin = CABasicAnimation::animationWithKeyPath(Some(&NSString::from_str("transform.rotation.z")));
    unsafe {
        spin.setFromValue(Some(&NSNumber::new_f64(0.0)));
        spin.setToValue(Some(&NSNumber::new_f64(2.0 * PI)));
    }
    spin.setDuration(5.0);
    spin.setRepeatCount(f32::INFINITY);
    spin.setRemovedOnCompletion(false);
    grad.addAnimation_forKey(&spin, Some(&NSString::from_str("spin")));
    container.addSublayer(&grad);
    (container, ring, grad)
}

/// Screen-edge glow rings: (inset width, opacity) — a crisp line plus two
/// soft, fading bands inside it.
const EDGE_RINGS: [(f64, f32); 3] = [(3.5, 1.0), (10.0, 0.28), (24.0, 0.1)];

/// Width of the RGB border ring.
const BORDER_W: f64 = 2.5;

/// The border ring: the island outline minus the same outline inset by
/// BORDER_W on the sides and bottom (the top stays open — it's the screen
/// edge). Filled even-odd.
fn border_ring(w: f64, h: f64, radius: f64) -> Retained<NSBezierPath> {
    let outer = island_path(w, h, radius);
    let inner = island_path(w - 2.0 * BORDER_W, h - BORDER_W, (radius - BORDER_W).max(1.0));
    let t = NSAffineTransform::transform();
    t.translateXBy_yBy(BORDER_W, 0.0);
    inner.transformUsingAffineTransform(&t);
    outer.appendBezierPath(&inner);
    outer
}

/// Island outline (flipped coords): flat top with concave "ears" flaring
/// into the screen edge, rounded bottom corners.
fn island_path(w: f64, h: f64, radius: f64) -> Retained<NSBezierPath> {
    let p = NSBezierPath::bezierPath();
    let r = radius.min(h / 2.0).min((w - 2.0 * EAR) / 2.0);
    p.moveToPoint(NSPoint::new(0.0, 0.0));
    p.curveToPoint_controlPoint1_controlPoint2(
        NSPoint::new(EAR, EAR),
        NSPoint::new(EAR * 0.6, 0.0),
        NSPoint::new(EAR, EAR * 0.4),
    );
    p.lineToPoint(NSPoint::new(EAR, h - r));
    p.appendBezierPathWithArcFromPoint_toPoint_radius(NSPoint::new(EAR, h), NSPoint::new(EAR + r, h), r);
    p.lineToPoint(NSPoint::new(w - EAR - r, h));
    p.appendBezierPathWithArcFromPoint_toPoint_radius(
        NSPoint::new(w - EAR, h),
        NSPoint::new(w - EAR, h - r),
        r,
    );
    p.lineToPoint(NSPoint::new(w - EAR, EAR));
    p.curveToPoint_controlPoint1_controlPoint2(
        NSPoint::new(w, 0.0),
        NSPoint::new(w - EAR, EAR * 0.4),
        NSPoint::new(w - EAR * 0.6, 0.0),
    );
    p.closePath();
    p
}

/// Little equaliser bars — static (no motion): bright and tall while
/// playing, dim and flat while paused.
/// Equaliser bars. With live `levels` (0..1 per band, from the audio tap)
/// they dance to the music; otherwise a static "playing" / "paused" pattern.
/// The cover's colour, made bright enough to show on the black island
/// (a dark or black cover would give black bars — "black squares").
fn visible_accent((r, g, b): (f64, f64, f64)) -> (f64, f64, f64) {
    let max = r.max(g).max(b);
    let min = r.min(g).min(b);
    if max < 0.08 || max - min < 0.06 {
        // black / grey cover: plain light grey
        return (0.82, 0.82, 0.85);
    }
    let k = if max < 0.7 { 0.7 / max } else { 1.0 };
    let (r, g, b) = ((r * k).min(1.0), (g * k).min(1.0), (b * k).min(1.0));
    // a touch towards white so it never reads as a dark block
    let mix = |c: f64| c + (1.0 - c) * 0.15;
    (mix(r), mix(g), mix(b))
}

fn draw_eq(r: NSRect, color: (f64, f64, f64), alpha: f64, playing: bool, levels: Option<[f64; 4]>) {
    const BARS: usize = 4;
    let gap = 2.0;
    let bw = (r.size.width - gap * (BARS - 1) as f64) / BARS as f64;
    let col = rgb(visible_accent(color), alpha * if playing { 1.0 } else { 0.4 });
    for i in 0..BARS {
        let fi = i as f64;
        let v = match (playing, levels) {
            (true, Some(l)) => 0.18 + 0.82 * l[i].clamp(0.0, 1.0),
            (true, None) => [0.55, 1.0, 0.7, 0.85][i],
            _ => 0.3,
        };
        let h = (r.size.height * v).max(bw);
        let x = r.origin.x + fi * (bw + gap);
        let y = r.origin.y + (r.size.height - h) / 2.0;
        fill_round(rect(x, y, bw, h), bw / 2.0, &col);
    }
}

/// Snapshot of what `draw` needs, so we don't hold the RefCell while drawing.
struct Frame {
    geo: Geometry,
    page: Page,
    /// 0→1 fade-in after switching pages
    page_t: f64,
    usage: Option<claude::Usage>,
    sessions: Vec<status::Session>,
    spin_frame: usize,
    controls: Option<controls::Controls>,
    seek_drag: Option<f64>,
    bar_hover: bool,
    vol_drag: Option<f64>,
    vol_hover: bool,
    art_blur: Option<Retained<NSImage>>,
    weather: Option<weather::Weather>,
    weather_err: Option<String>,
    place: Option<String>,
    loc_status: Option<CLAuthorizationStatus>,
    cam_on: bool,
    cam_denied: bool,
    detail: Option<Detail>,
    nets: Vec<nets::Net>,
    scanning: bool,
    joining: Option<String>,
    join_failed: Option<String>,
    password_for: Option<String>,
    bt_devs: Vec<nets::BtDev>,
    bt_busy: Option<String>,
    banner: Option<(Banner, Instant, Instant)>,
    privacy: privacy::Privacy,
    sys: Option<sysinfo::Stats>,
    speed: Option<Result<netspeed::TestResult, String>>,
    speed_since: Option<Instant>,
    limits: Option<Result<claude_api::Limits, String>>,
    shelf: Vec<std::path::PathBuf>,
    shelf_hover: Option<usize>,
    timer: Option<Timer>,
    timer_last: u32,
    timer_done: Option<Instant>,
    /// the USB device the current USB banner is about
    usb_info: Option<usb::Info>,
    shot: Option<Shot>,
    /// the screenshot card is out (collapsed island, taller than the notch)
    shot_card: bool,
    shot_hover: Option<ShotBtn>,
    shot_msg: Option<String>,
    history: Vec<HistItem>,
    hist_unseen: usize,
    hist_scroll: f64,
    hist_hover: Option<usize>,
    update_version: Option<String>,
    update_msg: String,
    clip: Vec<(String, Instant)>,
    clip_hover: Option<usize>,
    clip_copied: Option<Instant>,
    drives: Vec<drives::Volume>,
    browse: Option<std::rc::Rc<Browse>>,
    drive_scroll: f64,
    drive_hover: Option<usize>,
    drive_msg: Option<String>,
    ejecting: Option<std::path::PathBuf>,
    mirroring: bool,
    out_open: bool,
    outputs: Vec<audio::Output>,
    out_hover: Option<usize>,
    out_bt: Vec<nets::BtDev>,
    mview: MView,
    queue: Option<Result<player::Queue, String>>,
    queue_loading: bool,
    queue_scroll: f64,
    queue_hover: Option<usize>,
    drop_to_shelf: bool,
    ask_open: bool,
    /// live equaliser heights (None = no audio tap → static bars)
    eq: Option<[f64; 4]>,
    /// (percent, charging)
    battery: Option<(u8, bool)>,
    drop_hover: bool,
    wings: bool,
    track: Option<Track>,
    art: Option<Retained<NSImage>>,
    accent: (f64, f64, f64),
    icon: Option<Retained<NSImage>>,
    hover: Option<Btn>,
    pressed: Option<(Btn, Instant)>,
    glyph_changed: Option<(bool, Instant)>,
    pos: f64,
    dur: f64,
}

impl NotchView {
    fn new(mtm: MainThreadMarker, state: State) -> Retained<Self> {
        let this = Self::alloc(mtm).set_ivars(Ivars {
            state: RefCell::new(state),
        });
        let this: Retained<Self> = unsafe { msg_send![super(this), initWithFrame: NSRect::ZERO] };
        let area = unsafe {
            NSTrackingArea::initWithRect_options_owner_userInfo(
                NSTrackingArea::alloc(),
                NSRect::ZERO,
                NSTrackingAreaOptions::MouseEnteredAndExited
                    | NSTrackingAreaOptions::MouseMoved
                    | NSTrackingAreaOptions::ActiveAlways
                    | NSTrackingAreaOptions::InVisibleRect,
                Some(&this),
                None,
            )
        };
        this.addTrackingArea(&area);
        this.registerForDraggedTypes(&NSArray::from_slice(&[unsafe { NSPasteboardTypeFileURL }]));
        this
    }

    /// Mouse position in inner (ear-less) coordinates.
    fn inner_point(&self, event: &NSEvent) -> NSPoint {
        let p = self.convertPoint_fromView(event.locationInWindow(), None);
        NSPoint::new(p.x - EAR, p.y)
    }

    fn inner_width(&self) -> f64 {
        self.bounds().size.width - 2.0 * EAR
    }

    /// SF Symbol tinted with `color` (cached).
    fn symbol(&self, name: &str, size: f64, color: (f64, f64, f64, f64)) -> Option<Retained<NSImage>> {
        let key = format!("{name}|{size}|{color:?}");
        if let Some(i) = self.ivars().state.borrow().symbols.get(&key) {
            return Some(i.clone());
        }
        let img = NSImage::imageWithSystemSymbolName_accessibilityDescription(
            &NSString::from_str(name),
            None,
        )?;
        let cfg = unsafe {
            NSImageSymbolConfiguration::configurationWithPointSize_weight(size, NSFontWeightBold)
        };
        let col = NSColor::colorWithSRGBRed_green_blue_alpha(color.0, color.1, color.2, color.3);
        let cfg = cfg.configurationByApplyingConfiguration(
            &NSImageSymbolConfiguration::configurationWithHierarchicalColor(&col),
        );
        let img = img.imageWithSymbolConfiguration(&cfg)?;
        self.ivars().state.borrow_mut().symbols.insert(key, img.clone());
        Some(img)
    }

    fn target_frame(&self) -> NSRect {
        let st = self.ivars().state.borrow();
        SPLIT.store(
            st.page == Page::Music && st.mview != MView::Player && !st.out_open && st.track.is_some(),
            std::sync::atomic::Ordering::Relaxed,
        );
        let g = st.geo;
        let s = g.screen;
        let notch_x = s.origin.x + (s.size.width - g.notch_w) / 2.0;
        if !st.expanded && st.banner.is_none() {
            // collapsed: left = [privacy][music/Claude], right = [eq/Claude]
            let grow = if st.hovering && config::get().hover_bounce { HOVER_GROW } else { 0.0 };
            let left = if st.wings { WING + privacy_width(&st.privacy) } else { 0.0 } + grow;
            let tw = timer_wing(st.timer.is_some(), st.track.is_some(), !st.sessions.is_empty());
            let right = if st.wings { WING + tw } else { 0.0 } + grow;
            let w = g.notch_w + left + right + 2.0 * EAR;
            return rect(notch_x - left - EAR, s.origin.y + s.size.height - g.notch_h, w, g.notch_h);
        }
        let (w, h) = if st.expanded {
            let body = match st.page {
                Page::Controls if st.detail.is_some() => DETAIL_BODY_H,
                Page::Controls => CONTROLS_BODY_H,
                Page::Camera => CAMERA_BODY_H,
                Page::Music if st.mview != MView::Player && !st.out_open && st.track.is_some() => SPLIT_BODY_H,
                Page::Music if st.out_open => MUSIC_BODY_H.max(54.0 + (st.outputs.len() + st.out_bt.len()) as f64 * OUT_ROW_H),
                Page::Music => MUSIC_BODY_H,
                Page::Clipboard => CLIP_BODY_H,
                Page::Drives => files_geom(g.notch_h, st.shelf.len(), st.drives.len(), st.browse.is_some()).1,
                Page::History => HIST_BODY_H,
                Page::Claude if st.ask_answer.is_some() || st.ask_pending => CLAUDE_CHAT_H,
                Page::Claude => CLAUDE_BODY_H,
                _ => EXP_BODY_H,
            };
            (EXP_W.max(g.notch_w + 2.0 * WING), g.notch_h + body)
        } else {
            let b = match st.banner {
                Some((Banner::Usb(_), ..)) => st.usb_wing,
                Some((b, ..)) => b.wing(),
                None => WING,
            };
            let extra = if matches!(st.banner, Some((Banner::Shot, ..))) { SHOT_BODY } else { 0.0 };
            (g.notch_w + 2.0 * b, g.notch_h + extra)
        };
        let w = w + 2.0 * EAR;
        rect(
            s.origin.x + (s.size.width - w) / 2.0,
            s.origin.y + s.size.height - h,
            w,
            h,
        )
    }

    /// Create the RGB border layers (once). The rainbow turns on the GPU via
    /// a Core Animation rotation, so it costs no redraws.
    fn install_border(&self) {
        self.setWantsLayer(true);
        let Some(host) = self.layer() else { return };
        let (container, ring, grad) = glow_layers();
        // the ring path is in the view's flipped (y-down) coordinates
        container.setGeometryFlipped(!host.isGeometryFlipped());
        host.addSublayer(&container);
        self.ivars().state.borrow_mut().border = Some((container, ring, grad));
    }

    /// The click-through window that lights up the screen's edges.
    /// Displays plugged in / out, rearranged, or "show on" changed in the
    /// settings: move the island to the right screen.
    fn screen_changed(&self) {
        let geo = detect_geometry(self.mtm());
        {
            let mut st = self.ivars().state.borrow_mut();
            let old = st.geo;
            let same = old.screen.origin.x == geo.screen.origin.x
                && old.screen.origin.y == geo.screen.origin.y
                && old.screen.size.width == geo.screen.size.width
                && old.screen.size.height == geo.screen.size.height
                && old.notch_w == geo.notch_w
                && old.notch_h == geo.notch_h;
            if same {
                return;
            }
            st.geo = geo;
            // the screen-edge glow is sized to the screen: make a new one
            if let Some((edge, _)) = st.edge.take() {
                edge.orderOut(None);
            }
        }
        self.relayout();
        self.setNeedsDisplay(true);
    }

    fn make_edge_window(&self) -> (Retained<NSWindow>, Vec<GlowLayers>) {
        let mtm = self.mtm();
        let screen = self.ivars().state.borrow().geo.screen;
        let win = unsafe {
            NSWindow::initWithContentRect_styleMask_backing_defer(
                NSWindow::alloc(mtm),
                screen,
                NSWindowStyleMask::Borderless,
                NSBackingStoreType::Buffered,
                false,
            )
        };
        unsafe { win.setReleasedWhenClosed(false) };
        win.setLevel(25); // above the menu bar, just under the island (26)
        win.setOpaque(false);
        win.setBackgroundColor(Some(&NSColor::clearColor()));
        win.setHasShadow(false);
        win.setIgnoresMouseEvents(true);
        win.setCollectionBehavior(
            NSWindowCollectionBehavior::CanJoinAllSpaces
                | NSWindowCollectionBehavior::Stationary
                | NSWindowCollectionBehavior::FullScreenAuxiliary
                | NSWindowCollectionBehavior::IgnoresCycle,
        );
        let view = NSView::initWithFrame(NSView::alloc(mtm), rect(0.0, 0.0, screen.size.width, screen.size.height));
        view.setWantsLayer(true);
        let mut rings = Vec::new();
        if let Some(host) = view.layer() {
            let (w, h) = (screen.size.width, screen.size.height);
            // display corners are rounded (~10 pt)
            let corner = 10.0;
            for (inset, alpha) in EDGE_RINGS {
                let layers = glow_layers();
                let (container, ring, grad) = &layers;
                container.setFrame(rect(0.0, 0.0, w, h).into());
                container.setOpacity(alpha);
                ring.setFrame(rect(0.0, 0.0, w, h).into());
                let path = NSBezierPath::bezierPathWithRoundedRect_xRadius_yRadius(rect(0.0, 0.0, w, h), corner, corner);
                let r_in = (corner - inset).max(2.0);
                path.appendBezierPath(&NSBezierPath::bezierPathWithRoundedRect_xRadius_yRadius(
                    rect(inset, inset, w - 2.0 * inset, h - 2.0 * inset),
                    r_in,
                    r_in,
                ));
                ring.setPath(Some(&path.CGPath()));
                grad.setPosition(NSPoint::new(w / 2.0, h / 2.0).into());
                host.addSublayer(container);
                rings.push(layers);
            }
        }
        win.setContentView(Some(&view));
        (win, rings)
    }

    /// Fit the border to the island's current shape and colours (called
    /// from draw). Only on the open island: it fades in as it expands.
    fn update_border(&self, full_w: f64, h: f64, radius: f64, t: f64, accent: (f64, f64, f64)) {
        let cfg = config::get();
        let fade = ((t - 0.3) / 0.6).clamp(0.0, 1.0);
        let screen_edge = cfg.border_scope == "screen";
        let want_edge = cfg.rgb_border && screen_edge && fade > 0.0;
        if want_edge && self.ivars().state.borrow().edge.is_none() {
            let e = self.make_edge_window();
            let mut st = self.ivars().state.borrow_mut();
            st.edge = Some(e);
            st.border_key.clear(); // give the new rings their colours
        }
        let mut st = self.ivars().state.borrow_mut();
        let Some((container, ring, grad)) = st.border.clone() else { return };
        CATransaction::begin();
        CATransaction::setDisableActions(true);
        // screen edges: fade the whole window with the island
        if let Some((win, _)) = &st.edge {
            if want_edge {
                win.setAlphaValue(fade);
                if !win.isVisible() {
                    win.orderFrontRegardless();
                }
            } else if win.isVisible() {
                win.orderOut(None);
            }
        }
        let on = cfg.rgb_border && !screen_edge && fade > 0.0;
        container.setHidden(!on);
        container.setOpacity(fade as f32);
        if on || want_edge {
            let key = match cfg.border_style.as_str() {
                "artwork" => format!("artwork{accent:?}"),
                "solid" => format!("solid{}", cfg.border_color),
                _ => "rainbow".to_string(),
            };
            if key != st.border_key {
                let lighten = |(r, g, b): (f64, f64, f64), k: f64| (r + (1.0 - r) * k, g + (1.0 - g) * k, b + (1.0 - b) * k);
                let cols: Vec<(f64, f64, f64)> = match cfg.border_style.as_str() {
                    // the cover's colour with a light glint running round
                    "artwork" => {
                        let a = lighten(accent, 0.15);
                        vec![a, a, lighten(accent, 0.7), a, a, lighten(accent, 0.45), a]
                    }
                    "solid" => {
                        let c = config::parse_hex(&cfg.border_color).unwrap_or((1.0, 0.31, 0.85));
                        vec![c, c, lighten(c, 0.6), c, c]
                    }
                    _ => (0..=12)
                        .map(|i| {
                            let c = NSColor::colorWithHue_saturation_brightness_alpha((i % 12) as f64 / 12.0, 0.85, 1.0, 1.0);
                            (c.redComponent(), c.greenComponent(), c.blueComponent())
                        })
                        .collect(),
                };
                let cg: Vec<_> = cols.iter().map(|c| rgb(*c, 1.0).CGColor()).collect();
                let objs: Vec<&AnyObject> = cg.iter().map(|c| unsafe { &*(Retained::as_ptr(c) as *const AnyObject) }).collect();
                let arr = NSArray::from_slice(&objs);
                unsafe { grad.setColors(Some(&arr)) };
                if let Some((_, rings)) = &st.edge {
                    for (_, _, g) in rings {
                        unsafe { g.setColors(Some(&arr)) };
                    }
                }
                st.border_key = key;
            }
            let b = self.bounds();
            container.setFrame(b.into());
            ring.setFrame(rect(0.0, 0.0, b.size.width, b.size.height).into());
            ring.setPath(Some(&border_ring(full_w, h, radius).CGPath()));
            grad.setPosition(NSPoint::new(b.size.width / 2.0, b.size.height / 2.0).into());
        }
        CATransaction::commit();
    }

    fn relayout(&self) {
        let frame = self.target_frame();
        let (win, usb_open, usb_close) = {
            let st = self.ivars().state.borrow();
            let usb_open = !st.expanded && st.banner.is_some_and(|(b, ..)| b.slow());
            // the USB banner just ended → fold away slowly too
            let usb_close = !st.expanded && st.banner.is_none() && st.usb_until.is_some_and(|t| t.elapsed().as_secs_f64() < 1.0);
            (st.window.clone(), usb_open, usb_close)
        };
        let Some(win) = win else { return };
        let cur = win.frame();
        let expanding = frame.size.width > cur.size.width + 0.5 || frame.size.height > cur.size.height + 0.5;
        let block = RcBlock::new(move |ctx: NonNull<NSAnimationContext>| {
            let ctx = unsafe { ctx.as_ref() };
            // Springy overshoot when growing (open / hover bulge), smooth ease
            // when shrinking.
            let big = frame.size.height > cur.size.height + 0.5;
            let (dur, f) = if usb_open && expanding {
                // USB plugged: glide out slowly, no bounce
                (0.9, CAMediaTimingFunction::functionWithControlPoints(0.22, 1.0, 0.36, 1.0))
            } else if usb_close {
                (0.65, CAMediaTimingFunction::functionWithControlPoints(0.45, 0.0, 0.25, 1.0))
            } else if expanding && big {
                (0.45, CAMediaTimingFunction::functionWithControlPoints(0.3, 1.35, 0.5, 1.0))
            } else if expanding {
                // hover bulge: quicker, bouncier
                (0.38, CAMediaTimingFunction::functionWithControlPoints(0.25, 1.8, 0.45, 1.0))
            } else {
                (0.3, CAMediaTimingFunction::functionWithControlPoints(0.4, 0.0, 0.2, 1.0))
            };
            ctx.setDuration(dur);
            ctx.setTimingFunction(Some(&f));
            win.animator().setFrame_display(frame, true);
        });
        NSAnimationContext::runAnimationGroup(&block);
    }

    fn set_expanded(&self, e: bool) {
        {
            let mut st = self.ivars().state.borrow_mut();
            if e && !st.expanded {
                st.expanded_at = Instant::now();
            }
            if !e {
                st.out_open = false; // speaker list → back to the player next time
                if st.mview == MView::Queue {
                    st.mview = MView::Player;
                }
            }
            st.expanded = e;
            if !e {
                st.detail = None;
            }
        }
        if !e {
            self.hide_password_field();
        }
        self.relayout();
    }

    fn position_now(st: &State) -> (f64, f64) {
        match &st.track {
            Some(t) => {
                let mut p = t.position;
                if t.playing {
                    p += st.track_at.elapsed().as_secs_f64();
                }
                (p.min(t.duration), t.duration)
            }
            None => (0.0, 0.0),
        }
    }

    fn button_at(&self, p: NSPoint) -> Option<Btn> {
        let st = self.ivars().state.borrow();
        if !st.expanded {
            return None;
        }
        if let Some((page, _)) = tab_rects(st.geo.notch_h).into_iter().find(|(_, r)| contains(*r, p)) {
            return Some(Btn::Tab(page));
        }
        if st.page == Page::Timer {
            let u = timer_ui(self.inner_width(), st.geo.notch_h);
            if let Some(i) = u.presets.iter().position(|r| contains(*r, p)) {
                return Some(Btn::TimerPreset(i));
            }
            return [(u.toggle, Btn::TimerToggle), (u.reset, Btn::TimerReset), (u.plus, Btn::TimerPlus)]
                .into_iter()
                .find(|(r, _)| contains(*r, p))
                .map(|(_, b)| b);
        }
        if st.page != Page::Music || st.track.is_none() {
            return None;
        }
        if st.out_open {
            return None;
        }
        let l = layout(self.inner_width(), st.geo.notch_h);
        [
            (l.prev, Btn::Prev),
            (l.play, Btn::Play),
            (l.next, Btn::Next),
            (l.out_btn, Btn::Output),
            (l.queue_btn, Btn::Queue),
        ]
            .into_iter()
            .find(|(r, _)| contains(*r, p))
            .map(|(_, b)| b)
    }

    fn clicked(&self, p: NSPoint) {
        let (expanded, notch_h, track, opened_for) = {
            let st = self.ivars().state.borrow();
            (st.expanded, st.geo.notch_h, st.track.clone(), st.expanded_at.elapsed().as_secs_f64())
        };
        if !expanded && matches!(self.ivars().state.borrow().banner, Some((Banner::Shot, ..))) {
            return self.shot_click(p);
        }
        if !expanded && matches!(self.ivars().state.borrow().banner, Some((Banner::Update(0), ..))) {
            return self.start_update();
        }
        if !expanded {
            // a USB drive was just plugged in: clicking its banner opens it
            {
                let mut st = self.ivars().state.borrow_mut();
                let drive_banner = matches!(st.banner, Some((Banner::Usb(true), ..)))
                    && st.usb_info.as_ref().is_some_and(|i| matches!(i.kind, usb::Kind::FlashDrive | usb::Kind::ExternalDrive | usb::Kind::CardReader));
                if drive_banner && config::get().tab_drives {
                    st.page = Page::Drives;
                    st.page_changed = Instant::now();
                    st.open_drive_next = true;
                    st.drives_at = None;
                }
            }
            self.set_expanded(true);
            return;
        }
        // Ignore the 2nd click of a double-click (or a click landing while the
        // open animation is still running) so it doesn't close right away.
        if opened_for < 0.4 {
            return;
        }
        if self.ivars().state.borrow().out_open && self.ivars().state.borrow().page == Page::Music && p.y > notch_h {
            return self.outputs_click(p);
        }
        if self.ivars().state.borrow().mview != MView::Player
            && self.ivars().state.borrow().page == Page::Music
            && p.y > notch_h
            && p.x > split_x(self.inner_width()) + 8.0
        {
            return self.mview_click(p);
        }
        {
            let mut st = self.ivars().state.borrow_mut();
            let l = layout(self.inner_width(), notch_h);
            if seekable(&st) && contains(slider_hit(l.bar), p) {
                st.seek_drag = Some(slider_value(l.bar, p.x));
                drop(st);
                return self.setNeedsDisplay(true);
            }
            if has_player_volume(&st) {
                if contains(slider_hit(l.vol_track), p) {
                    let v = slider_value(l.vol_track, p.x);
                    st.vol_drag = Some(v);
                    let _ = st.cmd_tx.send(Cmd::SetVolume(v));
                    drop(st);
                    return self.setNeedsDisplay(true);
                }
                if contains(l.vol_icon, p) {
                    // speaker icon: mute ↔ previous level
                    let cur = st.track.as_ref().and_then(|t| t.volume).unwrap_or(0.0);
                    let v = if cur > 0.0 {
                        st.vol_before_mute = cur;
                        0.0
                    } else {
                        st.vol_before_mute.max(0.1)
                    };
                    if let Some(t) = st.track.as_mut() {
                        t.volume = Some(v);
                    }
                    st.vol_target = Some((v, Instant::now()));
                    let _ = st.cmd_tx.send(Cmd::SetVolume(v));
                    drop(st);
                    return self.setNeedsDisplay(true);
                }
            }
        }
        let page = self.ivars().state.borrow().page;
        if page == Page::Claude && contains(ask_send_rect(self.inner_width(), notch_h), p) {
            self.ask_submit();
            return;
        }
        if page == Page::History && p.y > notch_h {
            self.history_click(p);
            return;
        }
        if page == Page::Drives && p.y > notch_h {
            // files page: the shelf part on top, drives below
            let dtop = {
                let st = self.ivars().state.borrow();
                files_geom(notch_h, st.shelf.len(), st.drives.len(), st.browse.is_some()).0
            };
            if p.y < dtop {
                self.shelf_click(p);
            } else {
                self.drives_click(p);
            }
            return;
        }
        if page == Page::Clipboard && p.y > notch_h {
            self.clip_click(p);
            return;
        }
        if page == Page::Timer && p.y > notch_h {
            if let Some(b) = self.button_at(p) {
                self.timer_click(b);
            }
            return;
        }
        if page == Page::Weather && p.y > notch_h {
            let denied = self.ivars().state.borrow().location.as_ref().is_some_and(|l| {
                let s = unsafe { l.authorizationStatus() };
                s == CLAuthorizationStatus::Denied || s == CLAuthorizationStatus::Restricted
            });
            if denied {
                open_url("x-apple.systempreferences:com.apple.preference.security?Privacy_LocationServices");
                self.set_expanded(false);
            }
            return;
        }
        if page == Page::Camera && p.y > notch_h {
            if self.ivars().state.borrow().cam_denied {
                open_url("x-apple.systempreferences:com.apple.preference.security?Privacy_Camera");
                self.set_expanded(false);
            }
            return;
        }
        let on_controls = self.ivars().state.borrow().page == Page::Controls;
        if on_controls && p.y > notch_h {
            self.controls_click(p);
            return;
        }
        if let Some(btn) = self.button_at(p) {
            let cmd = match btn {
                Btn::Prev => Cmd::Previous,
                Btn::Play => Cmd::PlayPause,
                Btn::Next => Cmd::Next,
                Btn::TimerPreset(_) | Btn::TimerToggle | Btn::TimerReset | Btn::TimerPlus => return,
                Btn::Output => {
                    self.open_outputs();
                    return;
                }
                // the same button closes the panel again
                Btn::Queue => {
                    let cur = self.ivars().state.borrow().mview;
                    return self.set_mview(if cur == MView::Queue { MView::Player } else { MView::Queue });
                }
                Btn::Tab(page) => {
                    let mut st = self.ivars().state.borrow_mut();
                    if page == Page::History {
                        st.hist_unseen = 0;
                        st.hist_scroll = 0.0;
                    }
                    let changed = st.page != page;
                    if changed {
                        st.page = page;
                        st.page_changed = Instant::now();
                    }
                    drop(st);
                    if changed {
                        // pages have different heights (camera, Wi-Fi list…)
                        self.relayout();
                    }
                    if page == Page::Claude {
                        let mut st = self.ivars().state.borrow_mut();
                        if st.limits_poked.is_none_or(|t| t.elapsed().as_secs_f64() > 60.0) {
                            st.limits_poked = Some(Instant::now());
                            let _ = st.limits_poke.send(());
                        }
                    }
                    self.setNeedsDisplay(true);
                    return;
                }
            };
            {
                let mut st = self.ivars().state.borrow_mut();
                st.pressed = Some((btn, Instant::now()));
                // Optimistic UI update for play/pause.
                if cmd == Cmd::PlayPause {
                    let (pos, _) = Self::position_now(&st);
                    let mut new_state = None;
                    if let Some(t) = st.track.as_mut() {
                        t.playing = !t.playing;
                        t.position = pos;
                        new_state = Some(t.playing);
                    }
                    st.optimistic = new_state.map(|p| (p, Instant::now()));
                    st.track_at = Instant::now();
                }
            }
            match &track {
                Some(t) if !t.full => media_key(cmd),
                _ => {
                    let _ = self.ivars().state.borrow().cmd_tx.send(cmd);
                }
            }
            self.setNeedsDisplay(true);
            return;
        }
        let l = layout(self.inner_width(), notch_h);
        let on_music = self.ivars().state.borrow().page == Page::Music;
        if on_music && (contains(l.art, p) || contains(l.title, p) || contains(l.artist, p)) {
            // Click artwork / title → bring the player app / tab to the front.
            if track.is_some() {
                let _ = self.ivars().state.borrow().cmd_tx.send(Cmd::Focus);
            }
        } else if p.y <= notch_h {
            // Clicking the notch strip again closes it; empty space does nothing.
            self.set_expanded(false);
        }
    }

    fn ctl_at(&self, p: NSPoint) -> Option<Ctl> {
        let l = ctl_layout(self.inner_width(), self.ivars().state.borrow().geo.notch_h);
        if let Some((c, _)) = l.tiles.iter().find(|(_, r)| contains(*r, p)) {
            return Some(*c);
        }
        if contains(l.vol_icon, p) {
            Some(Ctl::Mute)
        } else if contains(slider_hit(l.vol_track), p) {
            Some(Ctl::Volume)
        } else if contains(slider_hit(l.bri_track), p) {
            Some(Ctl::Brightness)
        } else {
            None
        }
    }

    fn controls_click(&self, p: NSPoint) {
        if self.ivars().state.borrow().detail.is_some() {
            return self.detail_click(p);
        }
        let (_, btn) = speed_row(self.inner_width(), self.ivars().state.borrow().geo.notch_h);
        if contains(btn, p) {
            let mut st = self.ivars().state.borrow_mut();
            if st.speed_since.is_none() {
                let (tx, rx) = mpsc::channel();
                std::thread::spawn(move || {
                    let _ = tx.send(netspeed::speed_test());
                });
                st.speed_since = Some(Instant::now());
                st.speed_rx = Some(rx);
                drop(st);
                self.setNeedsDisplay(true);
            }
            return;
        }
        let Some(ctl) = self.ctl_at(p) else { return };
        if let Some(pane) = settings_pane(ctl) {
            let mut st = self.ivars().state.borrow_mut();
            if st.click_count >= 2 {
                // double-click: cancel the pending toggle and open the list
                // right here in the notch (AirDrop → its Settings pane)
                st.pending_tile = None;
                drop(st);
                match ctl {
                    Ctl::Wifi => self.open_detail(Detail::Wifi),
                    Ctl::Bluetooth => self.open_detail(Detail::Bluetooth),
                    _ => {
                        open_url(pane);
                        self.set_expanded(false);
                    }
                }
            } else {
                let wait = NSEvent::doubleClickInterval();
                st.pending_tile = Some((ctl, Instant::now() + std::time::Duration::from_secs_f64(wait)));
                st.pressed = Some((Btn::Tab(Page::Controls), Instant::now()));
            }
            return;
        }
        self.apply_tile(ctl, p);
    }

    /// View-space rect around the equaliser bars (collapsed wing or the
    /// music page), generously padded.
    fn eq_dirty_rect(&self) -> NSRect {
        let st = self.ivars().state.borrow();
        let b = self.bounds();
        if st.expanded {
            let l = layout(self.inner_width(), st.geo.notch_h);
            rect(l.eq.origin.x + EAR - 4.0, l.eq.origin.y - 4.0, l.eq.size.width + 8.0, l.eq.size.height + 8.0)
        } else {
            rect(b.size.width - EAR - WING - 8.0, 0.0, WING + 8.0, b.size.height)
        }
    }

    /// Run the audio tap while music plays and the bars are visible; turn
    /// band levels into smooth, auto-gained bar heights. Returns "redraw".
    fn tick_eq(&self) -> bool {
        let mut st = self.ivars().state.borrow_mut();
        let playing = st.track.as_ref().is_some_and(|t| t.playing);
        let visible = st.wings || (st.expanded && st.page == Page::Music);
        let want = playing && visible && config::get().waveform;
        if want {
            st.tap_idle_since = None;
            let may_retry = st.tap_failed_at.is_none_or(|t| t.elapsed().as_secs_f64() > 30.0);
            if st.tap.is_none() && may_retry {
                match tap::Tap::start() {
                    Ok(t) => {
                        eprintln!("notch: audio tap started");
                        st.tap = Some(t);
                        st.tap_failed_at = None;
                    }
                    Err(e) => {
                        eprintln!("notch: audio tap failed: OSStatus {e}");
                        st.tap_failed_at = Some(Instant::now());
                    }
                }
            }
        } else if st.tap.is_some() {
            // keep it a moment (pause / skip), then release the tap
            let since = *st.tap_idle_since.get_or_insert_with(Instant::now);
            if since.elapsed().as_secs_f64() > 3.0 {
                st.tap = None;
                st.tap_idle_since = None;
                st.eq_levels = [0.0; 4];
            }
        }
        if st.tap.is_none() || !playing || !config::get().waveform {
            return false;
        }
        let raw = tap::levels();
        if raw.iter().any(|v| *v > 0.0) && !st.tap_heard {
            st.tap_heard = true;
            eprintln!("notch: audio tap receiving audio (bands {raw:?})");
        }
        for k in 0..4 {
            let lv = raw[k] as f64;
            // auto-gain: track each band's recent peak, decaying slowly
            st.eq_peak[k] = lv.max(st.eq_peak[k] * 0.992).max(1e-4);
            let norm = (lv / st.eq_peak[k]).clamp(0.0, 1.0).sqrt();
            // fast attack, slower fall
            let cur = st.eq_levels[k];
            let k_s = if norm > cur { 0.65 } else { 0.22 };
            st.eq_levels[k] = cur + (norm - cur) * k_s;
        }
        true
    }

    /// Weather page: get permission → location → (city name) → forecast.
    #[allow(deprecated)]
    fn tick_weather(&self) {
        let mut st = self.ivars().state.borrow_mut();
        while let Ok(r) = st.wx_rx.try_recv() {
            match r {
                Ok(w) => {
                    st.weather = Some(w);
                    st.weather_err = None;
                }
                Err(e) => st.weather_err = Some(e),
            }
            drop(st);
            self.setNeedsDisplay(true);
            st = self.ivars().state.borrow_mut();
        }
        if !(st.expanded && st.page == Page::Weather) {
            return;
        }
        let Some(lm) = st.location.clone() else { return };
        let status = unsafe { lm.authorizationStatus() };
        if status == CLAuthorizationStatus::NotDetermined {
            if !st.locating {
                unsafe { lm.requestWhenInUseAuthorization() };
                st.locating = true; // don't spam the request
            }
            return;
        }
        if status != CLAuthorizationStatus::AuthorizedAlways && status != CLAuthorizationStatus::AuthorizedWhenInUse {
            return;
        }
        if st.coords.is_none() {
            if !st.locating || st.weather_at.is_none() {
                unsafe { lm.startUpdatingLocation() };
                st.locating = true;
            }
            if let Some(loc) = unsafe { lm.location() } {
                let c: objc2_core_location::CLLocationCoordinate2D = unsafe { msg_send![&*loc, coordinate] };
                st.coords = Some((c.latitude, c.longitude));
                unsafe { lm.stopUpdatingLocation() };
                st.locating = false;
                // city name (Apple's geocoder, on-device service)
                let geocoder = st.geocoder.get_or_insert_with(|| unsafe { CLGeocoder::new() }).clone();
                let view = self.retain();
                let done = RcBlock::new(move |marks: *mut NSArray<CLPlacemark>, _err: *mut NSError| {
                    let Some(marks) = (unsafe { marks.as_ref() }) else { return };
                    let name = marks.iter().next().and_then(|p| unsafe { p.locality() }).map(|s| s.to_string());
                    view.ivars().state.borrow_mut().place = name;
                    view.setNeedsDisplay(true);
                });
                unsafe { geocoder.reverseGeocodeLocation_completionHandler(&loc, RcBlock::as_ptr(&done)) };
            }
        }
        if let Some((lat, lon)) = st.coords {
            if st.weather_at.is_none_or(|t| t.elapsed().as_secs_f64() > WEATHER_REFRESH_SECS) {
                st.weather_at = Some(Instant::now());
                let _ = st.wx_tx.send((lat, lon));
            }
        }
    }

    /// Camera page: run the front camera only while the page is visible.
    fn tick_camera(&self) {
        let want = {
            let st = self.ivars().state.borrow();
            st.expanded && st.page == Page::Camera && st.expanded_at.elapsed().as_secs_f64() > 0.15
        };
        let on = self.ivars().state.borrow().cam_on;
        if want && !on {
            self.start_camera();
        } else if !want && on {
            self.stop_camera();
        }
    }

    fn camera_rect(&self) -> NSRect {
        let top = self.ivars().state.borrow().geo.notch_h;
        rect(PAD - 6.0, top + 8.0, self.inner_width() - 2.0 * PAD + 12.0, CAMERA_BODY_H - 18.0)
    }

    fn start_camera(&self) {
        let Some(video) = (unsafe { AVMediaTypeVideo }) else { return };
        match unsafe { AVCaptureDevice::authorizationStatusForMediaType(video) } {
            AVAuthorizationStatus::NotDetermined => {
                // ask once; later ticks re-check and start as soon as it's granted
                let mut st = self.ivars().state.borrow_mut();
                if !st.cam_asked {
                    st.cam_asked = true;
                    let asked = RcBlock::new(|_ok: objc2::runtime::Bool| {});
                    unsafe { AVCaptureDevice::requestAccessForMediaType_completionHandler(video, &asked) };
                }
                return;
            }
            AVAuthorizationStatus::Authorized => {}
            _ => {
                let mut st = self.ivars().state.borrow_mut();
                st.cam_denied = true;
                st.cam_on = true;
                return;
            }
        }
        let mut st = self.ivars().state.borrow_mut();
        st.cam_denied = false;
        if st.cam_session.is_none() {
            let Some(device) = (unsafe { AVCaptureDevice::defaultDeviceWithMediaType(video) }) else { return };
            let Ok(input) = (unsafe { AVCaptureDeviceInput::deviceInputWithDevice_error(&device) }) else { return };
            let session = unsafe { AVCaptureSession::new() };
            unsafe {
                if session.canAddInput(&input) {
                    session.addInput(&input);
                }
            }
            st.cam_session = Some(session);
        }
        let session = st.cam_session.clone().unwrap();
        drop(st);

        // layer-backed host view with the live preview, mirrored like a mirror
        let r = self.camera_rect();
        let host = NSView::new(self.mtm());
        host.setFrame(rect(r.origin.x + EAR, r.origin.y, r.size.width, r.size.height));
        host.setWantsLayer(true);
        if let Some(layer) = host.layer() {
            layer.setCornerRadius(16.0);
            layer.setMasksToBounds(true);
            let preview = unsafe { AVCaptureVideoPreviewLayer::layerWithSession(&session) };
            if let Some(g) = unsafe { AVLayerVideoGravityResizeAspectFill } {
                unsafe { preview.setVideoGravity(g) };
            }
            if let Some(conn) = unsafe { preview.connection() } {
                unsafe {
                    conn.setAutomaticallyAdjustsVideoMirroring(false);
                    conn.setVideoMirrored(true);
                }
            }
            preview.setFrame(rect(0.0, 0.0, r.size.width, r.size.height));
            layer.addSublayer(&preview);
        }
        self.addSubview(&host);
        let worker = SendSession(session);
        std::thread::spawn(move || { let w = worker; unsafe { w.0.startRunning() } });
        let mut st = self.ivars().state.borrow_mut();
        st.cam_view = Some(host);
        st.cam_on = true;
    }

    fn stop_camera(&self) {
        let mut st = self.ivars().state.borrow_mut();
        st.cam_on = false;
        if let Some(v) = st.cam_view.take() {
            v.removeFromSuperview();
        }
        if let Some(s) = st.cam_session.clone() {
            let worker = SendSession(s);
            std::thread::spawn(move || { let w = worker; unsafe { w.0.stopRunning() } });
        }
    }

    // ================= ask Claude =================

    /// Keep the text field / answer view in sync with the Claude page.
    fn tick_ask(&self) {
        let (want, top, has_answer) = {
            let st = self.ivars().state.borrow();
            (
                st.expanded && st.page == Page::Claude && st.expanded_at.elapsed().as_secs_f64() > 0.2,
                st.geo.notch_h,
                st.ask_answer.is_some() || st.ask_pending,
            )
        };
        let w = self.inner_width();
        let mtm = self.mtm();
        if !want {
            let (f, v, c) = {
                let mut st = self.ivars().state.borrow_mut();
                (st.ask_field.take(), st.ask_view.take(), st.ask_copy.take())
            };
            if let Some(c) = c {
                c.removeFromSuperview();
            }
            if let Some(f) = f {
                f.removeFromSuperview();
            }
            if let Some(v) = v {
                v.removeFromSuperview();
            }
            if !self.ivars().state.borrow().pw_field.is_some() {
                WANT_KEY.store(false, std::sync::atomic::Ordering::SeqCst);
            }
            return;
        }
        if self.ivars().state.borrow().ask_field.is_none() {
            let pill = ask_pill(w, top);
            let field = NSTextField::new(mtm);
            // sits inside the capsule we draw: after the ✦, before the send button
            field.setFrame(rect(pill.origin.x + 36.0 + EAR, pill.origin.y + 8.0, pill.size.width - 36.0 - 42.0, 20.0));
            field.setBezeled(false);
            field.setBordered(false);
            field.setDrawsBackground(false);
            field.setTextColor(Some(&NSColor::whiteColor()));
            field.setFont(Some(&font(14.0, 0.0)));
            field.setFocusRingType(NSFocusRingType::None);
            unsafe {
                let ph_font = font(14.0, 0.0);
                let ph_col = NSColor::colorWithWhite_alpha(1.0, 0.35);
                let keys: [&NSAttributedStringKey; 2] = [NSFontAttributeName, NSForegroundColorAttributeName];
                let vals: [&AnyObject; 2] = [&ph_font, &ph_col];
                let attrs = NSDictionary::from_slices(&keys, &vals);
                let ph = objc2_foundation::NSAttributedString::initWithString_attributes(
                    objc2_foundation::NSAttributedString::alloc(),
                    &NSString::from_str("ถาม Claude…"),
                    Some(&attrs),
                );
                field.setPlaceholderAttributedString(Some(&ph));
            }
            unsafe {
                field.setTarget(Some(self));
                field.setAction(Some(sel!(askSubmit:)));
            }
            self.addSubview(&field);
            WANT_KEY.store(true, std::sync::atomic::Ordering::SeqCst);
            if let Some(win) = self.window() {
                win.makeKeyWindow();
                win.makeFirstResponder(Some(&field));
            }
            self.ivars().state.borrow_mut().ask_field = Some(field);
        }
        let need_view = has_answer && self.bounds().size.height >= top + CLAUDE_CHAT_H - 2.0;
        let have_view = self.ivars().state.borrow().ask_view.is_some();
        if need_view && !have_view {
            let scroll = NSTextView::scrollableTextView(mtm);
            scroll.setFrame(rect(PAD + EAR + 4.0, top + 190.0, w - 2.0 * PAD - 8.0, CLAUDE_CHAT_H - 190.0 - 18.0));
            scroll.setDrawsBackground(false);
            scroll.setAutohidesScrollers(true);
            if let Some(tv) = scroll.documentView().and_then(|v| v.downcast::<NSTextView>().ok()) {
                tv.setEditable(false);
                tv.setSelectable(true);
                tv.setDrawsBackground(false);
                tv.setTextContainerInset(NSSize::new(10.0, 10.0));
            }
            self.addSubview(&scroll);
            // copy button, on top of the answer's top-right corner
            let f = scroll.frame();
            let btn = unsafe {
                objc2_app_kit::NSButton::buttonWithTitle_target_action(&NSString::from_str("คัดลอก"), Some(self), Some(sel!(copyAnswer:)), mtm)
            };
            btn.setBordered(false);
            btn.setFont(Some(&font(11.5, unsafe { NSFontWeightMedium })));
            btn.setContentTintColor(Some(&NSColor::colorWithWhite_alpha(1.0, 0.7)));
            if let Some(img) = small_symbol("doc.on.doc") {
                btn.setImage(Some(&img));
                btn.setImagePosition(objc2_app_kit::NSCellImagePosition::ImageLeading);
            }
            // left of the "esc  เริ่มใหม่" hint in the box's top-right corner
            btn.setFrame(rect(f.origin.x + f.size.width - 84.0 - 82.0, f.origin.y + 2.0, 82.0, 20.0));
            self.addSubview(&btn);
            let mut st = self.ivars().state.borrow_mut();
            st.ask_view = Some(scroll);
            st.ask_copy = Some(btn);
            drop(st);
            self.refresh_answer();
        } else if !need_view && have_view {
            let (v, c) = {
                let mut st = self.ivars().state.borrow_mut();
                (st.ask_view.take(), st.ask_copy.take())
            };
            if let Some(v) = v {
                v.removeFromSuperview();
            }
            if let Some(c) = c {
                c.removeFromSuperview();
            }
        }
        // copy button only once there's something to copy
        if let Some(c) = &self.ivars().state.borrow().ask_copy {
            let st = self.ivars().state.borrow();
            c.setHidden(st.ask_pending || st.ask_answer.is_none());
        }
    }

    /// Put the current Q/A into the answer view.
    fn refresh_answer(&self) {
        let st = self.ivars().state.borrow();
        let Some(scroll) = &st.ask_view else { return };
        let Some(tv) = scroll.documentView().and_then(|v| v.downcast::<NSTextView>().ok()) else { return };
        let q = st.ask_q.clone().unwrap_or_default();
        let answer = if st.ask_pending { "✻ กำลังคิด…".to_string() } else { st.ask_answer.clone().unwrap_or_default() };
        let rendered = markdown::render(&q, &answer, &markdown::Theme { size: 13.5 });
        if let Some(storage) = unsafe { tv.textStorage() } {
            storage.setAttributedString(&rendered);
        }
        tv.scrollRangeToVisible(objc2_foundation::NSRange::new(0, 0));
    }

    /// Copy the whole answer (as written, Markdown included) to the clipboard.
    fn copy_answer(&self) {
        let (text, btn) = {
            let st = self.ivars().state.borrow();
            (st.ask_answer.clone(), st.ask_copy.clone())
        };
        let Some(text) = text else { return };
        let pb = objc2_app_kit::NSPasteboard::generalPasteboard();
        pb.clearContents();
        pb.setString_forType(&NSString::from_str(&text), unsafe { objc2_app_kit::NSPasteboardTypeString });
        if let Some(b) = btn {
            b.setTitle(&NSString::from_str("คัดลอกแล้ว"));
            if let Some(img) = small_symbol("checkmark") {
                b.setImage(Some(&img));
            }
            b.setContentTintColor(Some(&NSColor::colorWithSRGBRed_green_blue_alpha(0.3, 0.85, 0.45, 1.0)));
            let b2 = b.clone();
            let back = RcBlock::new(move |_t: NonNull<NSTimer>| {
                b2.setTitle(&NSString::from_str("คัดลอก"));
                if let Some(img) = small_symbol("doc.on.doc") {
                    b2.setImage(Some(&img));
                }
                b2.setContentTintColor(Some(&NSColor::colorWithWhite_alpha(1.0, 0.7)));
            });
            unsafe { NSTimer::scheduledTimerWithTimeInterval_repeats_block(1.5, false, &back) };
        }
    }

    fn ask_submit(&self) {
        let text = {
            let st = self.ivars().state.borrow();
            st.ask_field.as_ref().map(|f| f.stringValue().to_string()).unwrap_or_default()
        };
        let text = text.trim().to_string();
        if text.is_empty() || self.ivars().state.borrow().ask_pending {
            return;
        }
        {
            let mut st = self.ivars().state.borrow_mut();
            if let Some(f) = &st.ask_field {
                f.setStringValue(&NSString::from_str(""));
            }
            st.ask_pending = true;
            st.ask_q = Some(text.clone());
            let session = st.ask_session.clone();
            let _ = st.ask_tx.send(ask::Question { text, session });
        }
        self.refresh_answer();
        self.relayout();
        self.setNeedsDisplay(true);
    }

    fn ask_reset(&self) {
        {
            let mut st = self.ivars().state.borrow_mut();
            if st.ask_pending {
                return; // let the running answer finish
            }
            st.ask_session = None;
            st.ask_q = None;
            st.ask_answer = None;
        }
        self.relayout();
    }

    // ================= file shelf =================

    fn update_drop_side(&self, sender: &ProtocolObject<dyn NSDraggingInfo>) {
        let p = self.convertPoint_fromView(sender.draggingLocation(), None);
        let left = p.x - EAR < self.inner_width() / 2.0;
        let mut st = self.ivars().state.borrow_mut();
        if st.drop_to_shelf != left {
            st.drop_to_shelf = left;
            drop(st);
            self.setNeedsDisplay(true);
        }
    }

    fn add_to_shelf(&self, files: &[Retained<NSURL>]) {
        {
            let mut st = self.ivars().state.borrow_mut();
            for u in files {
                if let Some(path) = u.path() {
                    let pb = std::path::PathBuf::from(path.to_string());
                    if !st.shelf.contains(&pb) {
                        st.shelf.push(pb);
                    }
                }
            }
            shelf::save(&st.shelf);
            if st.page != Page::Drives || st.browse.is_some() {
                st.page = Page::Drives;
                st.browse = None;
                st.page_changed = Instant::now();
            }
        }
        self.relayout();
        self.setNeedsDisplay(true);
    }

    fn shelf_click(&self, p: NSPoint) {
        let w = self.inner_width();
        let (top, n) = {
            let st = self.ivars().state.borrow();
            (st.geo.notch_h, st.shelf.len())
        };
        if n > 0 && contains(shelf_clear_rect(w, top), p) {
            let mut st = self.ivars().state.borrow_mut();
            st.shelf.clear();
            shelf::save(&st.shelf);
            drop(st);
            return self.setNeedsDisplay(true);
        }
        let rects = shelf_rects(w, top, n);
        let Some(i) = rects.iter().position(|r| contains(*r, p)) else { return };
        // little × in the corner removes it
        let r = rects[i];
        if contains(rect(r.origin.x + r.size.width - 22.0, r.origin.y, 22.0, 22.0), p) {
            let mut st = self.ivars().state.borrow_mut();
            st.shelf.remove(i);
            st.shelf_hover = None;
            shelf::save(&st.shelf);
            drop(st);
            return self.setNeedsDisplay(true);
        }
        self.ivars().state.borrow_mut().shelf_press = Some((i, p));
    }

    fn shot_click(&self, p: NSPoint) {
        let (shot, nh) = {
            let st = self.ivars().state.borrow();
            (st.shot.clone(), st.geo.notch_h)
        };
        let Some(shot) = shot else { return };
        let (thumb, btns) = shot_layout(self.inner_width(), nh, shot.dims);
        if contains(thumb, p) {
            self.ivars().state.borrow_mut().shot_press = Some(p);
            return;
        }
        let url = NSURL::fileURLWithPath(&NSString::from_str(&shot.path.to_string_lossy()));
        match btns.iter().find(|(_, r)| contains(*r, p)).map(|(b, _)| *b) {
            Some(ShotBtn::Copy) => {
                // the image itself (paste into chats, docs…)
                let pb = objc2_app_kit::NSPasteboard::generalPasteboard();
                pb.clearContents();
                let png = shot.path.extension().is_some_and(|e| e.eq_ignore_ascii_case("png"));
                let ok = match std::fs::read(&shot.path) {
                    Ok(bytes) if png => {
                        let data = objc2_foundation::NSData::with_bytes(&bytes);
                        pb.setData_forType(Some(&data), unsafe { objc2_app_kit::NSPasteboardTypePNG })
                    }
                    _ => NSImage::initWithContentsOfFile(NSImage::alloc(), &NSString::from_str(&shot.path.to_string_lossy()))
                        .and_then(|i| i.TIFFRepresentation())
                        .is_some_and(|d| pb.setData_forType(Some(&d), unsafe { objc2_app_kit::NSPasteboardTypeTIFF })),
                };
                let mut st = self.ivars().state.borrow_mut();
                st.shot_msg = Some((if ok { "คัดลอกรูปแล้ว" } else { "คัดลอกไม่ได้" }.into(), Instant::now()));
            }
            Some(ShotBtn::Reveal) => {
                NSWorkspace::sharedWorkspace().activateFileViewerSelectingURLs(&NSArray::from_retained_slice(&[url]));
            }
            Some(ShotBtn::Close) => {
                let mut st = self.ivars().state.borrow_mut();
                st.banner = None;
                st.shot = None;
                st.shot_hover = None;
            }
            Some(ShotBtn::Trash) => {
                let _ = objc2_foundation::NSFileManager::defaultManager().trashItemAtURL_resultingItemURL_error(&url, None);
                let mut st = self.ivars().state.borrow_mut();
                st.banner = None;
                st.shot = None;
                st.shot_hover = None;
            }
            // empty space on the card: nothing (it stays until ✕ / ลบ)
            None => return,
        }
        self.relayout();
        self.setNeedsDisplay(true);
    }

    /// Drag the screenshot out of the card (into a chat, a folder, an app).
    fn shot_drag_out(&self, event: &NSEvent) {
        let (shot, nh) = {
            let st = self.ivars().state.borrow();
            (st.shot.clone(), st.geo.notch_h)
        };
        let Some(shot) = shot else { return };
        let url = NSURL::fileURLWithPath(&NSString::from_str(&shot.path.to_string_lossy()));
        let item = NSDraggingItem::initWithPasteboardWriter(NSDraggingItem::alloc(), ProtocolObject::from_ref(&*url));
        let (thumb, _) = shot_layout(self.inner_width(), nh, shot.dims);
        unsafe { item.setDraggingFrame_contents(rect(thumb.origin.x + EAR, thumb.origin.y, thumb.size.width, thumb.size.height), Some(&shot.thumb)) };
        let items = NSArray::from_retained_slice(&[item]);
        // (the card stays: drag it to as many places as you like)
        self.beginDraggingSessionWithItems_event_source(&items, event, ProtocolObject::from_ref(self));
    }

    fn draw_shot_card(&self, w: f64, f: &Frame, a: f64) {
        let Some(shot) = &f.shot else { return };
        if a <= 0.0 {
            return;
        }
        let nh = f.geo.notch_h;
        let side = (w - f.geo.notch_w) / 2.0;
        // top strip: what happened, and the image size
        if let Some(i) = self.symbol("camera.viewfinder", 14.0, (1.0, 1.0, 1.0, 1.0)) {
            draw_centered(&i, rect(12.0, 0.0, 24.0, nh), a, 1.0);
        }
        draw_text("แคปหน้าจอแล้ว", rect(40.0, (nh - 17.0) / 2.0, side - 46.0, 17.0), &font(13.0, unsafe { NSFontWeightSemibold }), &white(a), NSTextAlignment::Left);
        let info = if shot.dims.0 > 0 { format!("{} × {}  ·  {}", shot.dims.0, shot.dims.1, drives::size(shot.bytes)) } else { drives::size(shot.bytes) };
        draw_text(&info, rect(w - side + 8.0, (nh - 15.0) / 2.0, side - 22.0 - 30.0, 15.0), &font(11.0, unsafe { NSFontWeightMedium }), &white(0.6 * a), NSTextAlignment::Right);
        // thumbnail
        let (thumb, btns) = shot_layout(w, nh, shot.dims);
        NSGraphicsContext::saveGraphicsState_class();
        NSBezierPath::bezierPathWithRoundedRect_xRadius_yRadius(thumb, 8.0, 8.0).addClip();
        if let Some(ctx) = NSGraphicsContext::currentContext() {
            ctx.setImageInterpolation(NSImageInterpolation::High);
        }
        draw_image(&shot.thumb, thumb, NSRect::ZERO, a);
        NSGraphicsContext::restoreGraphicsState_class();
        let ring = NSBezierPath::bezierPathWithRoundedRect_xRadius_yRadius(thumb, 8.0, 8.0);
        ring.setLineWidth(1.0);
        white(0.18 * a).setStroke();
        ring.stroke();
        // name + hint (or "copied")
        let x0 = thumb.origin.x + thumb.size.width + 14.0;
        let tw = w - 14.0 - x0;
        let name = shot.path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        draw_text(&name, rect(x0, nh + 8.0, tw, 16.0), &font(12.0, unsafe { NSFontWeightSemibold }), &white(0.9 * a), NSTextAlignment::Left);
        match &f.shot_msg {
            Some(m) => draw_text(m, rect(x0, nh + 26.0, tw, 15.0), &font(11.0, unsafe { NSFontWeightSemibold }), &rgb(CHARGE_GREEN, a), NSTextAlignment::Left),
            None => draw_text("ลากรูปไปวางได้หลายที่ · คลิกเพื่อเปิด · ✕ เพื่อเก็บ", rect(x0, nh + 26.0, tw, 15.0), &font(11.0, 0.0), &white(0.5 * a), NSTextAlignment::Left),
        }
        for (b, r) in btns {
            let hovered = f.shot_hover == Some(b);
            if b == ShotBtn::Close {
                fill_circle(center(r), 11.0, &white(if hovered { 0.24 } else { 0.12 } * a));
                if let Some(i) = self.symbol("xmark", 9.5, (1.0, 1.0, 1.0, if hovered { 1.0 } else { 0.75 })) {
                    draw_centered(&i, r, a, 1.0);
                }
                continue;
            }
            let (label, icon, danger) = match b {
                ShotBtn::Copy => ("คัดลอก", "doc.on.doc", false),
                ShotBtn::Reveal => ("Finder", "folder", false),
                ShotBtn::Trash => ("ลบ", "trash", true),
                ShotBtn::Close => continue,
            };
            let bg = if hovered && danger { rgb(LOW_RED, 0.85 * a) } else { white(if hovered { 0.2 } else { 0.11 } * a) };
            fill_round(r, r.size.height / 2.0, &bg);
            let col = if danger && !hovered { LOW_RED } else { (1.0, 1.0, 1.0) };
            let lf = font(11.5, unsafe { NSFontWeightSemibold });
            let tw = text_width(label, &lf);
            let total = 16.0 + tw;
            let bx = r.origin.x + (r.size.width - total) / 2.0;
            if let Some(i) = self.symbol(icon, 11.0, (col.0, col.1, col.2, 1.0)) {
                draw_centered(&i, rect(bx, r.origin.y, 12.0, r.size.height), a, 1.0);
            }
            draw_text(label, rect(bx + 16.0, r.origin.y + (r.size.height - 15.0) / 2.0, tw + 4.0, 15.0), &lf, &rgb(col, a), NSTextAlignment::Left);
        }
    }

    fn shelf_drag_out(&self, idx: usize, event: &NSEvent) {
        let (path, top) = {
            let st = self.ivars().state.borrow();
            (st.shelf.get(idx).cloned(), st.geo.notch_h)
        };
        let Some(path) = path else { return };
        let url = NSURL::fileURLWithPath(&NSString::from_str(&path.to_string_lossy()));
        let item = NSDraggingItem::initWithPasteboardWriter(NSDraggingItem::alloc(), ProtocolObject::from_ref(&*url));
        let r = shelf_rects(self.inner_width(), top, idx + 1)[idx];
        let icon = NSWorkspace::sharedWorkspace().iconForFile(&NSString::from_str(&path.to_string_lossy()));
        unsafe {
            item.setDraggingFrame_contents(
                rect(r.origin.x + EAR + (r.size.width - 44.0) / 2.0, r.origin.y + 6.0, 44.0, 44.0),
                Some(&icon),
            )
        };
        self.ivars().state.borrow_mut().shelf_dragging = Some(path);
        let items = NSArray::from_retained_slice(&[item]);
        self.beginDraggingSessionWithItems_event_source(&items, event, ProtocolObject::from_ref(self));
    }

    fn open_detail(&self, d: Detail) {
        {
            let mut st = self.ivars().state.borrow_mut();
            st.detail = Some(d);
            st.list_scroll = 0.0;
            st.join_failed = None;
            match d {
                Detail::Wifi => {
                    // network names need Location permission (asked once)
                    if let Some(lm) = &st.location {
                        if unsafe { lm.authorizationStatus() } == CLAuthorizationStatus::NotDetermined {
                            unsafe { lm.requestWhenInUseAuthorization() };
                        }
                    }
                    st.scanning = true;
                    let _ = st.req_tx.send(nets::Req::ScanWifi);
                    st.next_scan = Some(Instant::now() + std::time::Duration::from_secs(12));
                }
                Detail::Bluetooth => {
                    let _ = st.req_tx.send(nets::Req::ListBt);
                }
                Detail::Mirror => {
                    let (tx, rx) = mpsc::channel();
                    airplay::scan(3.0, tx);
                    st.airplay_rx = Some(rx);
                    st.scanning = true;
                    st.mirroring = airplay::mirroring();
                }
            }
        }
        self.relayout();
        self.setNeedsDisplay(true);
    }

    fn close_detail(&self) {
        self.hide_password_field();
        {
            let mut st = self.ivars().state.borrow_mut();
            st.detail = None;
            st.password_for = None;
        }
        self.relayout();
        self.setNeedsDisplay(true);
    }

    /// Rows of the open list with their rects (inner coords, before clipping).
    fn detail_rows(&self, w: f64) -> Vec<(Row, NSRect)> {
        let st = self.ivars().state.borrow();
        let top = st.geo.notch_h;
        let mut y = top + 46.0 - st.list_scroll;
        let x = PAD - 6.0;
        let rw = w - 2.0 * PAD + 12.0;
        let mut out = Vec::new();
        match st.detail {
            Some(Detail::Wifi) => {
                if st.wifi_err.as_deref() == Some("location") {
                    out.push((Row::LocationHint, rect(x, y, rw, 52.0)));
                    return out;
                }
                for n in &st.nets {
                    let h = if st.password_for.as_deref() == Some(&n.ssid) { ROW_H + 38.0 } else { ROW_H };
                    out.push((Row::Net(n.ssid.clone()), rect(x, y, rw, h - 2.0)));
                    y += h;
                }
            }
            Some(Detail::Bluetooth) => {
                for d in &st.bt_devs {
                    out.push((Row::Bt(d.addr.clone()), rect(x, y, rw, ROW_H - 2.0)));
                    y += ROW_H;
                }
            }
            Some(Detail::Mirror) => {
                for n in &st.airplay {
                    out.push((Row::AirPlay(n.clone()), rect(x, y, rw, ROW_H - 2.0)));
                    y += ROW_H;
                }
            }
            None => {}
        }
        out
    }

    fn list_area(&self) -> NSRect {
        let st = self.ivars().state.borrow();
        let top = st.geo.notch_h;
        rect(0.0, top + 42.0, self.inner_width(), DETAIL_BODY_H - 50.0)
    }

    fn detail_header(&self, w: f64) -> (NSRect, NSRect) {
        let top = self.ivars().state.borrow().geo.notch_h;
        (rect(PAD - 8.0, top + 6.0, 110.0, 30.0), rect(w - PAD - 40.0, top + 10.0, 40.0, 22.0))
    }

    fn detail_click(&self, p: NSPoint) {
        let w = self.inner_width();
        let (back, switch) = self.detail_header(w);
        let detail = self.ivars().state.borrow().detail;
        if contains(back, p) {
            return self.close_detail();
        }
        if contains(switch, p) {
            match detail {
                Some(Detail::Wifi) => {
                    self.apply_tile(Ctl::Wifi, p);
                    let mut st = self.ivars().state.borrow_mut();
                    st.nets.clear();
                    st.scanning = true;
                    st.next_scan = Some(Instant::now() + std::time::Duration::from_secs(4));
                }
                Some(Detail::Bluetooth) => {
                    self.apply_tile(Ctl::Bluetooth, p);
                    let st = self.ivars().state.borrow();
                    let _ = st.req_tx.send(nets::Req::ListBt);
                }
                // "ตั้งค่าจอ" in place of the switch
                Some(Detail::Mirror) => {
                    open_url(DISPLAYS_PANE);
                    self.set_expanded(false);
                }
                None => {}
            }
            return self.setNeedsDisplay(true);
        }
        if !contains(self.list_area(), p) {
            return;
        }
        let Some((row, r)) = self.detail_rows(w).into_iter().find(|(_, r)| contains(*r, p)) else { return };
        match row {
            Row::LocationHint => {
                let st = self.ivars().state.borrow();
                let status = st.location.as_ref().map(|lm| unsafe { lm.authorizationStatus() });
                if status == Some(CLAuthorizationStatus::NotDetermined) {
                    if let Some(lm) = &st.location {
                        unsafe { lm.requestWhenInUseAuthorization() };
                    }
                } else {
                    drop(st);
                    open_url("x-apple.systempreferences:com.apple.preference.security?Privacy_LocationServices");
                    self.set_expanded(false);
                }
            }
            Row::Net(ssid) => {
                let mut st = self.ivars().state.borrow_mut();
                let Some(n) = st.nets.iter().find(|n| n.ssid == ssid).cloned() else { return };
                if n.current || st.joining.is_some() {
                    return;
                }
                if st.password_for.as_deref() == Some(&ssid) {
                    // click inside the expanded row: the join button
                    let join_btn = rect(r.origin.x + r.size.width - 78.0, r.origin.y + ROW_H, 72.0, 28.0);
                    drop(st);
                    if contains(join_btn, p) {
                        self.submit_password();
                    }
                    return;
                }
                st.join_failed = None;
                if n.known || !n.secure {
                    st.joining = Some(ssid.clone());
                    let _ = st.req_tx.send(nets::Req::Join { ssid, password: None });
                    drop(st);
                    self.hide_password_field();
                } else {
                    st.password_for = Some(ssid);
                    drop(st);
                    self.show_password_field();
                }
            }
            Row::Bt(addr) => {
                let mut st = self.ivars().state.borrow_mut();
                if st.bt_busy.is_some() {
                    return;
                }
                let Some(d) = st.bt_devs.iter().find(|d| d.addr == addr).cloned() else { return };
                st.bt_busy = Some(addr.clone());
                let _ = st.req_tx.send(nets::Req::SetBt { addr, connect: !d.connected });
            }
            Row::AirPlay(_) => {
                // no public API to connect → Apple's Displays settings, where
                // the "+" menu lists the same receivers
                open_url(DISPLAYS_PANE);
                self.set_expanded(false);
                return;
            }
        }
        self.setNeedsDisplay(true);
    }

    fn scroll_list(&self, dy: f64) {
        let w = self.inner_width();
        let content = {
            let rows = self.detail_rows(w);
            let st = self.ivars().state.borrow();
            rows.last().map(|(_, r)| r.origin.y + r.size.height + st.list_scroll).unwrap_or(0.0)
        };
        let area = self.list_area();
        let max = (content - (area.origin.y + area.size.height) + 6.0).max(0.0);
        {
            let mut st = self.ivars().state.borrow_mut();
            if st.password_for.is_some() {
                return; // keep the text field where it is
            }
            st.list_scroll = (st.list_scroll - dy).clamp(0.0, max);
        }
        self.setNeedsDisplay(true);
    }

    fn show_password_field(&self) {
        let w = self.inner_width();
        let mtm = self.mtm();
        let ssid = self.ivars().state.borrow().password_for.clone();
        let Some(ssid) = ssid else { return };
        let Some((_, r)) = self.detail_rows(w).into_iter().find(|(row, _)| *row == Row::Net(ssid.clone())) else {
            return;
        };
        self.hide_password_field();
        let field = NSSecureTextField::new(mtm);
        // view coords include the ear offset
        field.setFrame(rect(r.origin.x + 30.0 + EAR, r.origin.y + ROW_H + 2.0, r.size.width - 30.0 - 86.0, 24.0));
        field.setBezeled(false);
        field.setDrawsBackground(true);
        field.setBackgroundColor(Some(&NSColor::colorWithWhite_alpha(1.0, 0.12)));
        field.setTextColor(Some(&NSColor::whiteColor()));
        field.setFont(Some(&font(13.0, 0.0)));
        field.setFocusRingType(NSFocusRingType::None);
        field.setPlaceholderString(Some(&NSString::from_str("รหัสผ่าน")));
        unsafe {
            field.setTarget(Some(self));
            field.setAction(Some(sel!(submitPassword:)));
        }
        self.addSubview(&field);
        WANT_KEY.store(true, std::sync::atomic::Ordering::SeqCst);
        if let Some(win) = self.window() {
            win.makeKeyWindow();
            win.makeFirstResponder(Some(&field));
        }
        self.ivars().state.borrow_mut().pw_field = Some(field);
    }

    fn hide_password_field(&self) {
        let field = self.ivars().state.borrow_mut().pw_field.take();
        if let Some(f) = field {
            f.removeFromSuperview();
        }
        let ask_up = self.ivars().state.borrow().ask_field.is_some();
        WANT_KEY.store(ask_up, std::sync::atomic::Ordering::SeqCst);
    }

    fn submit_password(&self) {
        let (field, ssid) = {
            let st = self.ivars().state.borrow();
            (st.pw_field.clone(), st.password_for.clone())
        };
        let (Some(field), Some(ssid)) = (field, ssid) else { return };
        let pw = field.stringValue().to_string();
        if pw.is_empty() {
            return;
        }
        self.hide_password_field();
        let mut st = self.ivars().state.borrow_mut();
        st.password_for = None;
        st.joining = Some(ssid.clone());
        let _ = st.req_tx.send(nets::Req::Join { ssid, password: Some(pw) });
        drop(st);
        self.setNeedsDisplay(true);
    }

    /// Perform a control's single-click action.
    fn apply_tile(&self, ctl: Ctl, p: NSPoint) {
        use controls::Action;
        let mut st = self.ivars().state.borrow_mut();
        let Some(c) = st.controls.as_mut() else { return };
        let action = match ctl {
            Ctl::Wifi => {
                c.wifi = !c.wifi;
                c.wifi_connected = false;
                c.wifi_ssid = None;
                Some(Action::Wifi(c.wifi))
            }
            Ctl::Bluetooth => c.bluetooth.as_mut().map(|b| {
                *b = !*b;
                c.bt_device = None;
                Action::Bluetooth(*b)
            }),
            Ctl::Dark => {
                c.dark = !c.dark;
                Some(Action::Dark(c.dark))
            }
            Ctl::Mute => {
                c.muted = !c.muted;
                Some(Action::Mute(c.muted))
            }
            Ctl::Volume | Ctl::Brightness => {
                st.dragging = Some(ctl);
                drop(st);
                return self.drag_to(p);
            }
            Ctl::AirDrop => {
                drop(st);
                self.set_expanded(false);
                pick_files_for_airdrop(self.mtm());
                return;
            }
            Ctl::Mirror => {
                drop(st);
                return self.open_detail(Detail::Mirror);
            }
        };
        st.controls_touched = Some(Instant::now());
        st.pressed = Some((Btn::Tab(Page::Controls), Instant::now()));
        if let Some(a) = action {
            let _ = st.action_tx.send(a);
        }
        drop(st);
        self.setNeedsDisplay(true);
    }

    /// Slider drag (volume / brightness).
    fn drag_to(&self, p: NSPoint) {
        let w = self.inner_width();
        let mut st = self.ivars().state.borrow_mut();
        let Some(which) = st.dragging else { return };
        let l = ctl_layout(w, st.geo.notch_h);
        st.controls_touched = Some(Instant::now());
        let Some(c) = st.controls.as_mut() else { return };
        match which {
            Ctl::Volume => {
                let v = slider_value(l.vol_track, p.x);
                if hit_end(c.volume, v) {
                    bump();
                }
                c.volume = v;
                c.muted = false;
                let _ = st.action_tx.send(controls::Action::Volume(v));
            }
            Ctl::Brightness => {
                let v = slider_value(l.bri_track, p.x);
                if hit_end(c.brightness.unwrap_or(0.5), v) {
                    bump();
                }
                c.brightness = Some(v);
                controls::set_brightness(v);
            }
            _ => {}
        }
        drop(st);
        self.setNeedsDisplay(true);
    }

    /// Called ~30×/s by the timer on the main thread.
    fn tick(&self) {
        let mut changed_shape = false;
        let mut redraw = false;
        let mut show_pw = false;
        let mut answer_arrived = false;
        let mut spin_dirty = false;
        // settings window: pick up config changes (~1×/s)
        let config_tick = self.ivars().state.borrow().hud_poll % 30 == 0;
        if config_tick {
            if config::reload_if_changed() {
                let cfg = config::get();
                // "เปิดใช้ notch" switch: hide / show the island (app keeps running)
                let win = self.ivars().state.borrow().window.clone();
                if let Some(win) = win {
                    if cfg.notch_enabled && !win.isVisible() {
                        win.orderFrontRegardless();
                    } else if !cfg.notch_enabled && win.isVisible() {
                        self.set_expanded(false);
                        win.orderOut(None);
                        if let Some((edge, _)) = &self.ivars().state.borrow().edge {
                            edge.orderOut(None);
                        }
                    }
                }
                let mut st = self.ivars().state.borrow_mut();
                if !cfg.claude_status {
                    st.sessions.clear();
                }
                if !cfg.camera_dot {
                    st.privacy = privacy::Privacy::default();
                }
                let pages = enabled_pages();
                if !pages.iter().any(|(p, _)| *p == st.page) {
                    st.page = pages[0].0;
                }
                // "show on" may have changed
                let display_changed = st.display != cfg.display;
                st.display = cfg.display.clone();
                drop(st);
                if display_changed {
                    self.screen_changed();
                }
                changed_shape = true;
                redraw = true;
            }
        }
        let cfg = config::get();
        {
            let mut st = self.ivars().state.borrow_mut();
            if let Some(names) = st.airplay_rx.as_ref().and_then(|rx| rx.try_recv().ok()) {
                st.airplay = names;
                st.airplay_rx = None;
                if st.detail == Some(Detail::Mirror) {
                    st.scanning = false;
                }
                redraw = true;
            }
            if st.queue_refetch.is_some_and(|t| Instant::now() >= t) {
                st.queue_refetch = None;
                let _ = st.cmd_tx.send(Cmd::FetchQueue);
            }
            if config_tick && st.expanded && st.page == Page::Music {
                let outs = audio::outputs();
                // a Bluetooth speaker we just connected has appeared → use it
                if let Some((name, at)) = st.out_switch_to.clone() {
                    if let Some(o) = outs.iter().find(|o| o.name == name) {
                        if !o.current {
                            audio::set_output(o);
                        }
                        st.out_switch_to = None;
                        st.last_volume = None;
                    } else if at.elapsed().as_secs_f64() > 20.0 {
                        st.out_switch_to = None;
                    }
                }
                let outs = if st.out_switch_to.is_none() { audio::outputs() } else { outs };
                let bt = idle_bt_speakers(&st.bt_devs, &outs);
                if outs != st.outputs || bt != st.out_bt {
                    st.outputs = outs;
                    st.out_bt = bt;
                    changed_shape |= st.out_open;
                    redraw = true;
                }
                if st.out_switch_to.is_some() || st.bt_busy.is_some() {
                    redraw = true; // spinner
                }
            }
            if config_tick && st.shot.as_ref().is_some_and(|s| !s.path.exists()) {
                st.shot = None;
                if matches!(st.banner, Some((Banner::Shot, ..))) {
                    st.banner = None;
                    changed_shape = true;
                }
            }
            if config_tick && st.expanded && st.page == Page::Controls {
                let m = airplay::mirroring();
                if m != st.mirroring {
                    st.mirroring = m;
                    redraw = true;
                }
            }
            while let Ok(msg) = st.msg_rx.try_recv() {
                match msg {
                    Msg::Track(t) => {
                        changed_shape |= st.track.is_some() != t.is_some();
                        if let Some(app) = t.as_ref().map(|t| t.app) {
                            if st.app_icon.as_ref().map(|(a, _)| *a) != Some(app) {
                                st.app_icon = app_icon(app).map(|i| (app, i));
                            }
                        }
                        let mut t = t;
                        if let (Some(tr), Some((p, at))) = (t.as_mut(), st.optimistic) {
                            if at.elapsed().as_secs_f64() < 1.5 {
                                tr.playing = p;
                            } else {
                                st.optimistic = None;
                            }
                        }
                        if let (Some(tr), Some((v, at))) = (t.as_mut(), st.vol_target) {
                            if at.elapsed().as_secs_f64() < 2.0 {
                                tr.volume = Some(v);
                            } else {
                                st.vol_target = None;
                            }
                        }
                        if let (Some(tr), Some((secs, at))) = (t.as_mut(), st.seek_target) {
                            let age = at.elapsed().as_secs_f64();
                            if age < 2.0 {
                                tr.position = secs + if tr.playing { age } else { 0.0 };
                            } else {
                                st.seek_target = None;
                            }
                        }
                        st.track = t;
                        st.track_at = Instant::now();
                    }
                    Msg::Queue(q) => {
                        // scroll so the playing item is near the top
                        if let Ok(q) = &q {
                            if st.queue.is_none() || st.queue_loading {
                                let cur = q.items.iter().position(|i| i.current).unwrap_or(0);
                                st.queue_scroll = ((cur as f64 - 1.0) * Q_ROW_H).max(0.0);
                            }
                        }
                        st.queue = Some(q);
                        st.queue_loading = false;
                    }
                    Msg::Artwork(bytes) => {
                        // keep only a display-sized copy (YouTube thumbnails
                        // are 1280×720; we show ~250 px)
                        st.art = bytes
                            .and_then(|b| NSImage::initWithData(NSImage::alloc(), &NSData::with_bytes(&b)))
                            .map(|img| downscale(&img, 320.0).unwrap_or(img));
                        st.accent = st.art.as_deref().and_then(accent_from).unwrap_or(DEFAULT_ACCENT);
                        st.art_blur = st.art.as_deref().and_then(blurred);
                    }
                }
                redraw = true;
            }
            while let Ok(r) = st.ask_rx.try_recv() {
                st.ask_pending = false;
                match r {
                    Ok(a) => {
                        st.ask_answer = Some(if a.text.is_empty() { "(ไม่มีคำตอบ)".into() } else { a.text });
                        if a.session.is_some() {
                            st.ask_session = a.session;
                        }
                    }
                    Err(e) => st.ask_answer = Some(format!("⚠️ {e}")),
                }
                answer_arrived = true;
            }
            while let Ok(l) = st.limits_rx.try_recv() {
                // keep the last good numbers if a refresh fails
                if l.is_ok() || !matches!(st.limits, Some(Ok(_))) {
                    st.limits = Some(l);
                }
                redraw = true;
            }
            if let Some(r) = st.speed_rx.as_ref().and_then(|rx| rx.try_recv().ok()) {
                st.speed = Some(r);
                st.speed_since = None;
                st.speed_rx = None;
                redraw = true;
            }
            if st.speed_since.is_some() && st.expanded && st.page == Page::Controls {
                redraw = true; // "กำลังวัด 7 วิ"
            }
            while let Ok(x) = st.sys_rx.try_recv() {
                st.sys = Some(x);
                if st.expanded {
                    redraw = true;
                }
            }
            while let Ok(p) = st.privacy_rx.try_recv() {
                let p = if cfg.camera_dot { p } else { privacy::Privacy::default() };
                changed_shape |= privacy_width(&st.privacy) != privacy_width(&p);
                st.privacy = p;
                redraw = true;
            }
            while let Ok(sessions) = st.status_rx.try_recv() {
                let sessions = if cfg.claude_status { sessions } else { Vec::new() };
                changed_shape |= st.sessions.is_empty() != sessions.is_empty();
                st.sessions = sessions;
                redraw = true;
            }
            if st.sessions.iter().any(|s| s.busy()) {
                // Claude Code style spinner: a new glyph every 120 ms
                let frame = (st.started.elapsed().as_millis() / 120) as usize % SPINNER.len();
                if frame != st.spin_frame {
                    st.spin_frame = frame;
                    // open island: the spinner is only the Claude tab icon
                    if st.expanded && st.page != Page::Claude {
                        spin_dirty = true;
                    } else {
                        redraw = true;
                    }
                }
            }
            // ---- banners ----
            let mut new_banner: Option<Banner> = None;
            // ---- timer ----
            if let Some(t) = st.timer.filter(|t| t.running()) {
                let r = t.remaining();
                if r <= 0.0 {
                    st.timer = None;
                    st.timer_done = Some(Instant::now());
                    new_banner = Some(Banner::TimerDone((t.total / 60.0).round() as u32));
                    if let Some(snd) = objc2_app_kit::NSSound::soundNamed(&NSString::from_str("Glass")) {
                        snd.play();
                    }
                    changed_shape = true;
                    redraw = true;
                } else if r.ceil() as i64 != st.timer_shown {
                    st.timer_shown = r.ceil() as i64;
                    redraw = true;
                }
            }
            if st.timer_done.is_some_and(|t| t.elapsed().as_secs_f64() < 5.0)
                || st.clip_copied.is_some_and(|t| t.elapsed().as_secs_f64() < 1.5)
            {
                redraw = true;
            }
            // ---- clipboard (2×/s; reading the change count is cheap) ----
            if cfg.tab_clipboard && st.hud_poll % 15 == 0 {
                let cc = clip::change_count();
                if cc != st.clip_change {
                    st.clip_change = cc;
                    if let Some(text) = clip::read() {
                        st.clip.retain(|(t, _)| *t != text);
                        st.clip.insert(0, (text, Instant::now()));
                        st.clip.truncate(CLIP_ROWS);
                        redraw = true;
                    }
                }
            } else if !cfg.tab_clipboard && !st.clip.is_empty() {
                st.clip.clear();
            }
            // Charger plugged in? (only the battery → AC transition)
            if st.expanded && st.page == Page::Drives && st.drives_at.is_none_or(|t| t.elapsed().as_secs_f64() > 2.0) {
                let v = drives::volumes();
                if v != st.drives {
                    st.drives = v;
                    redraw = true;
                }
                st.drives_at = Some(Instant::now());
                // banner click: jump straight into the newly plugged drive
                if st.open_drive_next {
                    let ext: Vec<drives::Volume> = st.drives.iter().filter(|d| d.ejectable).cloned().collect();
                    if let Some(d) = ext.last() {
                        st.open_drive_next = false;
                        let b = Browse { root: d.path.clone(), root_name: d.name.clone(), path: d.path.clone(), entries: drives::list(&d.path) };
                        st.browse = Some(std::rc::Rc::new(b));
                        st.drive_scroll = 0.0;
                        redraw = true;
                    }
                }
                // the drive being browsed went away
                if let Some(b) = st.browse.clone() {
                    if !st.drives.iter().any(|d| d.path == b.root) {
                        st.browse = None;
                        st.drive_scroll = 0.0;
                        redraw = true;
                    }
                }
            }
            if let Some(r) = st.eject_rx.as_ref().and_then(|rx| rx.try_recv().ok()) {
                let name = st.ejecting.take().and_then(|p| p.file_name().map(|n| n.to_string_lossy().into_owned())).unwrap_or_default();
                st.eject_rx = None;
                st.drive_msg = Some((match r {
                    Ok(()) => format!("นำ {name} ออกแล้ว ถอดได้เลย"),
                    Err(e) => e,
                }, Instant::now()));
                st.drives_at = None;
                redraw = true;
            }
            while let Ok(u) = st.update_rx.try_recv() {
                st.update = Some(u);
                new_banner = Some(Banner::Update(0));
            }
            if let Some(r) = st.update_check_rx.as_ref().and_then(|rx| rx.try_recv().ok()) {
                st.update_check_rx = None;
                new_banner = Some(match r {
                    Ok(Some(u)) => {
                        st.update = Some(u);
                        Banner::Update(0)
                    }
                    Ok(None) => {
                        st.update_msg = format!("v{}", updater::current());
                        Banner::Update(3)
                    }
                    Err(e) => {
                        st.update_msg = e;
                        Banner::Update(2)
                    }
                });
            }
            if let Some(r) = st.update_job.as_ref().and_then(|rx| rx.try_recv().ok()) {
                st.update_job = None;
                match r.and_then(|new_app| {
                    let app = updater::this_app().ok_or("ไม่ได้รันจาก Notch.app")?;
                    updater::swap_after_exit(&new_app, &app, std::process::id(), true)
                }) {
                    Ok(()) => {
                        // the swap script waits for us to quit, then opens the new one
                        drop(st);
                        settings::quit_app(self.mtm());
                        return;
                    }
                    Err(e) => {
                        st.update_msg = e;
                        new_banner = Some(Banner::Update(2));
                    }
                }
            }
            while let Ok(path) = st.shot_rx.try_recv() {
                if let Some(shot) = load_shot(&path) {
                    st.shot = Some(shot);
                    st.shot_msg = None;
                    new_banner = Some(Banner::Shot);
                }
            }
            for ev in usb::take_events() {
                let (info, plugged) = match ev {
                    usb::Event::Plugged(i) => (i, true),
                    usb::Event::Unplugged(i) => (i, false),
                };
                let wing = usb_wing(&info, plugged);
                changed_shape |= (wing - st.usb_wing).abs() > 0.5;
                st.usb_wing = wing;
                st.usb_info = Some(info);
                st.drives_at = None; // a disk may have come or gone
                new_banner = Some(Banner::Usb(plugged));
            }
            if power::take_changed() {
                let ac = power::on_ac();
                if ac && !st.on_ac {
                    let pct = controls::battery().map(|b| b.0).unwrap_or(0);
                    new_banner = Some(Banner::Charging(pct));
                    st.low_warned = 100;
                }
                st.on_ac = ac;
            }
            // Battery low (20% and again at 10%), only while on battery.
            if let Some((pct, charging)) = st.controls.as_ref().and_then(|c| c.battery) {
                if charging || st.on_ac {
                    st.low_warned = 100;
                } else if pct <= 10 && st.low_warned > 10 {
                    st.low_warned = 10;
                    new_banner = Some(Banner::LowBattery(pct));
                } else if pct <= 20 && st.low_warned > 20 {
                    st.low_warned = 20;
                    new_banner = Some(Banner::LowBattery(pct));
                }
            }
            // Volume / brightness keys → HUD (poll ~10×/s; both reads are cheap)
            st.hud_poll = st.hud_poll.wrapping_add(1);
            if st.hud_poll % 3 == 0 {
                let ours = st.dragging.is_some()
                    || st.controls_touched.is_some_and(|t| t.elapsed().as_secs_f64() < 1.0);
                if let Some(v) = audio::output_volume() {
                    if let Some(old) = st.last_volume {
                        if ((v.0 - old.0).abs() > 0.004 || v.1 != old.1) && !ours {
                            let dir = if v.1 && !old.1 { 0 } else if v.0 > old.0 { 1 } else if v.0 < old.0 { -1 } else { 0 };
                            new_banner = Some(Banner::Volume(v.0 as f64, v.1, dir));
                        }
                    }
                    st.last_volume = Some(v);
                }
                if let Some(b) = controls::brightness() {
                    // auto-brightness drifts slowly; key presses jump ~6%
                    if let Some(old) = st.last_brightness {
                        if (b - old).abs() > 0.02 && !ours {
                            new_banner = Some(Banner::Brightness(b, if b > old { 1 } else { -1 }));
                        }
                    }
                    st.last_brightness = Some(b);
                }
            }
            let new_banner = new_banner.filter(|b| match b {
                Banner::Charging(_) => cfg.banner_charging,
                Banner::LowBattery(_) => cfg.banner_low_battery,
                Banner::Volume(..) | Banner::Brightness(..) => cfg.banner_levels,
                Banner::TimerDone(_) => true,
                Banner::Usb(_) => cfg.banner_usb,
                Banner::Shot => cfg.banner_screenshot,
                Banner::Update(_) => true,
            });
            if let Some(item) = new_banner.and_then(|b| hist_item(b, &st)) {
                st.history.insert(0, item);
                st.history.truncate(HIST_MAX);
                if !(st.expanded && st.page == Page::History) {
                    st.hist_unseen += 1;
                }
            }
            if let Some(nb) = new_banner.filter(|_| !st.expanded) {
                let now = Instant::now();
                st.banner = Some(match st.banner {
                    // same kind of HUD already up: just update the value
                    Some((old, since, _)) if old.is_level() && nb.is_level()
                        && std::mem::discriminant(&old) == std::mem::discriminant(&nb) => (nb, since, now),
                    Some((old, ..)) => {
                        changed_shape |= old.wing() != nb.wing();
                        (nb, now, now)
                    }
                    None => {
                        changed_shape = true;
                        (nb, now, now)
                    }
                });
                redraw = true;
            }
            if let Some((b, since, updated)) = st.banner {
                if updated.elapsed().as_secs_f64() > b.secs() || st.expanded {
                    if b.slow() {
                        st.usb_until = Some(Instant::now());
                    }
                    st.banner = None;
                    changed_shape = true;
                } else if b != Banner::Shot || since.elapsed().as_secs_f64() < 1.6 {
                    redraw = true; // fill animations / fade (the resting card needs none)
                }
            }
            if st.shot_msg.as_ref().is_some_and(|(_, t)| t.elapsed().as_secs_f64() < 1.8) {
                redraw = true;
            }
            // a screenshot card stays until it's closed: back it comes after
            // the island was opened or another banner took its place
            if st.banner.is_none() && !st.expanded && st.shot.is_some() {
                if cfg.banner_screenshot {
                    let now = Instant::now();
                    st.banner = Some((Banner::Shot, now, now));
                    changed_shape = true;
                } else {
                    st.shot = None;
                }
            }
            if let Some((ctl, at)) = st.pending_tile {
                if Instant::now() >= at {
                    st.pending_tile = None;
                    drop(st);
                    self.apply_tile(ctl, NSPoint::ZERO);
                    st = self.ivars().state.borrow_mut();
                }
            }
            while let Ok(r) = st.resp_rx.try_recv() {
                match r {
                    nets::Resp::Wifi(res) => {
                        st.scanning = false;
                        match res {
                            Ok(v) => {
                                st.nets = v;
                                st.wifi_err = None;
                            }
                            Err(e) => st.wifi_err = Some(e),
                        }
                    }
                    nets::Resp::Joined { ssid, ok } => {
                        st.joining = None;
                        if !ok {
                            // saved password missing / wrong → ask for it
                            st.join_failed = Some(ssid.clone());
                            if st.detail == Some(Detail::Wifi) {
                                st.password_for = Some(ssid);
                                show_pw = true;
                            }
                        }
                    }
                    nets::Resp::Bt(v) => st.bt_devs = v,
                    nets::Resp::BtDone => st.bt_busy = None,
                }
                redraw = true;
            }
            if st.detail == Some(Detail::Wifi) && st.expanded && st.joining.is_none() {
                if st.next_scan.is_some_and(|t| Instant::now() >= t) {
                    st.scanning = true;
                    let _ = st.req_tx.send(nets::Req::ScanWifi);
                    st.next_scan = Some(Instant::now() + std::time::Duration::from_secs(12));
                }
            }
            if ((st.scanning || st.joining.is_some() || st.bt_busy.is_some()) && (st.detail.is_some() || st.out_open))
                || st.queue_loading
            {
                let frame = (st.started.elapsed().as_millis() / 120) as usize % SPINNER.len();
                if frame != st.spin_frame {
                    st.spin_frame = frame;
                    redraw = true;
                }
            }
            while let Ok(c) = st.controls_rx.try_recv() {
                let fresh = st.controls_touched.is_none_or(|t| t.elapsed().as_secs_f64() > 2.5);
                if fresh && st.dragging.is_none() {
                    st.controls = Some(c);
                    redraw = true;
                }
            }
            while let Ok(u) = st.usage_rx.try_recv() {
                st.usage = Some(u);
                redraw = true;
            }
            if st.page_changed.elapsed().as_secs_f64() < 0.3 {
                redraw = true;
            }
            // Claude page shows a countdown: refresh it about once a second.
            if st.expanded && st.page == Page::Claude && st.started.elapsed().subsec_millis() < 34 {
                redraw = true;
            }
            // Keep animating the equaliser while something plays (or might).
            let playing = st.track.as_ref().is_some_and(|t| t.playing);
            if playing != st.shown_playing {
                st.glyph_changed = Some((st.shown_playing, Instant::now()));
                st.shown_playing = playing;
            }
            if st.glyph_changed.is_some_and(|(_, t)| t.elapsed().as_secs_f64() < 0.3) {
                redraw = true;
            }
            // Nothing animates while playing; just keep the time/progress
            // bar current (~2×/s) when it's visible.
            let progress_visible = st.expanded
                && st.page == Page::Music
                && st.track.as_ref().is_some_and(|t| t.full && t.duration > 0.0);
            if playing && progress_visible && st.started.elapsed().subsec_millis() % 500 < 34 {
                redraw = true;
            }
            if st.pressed.is_some_and(|(_, t)| t.elapsed().as_secs_f64() < 0.35) {
                redraw = true;
            }
        }
        {
            // Idle → fold back to the bare notch. "Active" = music playing or a
            // Claude session to show; keep the wings a few seconds after that
            // so a quick pause / skip doesn't make the island jump.
            let mut st = self.ivars().state.borrow_mut();
            let playing = st.track.as_ref().is_some_and(|t| t.playing);
            if playing || !st.sessions.is_empty() {
                st.last_active = Instant::now();
            }
            let idle = match config::get().idle_secs {
                0 => f64::INFINITY,
                n => n as f64,
            };
            let wings = st.track.is_some() && st.last_active.elapsed().as_secs_f64() < idle
                || !st.sessions.is_empty()
                || !st.privacy.is_empty()
                || st.timer.is_some();
            if wings != st.wings {
                st.wings = wings;
                changed_shape = true;
            }
        }
        if show_pw {
            self.show_password_field();
        }
        if answer_arrived {
            self.refresh_answer();
        }
        self.tick_weather();
        self.tick_camera();
        self.tick_ask();
        if self.tick_eq() {
            // only repaint the little bars, not the whole island — but only
            // where the bars are actually on screen: on another page (or
            // while pages cross-fade) that patch would be wiped to black
            let (bars_shown, fading) = {
                let st = self.ivars().state.borrow();
                let on_player = st.page == Page::Music && !st.out_open && st.mview == MView::Player && st.track.is_some();
                (if st.expanded { on_player } else { st.banner.is_none() }, st.page_changed.elapsed().as_secs_f64() < 0.5)
            };
            if bars_shown && !fading {
                self.setNeedsDisplayInRect(self.eq_dirty_rect());
            } else if bars_shown {
                self.setNeedsDisplay(true);
            }
        }
        if self.update_hover() {
            changed_shape = true;
        }
        // The open island only closes on a click elsewhere (global monitor)
        // or on the notch strip — moving the mouse away keeps it open.
        if changed_shape {
            self.relayout();
        }
        if redraw {
            self.setNeedsDisplay(true);
        } else {
            let nh = self.ivars().state.borrow().geo.notch_h;
            if spin_dirty {
                if let Some((_, r)) = tab_rects(nh).into_iter().find(|(p, _)| *p == Page::Claude) {
                    self.setNeedsDisplayInRect(rect(r.origin.x + EAR - 2.0, r.origin.y - 2.0, r.size.width + 4.0, r.size.height + 4.0));
                }
            }
        }
    }

    /// Track whether the cursor is over the collapsed island. Returns true if
    /// that changed (→ bulge out / back in).
    fn update_hover(&self) -> bool {
        let mut st = self.ivars().state.borrow_mut();
        let Some(win) = st.window.clone() else { return false };
        let hovering = if st.expanded || st.banner.is_some() {
            false
        } else {
            let m = NSEvent::mouseLocation();
            let f = win.frame();
            // a little slack once bulged, so it doesn't flicker at the edge;
            // the screen's top edge counts as inside
            let slack = if st.hovering { 4.0 } else { 0.0 };
            m.x >= f.origin.x + EAR - slack
                && m.x <= f.origin.x + f.size.width - EAR + slack
                && m.y >= f.origin.y - slack
        };
        if hovering != st.hovering {
            st.hovering = hovering;
            return true;
        }
        false
    }

    fn snapshot(&self) -> Frame {
        let st = self.ivars().state.borrow();
        let (pos, dur) = Self::position_now(&st);
        Frame {
            geo: st.geo,
            page: st.page,
            page_t: (st.page_changed.elapsed().as_secs_f64() / 0.22).min(1.0),
            usage: st.usage.clone(),
            sessions: st.sessions.clone(),
            spin_frame: st.spin_frame,
            controls: st.controls.clone(),
            seek_drag: st.seek_drag,
            bar_hover: st.bar_hover,
            vol_drag: st.vol_drag,
            vol_hover: st.vol_hover,
            art_blur: st.art_blur.clone(),
            weather: st.weather.clone(),
            weather_err: st.weather_err.clone(),
            place: st.place.clone(),
            loc_status: st.location.as_ref().map(|l| unsafe { l.authorizationStatus() }),
            cam_on: st.cam_on,
            cam_denied: st.cam_denied,
            detail: st.detail,
            nets: st.nets.clone(),
            scanning: st.scanning,
            mirroring: st.mirroring,
            mview: st.mview,
            queue: st.queue.clone(),
            queue_loading: st.queue_loading,
            queue_scroll: st.queue_scroll,
            queue_hover: st.queue_hover,
            out_open: st.out_open,
            outputs: st.outputs.clone(),
            out_hover: st.out_hover,
            out_bt: st.out_bt.clone(),
            joining: st.joining.clone(),
            join_failed: st.join_failed.clone(),
            password_for: st.password_for.clone(),
            bt_devs: st.bt_devs.clone(),
            bt_busy: st.bt_busy.clone(),
            banner: st.banner,
            privacy: st.privacy.clone(),
            eq: st.tap.as_ref().map(|_| st.eq_levels),
            sys: st.sys,
            speed: st.speed.clone(),
            shot: st.shot.clone(),
            shot_card: !st.expanded && matches!(st.banner, Some((Banner::Shot, ..))),
            shot_hover: st.shot_hover,
            history: if st.expanded && st.page == Page::History { st.history.clone() } else { Vec::new() },
            hist_unseen: st.hist_unseen,
            hist_scroll: st.hist_scroll,
            hist_hover: st.hist_hover,
            update_version: st.update.as_ref().map(|u| u.version.clone()),
            update_msg: st.update_msg.clone(),
            shot_msg: st.shot_msg.clone().filter(|(_, t)| t.elapsed().as_secs_f64() < 1.6).map(|(m, _)| m),
            speed_since: st.speed_since,
            limits: st.limits.clone(),
            shelf: st.shelf.clone(),
            shelf_hover: st.shelf_hover,
            timer: st.timer,
            timer_last: st.timer_last,
            timer_done: st.timer_done,
            usb_info: st.usb_info.clone(),
            clip: st.clip.clone(),
            clip_hover: st.clip_hover,
            clip_copied: st.clip_copied,
            drives: st.drives.clone(),
            browse: st.browse.clone(),
            drive_scroll: st.drive_scroll,
            drive_hover: st.drive_hover,
            drive_msg: st.drive_msg.clone().filter(|(_, t)| t.elapsed().as_secs_f64() < 4.0).map(|(m, _)| m),
            ejecting: st.ejecting.clone(),
            drop_to_shelf: st.drop_to_shelf,
            ask_open: st.ask_answer.is_some() || st.ask_pending,
            battery: st.controls.as_ref().and_then(|c| c.battery).map(|(p, c)| (p, c || st.on_ac)),
            drop_hover: st.drop_hover,
            wings: st.wings,
            track: st.track.clone(),
            art: st.art.clone(),
            accent: st.accent,
            icon: st.app_icon.as_ref().map(|(_, i)| i.clone()),
            hover: st.hover,
            pressed: st.pressed,
            glyph_changed: st.glyph_changed,
            pos,
            dur,
        }
    }

    fn draw(&self, dirty: NSRect) {
        let f = self.snapshot();
        let b = self.bounds();
        // a small repaint (waveform bars, spinner): skip the
        // text-heavy parts that can't have changed
        let partial = dirty.size.width * dirty.size.height < 0.5 * b.size.width * b.size.height;
        let (full_w, h) = (b.size.width, b.size.height);
        let w = full_w - 2.0 * EAR;

        // How far we are into the expand animation (0 = collapsed, 1 = open).
        // (the screenshot card is taller than the notch but not "open")
        let t = if f.shot_card { 0.0 } else { ((h - f.geo.notch_h) / EXP_BODY_H).clamp(0.0, 1.0) };
        let radius = if f.shot_card { 10.0 + 10.0 * ((h - f.geo.notch_h) / SHOT_BODY).clamp(0.0, 1.0) } else { 10.0 + 14.0 * t };

        // ----- body -----
        let body = island_path(full_w, h, radius);
        self.update_border(full_w, h, radius, t, f.accent);
        NSColor::blackColor().setFill();
        body.fill();

        NSGraphicsContext::saveGraphicsState_class();
        body.addClip();
        let tr = NSAffineTransform::transform();
        tr.translateXBy_yBy(EAR, 0.0);
        tr.concat();

        let l = layout(w, f.geo.notch_h);
        let animate_eq = f.track.as_ref().is_some_and(|t| t.playing);

        // blurred-artwork backdrop on the music page (Apple Music style)
        if t > 0.05 && !f.drop_hover && f.page == Page::Music && f.track.is_some() {
            if let Some(bg) = &f.art_blur {
                if let Some(ctx) = NSGraphicsContext::currentContext() {
                    ctx.setImageInterpolation(NSImageInterpolation::High);
                }
                let body_r = rect(-EAR, 0.0, full_w, h);
                draw_image(bg, body_r, NSRect::ZERO, 0.85 * t);
                // darken + fade to black towards the bottom so text stays readable
                NSColor::colorWithWhite_alpha(0.0, 0.45 * t).setFill();
                NSBezierPath::fillRect(body_r);
                if let Some(g) = NSGradient::initWithStartingColor_endingColor(
                    NSGradient::alloc(),
                    &NSColor::colorWithWhite_alpha(0.0, 0.0),
                    &NSColor::colorWithWhite_alpha(0.0, 0.55 * t),
                ) {
                    g.drawInRect_angle(body_r, 90.0);
                }
            }
        }
        if partial && t >= 0.999 && !f.drop_hover && f.page_t >= 0.999 {
            // only what the partial repaints are for
            if f.page == Page::Music && f.track.is_some() && !f.out_open {
                draw_eq(l.eq, f.accent, 1.0, animate_eq, f.eq);
            }
            self.draw_tabs(&f, 1.0);
            NSGraphicsContext::restoreGraphicsState_class();
            return;
        }
        // ----- collapsed "wings" -----
        let claude = f.sessions.first();
        if let (Some((b, since, updated)), true) = (f.banner, t < 0.5) {
            let age = since.elapsed().as_secs_f64();
            let left = b.secs() - updated.elapsed().as_secs_f64();
            // fade in once the island has grown, fade out at the end
            let a = if b.slow() {
                // slower: wait for the slow glide, then fade in / out gently
                ((age - 0.4) / 0.6).clamp(0.0, 1.0) * ((left - 0.05) / 0.5).clamp(0.0, 1.0)
            } else {
                ((age - 0.15) / 0.25).clamp(0.0, 1.0) * ((left - 0.05) / 0.25).clamp(0.0, 1.0)
            };
            match b {
                Banner::Charging(pct) => self.draw_battery_banner(w, f.geo, age, a, pct, true),
                Banner::LowBattery(pct) => self.draw_battery_banner(w, f.geo, age, a, pct, false),
                Banner::Volume(v, muted, dir) => self.draw_level(w, f.geo, a, v, muted, dir, true, updated.elapsed().as_secs_f64()),
                Banner::Brightness(v, dir) => self.draw_level(w, f.geo, a, v, false, dir, false, updated.elapsed().as_secs_f64()),
                Banner::TimerDone(m) => self.draw_timer_banner(w, f.geo, a, m),
                Banner::Usb(plugged) => self.draw_usb_banner(w, f.geo, a, plugged, f.usb_info.as_ref()),
                Banner::Shot => self.draw_shot_card(w, &f, a),
                Banner::Update(state) => self.draw_update_banner(w, &f, a, state),
            }
        }
        if f.banner.is_none()
            && t < 0.5
            && f.wings
            && w > f.geo.notch_w + 10.0
            && (f.track.is_some() || claude.is_some() || !f.privacy.is_empty() || f.timer.is_some())
        {
            let a = 1.0 - t * 2.0;
            let nh = f.geo.notch_h;
            let s = (nh - 10.0).min(24.0);
            let pw = privacy_width(&f.privacy);
            // left wing = [privacy group][music art / Claude], anchored left
            self.draw_privacy(&f.privacy, rect(6.0, 0.0, pw, nh), a);
            let content = WING;
            let left = rect(pw + (content - s) / 2.0 + 2.0, (nh - s) / 2.0, s, s);
            // right wing = [eq / Claude][battery], anchored right
            let side = WING;
            let tw = timer_wing(f.timer.is_some(), f.track.is_some(), claude.is_some());
            let right = rect(w - WING - 2.0 - tw, 0.0, WING, nh);
            if let Some(tm) = f.timer {
                // countdown: own slot at the far right, or the normal right
                // wing when there's nothing else to show
                let r = if tw > 0.0 { rect(w - tw - 6.0, 0.0, tw, nh) } else { right };
                let col = if tm.running() { rgb(TIMER_ORANGE, a) } else { white(0.5 * a) };
                draw_text(
                    &fmt_time(tm.remaining().ceil()),
                    rect(r.origin.x, (nh - 15.0) / 2.0, r.size.width, 15.0),
                    &NSFont::monospacedDigitSystemFontOfSize_weight(12.0, unsafe { NSFontWeightSemibold }),
                    &col,
                    NSTextAlignment::Center,
                );
                if f.track.is_none() && claude.is_none() {
                    let c = (TIMER_ORANGE.0, TIMER_ORANGE.1, TIMER_ORANGE.2, if tm.running() { 1.0 } else { 0.5 });
                    if let Some(i) = self.symbol("timer", 13.0, c) {
                        draw_centered(&i, rect(pw + 2.0, 0.0, content, nh), a, 1.0);
                    }
                }
            }
            if f.track.is_some() {
                // left: artwork, right: Claude status if working, else equaliser
                match &f.art {
                    Some(art) => draw_artwork(art, left, 6.0, a),
                    None => {
                        if let Some(i) = self.symbol("music.note", 13.0, (1.0, 1.0, 1.0, 0.9)) {
                            draw_centered(&i, left, a, 1.0);
                        }
                    }
                }
                match claude {
                    Some(c) => self.draw_claude_indicator(c, f.spin_frame, right, 16.0, a),
                    None => {
                        let eq = rect(right.origin.x + (side - 18.0) / 2.0, (nh - 12.0) / 2.0, 18.0, 12.0);
                        draw_eq(eq, f.accent, a, animate_eq, f.eq);
                    }
                }
            } else if let Some(c) = claude {
                // no music: left = spinner, right = elapsed time
                self.draw_claude_indicator(c, f.spin_frame, rect(pw + 2.0, 0.0, content, nh), 16.0, a);
                let label = if c.activity == status::Activity::Done {
                    String::new()
                } else {
                    fmt_elapsed(status::unix_now() - c.since)
                };
                draw_text(
                    &label,
                    rect(right.origin.x, (nh - 14.0) / 2.0, side, 14.0),
                    &NSFont::monospacedDigitSystemFontOfSize_weight(11.0, unsafe { NSFontWeightMedium }),
                    &rgb(CLAUDE_ORANGE, a),
                    NSTextAlignment::Center,
                );
            }
        }

        // ----- expanded content -----
        if t > 0.35 {
            let a = ((t - 0.35) / 0.65).powi(2);
            self.draw_tabs(&f, a);
            let batt_x = w - PAD - BATT_W + 8.0;
            let cfg = config::get();
            let mut sys_right = w - PAD + 8.0;
            if let Some((pct, charging)) = f.battery.filter(|_| cfg.battery) {
                self.draw_battery(rect(batt_x, 0.0, BATT_W, f.geo.notch_h), pct, charging, a);
                sys_right = batt_x - 4.0;
            }
            if let Some(x) = f.sys.filter(|_| cfg.sysbar) {
                self.draw_sysbar(&x, sys_right, f.geo.notch_h, a);
            }
            let a = a * (1.0 - (1.0 - f.page_t).powi(2));
            let a_page = if f.drop_hover { 0.0 } else { a };
            let a = a_page;
            match f.page {
                Page::Music => self.draw_expanded(&f, &l, w, a),
                Page::Claude => self.draw_claude(&f, w, a),
                Page::Clipboard => self.draw_clipboard(&f, w, a),
                Page::Drives => {
                    if f.browse.is_none() {
                        self.draw_shelf(&f, w, a);
                    }
                    self.draw_drives(&f, w, a)
                }
                Page::History => self.draw_history(&f, w, a),
                Page::Timer => self.draw_timer(&f, w, a),
                Page::Weather => self.draw_weather(&f, w, a),
                Page::Camera => self.draw_camera(&f, w, a),
                Page::Controls if f.detail.is_some() => self.draw_detail(&f, w, a),
                Page::Controls => self.draw_controls(&f, w, a),
            }
            if f.drop_hover {
                self.draw_drop_zone(&f, w, ((t - 0.35) / 0.65).clamp(0.0, 1.0));
            }
            self.draw_tab_tip(&f, a);
        }

        NSGraphicsContext::restoreGraphicsState_class();
    }

    /// iPhone-style battery banner: "⚡ กำลังชาร์จ 87%" (green) or
    /// "แบตเหลือน้อย 15%" (red).
    fn draw_battery_banner(&self, w: f64, g: Geometry, age: f64, a: f64, pct: u8, charging: bool) {
        if a <= 0.0 {
            return;
        }
        let nh = g.notch_h;
        let col = if charging { CHARGE_GREEN } else { LOW_RED };
        let side = (w - g.notch_w) / 2.0;

        // left: icon + label
        let icon = if charging { "bolt.fill" } else { "exclamationmark.triangle.fill" };
        if let Some(i) = self.symbol(icon, 13.0, (col.0, col.1, col.2, 1.0)) {
            draw_centered(&i, rect(14.0, 0.0, 18.0, nh), a, 1.0);
        }
        draw_text(
            if charging { "กำลังชาร์จ" } else { "แบตเหลือน้อย" },
            rect(36.0, (nh - 17.0) / 2.0, side - 40.0, 17.0),
            &font(13.0, unsafe { NSFontWeightSemibold }),
            &white(a),
            NSTextAlignment::Left,
        );

        // right: 87% [■■■■□] — the charging one fills up from empty
        let fill = if charging {
            ease_out_cubic(((age - 0.3) / 0.9).clamp(0.0, 1.0)) * pct as f64 / 100.0
        } else {
            pct as f64 / 100.0
        };
        let bw = 26.0;
        let bh = 12.5;
        let bx = w - 14.0 - bw - 3.0;
        let by = (nh - bh) / 2.0;
        let body = NSBezierPath::bezierPathWithRoundedRect_xRadius_yRadius(rect(bx, by, bw, bh), 3.5, 3.5);
        white(0.45 * a).setStroke();
        body.setLineWidth(1.2);
        body.stroke();
        fill_round(rect(bx + bw + 1.2, by + bh / 2.0 - 2.5, 2.2, 5.0), 1.0, &white(0.45 * a));
        let inner = rect(bx + 2.2, by + 2.2, ((bw - 4.4) * fill).max(2.0), bh - 4.4);
        fill_round(inner, 1.8, &rgb(col, a));
        let shown = (fill * 100.0).round() as u8;
        draw_text(
            &format!("{shown}%"),
            rect(bx - 54.0, (nh - 17.0) / 2.0, 48.0, 17.0),
            &NSFont::monospacedDigitSystemFontOfSize_weight(13.0, unsafe { NSFontWeightSemibold }),
            &rgb(col, a),
            NSTextAlignment::Right,
        );
    }

    /// Volume / brightness HUD: icon on the left, level bar on the right.
    /// Volume / brightness HUD: [icon] เบาเสียง ······· ━━━━━── 62%
    #[allow(clippy::too_many_arguments)]
    fn draw_level(&self, w: f64, g: Geometry, a: f64, v: f64, muted: bool, dir: i8, volume: bool, since_update: f64) {
        if a <= 0.0 {
            return;
        }
        let nh = g.notch_h;
        let side = (w - g.notch_w) / 2.0;
        let v = if muted { 0.0 } else { v.clamp(0.0, 1.0) };
        let silent = volume && (muted || v == 0.0);
        let icon = if volume {
            if silent {
                "speaker.slash.fill"
            } else if v < 0.34 {
                "speaker.wave.1.fill"
            } else if v < 0.67 {
                "speaker.wave.2.fill"
            } else {
                "speaker.wave.3.fill"
            }
        } else if v < 0.5 {
            "sun.min.fill"
        } else {
            "sun.max.fill"
        };
        let label = match (volume, dir) {
            (true, _) if silent => "ปิดเสียง",
            (true, d) if d > 0 => "เพิ่มเสียง",
            (true, d) if d < 0 => "เบาเสียง",
            (true, _) => "ระดับเสียง",
            (false, d) if d > 0 => "เพิ่มความสว่าง",
            (false, d) if d < 0 => "ลดความสว่าง",
            (false, _) => "ความสว่าง",
        };
        let accent = if silent { LOW_RED } else if volume { (1.0, 1.0, 1.0) } else { (1.0, 0.82, 0.3) };
        // little "pop" of the icon on every key press
        let pop = 1.0 + 0.22 * (-since_update * 9.0).exp();
        if let Some(i) = self.symbol(icon, 14.0, (accent.0, accent.1, accent.2, 0.95)) {
            draw_centered(&i, rect(12.0, 0.0, 22.0, nh), a, pop);
        }
        draw_text(label, rect(38.0, (nh - 17.0) / 2.0, side - 42.0, 17.0), &font(13.0, unsafe { NSFontWeightSemibold }), &white(a), NSTextAlignment::Left);

        // right wing: bar + percent
        let pct_w = 38.0;
        let bar = rect(w - side + 16.0, (nh - 6.0) / 2.0, side - 16.0 - 14.0 - pct_w - 6.0, 6.0);
        fill_round(bar, 3.0, &white(0.2 * a));
        if v > 0.0 {
            let mut done = bar;
            done.size.width = (bar.size.width * v).max(6.0);
            fill_round(done, 3.0, &rgb(accent, a));
        }
        draw_text(
            &format!("{}%", (v * 100.0).round() as u32),
            rect(w - 14.0 - pct_w, (nh - 16.0) / 2.0, pct_w, 16.0),
            &NSFont::monospacedDigitSystemFontOfSize_weight(12.5, unsafe { NSFontWeightSemibold }),
            &white(0.9 * a),
            NSTextAlignment::Right,
        );
    }

    /// Drop target while files are dragged over the island:
    /// left half = park on the shelf, right half = AirDrop.
    fn draw_drop_zone(&self, f: &Frame, w: f64, a: f64) {
        let top = f.geo.notch_h;
        let gap = 10.0;
        let zw = (w - 2.0 * PAD - gap) / 2.0;
        let zones = [
            (rect(PAD, top + 10.0, zw, EXP_BODY_H - 24.0), true, "tray.and.arrow.down.fill", "พักไว้ในชั้นวาง", (0.95, 0.75, 0.35)),
            (rect(PAD + zw + gap, top + 10.0, zw, EXP_BODY_H - 24.0), false, "dot.radiowaves.up.forward", "ส่งผ่าน AirDrop", (0.45, 0.7, 1.0)),
        ];
        for (zone, is_shelf, icon, label, col) in zones {
            let active = f.drop_to_shelf == is_shelf;
            fill_round(zone, 16.0, &rgb(col, if active { 0.2 } else { 0.06 } * a));
            let border = NSBezierPath::bezierPathWithRoundedRect_xRadius_yRadius(zone, 16.0, 16.0);
            border.setLineWidth(1.5);
            let dash: [f64; 2] = [7.0, 5.0];
            unsafe { border.setLineDash_count_phase(dash.as_ptr(), 2, 0.0) };
            rgb(col, if active { 0.9 } else { 0.35 } * a).setStroke();
            border.stroke();
            if let Some(i) = self.symbol(icon, 26.0, (col.0, col.1, col.2, if active { 1.0 } else { 0.5 })) {
                draw_centered(&i, rect(zone.origin.x, zone.origin.y + 16.0, zone.size.width, 42.0), a, 1.0);
            }
            draw_text(label, rect(zone.origin.x, zone.origin.y + 66.0, zone.size.width, 20.0), &font(14.0, unsafe { NSFontWeightSemibold }), &white(if active { 1.0 } else { 0.55 } * a), NSTextAlignment::Center);
        }
    }

    /// Parked files: icon + name, × to remove, drag out to use, click to open.
    fn set_mview(&self, v: MView) {
        {
            let mut st = self.ivars().state.borrow_mut();
            st.mview = v;
            st.out_open = false;
            st.queue_hover = None;
            if v == MView::Queue {
                st.queue_loading = true;
                let _ = st.cmd_tx.send(Cmd::FetchQueue);
            }
        }
        self.relayout();
        self.setNeedsDisplay(true);
    }

    fn mview_click(&self, p: NSPoint) {
        let w = self.inner_width();
        let (top, view) = {
            let st = self.ivars().state.borrow();
            (st.geo.notch_h, st.mview)
        };
        if contains(panel_close_rect(w, top), p) {
            return self.set_mview(MView::Player);
        }
        if view != MView::Queue || !contains(queue_area(w, top), p) {
            return;
        }
        let mut st = self.ivars().state.borrow_mut();
        let scroll = st.queue_scroll;
        let Some(Ok(q)) = st.queue.as_mut() else { return };
        let Some(i) = queue_rows(w, top, q.items.len(), scroll).iter().position(|r| contains(*r, p)) else { return };
        let Ok(key) = q.items[i].key.parse::<u32>() else { return };
        for (j, it) in q.items.iter_mut().enumerate() {
            it.current = j == i; // optimistic
        }
        let _ = st.cmd_tx.send(Cmd::PlayItem(key));
        st.queue_refetch = Some(Instant::now() + std::time::Duration::from_millis(1800));
        drop(st);
        self.setNeedsDisplay(true);
    }

    fn scroll_mview(&self, dy: f64) {
        let mut st = self.ivars().state.borrow_mut();
        if st.page != Page::Music || st.out_open {
            return;
        }
        match st.mview {
            MView::Queue => {
                let n = st.queue.as_ref().and_then(|q| q.as_ref().ok()).map(|q| q.items.len()).unwrap_or(0);
                let max = (n as f64 * Q_ROW_H - (SPLIT_BODY_H - 56.0)).max(0.0);
                st.queue_scroll = (st.queue_scroll - dy).clamp(0.0, max);
            }
            MView::Player => return,
        }
        drop(st);
        self.setNeedsDisplay(true);
    }

    /// Header of the split panel: title ··· subtitle  ×, plus the divider
    /// between the player and the panel.
    fn draw_view_header(&self, w: f64, top: f64, title: &str, sub: &str, a: f64) {
        let p = split_panel(w, top);
        // vertical divider
        white(0.1 * a).setFill();
        NSBezierPath::fillRect(rect(p.origin.x - 12.0, top + 14.0, 1.0, SPLIT_BODY_H - 28.0));
        draw_text(title, rect(p.origin.x, top + 12.0, p.size.width * 0.62, 19.0), &font(14.0, unsafe { NSFontWeightBold }), &white(a), NSTextAlignment::Left);
        draw_text(sub, rect(p.origin.x + p.size.width * 0.62, top + 14.0, p.size.width * 0.38 - 32.0, 15.0), &font(11.0, 0.0), &white(0.45 * a), NSTextAlignment::Right);
        let c = panel_close_rect(w, top);
        if let Some(i) = self.symbol("xmark", 11.0, (1.0, 1.0, 1.0, 0.55)) {
            draw_centered(&i, c, a, 1.0);
        }
        white(0.08 * a).setFill();
        NSBezierPath::fillRect(rect(p.origin.x - 4.0, top + 39.0, p.size.width + 4.0, 1.0));
    }

    fn draw_queue(&self, f: &Frame, w: f64, a: f64) {
        let top = f.geo.notch_h;
        let (title, n) = match &f.queue {
            Some(Ok(q)) => (q.title.clone(), q.items.len()),
            _ => ("ถัดไป".to_string(), 0),
        };
        let sub = if n > 0 { format!("{n} เพลง") } else { String::new() };
        self.draw_view_header(w, top, &title, &sub, a);
        let area = queue_area(w, top);
        let msg = |m: &str| draw_text(m, rect(area.origin.x, area.origin.y + 60.0, area.size.width, 18.0), &font(13.0, 0.0), &white(0.45 * a), NSTextAlignment::Center);
        match &f.queue {
            _ if f.queue_loading && f.queue.is_none() => msg(&format!("{} กำลังโหลดรายการ…", SPINNER[(f.spin_frame + 1) % SPINNER.len()])),
            None => {}
            Some(Err(e)) => msg(e),
            Some(Ok(q)) if q.items.is_empty() => msg("ไม่มีรายการเพลง"),
            Some(Ok(q)) => {
                NSGraphicsContext::saveGraphicsState_class();
                NSBezierPath::clipRect(area);
                for (i, r) in queue_rows(w, top, q.items.len(), f.queue_scroll).iter().enumerate() {
                    if r.origin.y > area.origin.y + area.size.height || r.origin.y + r.size.height < area.origin.y {
                        continue;
                    }
                    let it = &q.items[i];
                    if it.current {
                        fill_round(*r, 9.0, &rgb(f.accent, 0.22 * a));
                    } else if f.queue_hover == Some(i) {
                        fill_round(*r, 9.0, &white(0.07 * a));
                    }
                    let lead = rect(r.origin.x + 4.0, r.origin.y, 30.0, r.size.height);
                    if it.current {
                        if let Some(ic) = self.symbol("speaker.wave.2.fill", 12.0, (1.0, 1.0, 1.0, 0.95)) {
                            draw_centered(&ic, lead, a, 1.0);
                        }
                    } else if f.queue_hover == Some(i) {
                        if let Some(ic) = self.symbol("play.fill", 11.0, (1.0, 1.0, 1.0, 0.9)) {
                            draw_centered(&ic, lead, a, 1.0);
                        }
                    } else {
                        draw_text(&format!("{}", i + 1), rect(lead.origin.x, r.origin.y + (r.size.height - 15.0) / 2.0, lead.size.width, 15.0), &NSFont::monospacedDigitSystemFontOfSize_weight(11.0, 0.0), &white(0.35 * a), NSTextAlignment::Center);
                    }
                    let ty = r.origin.y + (r.size.height - 17.0) / 2.0;
                    let tw = (r.size.width - 44.0) * 0.62;
                    let tf = if it.current { font(13.0, unsafe { NSFontWeightBold }) } else { font(13.0, unsafe { NSFontWeightMedium }) };
                    draw_text(&it.title, rect(r.origin.x + 40.0, ty, tw - 8.0, 17.0), &tf, &white(a), NSTextAlignment::Left);
                    draw_text(&it.artist, rect(r.origin.x + 40.0 + tw, ty + 1.0, r.size.width - 52.0 - tw, 15.0), &font(11.5, 0.0), &white(0.45 * a), NSTextAlignment::Right);
                }
                NSGraphicsContext::restoreGraphicsState_class();
            }
        }
    }

    fn open_outputs(&self) {
        {
            let mut st = self.ivars().state.borrow_mut();
            st.outputs = audio::outputs();
            st.out_bt = idle_bt_speakers(&st.bt_devs, &st.outputs);
            st.out_open = true;
            st.out_hover = None;
            let _ = st.req_tx.send(nets::Req::ListBt);
        }
        self.relayout();
        self.setNeedsDisplay(true);
    }

    fn close_outputs(&self) {
        self.ivars().state.borrow_mut().out_open = false;
        self.relayout();
        self.setNeedsDisplay(true);
    }

    fn outputs_click(&self, p: NSPoint) {
        let w = self.inner_width();
        let (top, outs, bts) = {
            let st = self.ivars().state.borrow();
            (st.geo.notch_h, st.outputs.clone(), st.out_bt.clone())
        };
        if contains(out_back_rect(top), p) {
            return self.close_outputs();
        }
        let hit = out_rows(w, top, outs.len() + bts.len()).iter().position(|r| contains(*r, p));
        if let Some(d) = hit.and_then(|i| i.checked_sub(outs.len())).and_then(|j| bts.get(j)) {
            // not connected yet: connect, then switch the sound to it once
            // macOS lists it as an output (see tick)
            let mut st = self.ivars().state.borrow_mut();
            if st.bt_busy.is_none() {
                st.bt_busy = Some(d.addr.clone());
                st.out_switch_to = Some((d.name.clone(), Instant::now()));
                let _ = st.req_tx.send(nets::Req::SetBt { addr: d.addr.clone(), connect: true });
            }
            drop(st);
            return self.setNeedsDisplay(true);
        }
        if let Some(i) = hit.filter(|i| *i < outs.len()) {
            if !audio::set_output(&outs[i]) {
                eprintln!("notch: could not switch output to {}", outs[i].name);
            }
            let mut st = self.ivars().state.borrow_mut();
            st.outputs = audio::outputs();
            st.last_volume = None; // new device, new volume: no HUD for the jump
            drop(st);
            self.setNeedsDisplay(true);
        }
    }

    /// Speaker picker (replaces the music page while open).
    fn draw_outputs(&self, f: &Frame, w: f64, a: f64) {
        let top = f.geo.notch_h;
        let back = out_back_rect(top);
        if let Some(i) = self.symbol("chevron.left", 14.0, (1.0, 1.0, 1.0, 0.8)) {
            draw_centered(&i, rect(back.origin.x, back.origin.y, 24.0, back.size.height), a, 1.0);
        }
        draw_text("เล่นเสียงที่", rect(back.origin.x + 24.0, back.origin.y + 5.0, 170.0, 20.0), &font(15.0, unsafe { NSFontWeightBold }), &white(a), NSTextAlignment::Left);
        white(0.08 * a).setFill();
        NSBezierPath::fillRect(rect(PAD - 6.0, top + 39.0, w - 2.0 * PAD + 12.0, 1.0));
        if f.outputs.is_empty() {
            draw_text("ไม่พบอุปกรณ์เสียง", rect(0.0, top + 80.0, w, 18.0), &font(13.0, 0.0), &white(0.45 * a), NSTextAlignment::Center);
            return;
        }
        let blue = (CC_BLUE.0 + 0.25, CC_BLUE.1 + 0.2, 1.0);
        for (i, r) in out_rows(w, top, f.outputs.len()).iter().enumerate() {
            let o = &f.outputs[i];
            let bg = if o.current { 0.1 } else if f.out_hover == Some(i) { 0.07 } else { 0.0 };
            if bg > 0.0 {
                fill_round(*r, 9.0, &white(bg * a));
            }
            let tint = if o.current { (blue.0, blue.1, blue.2, 1.0) } else { (1.0, 1.0, 1.0, 0.85) };
            if let Some(ic) = self.symbol(out_icon(o.kind, &o.name), 14.0, tint) {
                draw_centered(&ic, rect(r.origin.x + 6.0, r.origin.y, 26.0, r.size.height), a, 1.0);
            }
            let ty = r.origin.y + (r.size.height - 17.0) / 2.0;
            let name_font = if o.current { font(13.0, unsafe { NSFontWeightBold }) } else { font(13.0, unsafe { NSFontWeightMedium }) };
            draw_text(&o.name, rect(r.origin.x + 40.0, ty, r.size.width - 40.0 - 120.0, 17.0), &name_font, &white(a), NSTextAlignment::Left);
            let kind = match o.kind {
                audio::Kind::AirPlay => "AirPlay",
                audio::Kind::Bluetooth => "Bluetooth",
                audio::Kind::Headphones => "หูฟัง",
                audio::Kind::Display => "จอภาพ",
                audio::Kind::Usb => "USB",
                _ => "",
            };
            if o.current {
                if let Some(ic) = self.symbol("checkmark", 12.0, (blue.0, blue.1, blue.2, 1.0)) {
                    draw_centered(&ic, rect(r.origin.x + r.size.width - 30.0, r.origin.y, 22.0, r.size.height), a, 1.0);
                }
            } else if !kind.is_empty() {
                draw_text(kind, rect(r.origin.x + r.size.width - 118.0, ty + 1.0, 108.0, 15.0), &font(11.0, 0.0), &white(0.4 * a), NSTextAlignment::Right);
            }
        }
        // paired Bluetooth speakers that aren't connected yet
        let n = f.outputs.len();
        for (j, r) in out_rows(w, top, n + f.out_bt.len()).iter().enumerate().skip(n) {
            let d = &f.out_bt[j - n];
            if f.out_hover == Some(j) {
                fill_round(*r, 9.0, &white(0.07 * a));
            }
            if let Some(ic) = self.symbol(out_icon(audio::Kind::Bluetooth, &d.name), 14.0, (1.0, 1.0, 1.0, 0.45)) {
                draw_centered(&ic, rect(r.origin.x + 6.0, r.origin.y, 26.0, r.size.height), a, 1.0);
            }
            let ty = r.origin.y + (r.size.height - 17.0) / 2.0;
            draw_text(&d.name, rect(r.origin.x + 40.0, ty, r.size.width - 40.0 - 150.0, 17.0), &font(13.0, unsafe { NSFontWeightMedium }), &white(0.6 * a), NSTextAlignment::Left);
            let busy = f.bt_busy.as_deref() == Some(d.addr.as_str());
            let (label, col) = if busy {
                (format!("{} กำลังเชื่อมต่อ", SPINNER[f.spin_frame % SPINNER.len()]), white(0.6 * a))
            } else {
                ("กดเพื่อเชื่อมต่อ".to_string(), rgb((CC_BLUE.0 + 0.25, CC_BLUE.1 + 0.2, 1.0), 0.9 * a))
            };
            draw_text(&label, rect(r.origin.x + r.size.width - 148.0, ty + 1.0, 138.0, 15.0), &font(11.0, 0.0), &col, NSTextAlignment::Right);
        }
    }

    /// "time's up" banner: ⏱ หมดเวลา ········ 25 นาที
    /// USB banner:  [icon] แฟลชไดรฟ์ ·········· SanDisk Ultra
    ///                                         64 GB · USB 3
    fn draw_usb_banner(&self, w: f64, g: Geometry, a: f64, plugged: bool, info: Option<&usb::Info>) {
        let Some(info) = info.filter(|_| a > 0.0) else { return };
        let nh = g.notch_h;
        let side = (w - g.notch_w) / 2.0;
        // each half drifts out from the notch while it fades in
        let d = (1.0 - a).powi(2) * 14.0;
        let col = if plugged { (0.45, 0.72, 1.0) } else { (1.0, 1.0, 1.0) };
        if let Some(i) = self.symbol(info.kind.symbol(), 14.0, (col.0, col.1, col.2, if plugged { 1.0 } else { 0.55 })) {
            draw_centered(&i, rect(12.0 + d, 0.0, 24.0, nh), a, 1.0);
        }
        let label = if plugged { info.kind.label().to_string() } else { format!("ถอด{}แล้ว", info.kind.label()) };
        draw_text(&label, rect(40.0 + d, (nh - 17.0) / 2.0, side - 46.0, 17.0), &font(13.0, unsafe { NSFontWeightSemibold }), &white(if plugged { a } else { 0.75 * a }), NSTextAlignment::Left);
        // right wing: name, with size / maker underneath when there's room
        let name = if info.name.is_empty() { info.kind.label().to_string() } else { info.name.clone() };
        let x = w - side + 8.0 - d;
        let tw = side - 22.0;
        if info.detail.is_empty() || nh < 30.0 {
            let one = if info.detail.is_empty() { name } else { format!("{name} · {}", info.detail) };
            draw_text(&one, rect(x, (nh - 16.0) / 2.0, tw, 16.0), &font(12.5, unsafe { NSFontWeightMedium }), &white(0.9 * a), NSTextAlignment::Right);
        } else {
            draw_text(&name, rect(x, nh / 2.0 - 15.0, tw, 15.0), &font(12.0, unsafe { NSFontWeightSemibold }), &white(0.92 * a), NSTextAlignment::Right);
            // the details come in a beat later
            let a2 = ((a - 0.35) / 0.65).clamp(0.0, 1.0);
            draw_text(&info.detail, rect(x, nh / 2.0 + 0.5, tw, 14.0), &font(10.5, 0.0), &white(0.55 * a2), NSTextAlignment::Right);
        }
    }

    fn draw_timer_banner(&self, w: f64, g: Geometry, a: f64, minutes: u32) {
        if a <= 0.0 {
            return;
        }
        let nh = g.notch_h;
        let side = (w - g.notch_w) / 2.0;
        if let Some(i) = self.symbol("timer", 13.0, (TIMER_ORANGE.0, TIMER_ORANGE.1, TIMER_ORANGE.2, 1.0)) {
            draw_centered(&i, rect(14.0, 0.0, 18.0, nh), a, 1.0);
        }
        draw_text("หมดเวลา", rect(36.0, (nh - 17.0) / 2.0, side - 40.0, 17.0), &font(13.0, unsafe { NSFontWeightSemibold }), &white(a), NSTextAlignment::Left);
        draw_text(
            &format!("{minutes} นาที"),
            rect(w - side + 4.0, (nh - 17.0) / 2.0, side - 18.0, 17.0),
            &font(13.0, unsafe { NSFontWeightSemibold }),
            &rgb(TIMER_ORANGE, a),
            NSTextAlignment::Right,
        );
    }

    fn draw_timer(&self, f: &Frame, w: f64, a: f64) {
        let top = f.geo.notch_h;
        let u = timer_ui(w, top);
        let done = f.timer_done.is_some_and(|t| t.elapsed().as_secs_f64() < 5.0) && f.timer.is_none();
        let (rem, total, running) = match f.timer {
            Some(t) => (t.remaining().ceil(), t.total, t.running()),
            None => (if done { 0.0 } else { f.timer_last as f64 * 60.0 }, f.timer_last as f64 * 60.0, false),
        };
        let c = u.clock;
        // big digits
        let digit_col = if done {
            // gentle pulse
            let k = 0.65 + 0.35 * (f.timer_done.unwrap().elapsed().as_secs_f64() * 5.0).cos().abs();
            rgb(TIMER_ORANGE, a * k)
        } else if f.timer.is_none() {
            white(0.35 * a)
        } else if running {
            white(a)
        } else {
            white(0.6 * a)
        };
        draw_text(
            &fmt_time(rem),
            rect(c.origin.x, c.origin.y, c.size.width, 62.0),
            &NSFont::monospacedDigitSystemFontOfSize_weight(52.0, unsafe { NSFontWeightBold }),
            &digit_col,
            NSTextAlignment::Left,
        );
        // progress
        let bar = rect(c.origin.x + 2.0, c.origin.y + 74.0, c.size.width - 4.0, 5.0);
        fill_round(bar, 2.5, &white(0.12 * a));
        let frac = if f.timer.is_some() && total > 0.0 { (1.0 - rem / total).clamp(0.0, 1.0) } else if done { 1.0 } else { 0.0 };
        if frac > 0.0 {
            fill_round(rect(bar.origin.x, bar.origin.y, (bar.size.width * frac).max(5.0), bar.size.height), 2.5, &rgb(TIMER_ORANGE, a));
        }
        let status = if done {
            "หมดเวลาแล้ว!".to_string()
        } else if let Some(t) = f.timer {
            if running {
                let end = chrono::Local::now() + chrono::Duration::seconds(t.remaining().ceil() as i64);
                format!("กำลังจับเวลา · เสร็จตอน {}", end.format("%H:%M"))
            } else {
                "หยุดชั่วคราว".to_string()
            }
        } else {
            "เลือกเวลา หรือกด ▶ เพื่อเริ่ม".to_string()
        };
        draw_text(
            &status,
            rect(c.origin.x + 2.0, c.origin.y + 88.0, c.size.width, 16.0),
            &font(12.0, unsafe { NSFontWeightMedium }),
            &*if done { rgb(TIMER_ORANGE, a) } else { white(0.5 * a) },
            NSTextAlignment::Left,
        );

        // presets
        let cur_total = f.timer.map(|t| t.total);
        for (i, r) in u.presets.iter().enumerate() {
            let m = TIMER_PRESETS[i];
            let selected = cur_total.is_some_and(|t| (t - m as f64 * 60.0).abs() < 0.5);
            let hovered = f.hover == Some(Btn::TimerPreset(i));
            let bg = if selected { rgb(TIMER_ORANGE, 0.9 * a) } else { white(if hovered { 0.16 } else { 0.09 } * a) };
            fill_round(*r, r.size.height / 2.0, &bg);
            draw_text(
                &format!("{m} น."),
                rect(r.origin.x, r.origin.y + (r.size.height - 16.0) / 2.0, r.size.width, 16.0),
                &font(12.5, unsafe { NSFontWeightSemibold }),
                &*if selected { NSColor::colorWithWhite_alpha(0.0, 0.85 * a) } else { white(0.85 * a) },
                NSTextAlignment::Center,
            );
        }
        // ▶/⏸  ↺  +1 นาที
        let pressed = |b: Btn| f.pressed.is_some_and(|(p, t)| p == b && t.elapsed().as_secs_f64() < 0.15);
        let t = u.toggle;
        let k = if pressed(Btn::TimerToggle) { 0.92 } else { 1.0 };
        let cen = NSPoint::new(t.origin.x + t.size.width / 2.0, t.origin.y + t.size.height / 2.0);
        let hov = f.hover == Some(Btn::TimerToggle);
        fill_circle(cen, t.size.width / 2.0 * k, &*if hov { white(a) } else { white(0.92 * a) });
        let glyph = if running { "pause.fill" } else { "play.fill" };
        if let Some(i) = self.symbol(glyph, 17.0, (0.0, 0.0, 0.0, 0.9)) {
            let nudge = if running { 0.0 } else { 2.0 };
            draw_centered(&i, rect(t.origin.x + nudge, t.origin.y, t.size.width, t.size.height), a, 1.0);
        }
        let r = u.reset;
        let hov = f.hover == Some(Btn::TimerReset);
        let active = f.timer.is_some();
        fill_circle(NSPoint::new(r.origin.x + r.size.width / 2.0, r.origin.y + r.size.height / 2.0), r.size.width / 2.0, &white(if hov && active { 0.2 } else { 0.1 } * a));
        if let Some(i) = self.symbol("arrow.counterclockwise", 14.0, (1.0, 1.0, 1.0, if active { 0.9 } else { 0.35 })) {
            draw_centered(&i, r, a, 1.0);
        }
        let pl = u.plus;
        let hov = f.hover == Some(Btn::TimerPlus);
        fill_round(pl, pl.size.height / 2.0, &white(if hov { 0.16 } else { 0.09 } * a));
        draw_text(
            "+1 นาที",
            rect(pl.origin.x, pl.origin.y + (pl.size.height - 16.0) / 2.0, pl.size.width, 16.0),
            &font(12.5, unsafe { NSFontWeightSemibold }),
            &white(0.85 * a),
            NSTextAlignment::Center,
        );
    }

    fn timer_click(&self, b: Btn) {
        {
            let mut st = self.ivars().state.borrow_mut();
            st.pressed = Some((b, Instant::now()));
            st.timer_done = None;
            match b {
                Btn::TimerPreset(i) => {
                    let m = TIMER_PRESETS[i];
                    st.timer_last = m;
                    st.timer = Some(Timer::new(m as f64 * 60.0));
                }
                Btn::TimerToggle => {
                    st.timer = Some(match st.timer {
                        Some(t) if t.running() => Timer { left: t.remaining(), started: None, ..t },
                        Some(t) => Timer { started: Some(Instant::now()), ..t },
                        None => Timer::new(st.timer_last as f64 * 60.0),
                    });
                }
                Btn::TimerReset => st.timer = None,
                Btn::TimerPlus => {
                    let t = st.timer.get_or_insert(Timer { total: 0.0, left: 0.0, started: Some(Instant::now()) });
                    t.total += 60.0;
                    t.left += 60.0;
                }
                _ => {}
            }
            st.timer_shown = -1;
        }
        self.relayout(); // collapsed wing width depends on the timer
        self.setNeedsDisplay(true);
    }

    fn draw_clipboard(&self, f: &Frame, w: f64, a: f64) {
        let top = f.geo.notch_h;
        let n = f.clip.len();
        draw_text(
            &if n == 0 { "คลิปบอร์ด".to_string() } else { format!("คลิปบอร์ด · {n} รายการล่าสุด") },
            rect(PAD, top + 10.0, 260.0, 16.0),
            &font(12.0, unsafe { NSFontWeightMedium }),
            &white(0.5 * a),
            NSTextAlignment::Left,
        );
        if n == 0 {
            if let Some(i) = self.symbol("doc.on.clipboard", 26.0, (1.0, 1.0, 1.0, 0.3)) {
                draw_centered(&i, rect(0.0, top + 62.0, w, 38.0), a, 1.0);
            }
            draw_text("คัดลอกข้อความที่ไหนก็ได้ แล้วจะมาอยู่ที่นี่", rect(0.0, top + 110.0, w, 18.0), &font(13.0, 0.0), &white(0.55 * a), NSTextAlignment::Center);
            draw_text("เก็บไว้ในหน่วยความจำเท่านั้น · ไม่เก็บรหัสผ่านจากตัวจัดการรหัสผ่าน", rect(0.0, top + 130.0, w, 16.0), &font(11.5, 0.0), &white(0.35 * a), NSTextAlignment::Center);
            return;
        }
        draw_text("ล้างทั้งหมด", shelf_clear_rect(w, top), &font(11.5, unsafe { NSFontWeightMedium }), &white(0.5 * a), NSTextAlignment::Right);
        let copied = f.clip_copied.is_some_and(|t| t.elapsed().as_secs_f64() < 1.5);
        for (i, r) in clip_rows(w, top, n).iter().enumerate() {
            let (text, at) = &f.clip[i];
            let hovered = f.clip_hover == Some(i);
            if hovered {
                fill_round(*r, 8.0, &white(0.08 * a));
            }
            let ty = r.origin.y + (r.size.height - 16.0) / 2.0;
            draw_text(&clip::one_line(text), rect(r.origin.x + 10.0, ty, r.size.width - 130.0, 16.0), &font(12.5, 0.0), &white(0.88 * a), NSTextAlignment::Left);
            let right = rect(r.origin.x + r.size.width - 118.0, ty, 108.0, 16.0);
            if copied && i == 0 {
                draw_text("✓ คัดลอกแล้ว", right, &font(11.5, unsafe { NSFontWeightSemibold }), &rgb(CHARGE_GREEN, a), NSTextAlignment::Right);
            } else if hovered {
                draw_text("คลิกเพื่อคัดลอก", right, &font(11.5, unsafe { NSFontWeightMedium }), &white(0.6 * a), NSTextAlignment::Right);
            } else {
                let secs = at.elapsed().as_secs();
                let ago = match secs {
                    0..=59 => "เมื่อกี้".to_string(),
                    60..=3599 => format!("{} นาที", secs / 60),
                    _ => format!("{} ชม.", secs / 3600),
                };
                draw_text(&ago, right, &font(11.0, 0.0), &white(0.35 * a), NSTextAlignment::Right);
            }
        }
    }

    fn open_folder(&self, root: std::path::PathBuf, root_name: String, path: std::path::PathBuf) {
        let entries = drives::list(&path);
        let mut st = self.ivars().state.borrow_mut();
        st.browse = Some(std::rc::Rc::new(Browse { root, root_name, path, entries }));
        st.drive_scroll = 0.0;
        st.drive_hover = None;
    }

    fn drives_click(&self, p: NSPoint) {
        let w = self.inner_width();
        let (top, bottom, browse, vols, scroll) = {
            let st = self.ivars().state.borrow();
            let (top, body) = files_geom(st.geo.notch_h, st.shelf.len(), st.drives.len(), st.browse.is_some());
            (top, st.geo.notch_h + body - 6.0, st.browse.clone(), st.drives.clone(), st.drive_scroll)
        };
        match browse {
            Some(b) => {
                if contains(browse_back_rect(top), p) {
                    // up one folder; from the drive's top level back to the list
                    if b.path == b.root {
                        let mut st = self.ivars().state.borrow_mut();
                        st.browse = None;
                        st.drive_scroll = 0.0;
                    } else if let Some(parent) = b.path.parent() {
                        self.open_folder(b.root.clone(), b.root_name.clone(), parent.to_path_buf());
                    }
                } else if contains(finder_rect(w, top), p) {
                    let url = NSURL::fileURLWithPath(&NSString::from_str(&b.path.to_string_lossy()));
                    NSWorkspace::sharedWorkspace().openURL(&url);
                } else if contains(drives_area(w, top, bottom, true), p) {
                    if let Ok(entries) = &b.entries {
                        if let Some(i) = file_rows(w, top, entries.len(), scroll).iter().position(|r| contains(*r, p)) {
                            let e = entries[i].clone();
                            if e.is_dir {
                                self.open_folder(b.root.clone(), b.root_name.clone(), e.path);
                            } else {
                                let url = NSURL::fileURLWithPath(&NSString::from_str(&e.path.to_string_lossy()));
                                NSWorkspace::sharedWorkspace().openURL(&url);
                            }
                        }
                    }
                }
            }
            None => {
                if !contains(drives_area(w, top, bottom, false), p) {
                    return;
                }
                let rows = vol_rows(w, top, vols.len(), scroll);
                let Some(i) = rows.iter().position(|r| contains(*r, p)) else { return };
                let v = vols[i].clone();
                if v.ejectable && contains(eject_rect(rows[i]), p) {
                    let mut st = self.ivars().state.borrow_mut();
                    if st.ejecting.is_none() {
                        let (tx, rx) = mpsc::channel();
                        let path = v.path.clone();
                        std::thread::spawn(move || {
                            let _ = tx.send(drives::eject(&path));
                        });
                        st.ejecting = Some(v.path);
                        st.eject_rx = Some(rx);
                    }
                } else {
                    self.open_folder(v.path.clone(), v.name.clone(), v.path);
                }
            }
        }
        self.relayout();
        self.setNeedsDisplay(true);
    }

    fn scroll_drives(&self, dy: f64) {
        let w = self.inner_width();
        let mut st = self.ivars().state.borrow_mut();
        let (top, body) = files_geom(st.geo.notch_h, st.shelf.len(), st.drives.len(), st.browse.is_some());
        let view_h = drives_area(w, top, st.geo.notch_h + body - 6.0, st.browse.is_some()).size.height;
        let (rows, row_h) = match &st.browse {
            Some(b) => (b.entries.as_ref().map(|e| e.len()).unwrap_or(0), FILE_ROW),
            None => (st.drives.len(), VOL_ROW),
        };
        let max = (rows as f64 * row_h + 8.0 - view_h).max(0.0);
        st.drive_scroll = (st.drive_scroll - dy).clamp(0.0, max);
        drop(st);
        self.setNeedsDisplay(true);
    }

    fn draw_drives(&self, f: &Frame, w: f64, a: f64) {
        let (top, body) = files_geom(f.geo.notch_h, f.shelf.len(), f.drives.len(), f.browse.is_some());
        let bottom = f.geo.notch_h + body - 6.0;
        let ws = NSWorkspace::sharedWorkspace();
        let blue = (CC_BLUE.0 + 0.25, CC_BLUE.1 + 0.2, 1.0);
        let Some(b) = &f.browse else {
            // ---- volume list ----
            draw_text("ที่เก็บข้อมูล", rect(PAD, top + 9.0, 200.0, 16.0), &font(12.0, unsafe { NSFontWeightMedium }), &white(0.5 * a), NSTextAlignment::Left);
            if let Some(m) = &f.drive_msg {
                draw_text(m, rect(PAD + 120.0, top + 9.0, w - 2.0 * PAD - 120.0, 16.0), &font(11.5, unsafe { NSFontWeightMedium }), &rgb(CHARGE_GREEN, a), NSTextAlignment::Right);
            }
            let area = drives_area(w, top, bottom, false);
            NSGraphicsContext::saveGraphicsState_class();
            NSBezierPath::clipRect(area);
            for (i, r) in vol_rows(w, top, f.drives.len(), f.drive_scroll).iter().enumerate() {
                if r.origin.y > area.origin.y + area.size.height || r.origin.y + r.size.height < area.origin.y {
                    continue;
                }
                let v = &f.drives[i];
                if f.drive_hover == Some(i) {
                    fill_round(*r, 10.0, &white(0.07 * a));
                }
                let icon = ws.iconForFile(&NSString::from_str(&v.path.to_string_lossy()));
                draw_image(&icon, rect(r.origin.x + 8.0, r.origin.y + (r.size.height - 32.0) / 2.0, 32.0, 32.0), NSRect::ZERO, a);
                let tx = r.origin.x + 50.0;
                let right_pad = if v.ejectable { 46.0 } else { 12.0 };
                let tw = r.size.width - 50.0 - right_pad;
                draw_text(&v.name, rect(tx, r.origin.y + 5.0, tw * 0.6, 17.0), &font(13.0, unsafe { NSFontWeightSemibold }), &white(a), NSTextAlignment::Left);
                let eject_busy = f.ejecting.as_ref() == Some(&v.path);
                let info = if eject_busy {
                    "กำลังนำออก…".to_string()
                } else {
                    format!("เหลือ {} จาก {}", drives::size(v.free), drives::size(v.total))
                };
                draw_text(&info, rect(tx + tw * 0.4, r.origin.y + 6.0, tw * 0.6, 15.0), &font(11.0, 0.0), &white(0.55 * a), NSTextAlignment::Right);
                // capacity bar
                let used = 1.0 - (v.free as f64 / v.total.max(1) as f64);
                let free_ratio = 1.0 - used;
                let col = if free_ratio < 0.1 { LOW_RED } else if free_ratio < 0.2 { TIMER_ORANGE } else { blue };
                let bar = rect(tx, r.origin.y + 28.0, tw, 6.0);
                fill_round(bar, 3.0, &white(0.14 * a));
                fill_round(rect(bar.origin.x, bar.origin.y, (bar.size.width * used).max(6.0), bar.size.height), 3.0, &rgb(col, a));
                if v.ejectable {
                    let e = eject_rect(*r);
                    fill_circle(center(e), 13.0, &white(if f.drive_hover == Some(i) { 0.16 } else { 0.09 } * a));
                    if let Some(img) = self.symbol("eject.fill", 11.0, (1.0, 1.0, 1.0, if eject_busy { 0.35 } else { 0.9 })) {
                        draw_centered(&img, e, a, 1.0);
                    }
                }
            }
            NSGraphicsContext::restoreGraphicsState_class();
            if f.drives.is_empty() {
                draw_text("ไม่พบไดรฟ์", rect(0.0, top + 100.0, w, 18.0), &font(13.0, 0.0), &white(0.45 * a), NSTextAlignment::Center);
            }
            return;
        };
        // ---- file browser ----
        let back = browse_back_rect(top);
        if let Some(i) = self.symbol("chevron.left", 14.0, (1.0, 1.0, 1.0, 0.8)) {
            draw_centered(&i, back, a, 1.0);
        }
        let title = if b.path == b.root {
            b.root_name.clone()
        } else {
            b.path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()
        };
        let fin = finder_rect(w, top);
        let tx = back.origin.x + back.size.width + 4.0;
        draw_text(&title, rect(tx, top + 11.0, fin.origin.x - tx - 12.0, 19.0), &font(14.0, unsafe { NSFontWeightBold }), &white(a), NSTextAlignment::Left);
        fill_round(fin, fin.size.height / 2.0, &white(0.1 * a));
        draw_text("เปิดใน Finder", rect(fin.origin.x, fin.origin.y + 5.0, fin.size.width, 15.0), &font(11.5, unsafe { NSFontWeightMedium }), &white(0.85 * a), NSTextAlignment::Center);
        white(0.08 * a).setFill();
        NSBezierPath::fillRect(rect(PAD - 6.0, top + 39.0, w - 2.0 * PAD + 12.0, 1.0));
        let area = drives_area(w, top, bottom, true);
        let entries = match &b.entries {
            Ok(e) => e,
            Err(msg) => {
                draw_text(msg, rect(0.0, top + 110.0, w, 18.0), &font(13.0, 0.0), &white(0.5 * a), NSTextAlignment::Center);
                return;
            }
        };
        if entries.is_empty() {
            draw_text("โฟลเดอร์ว่าง", rect(0.0, top + 110.0, w, 18.0), &font(13.0, 0.0), &white(0.45 * a), NSTextAlignment::Center);
            return;
        }
        NSGraphicsContext::saveGraphicsState_class();
        NSBezierPath::clipRect(area);
        for (i, r) in file_rows(w, top, entries.len(), f.drive_scroll).iter().enumerate() {
            if r.origin.y > area.origin.y + area.size.height || r.origin.y + r.size.height < area.origin.y {
                continue;
            }
            let e = &entries[i];
            if f.drive_hover == Some(i) {
                fill_round(*r, 8.0, &white(0.07 * a));
            }
            let icon = ws.iconForFile(&NSString::from_str(&e.path.to_string_lossy()));
            draw_image(&icon, rect(r.origin.x + 8.0, r.origin.y + (r.size.height - 20.0) / 2.0, 20.0, 20.0), NSRect::ZERO, a);
            let ty = r.origin.y + (r.size.height - 16.0) / 2.0;
            draw_text(&e.name, rect(r.origin.x + 36.0, ty, r.size.width - 36.0 - 110.0, 16.0), &font(12.5, 0.0), &white(0.9 * a), NSTextAlignment::Left);
            if e.is_dir {
                if let Some(c) = self.symbol("chevron.right", 10.0, (1.0, 1.0, 1.0, 0.4)) {
                    draw_centered(&c, rect(r.origin.x + r.size.width - 26.0, r.origin.y, 18.0, r.size.height), a, 1.0);
                }
            } else {
                draw_text(&drives::size(e.size), rect(r.origin.x + r.size.width - 110.0, ty + 1.0, 100.0, 15.0), &font(11.0, 0.0), &white(0.45 * a), NSTextAlignment::Right);
            }
        }
        NSGraphicsContext::restoreGraphicsState_class();
    }

    /// Download the offered update; the tick swaps it in and restarts.
    fn start_update(&self) {
        let mut st = self.ivars().state.borrow_mut();
        let Some(u) = st.update.clone() else { return };
        if st.update_job.is_some() {
            return;
        }
        let now = Instant::now();
        if updater::this_app().is_none() {
            st.update_msg = "ต้องเปิดจาก Notch.app ถึงจะอัปเดตเองได้".into();
            st.banner = Some((Banner::Update(2), now, now));
        } else {
            let (tx, rx) = mpsc::channel();
            std::thread::spawn(move || {
                let _ = tx.send(updater::download(&u));
            });
            st.update_job = Some(rx);
            st.banner = Some((Banner::Update(1), now, now));
        }
        drop(st);
        self.relayout();
        self.setNeedsDisplay(true);
    }

    fn draw_update_banner(&self, w: f64, f: &Frame, a: f64, state: u8) {
        if a <= 0.0 {
            return;
        }
        let nh = f.geo.notch_h;
        let side = (w - f.geo.notch_w) / 2.0;
        let (icon, col) = match state {
            2 => ("exclamationmark.circle.fill", LOW_RED),
            3 => ("checkmark.circle.fill", CHARGE_GREEN),
            _ => ("arrow.down.circle.fill", (0.45, 0.72, 1.0)),
        };
        if let Some(i) = self.symbol(icon, 15.0, (col.0, col.1, col.2, 1.0)) {
            draw_centered(&i, rect(12.0, 0.0, 24.0, nh), a, 1.0);
        }
        let label = match state {
            0 => "Notch เวอร์ชันใหม่",
            1 => "กำลังอัปเดต…",
            2 => "อัปเดตไม่สำเร็จ",
            _ => "เป็นเวอร์ชันล่าสุดแล้ว",
        };
        draw_text(label, rect(40.0, (nh - 17.0) / 2.0, side - 46.0, 17.0), &font(13.0, unsafe { NSFontWeightSemibold }), &white(a), NSTextAlignment::Left);
        let x = w - side + 8.0;
        let tw = side - 22.0;
        match state {
            0 => {
                let v = f.update_version.clone().unwrap_or_default();
                draw_text(&format!("v{} → v{v}", updater::current()), rect(x, nh / 2.0 - 15.0, tw, 15.0), &font(12.0, unsafe { NSFontWeightSemibold }), &white(0.92 * a), NSTextAlignment::Right);
                draw_text("คลิกเพื่ออัปเดต", rect(x, nh / 2.0 + 0.5, tw, 14.0), &font(10.5, 0.0), &rgb((0.55, 0.78, 1.0), a), NSTextAlignment::Right);
            }
            1 => {
                let v = f.update_version.clone().unwrap_or_default();
                draw_text(&format!("v{v}"), rect(x, (nh - 15.0) / 2.0, tw, 15.0), &font(12.0, unsafe { NSFontWeightMedium }), &white(0.7 * a), NSTextAlignment::Right);
            }
            _ => {
                draw_text(&f.update_msg, rect(x, (nh - 15.0) / 2.0, tw, 15.0), &font(11.5, unsafe { NSFontWeightMedium }), &white(0.75 * a), NSTextAlignment::Right);
            }
        }
    }

    fn history_click(&self, p: NSPoint) {
        let w = self.inner_width();
        let mut st = self.ivars().state.borrow_mut();
        let top = st.geo.notch_h;
        if !st.history.is_empty() && contains(hist_clear_rect(w, top), p) {
            st.history.clear();
            st.hist_scroll = 0.0;
            st.hist_hover = None;
        } else if contains(hist_area(w, top), p) {
            let rows = hist_rows(w, top, st.history.len(), st.hist_scroll);
            let Some(i) = rows.iter().position(|r| contains(*r, p)) else { return };
            match st.history[i].action.clone() {
                HistAction::Open(path) if path.exists() => {
                    drop(st);
                    NSWorkspace::sharedWorkspace().openURL(&NSURL::fileURLWithPath(&NSString::from_str(&path.to_string_lossy())));
                    return;
                }
                HistAction::Update => {
                    drop(st);
                    self.set_expanded(false);
                    self.start_update();
                    return;
                }
                HistAction::Files => {
                    st.page = Page::Drives;
                    st.browse = None;
                    st.page_changed = Instant::now();
                    st.drives_at = None;
                    drop(st);
                    self.relayout();
                    self.setNeedsDisplay(true);
                    return;
                }
                _ => return,
            }
        }
        drop(st);
        self.setNeedsDisplay(true);
    }

    fn draw_history(&self, f: &Frame, w: f64, a: f64) {
        let top = f.geo.notch_h;
        let n = f.history.len();
        draw_text(
            &if n == 0 { "ประวัติแจ้งเตือน".to_string() } else { format!("ประวัติแจ้งเตือน · {n}") },
            rect(PAD, top + 9.0, 220.0, 16.0),
            &font(12.0, unsafe { NSFontWeightMedium }),
            &white(0.5 * a),
            NSTextAlignment::Left,
        );
        if n == 0 {
            if let Some(i) = self.symbol("bell.slash", 24.0, (1.0, 1.0, 1.0, 0.3)) {
                draw_centered(&i, rect(0.0, top + 70.0, w, 34.0), a, 1.0);
            }
            draw_text("ยังไม่มีแจ้งเตือน", rect(0.0, top + 110.0, w, 18.0), &font(13.0, 0.0), &white(0.55 * a), NSTextAlignment::Center);
            draw_text("เสียบ USB แคปหน้าจอ ชาร์จแบต ตัวจับเวลา … จะเก็บไว้ที่นี่", rect(0.0, top + 130.0, w, 16.0), &font(11.5, 0.0), &white(0.35 * a), NSTextAlignment::Center);
            return;
        }
        draw_text("ล้างทั้งหมด", hist_clear_rect(w, top), &font(11.5, unsafe { NSFontWeightMedium }), &white(0.5 * a), NSTextAlignment::Right);
        let area = hist_area(w, top);
        NSGraphicsContext::saveGraphicsState_class();
        NSBezierPath::clipRect(area);
        for (i, r) in hist_rows(w, top, n, f.hist_scroll).iter().enumerate() {
            if r.origin.y > area.origin.y + area.size.height || r.origin.y + r.size.height < area.origin.y {
                continue;
            }
            let it = &f.history[i];
            if f.hist_hover == Some(i) {
                fill_round(*r, 10.0, &white(0.07 * a));
            }
            let c = NSPoint::new(r.origin.x + 22.0, r.origin.y + r.size.height / 2.0);
            fill_circle(c, 14.0, &white(0.08 * a));
            if let Some(img) = self.symbol(it.icon, 13.0, (it.color.0, it.color.1, it.color.2, 1.0)) {
                draw_centered(&img, rect(c.x - 14.0, c.y - 14.0, 28.0, 28.0), a, 1.0);
            }
            let tx = r.origin.x + 46.0;
            let tw = r.size.width - 46.0 - 80.0;
            draw_text(&it.title, rect(tx, r.origin.y + 3.0, tw, 16.0), &font(12.5, unsafe { NSFontWeightSemibold }), &white(0.92 * a), NSTextAlignment::Left);
            draw_text(&it.detail, rect(tx, r.origin.y + 19.0, tw, 15.0), &font(11.0, 0.0), &white(0.5 * a), NSTextAlignment::Left);
            let secs = it.at.elapsed().as_secs();
            let when = if secs < 60 { "เมื่อกี้".to_string() } else if secs < 3600 { format!("{} นาที", secs / 60) } else { it.time.clone() };
            draw_text(&when, rect(r.origin.x + r.size.width - 80.0, r.origin.y + 11.0, 70.0, 15.0), &font(11.0, 0.0), &white(0.4 * a), NSTextAlignment::Right);
        }
        NSGraphicsContext::restoreGraphicsState_class();
    }

    /// Name of the tab under the pointer, in a small pill under it.
    fn draw_tab_tip(&self, f: &Frame, a: f64) {
        let Some(Btn::Tab(page)) = f.hover else { return };
        let Some((_, r)) = tab_rects(f.geo.notch_h).into_iter().find(|(p, _)| *p == page) else { return };
        let name = page_name(page);
        let tf = font(11.0, unsafe { NSFontWeightSemibold });
        let tw = text_width(name, &tf) + 18.0;
        let x = (r.origin.x + r.size.width / 2.0 - tw / 2.0).max(4.0);
        let pill = rect(x, f.geo.notch_h + 2.0, tw, 20.0);
        fill_round(pill, 10.0, &rgb((0.2, 0.2, 0.22), 0.97 * a));
        draw_text(name, rect(pill.origin.x, pill.origin.y + 3.0, pill.size.width, 14.0), &tf, &white(a), NSTextAlignment::Center);
    }

    fn clip_click(&self, p: NSPoint) {
        let w = self.inner_width();
        let mut st = self.ivars().state.borrow_mut();
        let top = st.geo.notch_h;
        if !st.clip.is_empty() && contains(shelf_clear_rect(w, top), p) {
            st.clip.clear();
            st.clip_hover = None;
        } else if let Some(i) = clip_rows(w, top, st.clip.len()).iter().position(|r| contains(*r, p)) {
            let item = st.clip.remove(i);
            st.clip_change = clip::write(&item.0);
            st.clip.insert(0, (item.0, Instant::now()));
            st.clip_copied = Some(Instant::now());
        }
        drop(st);
        self.setNeedsDisplay(true);
    }

    fn draw_shelf(&self, f: &Frame, w: f64, a: f64) {
        let top = f.geo.notch_h;
        let n = f.shelf.len();
        draw_text(
            &if n == 0 { "ชั้นวาง".to_string() } else { format!("ชั้นวาง · {n} ไฟล์") },
            rect(PAD, top + 10.0, 200.0, 16.0),
            &font(12.0, unsafe { NSFontWeightMedium }),
            &white(0.5 * a),
            NSTextAlignment::Left,
        );
        // divider between the shelf part and the drives part
        let sec = if n == 0 { SHELF_SEC_EMPTY } else { SHELF_SEC };
        white(0.08 * a).setFill();
        NSBezierPath::fillRect(rect(PAD - 6.0, top + sec - 3.0, w - 2.0 * PAD + 12.0, 1.0));
        if n == 0 {
            draw_text("ลากไฟล์มาวางที่ notch ฝั่งซ้ายเพื่อพักไว้ แล้วค่อยลากออกไปวางที่ไหนก็ได้", rect(PAD + 110.0, top + 10.0, w - 2.0 * PAD - 110.0, 16.0), &font(11.5, 0.0), &white(0.35 * a), NSTextAlignment::Right);
            return;
        }
        draw_text("ล้างทั้งหมด", shelf_clear_rect(w, top), &font(11.5, unsafe { NSFontWeightMedium }), &white(0.5 * a), NSTextAlignment::Right);
        let rects = shelf_rects(w, top, n);
        for (i, r) in rects.iter().enumerate() {
            let path = &f.shelf[i];
            let hovered = f.shelf_hover == Some(i);
            if hovered {
                fill_round(*r, 12.0, &white(0.08 * a));
            }
            let icon = NSWorkspace::sharedWorkspace().iconForFile(&NSString::from_str(&path.to_string_lossy()));
            draw_image(&icon, rect(r.origin.x + (r.size.width - 44.0) / 2.0, r.origin.y + 6.0, 44.0, 44.0), NSRect::ZERO, a);
            let name = path.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
            draw_text(&name, rect(r.origin.x + 2.0, r.origin.y + 54.0, r.size.width - 4.0, 15.0), &font(10.5, 0.0), &white(0.85 * a), NSTextAlignment::Center);
            if hovered {
                let c = NSPoint::new(r.origin.x + r.size.width - 11.0, r.origin.y + 11.0);
                fill_circle(c, 8.0, &NSColor::colorWithWhite_alpha(0.25, a));
                if let Some(x) = self.symbol("xmark", 8.0, (1.0, 1.0, 1.0, 0.9)) {
                    draw_centered(&x, rect(c.x - 8.0, c.y - 8.0, 16.0, 16.0), a, 1.0);
                }
            }
        }
        let shown = rects.len();
        if shown < n {
            draw_text(&format!("+{} ไฟล์", n - shown), rect(w - PAD - 80.0, top + 118.0, 80.0, 14.0), &font(11.0, 0.0), &white(0.45 * a), NSTextAlignment::Right);
        }
    }

    /// iOS-style on/off switch.
    fn draw_switch(r: NSRect, on: bool, a: f64) {
        fill_round(r, r.size.height / 2.0, &*if on { rgb(CC_BLUE, a) } else { white(0.22 * a) });
        let k = r.size.height - 4.0;
        let x = if on { r.origin.x + r.size.width - k - 2.0 } else { r.origin.x + 2.0 };
        fill_circle(NSPoint::new(x + k / 2.0, r.origin.y + r.size.height / 2.0), k / 2.0, &white(a));
    }

    /// Wi-Fi network list / Bluetooth device list.
    fn draw_detail(&self, f: &Frame, w: f64, a: f64) {
        let Some(d) = f.detail else { return };
        let (back, switch) = self.detail_header(w);
        let on = match d {
            Detail::Wifi => f.controls.as_ref().is_some_and(|c| c.wifi),
            Detail::Bluetooth => f.controls.as_ref().is_some_and(|c| c.bluetooth == Some(true)),
            Detail::Mirror => true,
        };
        // header: ‹ Wi-Fi ............ [spinner] (switch)
        if let Some(i) = self.symbol("chevron.left", 14.0, (1.0, 1.0, 1.0, 0.8)) {
            draw_centered(&i, rect(back.origin.x, back.origin.y, 24.0, back.size.height), a, 1.0);
        }
        draw_text(
            match d { Detail::Wifi => "Wi-Fi", Detail::Bluetooth => "Bluetooth", Detail::Mirror => "สะท้อนหน้าจอ" },
            rect(back.origin.x + 24.0, back.origin.y + 5.0, 120.0, 20.0),
            &font(15.0, unsafe { NSFontWeightBold }),
            &white(a),
            NSTextAlignment::Left,
        );
        if d == Detail::Mirror {
            // no on/off here: a shortcut to Apple's Displays settings instead
            let b = rect(switch.origin.x - 70.0, switch.origin.y - 2.0, 110.0, 26.0);
            fill_round(b, 13.0, &white(0.12 * a));
            draw_text("ตั้งค่าจอ ›", rect(b.origin.x, b.origin.y + 5.0, b.size.width, 16.0), &font(12.0, unsafe { NSFontWeightSemibold }), &white(0.85 * a), NSTextAlignment::Center);
            let status = if f.scanning {
                format!("{} กำลังค้นหา", SPINNER[f.spin_frame % SPINNER.len()])
            } else if f.mirroring {
                "● กำลังสะท้อนอยู่".to_string()
            } else {
                String::new()
            };
            draw_text(&status, rect(b.origin.x - 130.0, b.origin.y + 5.0, 122.0, 16.0), &font(11.0, 0.0), &*if f.mirroring && !f.scanning { rgb(CHARGE_GREEN, a) } else { white(0.5 * a) }, NSTextAlignment::Right);
        } else {
            Self::draw_switch(switch, on, a);
        }
        if f.scanning && d == Detail::Wifi {
            draw_text(
                &format!("{} กำลังค้นหา", SPINNER[f.spin_frame % SPINNER.len()]),
                rect(switch.origin.x - 120.0, switch.origin.y + 3.0, 110.0, 16.0),
                &font(11.0, 0.0),
                &white(0.5 * a),
                NSTextAlignment::Right,
            );
        }
        white(0.08 * a).setFill();
        NSBezierPath::fillRect(rect(PAD - 6.0, back.origin.y + back.size.height + 3.0, w - 2.0 * PAD + 12.0, 1.0));

        // list (clipped)
        let area = self.list_area();
        NSGraphicsContext::saveGraphicsState_class();
        NSBezierPath::clipRect(area);
        let rows = self.detail_rows(w);
        let row_font = font(13.0, unsafe { NSFontWeightMedium });
        let small = font(11.0, 0.0);
        let blue = (CC_BLUE.0 + 0.25, CC_BLUE.1 + 0.2, 1.0);
        if !on {
            draw_text(
                match d { Detail::Wifi => "Wi-Fi ปิดอยู่", _ => "Bluetooth ปิดอยู่" },
                rect(0.0, area.origin.y + 40.0, w, 18.0),
                &font(13.0, 0.0),
                &white(0.45 * a),
                NSTextAlignment::Center,
            );
        } else if rows.is_empty() {
            let msg = match d {
                Detail::Wifi if f.scanning => "กำลังค้นหาเครือข่าย…",
                Detail::Wifi => "ไม่พบเครือข่าย",
                Detail::Bluetooth => "ยังไม่มีอุปกรณ์ที่จับคู่ไว้",
                Detail::Mirror if f.scanning => "กำลังค้นหาทีวี / Apple TV ในเครือข่าย…",
                Detail::Mirror => "ไม่พบทีวีหรือ Apple TV ใน Wi-Fi นี้",
            };
            draw_text(msg, rect(0.0, area.origin.y + 40.0, w, 18.0), &font(13.0, 0.0), &white(0.45 * a), NSTextAlignment::Center);
        }
        for (row, r) in rows.iter().filter(|_| on) {
            if r.origin.y > area.origin.y + area.size.height || r.origin.y + r.size.height < area.origin.y {
                continue;
            }
            let ty = r.origin.y + (ROW_H - 2.0 - 17.0) / 2.0;
            match row {
                Row::LocationHint => {
                    fill_round(*r, 10.0, &white(0.07 * a));
                    if let Some(i) = self.symbol("location.fill", 14.0, (blue.0, blue.1, blue.2, 1.0)) {
                        draw_centered(&i, rect(r.origin.x + 8.0, r.origin.y, 24.0, r.size.height), a, 1.0);
                    }
                    draw_text("อนุญาต Location เพื่อดูชื่อ Wi-Fi", rect(r.origin.x + 38.0, r.origin.y + 8.0, r.size.width - 44.0, 17.0), &row_font, &white(a), NSTextAlignment::Left);
                    draw_text("macOS ซ่อนชื่อเครือข่ายจนกว่าจะอนุญาต · คลิกที่นี่", rect(r.origin.x + 38.0, r.origin.y + 27.0, r.size.width - 44.0, 15.0), &small, &white(0.5 * a), NSTextAlignment::Left);
                }
                Row::Net(ssid) => {
                    let Some(n) = f.nets.iter().find(|n| &n.ssid == ssid) else { continue };
                    if n.current {
                        fill_round(rect(r.origin.x, r.origin.y, r.size.width, ROW_H - 2.0), 9.0, &white(0.08 * a));
                    }
                    let strength = ((n.rssi as f64 + 90.0) / 40.0).clamp(0.15, 1.0);
                    if let Some(i) = self.symbol_var("wifi", strength, 13.0, (1.0, 1.0, 1.0, 0.9)) {
                        draw_centered(&i, rect(r.origin.x + 6.0, r.origin.y, 24.0, ROW_H - 2.0), a, 1.0);
                    }
                    let name_w = r.size.width - 30.0 - 130.0;
                    draw_text(ssid, rect(r.origin.x + 36.0, ty, name_w, 17.0), &*if n.current { font(13.0, unsafe { NSFontWeightBold }) } else { row_font.clone() }, &white(a), NSTextAlignment::Left);
                    let right = rect(r.origin.x + r.size.width - 130.0, ty, 122.0, 17.0);
                    if f.joining.as_deref() == Some(ssid.as_str()) {
                        draw_text(&format!("{} กำลังเชื่อมต่อ", SPINNER[f.spin_frame % SPINNER.len()]), right, &small, &white(0.6 * a), NSTextAlignment::Right);
                    } else if n.current {
                        if let Some(i) = self.symbol("checkmark", 12.0, (blue.0, blue.1, blue.2, 1.0)) {
                            draw_centered(&i, rect(right.origin.x + right.size.width - 18.0, r.origin.y, 18.0, ROW_H - 2.0), a, 1.0);
                        }
                    } else if f.join_failed.as_deref() == Some(ssid.as_str()) && f.password_for.as_deref() != Some(ssid.as_str()) {
                        draw_text("เชื่อมต่อไม่สำเร็จ", right, &small, &rgb((1.0, 0.45, 0.4), a), NSTextAlignment::Right);
                    } else if n.secure {
                        if let Some(i) = self.symbol("lock.fill", 10.0, (1.0, 1.0, 1.0, 0.45)) {
                            draw_centered(&i, rect(right.origin.x + right.size.width - 18.0, r.origin.y, 18.0, ROW_H - 2.0), a, 1.0);
                        }
                    }
                    if f.password_for.as_deref() == Some(ssid.as_str()) {
                        // the NSSecureTextField sits at the left; draw the join button
                        let btn = rect(r.origin.x + r.size.width - 78.0, r.origin.y + ROW_H, 72.0, 28.0);
                        fill_round(btn, 8.0, &rgb(CC_BLUE, a));
                        draw_text("เข้าร่วม", rect(btn.origin.x, btn.origin.y + 5.0, btn.size.width, 17.0), &font(12.0, unsafe { NSFontWeightSemibold }), &white(a), NSTextAlignment::Center);
                        if f.join_failed.as_deref() == Some(ssid.as_str()) {
                            draw_text("รหัสผ่านไม่ถูกต้องหรือหมดเวลา", rect(r.origin.x + 36.0, r.origin.y + ROW_H - 14.0, 220.0, 13.0), &font(10.0, 0.0), &rgb((1.0, 0.45, 0.4), a), NSTextAlignment::Left);
                        }
                    }
                }
                Row::Bt(addr) => {
                    let Some(dv) = f.bt_devs.iter().find(|d| &d.addr == addr) else { continue };
                    if dv.connected {
                        fill_round(*r, 9.0, &white(0.08 * a));
                    }
                    let icon = bt_icon(&dv.name);
                    let tint = if dv.connected { (blue.0, blue.1, blue.2, 1.0) } else { (1.0, 1.0, 1.0, 0.8) };
                    if let Some(i) = self.symbol(icon, 13.0, tint) {
                        draw_centered(&i, rect(r.origin.x + 6.0, r.origin.y, 24.0, r.size.height), a, 1.0);
                    }
                    draw_text(&dv.name, rect(r.origin.x + 36.0, ty, r.size.width - 30.0 - 130.0, 17.0), &row_font, &white(a), NSTextAlignment::Left);
                    let right = rect(r.origin.x + r.size.width - 130.0, ty, 122.0, 17.0);
                    let (label, col) = if f.bt_busy.as_deref() == Some(addr.as_str()) {
                        (format!("{} กำลังดำเนินการ", SPINNER[f.spin_frame % SPINNER.len()]), white(0.6 * a))
                    } else if dv.connected {
                        ("เชื่อมต่อแล้ว".to_string(), rgb(blue, a))
                    } else {
                        ("ไม่ได้เชื่อมต่อ".to_string(), white(0.45 * a))
                    };
                    draw_text(&label, right, &small, &col, NSTextAlignment::Right);
                }
                Row::AirPlay(name) => {
                    let lower = name.to_lowercase();
                    let icon = if lower.contains("apple tv") {
                        "appletv.fill"
                    } else if lower.contains("mac") {
                        "laptopcomputer"
                    } else if lower.contains("ipad") {
                        "ipad.landscape"
                    } else {
                        "tv"
                    };
                    fill_round(*r, 9.0, &white(0.05 * a));
                    if let Some(i) = self.symbol(icon, 13.0, (1.0, 1.0, 1.0, 0.85)) {
                        draw_centered(&i, rect(r.origin.x + 6.0, r.origin.y, 24.0, r.size.height), a, 1.0);
                    }
                    draw_text(name, rect(r.origin.x + 36.0, ty, r.size.width - 30.0 - 160.0, 17.0), &row_font, &white(a), NSTextAlignment::Left);
                    draw_text("สะท้อนไปที่จอนี้ ›", rect(r.origin.x + r.size.width - 160.0, ty, 152.0, 17.0), &small, &rgb(blue, a), NSTextAlignment::Right);
                }
            }
        }
        NSGraphicsContext::restoreGraphicsState_class();
    }

    /// SF Symbol with a variable value (e.g. Wi-Fi bars), tinted and cached.
    fn symbol_var(&self, name: &str, value: f64, size: f64, color: (f64, f64, f64, f64)) -> Option<Retained<NSImage>> {
        let v = (value * 4.0).round() / 4.0; // cache-friendly steps
        let key = format!("{name}|{v}|{size}|{color:?}");
        if let Some(i) = self.ivars().state.borrow().symbols.get(&key) {
            return Some(i.clone());
        }
        let img = NSImage::imageWithSystemSymbolName_variableValue_accessibilityDescription(&NSString::from_str(name), v, None)?;
        let cfg = unsafe { NSImageSymbolConfiguration::configurationWithPointSize_weight(size, NSFontWeightBold) };
        let col = NSColor::colorWithSRGBRed_green_blue_alpha(color.0, color.1, color.2, color.3);
        let cfg = cfg.configurationByApplyingConfiguration(&NSImageSymbolConfiguration::configurationWithHierarchicalColor(&col));
        let img = img.imageWithSymbolConfiguration(&cfg)?;
        self.ivars().state.borrow_mut().symbols.insert(key, img.clone());
        Some(img)
    }

    /// Multicolour SF Symbol (weather icons), cached.
    fn symbol_multi(&self, name: &str, size: f64) -> Option<Retained<NSImage>> {
        let key = format!("multi|{name}|{size}");
        if let Some(i) = self.ivars().state.borrow().symbols.get(&key) {
            return Some(i.clone());
        }
        let img = NSImage::imageWithSystemSymbolName_accessibilityDescription(&NSString::from_str(name), None)?;
        let cfg = unsafe { NSImageSymbolConfiguration::configurationWithPointSize_weight(size, NSFontWeightMedium) }
            .configurationByApplyingConfiguration(&NSImageSymbolConfiguration::configurationPreferringMulticolor());
        let img = img.imageWithSymbolConfiguration(&cfg)?;
        self.ivars().state.borrow_mut().symbols.insert(key, img.clone());
        Some(img)
    }

    fn draw_weather(&self, f: &Frame, w: f64, a: f64) {
        let top = f.geo.notch_h;
        let gray = white(0.5 * a);
        let center_msg = |msg: &str, sub: &str| {
            draw_text(msg, rect(0.0, top + 50.0, w, 20.0), &font(14.0, unsafe { NSFontWeightSemibold }), &white(0.8 * a), NSTextAlignment::Center);
            draw_text(sub, rect(0.0, top + 72.0, w, 16.0), &font(11.5, 0.0), &white(0.45 * a), NSTextAlignment::Center);
        };
        let denied = matches!(f.loc_status, Some(s) if s == CLAuthorizationStatus::Denied || s == CLAuthorizationStatus::Restricted);
        let Some(wx) = &f.weather else {
            if denied {
                center_msg("อนุญาต Location เพื่อดูสภาพอากาศ", "คลิกเพื่อเปิดการตั้งค่า");
            } else if let Some(e) = &f.weather_err {
                center_msg(e, "จะลองใหม่อีกครั้ง");
            } else {
                center_msg("กำลังโหลดสภาพอากาศ…", "ใช้ตำแหน่งปัจจุบัน · ข้อมูลจาก Open-Meteo");
            }
            return;
        };
        let (icon, desc) = weather::describe(wx.code, wx.is_day);
        // left: big icon + temperature
        if let Some(i) = self.symbol_multi(icon, 40.0) {
            draw_centered(&i, rect(PAD - 4.0, top + 12.0, 64.0, 60.0), a, 1.0);
        }
        draw_text(
            &format!("{:.0}°", wx.temp),
            rect(PAD + 66.0, top + 10.0, 120.0, 50.0),
            &font(42.0, unsafe { NSFontWeightSemibold }),
            &white(a),
            NSTextAlignment::Left,
        );
        draw_text(desc, rect(PAD + 68.0, top + 60.0, 170.0, 17.0), &font(13.0, unsafe { NSFontWeightSemibold }), &white(0.85 * a), NSTextAlignment::Left);
        let place = f.place.clone().unwrap_or_else(|| "ตำแหน่งปัจจุบัน".into());
        if let Some(i) = self.symbol("location.fill", 9.0, (1.0, 1.0, 1.0, 0.5)) {
            draw_centered(&i, rect(PAD, top + 89.0, 12.0, 14.0), a, 1.0);
        }
        draw_text(&format!("{place} · รู้สึกเหมือน {:.0}°", wx.feels), rect(PAD + 16.0, top + 88.0, 230.0, 15.0), &font(11.5, 0.0), &gray, NSTextAlignment::Left);
        draw_text(
            &format!("สูง {:.0}° · ต่ำ {:.0}° · ความชื้น {:.0}%", wx.max, wx.min, wx.humidity),
            rect(PAD, top + 107.0, 250.0, 15.0),
            &font(11.5, 0.0),
            &gray,
            NSTextAlignment::Left,
        );

        // divider
        white(0.08 * a).setFill();
        let x1 = PAD + 262.0;
        NSBezierPath::fillRect(rect(x1 - 14.0, top + 14.0, 1.0, EXP_BODY_H - 28.0));

        // right: next hours
        let cw = (w - x1 - PAD) / wx.hours.len().max(1) as f64;
        let small = NSFont::monospacedDigitSystemFontOfSize_weight(11.0, unsafe { NSFontWeightMedium });
        for (i, h) in wx.hours.iter().enumerate() {
            let x = x1 + i as f64 * cw;
            draw_text(&format!("{:02}:00", h.hour), rect(x, top + 20.0, cw, 14.0), &small, &gray, NSTextAlignment::Center);
            let (hi, _) = weather::describe(h.code, h.is_day);
            if let Some(img) = self.symbol_multi(hi, 17.0) {
                draw_centered(&img, rect(x, top + 42.0, cw, 34.0), a, 1.0);
            }
            draw_text(&format!("{:.0}°", h.temp), rect(x, top + 86.0, cw, 18.0), &font(14.0, unsafe { NSFontWeightSemibold }), &white(a), NSTextAlignment::Center);
        }
    }

    /// Camera "mirror": the live preview is a subview; this draws what's
    /// behind it (frame, and messages when the camera isn't running).
    fn draw_camera(&self, f: &Frame, _w: f64, a: f64) {
        let r = self.camera_rect();
        fill_round(r, 16.0, &white(0.06 * a));
        let msg = if f.cam_denied {
            Some(("อนุญาตให้ Notch ใช้กล้อง", "คลิกเพื่อเปิดการตั้งค่า"))
        } else if !f.cam_on {
            Some(("กำลังเปิดกล้อง…", ""))
        } else {
            None
        };
        if let Some((m, sub)) = msg {
            if let Some(i) = self.symbol("camera.fill", 22.0, (1.0, 1.0, 1.0, 0.4)) {
                draw_centered(&i, rect(r.origin.x, r.origin.y + r.size.height / 2.0 - 46.0, r.size.width, 30.0), a, 1.0);
            }
            draw_text(m, rect(r.origin.x, r.origin.y + r.size.height / 2.0 - 8.0, r.size.width, 20.0), &font(14.0, unsafe { NSFontWeightSemibold }), &white(0.8 * a), NSTextAlignment::Center);
            draw_text(sub, rect(r.origin.x, r.origin.y + r.size.height / 2.0 + 14.0, r.size.width, 16.0), &font(11.5, 0.0), &white(0.45 * a), NSTextAlignment::Center);
        }
    }

    /// "87% [▮▮▮]" — green + bolt while charging, red at 20% or below.
    fn draw_battery(&self, r: NSRect, pct: u8, charging: bool, a: f64) {
        let nh = r.size.height;
        let col = if charging {
            CHARGE_GREEN
        } else if pct <= 20 {
            LOW_RED
        } else {
            (1.0, 1.0, 1.0)
        };
        let bw = 22.0;
        let bh = 11.0;
        let bx = r.origin.x + r.size.width - bw - 6.0;
        let by = (nh - bh) / 2.0;
        let body = NSBezierPath::bezierPathWithRoundedRect_xRadius_yRadius(rect(bx, by, bw, bh), 3.0, 3.0);
        white(0.4 * a).setStroke();
        body.setLineWidth(1.0);
        body.stroke();
        fill_round(rect(bx + bw + 1.0, by + bh / 2.0 - 2.0, 1.8, 4.0), 0.9, &white(0.4 * a));
        let inner = rect(bx + 2.0, by + 2.0, ((bw - 4.0) * pct as f64 / 100.0).max(1.5), bh - 4.0);
        fill_round(inner, 1.5, &rgb(col, if charging || pct <= 20 { a } else { 0.9 * a }));
        if charging {
            if let Some(i) = self.symbol("bolt.fill", 8.0, (1.0, 1.0, 1.0, 1.0)) {
                draw_centered(&i, rect(bx, by, bw, bh), a, 1.0);
            }
        }
        draw_text(
            &format!("{pct}%"),
            rect(r.origin.x, (nh - 15.0) / 2.0, bx - r.origin.x - 4.0, 15.0),
            &NSFont::monospacedDigitSystemFontOfSize_weight(11.5, unsafe { NSFontWeightSemibold }),
            &*if charging || pct <= 20 { rgb(col, a) } else { white(0.9 * a) },
            NSTextAlignment::Right,
        );
    }

    /// 🎙[app icons]  📹 — like the iPhone's orange / green dots.
    fn draw_privacy(&self, p: &privacy::Privacy, r: NSRect, a: f64) {
        if p.is_empty() {
            return;
        }
        let nh = r.size.height;
        let x = r.origin.x + 4.0;
        if p.camera {
            let g = CAM_GREEN;
            if let Some(i) = self.symbol("video.fill", 10.0, (g.0, g.1, g.2, 1.0)) {
                draw_centered(&i, rect(x + 2.0, 0.0, 16.0, nh), a, 1.0);
            }
        }
    }


    /// Mini Control Center.
    fn draw_controls(&self, f: &Frame, w: f64, a: f64) {
        let top = f.geo.notch_h;
        let Some(c) = &f.controls else {
            draw_text("กำลังอ่านค่า…", rect(0.0, top + 60.0, w, 18.0), &font(13.0, 0.0), &white(0.45 * a), NSTextAlignment::Center);
            return;
        };
        let l = ctl_layout(w, top);
        let label_font = font(11.0, unsafe { NSFontWeightMedium });

        for (ctl, r) in l.tiles {
            let (on, icon, label): (bool, String, String) = match ctl {
                Ctl::Wifi => (
                    c.wifi,
                    if c.wifi { "wifi" } else { "wifi.slash" }.into(),
                    match (&c.wifi_ssid, c.wifi, c.wifi_connected) {
                        (_, false, _) => "Wi-Fi ปิด".into(),
                        (Some(name), _, true) => name.clone(),
                        (None, _, true) => "Wi-Fi".into(),
                        _ => "ไม่ได้เชื่อมต่อ".into(),
                    },
                ),
                Ctl::Bluetooth => (
                    c.bluetooth == Some(true),
                    "dot.radiowaves.left.and.right".into(),
                    match (c.bluetooth, &c.bt_device) {
                        (Some(true), Some(name)) => name.clone(),
                        (Some(false), _) => "Bluetooth ปิด".into(),
                        _ => "Bluetooth".into(),
                    },
                ),
                Ctl::Dark => (c.dark, "moon.fill".into(), if c.dark { "โหมดมืด" } else { "โหมดสว่าง" }.into()),
                Ctl::Mirror => (
                    f.mirroring,
                    "rectangle.on.rectangle".into(),
                    if f.mirroring { "กำลังสะท้อนจอ" } else { "สะท้อนหน้าจอ" }.into(),
                ),
                _ => (false, "dot.radiowaves.up.forward".into(), "AirDrop".into()),
            };
            let bg = if on { rgb(CC_BLUE, a) } else { white(0.10 * a) };
            fill_round(r, 14.0, &bg);
            let tint = if ctl == Ctl::AirDrop {
                (CC_BLUE.0 + 0.2, CC_BLUE.1 + 0.15, 1.0, 1.0) // AirDrop blue
            } else {
                (1.0, 1.0, 1.0, if on { 1.0 } else { 0.8 })
            };
            if let Some(i) = self.symbol(&icon, 17.0, tint) {
                draw_centered(&i, rect(r.origin.x, r.origin.y + 6.0, r.size.width, 26.0), a, 1.0);
            }
            draw_text(
                &label,
                rect(r.origin.x + 4.0, r.origin.y + 36.0, r.size.width - 8.0, 15.0),
                &label_font,
                &white(if on { 1.0 } else { 0.7 } * a),
                NSTextAlignment::Center,
            );
        }

        // sliders
        let vol_icon = if c.muted || c.volume == 0.0 {
            "speaker.slash.fill"
        } else if c.volume < 0.34 {
            "speaker.wave.1.fill"
        } else if c.volume < 0.67 {
            "speaker.wave.2.fill"
        } else {
            "speaker.wave.3.fill"
        };
        let rows = [
            (l.vol_icon, l.vol_track, vol_icon, if c.muted { 0.0 } else { c.volume }, true),
            (l.bri_icon, l.bri_track, "sun.max.fill", c.brightness.unwrap_or(0.0), c.brightness.is_some()),
        ];
        let pct_font = NSFont::monospacedDigitSystemFontOfSize_weight(11.0, unsafe { NSFontWeightMedium });
        for (icon_r, track, icon, v, enabled) in rows {
            if let Some(i) = self.symbol(icon, 13.0, (1.0, 1.0, 1.0, 0.85)) {
                draw_centered(&i, icon_r, a, 1.0);
            }
            fill_round(track, 2.5, &white(0.18 * a));
            if enabled {
                let mut done = track;
                done.size.width *= v;
                fill_round(done, 2.5, &white(0.92 * a));
                let knob = NSPoint::new(track.origin.x + track.size.width * v, track.origin.y + 2.5);
                fill_circle(knob, 8.0, &NSColor::colorWithWhite_alpha(0.0, 0.35 * a));
                fill_circle(knob, 7.0, &white(a));
            }
            draw_text(
                &if enabled { format!("{}%", (v * 100.0).round() as i32) } else { "—".into() },
                rect(w - PAD - 40.0, icon_r.origin.y + 4.0, 40.0, 16.0),
                &pct_font,
                &white(0.6 * a),
                NSTextAlignment::Right,
            );
        }
        self.draw_speed_row(f, w, a);
    }

    /// "↓ 2.4 MB/s  ↑ 180 KB/s" live, and the speed-test button / result.
    fn draw_speed_row(&self, f: &Frame, w: f64, a: f64) {
        let (row, btn) = speed_row(w, f.geo.notch_h);
        fill_round(row, 10.0, &white(0.06 * a));
        let num = NSFont::monospacedDigitSystemFontOfSize_weight(12.0, unsafe { NSFontWeightSemibold });
        let small = font(10.5, unsafe { NSFontWeightMedium });
        let cy = row.origin.y + (row.size.height - 15.0) / 2.0;
        let green = (0.35, 0.85, 0.5);
        let blue = (CC_BLUE.0 + 0.3, CC_BLUE.1 + 0.2, 1.0);
        // live
        let mut x = row.origin.x + 10.0;
        draw_text("กำลังใช้", rect(x, cy + 1.0, 50.0, 14.0), &small, &white(0.45 * a), NSTextAlignment::Left);
        x += 50.0;
        let (d, u) = f.sys.map(|s| (s.net_down, s.net_up)).unwrap_or((0.0, 0.0));
        for (icon, v, col) in [("arrow.down", d, green), ("arrow.up", u, blue)] {
            if let Some(i) = self.symbol(icon, 10.0, (col.0, col.1, col.2, 1.0)) {
                draw_centered(&i, rect(x, row.origin.y, 12.0, row.size.height), a, 1.0);
            }
            draw_text(&netspeed::rate(v), rect(x + 14.0, cy, 80.0, 15.0), &num, &white(0.9 * a), NSTextAlignment::Left);
            x += 94.0;
        }
        // test button
        let running = f.speed_since.map(|t| t.elapsed().as_secs());
        let btn_bg = if running.is_some() { white(0.08 * a) } else { rgb(CC_BLUE, a) };
        fill_round(btn, btn.size.height / 2.0, &btn_bg);
        let label = match running {
            Some(s) => format!("กำลังวัด… {s} วิ"),
            None if f.speed.is_some() => "วัดอีกครั้ง".into(),
            None => "ทดสอบความเร็ว".into(),
        };
        draw_text(&label, rect(btn.origin.x, btn.origin.y + 5.0, btn.size.width, 15.0), &font(11.5, unsafe { NSFontWeightSemibold }), &white(if running.is_some() { 0.6 } else { 1.0 } * a), NSTextAlignment::Center);
        // last result, between the live numbers and the button
        let rx = x + 8.0;
        let rw = btn.origin.x - 10.0 - rx;
        match &f.speed {
            Some(Ok(r)) if rw > 60.0 => {
                let mut parts = vec![(format!("↓ {}", netspeed::mbps(r.down)), green), (format!("↑ {}", netspeed::mbps(r.up)), blue)];
                if let Some(p) = r.ping {
                    parts.push((format!("ping {p:.0} ms"), (0.75, 0.75, 0.75)));
                }
                // right-aligned against the button; ping goes first if it won't fit
                let fit = |parts: &[(String, (f64, f64, f64))]| {
                    parts.iter().map(|(t, _)| text_width(t, &num)).sum::<f64>() + 12.0 * (parts.len() as f64 - 1.0)
                };
                while parts.len() > 2 && fit(&parts) > btn.origin.x - 12.0 - (rx + 44.0) {
                    parts.pop();
                }
                let widths: Vec<f64> = parts.iter().map(|(t, _)| text_width(t, &num)).collect();
                let total = fit(&parts);
                let mut px = (btn.origin.x - 12.0 - total).max(rx + 44.0);
                draw_text("เร็วสุด", rect(px - 44.0, cy + 1.0, 40.0, 14.0), &small, &white(0.45 * a), NSTextAlignment::Left);
                for ((t, col), tw) in parts.iter().zip(widths) {
                    draw_text(t, rect(px, cy, tw + 2.0, 15.0), &num, &rgb(*col, a), NSTextAlignment::Left);
                    px += tw + 12.0;
                }
            }
            Some(Err(e)) if rw > 60.0 => {
                draw_text(e, rect(rx, cy + 1.0, rw, 14.0), &small, &rgb(LOW_RED, a), NSTextAlignment::Right);
            }
            _ => {}
        }
    }

    /// Spinner (busy), raised hand (needs you) or green check (done).
    fn draw_claude_indicator(&self, c: &status::Session, frame: usize, r: NSRect, size: f64, a: f64) {
        match c.activity {
            status::Activity::Thinking | status::Activity::Tool(_) => {
                let font = NSFont::systemFontOfSize_weight(size, unsafe { NSFontWeightBold });
                let h = size + 4.0;
                draw_text(
                    SPINNER[frame % SPINNER.len()],
                    rect(r.origin.x, r.origin.y + (r.size.height - h) / 2.0, r.size.width, h),
                    &font,
                    &rgb(CLAUDE_ORANGE, a),
                    NSTextAlignment::Center,
                );
            }
            status::Activity::Waiting => {
                let o = CLAUDE_ORANGE;
                if let Some(i) = self.symbol("hand.raised.fill", size - 3.0, (o.0, o.1, o.2, 1.0)) {
                    draw_centered(&i, r, a, 1.0);
                }
            }
            status::Activity::Done => {
                if let Some(i) = self.symbol("checkmark.circle.fill", size - 3.0, (0.3, 0.85, 0.45, 1.0)) {
                    draw_centered(&i, r, a, 1.0);
                }
            }
        }
    }

    /// "􀧓 12%  􀫦 68%  🌡 47°  ⚡ 8.4W" right-aligned so it ends at `right`.
    fn draw_sysbar(&self, x: &sysinfo::Stats, right: f64, nh: f64, a: f64) {
        let mem = if x.mem_total > 0 { x.mem_used as f64 / x.mem_total as f64 } else { 0.0 };
        let warn = |v: f64, hi: f64, crit: f64| {
            if v >= crit {
                (1.0, 0.4, 0.35)
            } else if v >= hi {
                (1.0, 0.7, 0.3)
            } else {
                (1.0, 1.0, 1.0)
            }
        };
        let mut items: Vec<(&str, String, (f64, f64, f64))> = vec![
            ("cpu", format!("{:.0}%", x.cpu * 100.0), warn(x.cpu, 0.7, 0.9)),
            ("memorychip", format!("{:.0}%", mem * 100.0), warn(mem, 0.8, 0.92)),
        ];
        if let Some(t) = x.temp {
            items.push(("thermometer.medium", format!("{t:.0}°"), warn(t, 70.0, 85.0)));
        }
        if let Some(pw) = x.power_w {
            let txt = if pw < 10.0 { format!("{pw:.1}W") } else { format!("{pw:.0}W") };
            items.push(("bolt.fill", txt, warn(pw, 30.0, 60.0)));
        }
        let text_font = NSFont::monospacedDigitSystemFontOfSize_weight(11.0, unsafe { NSFontWeightSemibold });
        let item_w = |s: &str| 13.5 + s.chars().count() as f64 * 6.4;
        let gap = 6.5;
        let total: f64 = items.iter().map(|(_, s, _)| item_w(s)).sum::<f64>() + gap * (items.len() as f64 - 1.0);
        let mut cx = right - total;
        for (icon, txt, col) in &items {
            if let Some(i) = self.symbol(icon, 10.0, (col.0, col.1, col.2, 0.7)) {
                draw_centered(&i, rect(cx, 0.0, 11.0, nh), a, 1.0);
            }
            draw_text(txt, rect(cx + 12.5, (nh - 14.0) / 2.0, item_w(txt), 14.0), &text_font, &rgb(*col, 0.9 * a), NSTextAlignment::Left);
            cx += item_w(txt) + gap;
        }
    }

    /// The page menu: small pills in the strip left of the hardware notch.
    fn draw_tabs(&self, f: &Frame, a: f64) {
        for (page, r) in tab_rects(f.geo.notch_h) {
            let selected = f.page == page;
            let hovered = f.hover == Some(Btn::Tab(page));
            let bg = if selected { 0.18 } else if hovered { 0.09 } else { 0.0 };
            if bg > 0.0 {
                fill_round(r, r.size.height / 2.0, &white(bg * a));
            }
            let name = PAGES.iter().find(|(p, ..)| *p == page).map(|(_, n, ..)| *n).unwrap_or("circle");
            let col = match (selected, page) {
                (true, Page::Claude) => (CLAUDE_ORANGE.0, CLAUDE_ORANGE.1, CLAUDE_ORANGE.2, 1.0),
                (true, _) => (1.0, 1.0, 1.0, 1.0),
                (false, _) => (1.0, 1.0, 1.0, 0.45),
            };
            let claude = f.sessions.first().filter(|_| page == Page::Claude);
            match claude {
                Some(c) if c.busy() => {
                    let font = NSFont::systemFontOfSize_weight(14.0, unsafe { NSFontWeightBold });
                    draw_text(
                        SPINNER[f.spin_frame % SPINNER.len()],
                        rect(r.origin.x, r.origin.y + (r.size.height - 18.0) / 2.0, r.size.width, 18.0),
                        &font,
                        &rgb(CLAUDE_ORANGE, a),
                        NSTextAlignment::Center,
                    );
                }
                Some(c) => self.draw_claude_indicator(c, f.spin_frame, r, 13.0, a),
                None => {
                    if let Some(i) = self.symbol(name, 11.5, col) {
                        draw_centered(&i, r, a, 1.0);
                    }
                }
            }
            // new notifications since the history was last opened
            if page == Page::History && f.hist_unseen > 0 && !selected {
                fill_circle(NSPoint::new(r.origin.x + r.size.width - 5.0, r.origin.y + 5.0), 3.5, &rgb(LOW_RED, a));
            }
        }
    }

    /// Claude usage page, like Claude Code's `/usage`: two bars (current
    /// 5-hour window, this week) and a one-line summary of today.
    fn draw_claude(&self, f: &Frame, w: f64, a: f64) {
        let top = f.geo.notch_h;
        let gray = white(0.5 * a);
        let orange = CLAUDE_ORANGE;
        let semibold = unsafe { NSFontWeightSemibold };
        let medium = unsafe { NSFontWeightMedium };
        let x = PAD;
        let bw = w - 2.0 * PAD;
        let now = chrono::Local::now();
        let limits = match &f.limits {
            Some(Ok(l)) => Some(l),
            _ => None,
        };

        let bar_color = |pct: f64| {
            if pct >= 90.0 {
                (1.0, 0.4, 0.35)
            } else if pct >= 75.0 {
                (1.0, 0.7, 0.3)
            } else {
                orange
            }
        };
        // one row: label ............ value · detail, then a bar
        let row = |y: f64, label: &str, pct: Option<f64>, detail: String| {
            draw_text(label, rect(x, y, 200.0, 18.0), &font(13.5, semibold), &white(a), NSTextAlignment::Left);
            let value = match pct {
                Some(p) => format!("{p:.0}%"),
                None => "—".into(),
            };
            let right = if detail.is_empty() { value.clone() } else { format!("{value}  ·  {detail}") };
            draw_text(&right, rect(x + 200.0, y + 1.0, bw - 200.0, 16.0), &font(12.0, medium), &white(0.7 * a), NSTextAlignment::Right);
            let bar = rect(x, y + 24.0, bw, 8.0);
            fill_round(bar, 4.0, &white(0.13 * a));
            if let Some(p) = pct {
                let frac = (p / 100.0).clamp(0.0, 1.0);
                if frac > 0.0 {
                    let mut done = bar;
                    done.size.width = (bw * frac).max(8.0);
                    fill_round(done, 4.0, &rgb(bar_color(p), a));
                }
            }
        };
        let reset_in = |t: chrono::DateTime<chrono::Local>| {
            let m = (t - now).num_minutes().max(0);
            if m >= 24 * 60 {
                const TH_DAYS: [&str; 7] = ["จ.", "อ.", "พ.", "พฤ.", "ศ.", "ส.", "อา."];
                format!("รีเซ็ต {} {}", TH_DAYS[t.weekday().num_days_from_monday() as usize], t.format("%H:%M"))
            } else {
                format!("รีเซ็ตใน {} ชม. {:02} น.", m / 60, m % 60)
            }
        };

        // ---- 5-hour window ----
        let five = limits.and_then(|l| l.five_hour.as_ref());
        let five_reset = five
            .and_then(|l| l.resets_at)
            .or_else(|| f.usage.as_ref().and_then(|u| u.block.as_ref()).map(|b| b.end));
        row(top + 14.0, "รอบ 5 ชม.", five.map(|l| l.pct), five_reset.map(reset_in).unwrap_or_default());

        // ---- this week ----
        let week = limits.and_then(|l| l.week.as_ref());
        row(top + 60.0, "สัปดาห์นี้", week.map(|l| l.pct), week.and_then(|l| l.resets_at).map(reset_in).unwrap_or_default());

        // ---- today, one line ----
        let y = top + 110.0;
        let mut line = String::new();
        if let Some(u) = &f.usage {
            line = format!("วันนี้ {} tokens · {} ข้อความ", claude::format_tokens(u.today.total()), u.today_messages);
            if let Some(m) = &u.top_model {
                line.push_str(&format!(" · {m}"));
            }
        }
        if let Some(Err(e)) = &f.limits {
            // can't show % — say why, briefly
            line = if line.is_empty() { e.clone() } else { format!("{line}    ({e})") };
        }
        fill_circle(NSPoint::new(x + 3.5, y + 8.0), 3.5, &rgb(orange, a));
        draw_text(&line, rect(x + 12.0, y, bw - 12.0, 16.0), &font(11.5, 0.0), &gray, NSTextAlignment::Left);
        // ask capsule
        let pill = ask_pill(w, top);
        fill_round(pill, pill.size.height / 2.0, &white(0.08 * a));
        white(0.12 * a).setStroke();
        let outline = NSBezierPath::bezierPathWithRoundedRect_xRadius_yRadius(pill, pill.size.height / 2.0, pill.size.height / 2.0);
        outline.setLineWidth(1.0);
        outline.stroke();
        if let Some(i) = self.symbol("sparkle", 13.0, (orange.0, orange.1, orange.2, 1.0)) {
            draw_centered(&i, rect(pill.origin.x + 8.0, pill.origin.y, 24.0, pill.size.height), a, 1.0);
        }
        let send = ask_send_rect(w, top);
        fill_circle(center(send), 14.0, &rgb(orange, a));
        if let Some(i) = self.symbol("arrow.up", 12.0, (1.0, 1.0, 1.0, 1.0)) {
            draw_centered(&i, send, a, 1.0);
        }
        if f.ask_open {
            let r = rect(x, top + 186.0, bw, CLAUDE_CHAT_H - 186.0 - 14.0);
            fill_round(r, 14.0, &white(0.05 * a));
            draw_text("esc  เริ่มใหม่", rect(r.origin.x, r.origin.y + 8.0, r.size.width - 14.0, 13.0), &font(10.0, 0.0), &white(0.3 * a), NSTextAlignment::Right);
        }
    }

    /// Big round play/pause button: white disc, accent halo that breathes
    /// while playing, and the glyph morphs (scale + cross-fade) on change.
    fn draw_play_button(&self, f: &Frame, r: NSRect, playing: bool, press: f64, a: f64) {
        let c = center(r);
        let hovered = f.hover == Some(Btn::Play);
        let s = press * if hovered { 1.07 } else { 1.0 };
        let radius = 21.0 * s;

        // subtle, tight glow hugging the disc (was a wide, hazy halo)
        let halo = (if playing { 0.22 } else { 0.0 }) + if hovered { 0.12 } else { 0.0 };
        if halo > 0.0 {
            if let Some(g) = NSGradient::initWithStartingColor_endingColor(
                NSGradient::alloc(),
                &rgb(f.accent, halo * a),
                &rgb(f.accent, 0.0),
            ) {
                g.drawFromCenter_radius_toCenter_radius_options(
                    c,
                    radius - 1.0,
                    c,
                    radius + 6.0,
                    NSGradientDrawingOptions::empty(),
                );
            }
        }

        // disc with a soft top highlight
        fill_circle(c, radius, &white(a));
        if let Some(g) = NSGradient::initWithStartingColor_endingColor(
            NSGradient::alloc(),
            &white(0.0),
            &NSColor::colorWithWhite_alpha(0.0, 0.10 * a),
        ) {
            let disc = NSBezierPath::bezierPathWithOvalInRect(rect(c.x - radius, c.y - radius, 2.0 * radius, 2.0 * radius));
            g.drawInBezierPath_angle(&disc, 90.0);
        }

        // glyph morph
        let glyph = |p: bool| if p { "pause.fill" } else { "play.fill" };
        let draw_glyph = |p: bool, alpha: f64, scale: f64| {
            if let Some(i) = self.symbol(glyph(p), 18.0, (0.0, 0.0, 0.0, 1.0)) {
                let mut gr = r;
                if !p {
                    gr.origin.x += 1.5; // optical centring of ▶
                }
                draw_centered(&i, gr, alpha * a, scale * s);
            }
        };
        match f.glyph_changed {
            Some((old, at)) if at.elapsed().as_secs_f64() < 0.25 => {
                let e = at.elapsed().as_secs_f64() / 0.25;
                let e = 1.0 - (1.0 - e).powi(3); // ease-out
                draw_glyph(old, 1.0 - e, 1.0 - 0.5 * e);
                draw_glyph(playing, e, 0.5 + 0.5 * e);
            }
            _ => draw_glyph(playing, 1.0, 1.0),
        }
    }

    fn draw_expanded(&self, f: &Frame, l: &Layout, w: f64, a: f64) {
        if f.out_open {
            return self.draw_outputs(f, w, a);
        }
        if let (Some(_), false) = (&f.track, f.out_open) {
            match f.mview {
                MView::Queue => self.draw_queue(f, w, a),
                MView::Player => {}
            }
        }
        let Some(tr) = &f.track else {
            // ----- nothing playing -----
            let cy = f.geo.notch_h + MUSIC_BODY_H / 2.0;
            if let Some(i) = self.symbol("music.note", 22.0, (1.0, 1.0, 1.0, 0.35)) {
                draw_centered(&i, rect(0.0, cy - 36.0, w, 30.0), a, 1.0);
            }
            draw_text(
                "ยังไม่มีเพลงเล่นอยู่",
                rect(0.0, cy, w, 20.0),
                &font(14.0, unsafe { NSFontWeightSemibold }),
                &white(0.75 * a),
                NSTextAlignment::Center,
            );
            draw_text(
                "Spotify · Apple Music · YouTube",
                rect(0.0, cy + 21.0, w, 18.0),
                &font(12.0, 0.0),
                &white(0.4 * a),
                NSTextAlignment::Center,
            );
            return;
        };

        // ----- artwork + app badge -----
        match &f.art {
            Some(img) => draw_artwork(img, l.art, 16.0, a),
            None => {
                fill_round(l.art, 16.0, &white(0.08 * a));
                if let Some(i) = self.symbol("music.note", 30.0, (1.0, 1.0, 1.0, 0.5)) {
                    draw_centered(&i, l.art, a, 1.0);
                }
            }
        }
        if let Some(icon) = &f.icon {
            let s = 26.0;
            let c = NSPoint::new(l.art.origin.x + l.art.size.width - 6.0, l.art.origin.y + l.art.size.height - 6.0);
            fill_circle(c, s / 2.0 + 1.5, &NSColor::colorWithWhite_alpha(0.0, a));
            draw_image(icon, rect(c.x - s / 2.0, c.y - s / 2.0, s, s), NSRect::ZERO, a);
        }

        // ----- text -----
        draw_text(
            &tr.title,
            l.title,
            &font(16.0, unsafe { NSFontWeightBold }),
            &white(a),
            NSTextAlignment::Left,
        );
        draw_text(
            if tr.artist.is_empty() { "—" } else { &tr.artist },
            l.artist,
            &font(13.0, unsafe { NSFontWeightMedium }),
            &white(0.55 * a),
            NSTextAlignment::Left,
        );
        draw_eq(l.eq, f.accent, a, tr.playing, f.eq);

        // ----- controls -----
        let press_scale = |b: Btn| match f.pressed {
            Some((p, t)) if p == b => {
                let e = t.elapsed().as_secs_f64() / 0.35;
                if e < 1.0 { 1.0 - 0.18 * (e * PI).sin() } else { 1.0 }
            }
            _ => 1.0,
        };
        for (btn, r, name) in [
            (Btn::Prev, l.prev, "backward.fill"),
            (Btn::Next, l.next, "forward.fill"),
        ] {
            if f.hover == Some(btn) {
                fill_circle(center(r), 20.0 * press_scale(btn), &white(0.12 * a));
            }
            if let Some(i) = self.symbol(name, 19.0, (1.0, 1.0, 1.0, 1.0)) {
                draw_centered(&i, r, a, press_scale(btn));
            }
        }
        self.draw_play_button(f, l.play, tr.playing, press_scale(Btn::Play), a);

        // ----- player volume: 🔈 ━━━━━━──── 🔊 -----
        if let Some(vol) = f.vol_drag.or(tr.volume).filter(|_| tr.full) {
            let lo = if vol <= 0.001 { "speaker.slash.fill" } else { "speaker.fill" };
            if let Some(i) = self.symbol(lo, 11.0, (1.0, 1.0, 1.0, 0.6)) {
                draw_centered(&i, l.vol_icon, a, 1.0);
            }
            if let Some(i) = self.symbol("speaker.wave.3.fill", 11.0, (1.0, 1.0, 1.0, 0.6)) {
                draw_centered(&i, l.vol_max, a, 1.0);
            }
            let active = f.vol_drag.is_some() || f.vol_hover;
            let mut track = l.vol_track;
            if active {
                track.origin.y -= 1.5;
                track.size.height += 3.0;
            }
            let r = track.size.height / 2.0;
            fill_round(track, r, &white(0.2 * a));
            if vol > 0.0 {
                let mut done = track;
                done.size.width = (track.size.width * vol).max(track.size.height);
                fill_round(done, r, &white(if active { 1.0 } else { 0.8 } * a));
            }
            if active {
                let knob = NSPoint::new(track.origin.x + track.size.width * vol, track.origin.y + r);
                fill_circle(knob, 7.5, &NSColor::colorWithWhite_alpha(0.0, 0.3 * a));
                fill_circle(knob, 6.5, &white(a));
            }
        }

        // ----- speaker picker button (blue when not on the Mac's own speakers) -----
        {
            let away = f.outputs.iter().find(|o| o.current).is_some_and(|o| o.kind != audio::Kind::BuiltIn);
            let r = l.out_btn;
            if f.hover == Some(Btn::Output) {
                fill_circle(center(r), 14.0, &white(0.12 * a));
            }
            let tint = if away { (CC_BLUE.0 + 0.25, CC_BLUE.1 + 0.2, 1.0, 1.0) } else { (1.0, 1.0, 1.0, 0.7) };
            if let Some(i) = self.symbol("airplayaudio", 13.0, tint) {
                draw_centered(&i, r, a, 1.0);
            }
            for (b, r, icon, view) in [
                (Btn::Queue, l.queue_btn, "list.bullet", MView::Queue),
            ] {
                let active = f.mview == view;
                if active {
                    fill_circle(center(r), 14.0, &white(0.2 * a));
                } else if f.hover == Some(b) {
                    fill_circle(center(r), 14.0, &white(0.12 * a));
                }
                if let Some(i) = self.symbol(icon, 13.0, (1.0, 1.0, 1.0, if active { 1.0 } else { 0.7 })) {
                    draw_centered(&i, r, a, 1.0);
                }
            }
        }

        // ----- progress / hint -----
        if tr.full && f.dur > 0.0 {
            let frac = f.seek_drag.unwrap_or((f.pos / f.dur).clamp(0.0, 1.0));
            let active = f.seek_drag.is_some() || f.bar_hover;
            let mut bar = l.bar;
            if active {
                bar.origin.y -= 1.5;
                bar.size.height += 3.0;
            }
            let r = bar.size.height / 2.0;
            fill_round(bar, r, &white(0.18 * a));
            let mut done = bar;
            done.size.width = (done.size.width * frac).max(bar.size.height);
            fill_round(done, r, &rgb(visible_accent(f.accent), a));
            if active {
                let knob = NSPoint::new(bar.origin.x + bar.size.width * frac, bar.origin.y + r);
                fill_circle(knob, 7.5, &NSColor::colorWithWhite_alpha(0.0, 0.3 * a));
                fill_circle(knob, 6.5, &white(a));
            }
            let f_pos = frac * f.dur;
            let small = NSFont::monospacedDigitSystemFontOfSize_weight(10.5, unsafe { NSFontWeightMedium });
            let ty = l.bar.origin.y + l.bar.size.height + 6.0;
            let col = white(0.55 * a);
            let hi = if f.seek_drag.is_some() { white(a) } else { col.clone() };
            draw_text(&fmt_time(f_pos), rect(l.bar.origin.x, ty, 60.0, 13.0), &small, &hi, NSTextAlignment::Left);
            draw_text(
                &format!("-{}", fmt_time(f.dur - f_pos)),
                rect(l.bar.origin.x + l.bar.size.width - 60.0, ty, 60.0, 13.0),
                &small,
                &hi,
                NSTextAlignment::Right,
            );
        } else if !tr.full {
            let name = if tr.app == App::Safari { "Safari" } else { "Chrome" };
            fill_round(l.bar, 2.0, &white(0.12 * a));
            draw_text(
                &format!("เปิดอนุญาต JavaScript ใน {name} เพื่อดูเวลาและเลื่อนเพลง"),
                rect(l.bar.origin.x, l.bar.origin.y + 10.0, l.bar.size.width, 14.0),
                &font(10.5, 0.0),
                &white(0.4 * a),
                NSTextAlignment::Center,
            );
        } else {
            fill_round(l.bar, 2.0, &white(0.18 * a)); // live stream: no duration
            draw_text("LIVE", rect(l.bar.origin.x, l.bar.origin.y + 10.0, 60.0, 13.0), &font(10.0, unsafe { NSFontWeightBold }), &rgb((1.0, 0.35, 0.35), a), NSTextAlignment::Left);
        }
    }
}

/// Find the built-in display with a notch (falls back to the main screen).
fn detect_geometry(mtm: MainThreadMarker) -> Geometry {
    let screens = NSScreen::screens(mtm);
    // the first screen is the one with the menu bar
    let menu_bar_screen = screens.firstObject();
    let notched = screens.iter().find(|s| s.safeAreaInsets().top > 0.0);
    let screen = if config::get().display == "main" { menu_bar_screen } else { notched.or(menu_bar_screen) }
        .or_else(|| NSScreen::mainScreen(mtm))
        .expect("no screen");
    let frame = screen.frame();
    let top = screen.safeAreaInsets().top;
    if top > 0.0 {
        let l = screen.auxiliaryTopLeftArea();
        let r = screen.auxiliaryTopRightArea();
        let notch_w = frame.size.width - l.size.width - r.size.width;
        Geometry { screen: frame, notch_w, notch_h: top }
    } else {
        // No notch: draw a fake one in the menu bar.
        let mb = frame.origin.y + frame.size.height
            - (screen.visibleFrame().origin.y + screen.visibleFrame().size.height);
        Geometry { screen: frame, notch_w: 190.0, notch_h: if mb > 0.0 { mb } else { 32.0 } }
    }
}

/// Generated cover art for demo screenshots (soft gradient + rings).
fn demo_artwork() -> Retained<NSImage> {
    let size = 300.0;
    let img = NSImage::initWithSize(NSImage::alloc(), NSSize::new(size, size));
    #[allow(deprecated)]
    img.lockFocus();
    let colors = NSArray::from_retained_slice(&[
        rgb((0.98, 0.42, 0.45), 1.0),
        rgb((0.62, 0.3, 0.85), 1.0),
        rgb((0.18, 0.2, 0.55), 1.0),
    ]);
    if let Some(g) = NSGradient::initWithColors(NSGradient::alloc(), &colors) {
        g.drawInRect_angle(rect(0.0, 0.0, size, size), 45.0);
    }
    for (r, alpha) in [(120.0, 0.18), (85.0, 0.22), (50.0, 0.3)] {
        let p = NSBezierPath::bezierPathWithOvalInRect(rect(size / 2.0 - r, size / 2.0 - r, 2.0 * r, 2.0 * r));
        p.setLineWidth(6.0);
        white(alpha).setStroke();
        p.stroke();
    }
    #[allow(deprecated)]
    img.unlockFocus();
    img
}

/// A made-up "desktop with a window" for the screenshot card demo.
fn demo_screenshot() -> Retained<NSImage> {
    let (w, h) = (420.0, 273.0);
    let img = NSImage::initWithSize(NSImage::alloc(), NSSize::new(w, h));
    #[allow(deprecated)]
    img.lockFocus();
    let colors = NSArray::from_retained_slice(&[rgb((0.2, 0.35, 0.75), 1.0), rgb((0.55, 0.3, 0.7), 1.0), rgb((0.95, 0.55, 0.45), 1.0)]);
    if let Some(g) = NSGradient::initWithColors(NSGradient::alloc(), &colors) {
        g.drawInRect_angle(rect(0.0, 0.0, w, h), 30.0);
    }
    white(0.25).setFill();
    NSBezierPath::fillRect(rect(0.0, h - 12.0, w, 12.0));
    let win = rect(70.0, 40.0, 280.0, 180.0);
    white(0.95).setFill();
    NSBezierPath::bezierPathWithRoundedRect_xRadius_yRadius(win, 10.0, 10.0).fill();
    rgb((0.92, 0.92, 0.94), 1.0).setFill();
    NSBezierPath::fillRect(rect(70.0, 196.0, 280.0, 14.0));
    for (i, c) in [(1.0, 0.37, 0.34), (1.0, 0.74, 0.18), (0.16, 0.79, 0.25)].iter().enumerate() {
        rgb(*c, 1.0).setFill();
        NSBezierPath::bezierPathWithOvalInRect(rect(80.0 + i as f64 * 12.0, 199.0, 8.0, 8.0)).fill();
    }
    rgb((0.8, 0.82, 0.86), 1.0).setFill();
    for (i, lw) in [220.0, 180.0, 240.0, 150.0, 200.0].iter().enumerate() {
        NSBezierPath::bezierPathWithRoundedRect_xRadius_yRadius(rect(90.0, 170.0 - i as f64 * 22.0, *lw, 9.0), 4.0, 4.0).fill();
    }
    #[allow(deprecated)]
    img.unlockFocus();
    img
}

/// `notch --snapshot DIR`: render the collapsed + expanded island with the
/// current track to PNGs (handy for checking the design without a screen grab).
fn snapshot(mtm: MainThreadMarker, dir: &str) {
    // NOTCH_DEMO=1: made-up track, generated artwork and sample numbers —
    // for README screenshots (no copyrighted cover art, no personal data).
    let demo = std::env::var_os("NOTCH_DEMO").is_some();
    let (cmd_tx, _cmd_rx) = mpsc::channel();
    let (msg_tx, msg_rx) = mpsc::channel();
    let track = if demo {
        Some(Track {
            app: App::Spotify,
            playing: true,
            title: "Midnight Drive".into(),
            artist: "The Placeholders".into(),
            id: "demo".into(),
            position: 85.0,
            duration: 214.0,
            artwork_url: None,
            tab: None,
            full: true,
            volume: Some(0.65),
        })
    } else {
        player::current()
    };
    let art = if demo { None } else { track.as_ref().and_then(player::fetch_artwork) };
    msg_tx.send(Msg::Track(track)).unwrap();
    msg_tx.send(Msg::Artwork(art)).unwrap();
    let (usage_tx, usage_rx) = mpsc::channel();
    usage_tx
        .send(if demo {
            let mut u = claude::Usage::default();
            u.today.input = 1_200;
            u.today.output = 310_000;
            u.today.cache_write = 1_400_000;
            u.today.cache_read = 46_000_000;
            u.today_messages = 182;
            u.top_model = Some("Opus 5.5".into());
            u
        } else {
            claude::current()
        })
        .unwrap();
    let (status_tx, status_rx) = mpsc::channel();
    status_tx
        .send(if demo {
            vec![status::Session { project: "notch".into(), activity: status::Activity::Tool("Bash".into()), since: status::unix_now() - 42.0 }]
        } else {
            status::current()
        })
        .unwrap();
    let (sys_tx, sys_rx) = mpsc::channel();
    let mut s = sysinfo::current();
    if demo {
        s.temp = s.temp.or(Some(47.0));
        s.power_w = s.power_w.or(Some(8.4));
    }
    let _ = sys_tx.send(s);
    let (limits_tx, limits_rx) = mpsc::channel();
    let (limits_poke, _poke_rx) = mpsc::channel();
    let (ask_tx, _ask_q_rx) = mpsc::channel();
    let (_ask_a_tx, ask_rx) = mpsc::channel();
    // sample data for the render (no network / keychain access)
    let _ = limits_tx.send(Ok(claude_api::Limits {
        five_hour: Some(claude_api::Limit { pct: 23.0, resets_at: Some(chrono::Local::now() + chrono::TimeDelta::minutes(111)) }),
        week: Some(claude_api::Limit { pct: 42.0, resets_at: Some(chrono::Local::now() + chrono::TimeDelta::days(3)) }),
    }));
    let (privacy_tx, privacy_rx) = mpsc::channel();
    // sample data for the render
    privacy_tx
        .send(privacy::Privacy { camera: true })
        .unwrap();
    let (controls_tx, controls_rx) = mpsc::channel();
    let (action_tx, _action_rx) = mpsc::channel();
    let mut c = controls::read();
    if std::env::var_os("NOTCH_DEMO").is_some() {
        // never put the real network name in published screenshots
        c.wifi = true;
        c.wifi_connected = true;
        c.wifi_ssid = Some("Home 5G".into());
        c.bluetooth = Some(true);
        c.bt_device = Some("AirPods Pro".into());
        c.volume = 0.45;
        c.muted = false;
        c.brightness = Some(0.6);
    }
    controls_tx.send(c).unwrap();
    let (req_tx, _req_rx) = mpsc::channel();
    let (_resp_tx, resp_rx) = mpsc::channel();
    let (wx_tx, _wx_req_rx) = mpsc::channel();
    let (wx_resp_tx, wx_rx) = mpsc::channel();
    // sample data for the render (generic city centre, not your location)
    let _ = wx_resp_tx.send(weather::fetch(13.75, 100.50));
    let view = NotchView::new(
        mtm,
        new_state(detect_geometry(mtm), cmd_tx, msg_rx, usage_rx, status_rx, controls_rx, action_tx, req_tx, resp_rx, wx_tx, wx_rx, privacy_rx, sys_rx, limits_rx, limits_poke, ask_tx, ask_rx),
    );
    view.install_border();
    view.tick();
    if demo {
        let art = demo_artwork();
        let mut st = view.ivars().state.borrow_mut();
        st.accent = accent_from(&art).unwrap_or(DEFAULT_ACCENT);
        st.art_blur = blurred(&art);
        st.art = Some(art);
        st.app_icon = app_icon(App::Spotify).or_else(|| app_icon(App::Music)).map(|i| (App::Spotify, i));
        st.eq_levels = [0.55, 0.95, 0.7, 0.4];
        st.spin_frame = 4; // ✻
        if let Some(x) = st.sys.as_mut() {
            x.cpu = 0.18;
        }
    }
    for (name, expanded, hover, playing, page) in [
        ("collapsed", false, None, false, Page::Music),
        ("expanded-paused", true, None, false, Page::Music),
        ("expanded-playing", true, None, true, Page::Music),
        ("expanded-hover", true, Some(Btn::Play), true, Page::Music),
        ("claude", true, Some(Btn::Tab(Page::Music)), true, Page::Claude),
        ("controls", true, None, true, Page::Controls),
        ("charging", false, None, true, Page::Music),
        ("privacy", false, None, true, Page::Music),
        ("idle", false, None, false, Page::Music),
        ("lowbattery", false, None, true, Page::Music),
        ("volume", false, None, true, Page::Music),
        ("brightness", false, None, true, Page::Music),
        ("drop", true, None, true, Page::Music),
        ("weather", true, None, true, Page::Weather),
        ("camera", true, None, true, Page::Camera),
        ("files", true, None, true, Page::Drives),
        ("history", true, None, true, Page::History),
        ("tab-tip", true, Some(Btn::Tab(Page::Drives)), true, Page::Music),
        ("update", false, None, true, Page::Music),
        ("ask", true, None, true, Page::Claude),
        ("wifi", true, None, true, Page::Controls),
        ("bluetooth", true, None, true, Page::Controls),
        ("mirror", true, None, true, Page::Controls),
        ("speakers", true, None, true, Page::Music),
        ("queue", true, None, true, Page::Music),
        ("timer", true, None, true, Page::Timer),
        ("timer-collapsed", false, None, true, Page::Music),
        ("timerdone", false, None, true, Page::Music),
        ("usb", false, None, true, Page::Music),
        ("usb-t1", false, None, true, Page::Music),
        ("usb-t2", false, None, true, Page::Music),
        ("usb-out", false, None, true, Page::Music),
        ("screenshot", false, None, true, Page::Music),
        ("screenshot-copied", false, None, true, Page::Music),
        ("drives", true, None, true, Page::Drives),
        ("drives-browse", true, None, true, Page::Drives),
        ("clipboard", true, Some(Btn::Tab(Page::Music)), true, Page::Clipboard),
    ] {
        {
            let mut st = view.ivars().state.borrow_mut();
            st.page = page;
            st.page_changed = Instant::now() - std::time::Duration::from_secs(1);
            st.drop_hover = name == "drop";
            st.drop_to_shelf = true;
            if name == "ask" {
                st.ask_q = Some("สรุปการเปลี่ยนแปลงใน Rust 2024 edition ให้หน่อย".into());
                st.ask_answer = Some("Rust 2024 edition มีการเปลี่ยนแปลงหลักๆ ดังนี้:\n\n1. **RPIT lifetime capture** — `impl Trait` ในตำแหน่ง return จะ capture lifetime ทั้งหมดโดยอัตโนมัติ\n2. **`unsafe extern` blocks** — ต้องเขียน `unsafe extern \"C\" { … }`\n3. **`gen` เป็น reserved keyword**\n4. **Never type fallback** เปลี่ยนเป็น `!`\n\nส่วนใหญ่ย้ายได้อัตโนมัติด้วย `cargo fix --edition`".into());
            } else {
                st.ask_q = None;
                st.ask_answer = None;
            }
            st.expanded_at = Instant::now() - std::time::Duration::from_secs(1);
            st.shelf.clear();
            if name == "files" {
                let home = std::path::PathBuf::from(std::env::var("HOME").unwrap_or_default());
                for f in ["สไลด์ประชุม.key", "invoice-1123.pdf", "logo.png"] {
                    let _ = std::fs::write(home.join(f), b"demo");
                }
                st.shelf = ["สไลด์ประชุม.key", "invoice-1123.pdf", "logo.png"].iter().map(|f| home.join(f)).collect();
            }
            if name == "history" {
                let item = |icon, color, title: &str, detail: &str, time: &str, mins: u64, action| HistItem {
                    icon,
                    color,
                    title: title.into(),
                    detail: detail.into(),
                    time: time.into(),
                    at: Instant::now() - std::time::Duration::from_secs(mins * 60),
                    action,
                };
                st.history = vec![
                    item("camera.viewfinder", (0.85, 0.85, 0.9), "แคปหน้าจอ", "ภาพหน้าจอ 2569-11-30 เวลา 10.42.07.png", "10:42", 0, HistAction::Open("/tmp/x.png".into())),
                    item("externaldrive.fill", (0.45, 0.72, 1.0), "เสียบแฟลชไดรฟ์", "Ultra Fit · SanDisk · 61.53 GB", "10:31", 11, HistAction::Files),
                    item("timer", TIMER_ORANGE, "หมดเวลา", "ตั้งไว้ 25 นาที", "10:05", 37, HistAction::None),
                    item("bolt.fill", CHARGE_GREEN, "เริ่มชาร์จ", "แบต 34%", "09:12", 90, HistAction::None),
                    item("keyboard.fill", (0.7, 0.7, 0.7), "ถอดคีย์บอร์ดแล้ว", "MX Keys · Logitech", "08:55", 107, HistAction::None),
                ];
                st.hist_hover = Some(1);
            }
            if name == "update" {
                st.update = Some(updater::Update { version: "0.2.0".into(), zip_url: String::new(), page: String::new() });
            }
            st.hovering = false;
            st.detail = match name {
                "wifi" => Some(Detail::Wifi),
                "bluetooth" => Some(Detail::Bluetooth),
                "mirror" => Some(Detail::Mirror),
                _ => None,
            };
            if name == "wifi" {
                let net = |ssid: &str, rssi, secure, known, current| nets::Net { ssid: ssid.into(), rssi, secure, known, current };
                st.nets = vec![
                    net("Home 5G", -48, true, true, true),
                    net("Office", -62, true, true, false),
                    net("Starbucks Free WiFi", -71, false, false, false),
                    net("TrueMove H", -77, true, false, false),
                    net("AIS SUPER WiFi", -83, true, false, false),
                    net("Neighbor", -88, true, false, false),
                ];
                st.joining = Some("Office".into());
                st.password_for = Some("TrueMove H".into());
            }
            {
                let o = |name: &str, kind, current| audio::Output { device: 0, source: None, name: name.into(), kind, current };
                st.outputs = vec![
                    o("ลำโพง MacBook Air", audio::Kind::BuiltIn, false),
                    o("AirPods Pro", audio::Kind::Bluetooth, false),
                    o("HomePod ห้องนั่งเล่น", audio::Kind::AirPlay, true),
                    o("Marshall Emberton", audio::Kind::Bluetooth, false),
                ];
                st.out_bt = vec![nets::BtDev { name: "JBL Flip 6".into(), addr: "x".into(), connected: false, audio: true }];
                st.out_open = name == "speakers";
                st.out_hover = if name == "speakers" { Some(1) } else { None };
            }
            st.mview = match name {
                "queue" => MView::Queue,
                _ => MView::Player,
            };
            if name == "queue" {
                let it = |k: u32, t: &str, ar: &str, c: bool| player::QItem { key: k.to_string(), title: t.into(), artist: ar.into(), current: c };
                st.queue = Some(Ok(player::Queue {
                    title: "เพลย์ลิสต์ · Night Drive".into(),
                    items: vec![
                        it(1, "City Lights", "The Placeholders", false),
                        it(2, "Midnight Drive", "The Placeholders", true),
                        it(3, "Neon Rain", "Lo-Fi Collective", false),
                        it(4, "Afterglow", "Sample Band", false),
                        it(5, "Slow Motion", "Demo Artist", false),
                        it(6, "Paper Planes", "The Examples", false),
                        it(7, "Late Checkout", "Lo-Fi Collective", false),
                    ],
                }));
                st.queue_scroll = 0.0;
                st.queue_hover = Some(3);
            }
            st.usb_info = match name {
                "usb" | "usb-t1" | "usb-t2" => Some(usb::Info { kind: usb::Kind::FlashDrive, name: "Ultra Fit".into(), detail: "SanDisk · 61.53 GB".into() }),
                "usb-out" => Some(usb::Info { kind: usb::Kind::FlashDrive, name: "DataTraveler 3.0".into(), detail: "Kingston · 61.53 GB".into() }),
                _ => None,
            };
            if let Some(info) = st.usb_info.clone() {
                st.usb_wing = usb_wing(&info, name != "usb-out");
            }
            if name.starts_with("screenshot") {
                st.shot = Some(Shot { path: "ภาพหน้าจอ 2569-11-29 เวลา 21.50.12.png".into(), thumb: demo_screenshot(), dims: (3024, 1964), bytes: 2_843_000 });
                st.shot_hover = Some(ShotBtn::Copy);
                if name == "screenshot-copied" {
                    st.shot_msg = Some(("คัดลอกรูปแล้ว".into(), Instant::now()));
                    st.shot_hover = Some(ShotBtn::Trash);
                }
            }
            if name == "controls" {
                let mut x = st.sys.unwrap_or_else(sysinfo::current);
                x.power_w = x.power_w.or(Some(8.4));
                x.net_down = 2_430_000.0;
                x.net_up = 182_000.0;
                st.sys = Some(x);
                st.speed = Some(Ok(netspeed::TestResult { down: 312_400_000.0, up: 45_200_000.0, ping: Some(18.0) }));
            }
            if name.starts_with("drives") || name == "files" {
                // demo drive: a folder of made-up files under the scratch HOME
                let root = std::path::PathBuf::from(std::env::var("HOME").unwrap_or_default()).join("NotchDemo/USB");
                for d in ["รูปทริปเชียงใหม่", "งานนำเสนอ", "เพลง"] {
                    let _ = std::fs::create_dir_all(root.join(d));
                }
                for (f, n) in [("รายงานประจำปี.pdf", 2_400_000usize), ("budget-2026.xlsx", 86_000), ("demo.mp4", 3_100_000), ("notes.txt", 1_200)] {
                    let _ = std::fs::write(root.join(f), vec![0u8; n]);
                }
                st.drives = vec![
                    drives::Volume { name: "Macintosh HD".into(), path: "/".into(), total: 494_384_795_648, free: 320_775_261_683, ejectable: false, internal: true },
                    drives::Volume { name: "USB".into(), path: root.clone(), total: 61_530_000_000, free: 48_920_000_000, ejectable: true, internal: false },
                ];
                st.drives_at = Some(Instant::now() + std::time::Duration::from_secs(3600));
                st.drive_hover = Some(1);
                if name == "drives-browse" {
                    st.browse = Some(std::rc::Rc::new(Browse { root: root.clone(), root_name: "USB".into(), path: root.clone(), entries: drives::list(&root) }));
                    st.drive_hover = Some(1);
                }
            }
            if name == "mirror" {
                st.airplay = vec!["Apple TV ห้องนั่งเล่น".into(), "Samsung 7 Series (55)".into(), "LG OLED ห้องนอน".into()];
                st.scanning = false;
            }
            if name == "bluetooth" {
                let dev = |n: &str, a: &str, c| nets::BtDev { name: n.into(), addr: a.into(), connected: c, audio: true };
                st.bt_devs = vec![
                    dev("AirPods Pro", "a", true),
                    dev("Magic Keyboard", "b", true),
                    dev("iPad (6)", "c", false),
                    dev("JBL Flip 6", "d", false),
                ];
            }
            st.wings = name != "idle";
            if name == "idle" {
                st.privacy = privacy::Privacy::default();
                st.sessions.clear();
            }
            if name == "weather" {
                st.place = Some("กรุงเทพมหานคร".into());
            }
            st.timer = if name == "timer" || name == "timer-collapsed" {
                // 25-minute pomodoro, 6:18 in
                Some(Timer { total: 1500.0, left: 1500.0, started: Some(Instant::now() - std::time::Duration::from_secs(378)) })
            } else {
                None
            };
            if name == "timer" {
                st.timer_last = 25;
            }
            if name == "clipboard" {
                let ago = |m: u64| Instant::now() - std::time::Duration::from_secs(m * 60);
                st.clip = vec![
                    ("cargo build --release && ./scripts/bundle.sh".into(), ago(0)),
                    ("https://github.com/madsmtm/objc2".into(), ago(3)),
                    ("ประชุมทีมวันพฤหัส 14:00 ห้อง 3B".into(), ago(12)),
                    ("fn main() {\n    println!(\"hello\");\n}".into(), ago(25)),
                    ("Midnight Drive — The Placeholders".into(), ago(48)),
                    ("support@example.com".into(), ago(95)),
                ];
                st.clip_hover = Some(1);
            } else {
                st.clip_hover = None;
            }
            let ago = |ms| Instant::now() - std::time::Duration::from_millis(ms);
            st.banner = match name {
                "charging" => Some((Banner::Charging(87), ago(1500), ago(1500))),
                "lowbattery" => Some((Banner::LowBattery(15), ago(800), ago(800))),
                "volume" => Some((Banner::Volume(0.62, false, -1), ago(800), ago(800))),
                "brightness" => Some((Banner::Brightness(0.35, 1), ago(800), ago(800))),
                "timerdone" => Some((Banner::TimerDone(25), ago(800), ago(800))),
                "usb" => Some((Banner::Usb(true), ago(1500), ago(1500))),
                "usb-t1" => Some((Banner::Usb(true), ago(550), ago(550))),
                "screenshot" | "screenshot-copied" => Some((Banner::Shot, ago(1500), ago(1500))),
                "update" => Some((Banner::Update(0), ago(1500), ago(1500))),
                "usb-t2" => Some((Banner::Usb(true), ago(800), ago(800))),
                "usb-out" => Some((Banner::Usb(false), ago(800), ago(800))),
                _ => None,
            };
            st.expanded = expanded;
            st.hover = hover;
            // no half-finished ▶/⏸ morph in still images
            st.glyph_changed = None;
            st.shown_playing = playing;
            if let Some(t) = st.track.as_mut() {
                if t.full && t.volume.is_none() {
                    t.volume = Some(0.65);
                }
                t.playing = playing;
            }
        }
        let f = view.target_frame();
        view.setFrame(rect(0.0, 0.0, f.size.width, f.size.height));
        view.tick_ask(); // real subviews (text field / answer) for this page
        let b = view.bounds();
        let Some(rep) = view.bitmapImageRepForCachingDisplayInRect(b) else { continue };
        view.cacheDisplayInRect_toBitmapImageRep(b, &rep);
        // the RGB border is a Core Animation layer (not drawn by drawRect):
        // composite it on top so the screenshots show it
        let border = view.ivars().state.borrow().border.clone();
        if let (Some((container, ..)), true) = (border, config::get().rgb_border) {
            if let Some(ctx) = NSGraphicsContext::graphicsContextWithBitmapImageRep(&rep) {
                NSGraphicsContext::saveGraphicsState_class();
                NSGraphicsContext::setCurrentContext(Some(&ctx));
                let cg = ctx.CGContext();
                // the bitmap is y-up; the view (and so the layer geometry) is y-down
                objc2_core_graphics::CGContext::translate_ctm(Some(&cg), 0.0, b.size.height);
                objc2_core_graphics::CGContext::scale_ctm(Some(&cg), 1.0, -1.0);
                container.renderInContext(&cg);
                ctx.flushGraphics();
                NSGraphicsContext::restoreGraphicsState_class();
            }
        }
        let data = unsafe {
            rep.representationUsingType_properties(NSBitmapImageFileType::PNG, &NSDictionary::new())
        };
        if let Some(d) = data {
            let path = format!("{dir}/{name}.png");
            std::fs::write(&path, d.to_vec()).unwrap();
            println!("wrote {path}");
        }
    }
    // the screen-edge glow (its own window) as edge.png, for a look
    {
        let (win, rings) = view.make_edge_window();
        let colors: Vec<_> = (0..=12)
            .map(|i| NSColor::colorWithHue_saturation_brightness_alpha((i % 12) as f64 / 12.0, 0.85, 1.0, 1.0).CGColor())
            .collect();
        let objs: Vec<&AnyObject> = colors.iter().map(|c| unsafe { &*(Retained::as_ptr(c) as *const AnyObject) }).collect();
        let arr = NSArray::from_slice(&objs);
        for (_, _, g) in &rings {
            unsafe { g.setColors(Some(&arr)) };
        }
        if let (Some(cv), Some(rep)) = (
            win.contentView(),
            win.contentView().and_then(|v| v.bitmapImageRepForCachingDisplayInRect(v.bounds())),
        ) {
            if let (Some(ctx), Some(layer)) = (NSGraphicsContext::graphicsContextWithBitmapImageRep(&rep), cv.layer()) {
                NSGraphicsContext::saveGraphicsState_class();
                NSGraphicsContext::setCurrentContext(Some(&ctx));
                NSColor::colorWithWhite_alpha(0.12, 1.0).setFill();
                NSBezierPath::fillRect(cv.bounds());
                layer.renderInContext(&ctx.CGContext());
                ctx.flushGraphics();
                NSGraphicsContext::restoreGraphicsState_class();
                if let Some(d) = unsafe { rep.representationUsingType_properties(NSBitmapImageFileType::PNG, &NSDictionary::new()) } {
                    let path = format!("{dir}/edge.png");
                    std::fs::write(&path, d.to_vec()).unwrap();
                    println!("wrote {path}");
                }
            }
        }
    }
}

fn new_state(
    geo: Geometry,
    cmd_tx: Sender<Cmd>,
    msg_rx: Receiver<Msg>,
    usage_rx: Receiver<claude::Usage>,
    status_rx: Receiver<Vec<status::Session>>,
    controls_rx: Receiver<controls::Controls>,
    action_tx: Sender<controls::Action>,
    req_tx: Sender<nets::Req>,
    resp_rx: Receiver<nets::Resp>,
    wx_tx: Sender<(f64, f64)>,
    wx_rx: Receiver<Result<weather::Weather, String>>,
    privacy_rx: Receiver<privacy::Privacy>,
    sys_rx: Receiver<sysinfo::Stats>,
    limits_rx: Receiver<Result<claude_api::Limits, String>>,
    limits_poke: Sender<()>,
    ask_tx: Sender<ask::Question>,
    ask_rx: Receiver<Result<ask::Answer, String>>,
) -> State {
    State {
        geo,
        page: Page::Music,
        page_changed: Instant::now(),
        usage: None,
        usage_rx,
        sessions: Vec::new(),
        status_rx,
        spin_frame: 0,
        controls: None,
        controls_rx,
        action_tx,
        controls_touched: None,
        dragging: None,
        click_count: 1,
        vol_drag: None,
        vol_target: None,
        vol_hover: false,
        vol_before_mute: 0.6,
        art_blur: None,
        seek_drag: None,
        seek_target: None,
        bar_hover: false,
        detail: None,
        nets: Vec::new(),
        wifi_err: None,
        scanning: false,
        next_scan: None,
        mview: MView::Player,
        queue: None,
        queue_loading: false,
        queue_scroll: 0.0,
        queue_hover: None,
        queue_refetch: None,
        out_open: false,
        outputs: Vec::new(),
        out_hover: None,
        out_bt: Vec::new(),
        out_switch_to: None,
        airplay: Vec::new(),
        airplay_rx: None,
        mirroring: false,
        joining: None,
        join_failed: None,
        password_for: None,
        pw_field: None,
        bt_devs: Vec::new(),
        bt_busy: None,
        list_scroll: 0.0,
        req_tx,
        resp_rx,
        location: None,
        weather: None,
        weather_err: None,
        weather_at: None,
        place: None,
        coords: None,
        locating: false,
        wx_tx,
        wx_rx,
        geocoder: None,
        cam_session: None,
        cam_view: None,
        cam_on: false,
        cam_denied: false,
        cam_asked: false,
        pending_tile: None,
        drop_hover: false,
        wings: false,
        sys: None,
        sys_rx,
        speed: None,
        speed_since: None,
        speed_rx: None,
        ask_tx,
        ask_rx,
        ask_session: None,
        ask_q: None,
        ask_answer: None,
        ask_pending: false,
        ask_field: None,
        ask_view: None,
        ask_copy: None,
        shelf: shelf::load(),
        drop_to_shelf: false,
        shelf_press: None,
        shelf_hover: None,
        shelf_dragging: None,
        limits: None,
        limits_rx,
        limits_poke,
        limits_poked: None,
        tap: None,
        tap_failed_at: None,
        tap_idle_since: None,
        tap_heard: false,
        eq_levels: [0.0; 4],
        eq_peak: [1e-3; 4],
        hovering: false,
        privacy: privacy::Privacy::default(),
        privacy_rx,
        last_active: Instant::now() - std::time::Duration::from_secs(3600),
        banner: None,
        last_volume: audio::output_volume(),
        last_brightness: controls::brightness(),
        hud_poll: 0,
        border: None,
        edge: None,
        border_key: String::new(),
        timer: None,
        timer_last: 25,
        timer_shown: -1,
        timer_done: None,
        usb_info: None,
        usb_wing: USB_WING,
        usb_until: None,
        shot: None,
        shot_rx: mpsc::channel().1,
        shot_press: None,
        shot_hover: None,
        shot_msg: None,
        display: config::get().display,
        update: None,
        update_msg: String::new(),
        update_rx: mpsc::channel().1,
        update_check_rx: None,
        update_job: None,
        history: Vec::new(),
        hist_unseen: 0,
        hist_scroll: 0.0,
        hist_hover: None,
        clip: Vec::new(),
        clip_change: clip::change_count(),
        clip_hover: None,
        clip_copied: None,
        drives: Vec::new(),
        browse: None,
        drive_scroll: 0.0,
        drive_hover: None,
        drives_at: None,
        drive_msg: None,
        ejecting: None,
        eject_rx: None,
        open_drive_next: false,
        low_warned: 100,
        on_ac: power::on_ac(),
        expanded: false,
        track: None,
        track_at: Instant::now(),
        art: None,
        accent: DEFAULT_ACCENT,
        app_icon: None,
        hover: None,
        pressed: None,
        expanded_at: Instant::now(),
        optimistic: None,
        shown_playing: false,
        glyph_changed: None,
        symbols: HashMap::new(),
        started: Instant::now(),
        cmd_tx,
        msg_rx,
        window: None,
    }
}

fn main() {
    // `notch --hook <Event>`: called by Claude Code hooks (see status.rs).
    let args: Vec<String> = std::env::args().collect();
    if let Some(i) = args.iter().position(|a| a == "--make-icon") {
        let _mtm = MainThreadMarker::new().unwrap();
        return make_icon(args.get(i + 1).map(String::as_str).unwrap_or("."));
    }
    if let Some(i) = args.iter().position(|a| a == "--settings-snapshot") {
        let path = args.get(i + 1).map(String::as_str).unwrap_or("settings.png");
        let dark = args.iter().any(|a| a == "dark");
        return settings::snapshot(MainThreadMarker::new().unwrap(), path, dark);
    }
    if let Some(i) = args.iter().position(|a| a == "--hook") {
        status::handle_hook(args.get(i + 1).map(String::as_str).unwrap_or(""));
        return;
    }
    // `notch --check-update [--download]`: what the updater sees
    if std::env::args().any(|a| a == "--check-update") {
        match updater::check() {
            Ok(Some(u)) => {
                println!("เวอร์ชันใหม่ {} (ตอนนี้ {}) → {}", u.version, updater::current(), u.zip_url);
                if std::env::args().any(|a| a == "--download") {
                    match updater::download(&u) {
                        Ok(app) => println!("ดาวน์โหลดและตรวจแล้ว: {}", app.display()),
                        Err(e) => println!("ดาวน์โหลดไม่สำเร็จ: {e}"),
                    }
                }
            }
            Ok(None) => println!("เป็นเวอร์ชันล่าสุดแล้ว ({})", updater::current()),
            Err(e) => println!("ตรวจไม่ได้: {e}"),
        }
        return;
    }
    if std::env::args().any(|a| a == "--usb") {
        let l = usb::list();
        if l.is_empty() {
            println!("(ไม่มีอุปกรณ์ USB เสียบอยู่ — ไม่นับ hub)");
        }
        for i in l {
            println!("{}  ·  {}  ·  {}", i.kind.label(), if i.name.is_empty() { "-" } else { &i.name }, i.detail);
        }
        return;
    }
    if std::env::args().any(|a| a == "--scan") {
        nets::debug_print();
        return;
    }
    // `notch --dump`: print what is currently detected and exit (debugging).
    if std::env::args().any(|a| a == "--dump") {
        println!("{:#?}", player::current());
        println!("{:#?}", claude::current());
        println!("{:#?}", status::current());
        return;
    }

    let mtm = MainThreadMarker::new().unwrap();
    let args: Vec<String> = std::env::args().collect();
    if let Some(i) = args.iter().position(|a| a == "--snapshot") {
        return snapshot(mtm, args.get(i + 1).map(String::as_str).unwrap_or("."));
    }
    let app = NSApplication::sharedApplication(mtm);
    app.setActivationPolicy(NSApplicationActivationPolicy::Accessory);
    settings::install(mtm);

    let (cmd_tx, cmd_rx) = mpsc::channel();
    let (msg_tx, msg_rx) = mpsc::channel();
    std::thread::spawn(move || player::run(msg_tx, cmd_rx));
    let (usage_tx, usage_rx) = mpsc::channel();
    std::thread::spawn(move || claude::run(usage_tx));
    let (status_tx, status_rx) = mpsc::channel();
    std::thread::spawn(move || status::run(status_tx));
    let (privacy_tx, privacy_rx) = mpsc::channel();
    std::thread::spawn(move || privacy::run(privacy_tx));
    let (sys_tx, sys_rx) = mpsc::channel();
    std::thread::spawn(move || sysinfo::run(sys_tx));
    let (limits_tx, limits_rx) = mpsc::channel();
    let (limits_poke, poke_rx) = mpsc::channel();
    std::thread::spawn(move || claude_api::run(limits_tx, poke_rx));
    let (ask_tx, ask_q_rx) = mpsc::channel();
    let (ask_a_tx, ask_rx) = mpsc::channel();
    std::thread::spawn(move || ask::run(ask_q_rx, ask_a_tx));
    let (controls_tx, controls_rx) = mpsc::channel();
    let (action_tx, action_rx) = mpsc::channel();
    std::thread::spawn(move || controls::run_loop(controls_tx, action_rx));
    let (req_tx, req_rx) = mpsc::channel();
    let (resp_tx, resp_rx) = mpsc::channel();
    std::thread::spawn(move || nets::run(req_rx, resp_tx));
    let (wx_tx, wx_req_rx) = mpsc::channel();
    let (wx_resp_tx, wx_rx) = mpsc::channel();
    std::thread::spawn(move || weather::run(wx_req_rx, wx_resp_tx));

    let view = NotchView::new(
        mtm,
        new_state(detect_geometry(mtm), cmd_tx, msg_rx, usage_rx, status_rx, controls_rx, action_tx, req_tx, resp_rx, wx_tx, wx_rx, privacy_rx, sys_rx, limits_rx, limits_poke, ask_tx, ask_rx),
    );

    let panel: Retained<KeyPanel> = unsafe {
        msg_send![
            KeyPanel::alloc(mtm),
            initWithContentRect: view.target_frame(),
            styleMask: NSWindowStyleMask::Borderless | NSWindowStyleMask::NonactivatingPanel,
            backing: NSBackingStoreType::Buffered,
            defer: false
        ]
    };
    let panel: Retained<NSPanel> = Retained::into_super(panel);
    // Location permission → Wi-Fi network names (only works inside Notch.app)
    view.ivars().state.borrow_mut().location = Some(unsafe { CLLocationManager::new() });
    view.install_border();
    unsafe { panel.setReleasedWhenClosed(false) };
    panel.setLevel(26); // above the menu bar (NSMainMenuWindowLevel = 24)
    panel.setCollectionBehavior(
        NSWindowCollectionBehavior::CanJoinAllSpaces
            | NSWindowCollectionBehavior::Stationary
            | NSWindowCollectionBehavior::FullScreenAuxiliary
            | NSWindowCollectionBehavior::IgnoresCycle,
    );
    panel.setOpaque(false);
    panel.setBackgroundColor(Some(&NSColor::clearColor()));
    panel.setHasShadow(false);
    panel.setMovable(false);
    panel.setHidesOnDeactivate(false);
    panel.setAcceptsMouseMovedEvents(true);
    panel.setContentView(Some(&view));
    view.ivars().state.borrow_mut().window = Some(panel.clone());
    if config::get().notch_enabled {
        panel.orderFrontRegardless();
    }

    power::watch();
    usb::watch();
    {
        // displays plugged in / out or rearranged → move the island
        let v = view.clone();
        let block = RcBlock::new(move |_n: NonNull<objc2_foundation::NSNotification>| v.screen_changed());
        let token = unsafe {
            objc2_foundation::NSNotificationCenter::defaultCenter().addObserverForName_object_queue_usingBlock(
                Some(objc2_app_kit::NSApplicationDidChangeScreenParametersNotification),
                None,
                None,
                &block,
            )
        };
        std::mem::forget(token); // for the life of the app
    }
    {
        let (tx, rx) = mpsc::channel();
        view.ivars().state.borrow_mut().shot_rx = rx;
        std::thread::spawn(move || screenshot::run(tx));
        let (tx, rx) = mpsc::channel();
        view.ivars().state.borrow_mut().update_rx = rx;
        std::thread::spawn(move || updater::run(tx));
    }

    // Click anywhere outside the island (in another app, on the desktop, …)
    // → close it. A global monitor only sees events aimed at *other* apps, so
    // clicks on the island itself still go to `mouseDown:`. Mouse monitors
    // don't need any extra permission.
    let v = view.clone();
    let outside_click = RcBlock::new(move |_e: NonNull<NSEvent>| {
        if v.ivars().state.borrow().expanded {
            v.set_expanded(false);
        }
    });
    let _click_monitor = NSEvent::addGlobalMonitorForEventsMatchingMask_handler(
        NSEventMask::LeftMouseDown | NSEventMask::RightMouseDown | NSEventMask::OtherMouseDown,
        &outside_click,
    );

    // Main-thread timer (~30 fps): pull updates from the player thread and
    // drive the little animations.
    let v = view.clone();
    let block = RcBlock::new(move |_t: NonNull<NSTimer>| v.tick());
    let _timer =
        unsafe { NSTimer::scheduledTimerWithTimeInterval_repeats_block(1.0 / 30.0, true, &block) };

    app.run();
}

/// `notch --make-icon DIR`: draw the app icon into DIR/AppIcon.iconset
/// (all sizes), ready for `iconutil -c icns`.
///
///   ┌──────────────────────┐   purple → blue squircle (like the music page)
///   │   ███[▣  ▮▮▮▮]███    │   a black island with artwork + waveform bars
///   │                      │
///   └──────────────────────┘
fn make_icon(dir: &str) {
    let set = format!("{dir}/AppIcon.iconset");
    std::fs::create_dir_all(&set).unwrap();
    for (px, name) in [
        (16, "icon_16x16"), (32, "icon_16x16@2x"), (32, "icon_32x32"), (64, "icon_32x32@2x"),
        (128, "icon_128x128"), (256, "icon_128x128@2x"), (256, "icon_256x256"), (512, "icon_256x256@2x"),
        (512, "icon_512x512"), (1024, "icon_512x512@2x"),
    ] {
        let rep = unsafe {
            NSBitmapImageRep::initWithBitmapDataPlanes_pixelsWide_pixelsHigh_bitsPerSample_samplesPerPixel_hasAlpha_isPlanar_colorSpaceName_bytesPerRow_bitsPerPixel(
                NSBitmapImageRep::alloc(), std::ptr::null_mut(), px, px, 8, 4, true, false,
                NSDeviceRGBColorSpace, px * 4, 32,
            )
        }
        .unwrap();
        let ctx = NSGraphicsContext::graphicsContextWithBitmapImageRep(&rep).unwrap();
        NSGraphicsContext::saveGraphicsState_class();
        NSGraphicsContext::setCurrentContext(Some(&ctx));
        // draw on a 1024 grid (y up), scaled to this size
        let t = NSAffineTransform::transform();
        t.scaleBy(px as f64 / 1024.0);
        t.concat();
        draw_icon();
        ctx.flushGraphics();
        NSGraphicsContext::restoreGraphicsState_class();
        let data = unsafe { rep.representationUsingType_properties(NSBitmapImageFileType::PNG, &NSDictionary::new()) }.unwrap();
        std::fs::write(format!("{set}/{name}.png"), data.to_vec()).unwrap();
    }
    println!("wrote {set}");
}

fn draw_icon() {
    let grad = |a: (f64, f64, f64), b: (f64, f64, f64)| {
        NSGradient::initWithStartingColor_endingColor(NSGradient::alloc(), &rgb(a, 1.0), &rgb(b, 1.0)).unwrap()
    };
    // macOS icon grid: 824×824 body, 100 pt margin, ~185 pt corners
    let body = rect(100.0, 100.0, 824.0, 824.0);
    let shape = NSBezierPath::bezierPathWithRoundedRect_xRadius_yRadius(body, 186.0, 186.0);

    // soft drop shadow
    NSGraphicsContext::saveGraphicsState_class();
    let shadow = objc2_app_kit::NSShadow::new();
    shadow.setShadowColor(Some(&NSColor::colorWithWhite_alpha(0.0, 0.35)));
    shadow.setShadowBlurRadius(28.0);
    shadow.setShadowOffset(NSSize::new(0.0, -12.0));
    shadow.set();
    NSColor::blackColor().setFill();
    shape.fill();
    NSGraphicsContext::restoreGraphicsState_class();

    // background: deep purple → indigo, with a warm glow at the bottom
    NSGraphicsContext::saveGraphicsState_class();
    shape.addClip();
    grad((0.36, 0.16, 0.62), (0.10, 0.10, 0.32)).drawInRect_angle(body, -70.0);
    if let Some(glow) = NSGradient::initWithStartingColor_endingColor(
        NSGradient::alloc(),
        &NSColor::colorWithSRGBRed_green_blue_alpha(1.0, 0.35, 0.55, 0.55),
        &NSColor::colorWithSRGBRed_green_blue_alpha(1.0, 0.35, 0.55, 0.0),
    ) {
        glow.drawFromCenter_radius_toCenter_radius_options(
            NSPoint::new(330.0, 160.0), 0.0, NSPoint::new(330.0, 160.0), 520.0,
            NSGradientDrawingOptions::empty(),
        );
    }
    if let Some(glow) = NSGradient::initWithStartingColor_endingColor(
        NSGradient::alloc(),
        &NSColor::colorWithSRGBRed_green_blue_alpha(0.35, 0.55, 1.0, 0.45),
        &NSColor::colorWithSRGBRed_green_blue_alpha(0.35, 0.55, 1.0, 0.0),
    ) {
        glow.drawFromCenter_radius_toCenter_radius_options(
            NSPoint::new(800.0, 330.0), 0.0, NSPoint::new(800.0, 330.0), 460.0,
            NSGradientDrawingOptions::empty(),
        );
    }
    // the island (black pill hanging from the top edge)
    let island = rect(222.0, 610.0, 580.0, 300.0);
    NSGraphicsContext::saveGraphicsState_class();
    let s2 = objc2_app_kit::NSShadow::new();
    s2.setShadowColor(Some(&NSColor::colorWithWhite_alpha(0.0, 0.6)));
    s2.setShadowBlurRadius(40.0);
    s2.setShadowOffset(NSSize::new(0.0, -14.0));
    s2.set();
    NSColor::blackColor().setFill();
    NSBezierPath::bezierPathWithRoundedRect_xRadius_yRadius(island, 120.0, 120.0).fill();
    NSGraphicsContext::restoreGraphicsState_class();
    // square top so it merges with the screen edge
    NSColor::blackColor().setFill();
    NSBezierPath::fillRect(rect(island.origin.x, 790.0, island.size.width, 134.0));

    // artwork tile on the left of the island
    let art = rect(282.0, 652.0, 150.0, 150.0);
    NSGraphicsContext::saveGraphicsState_class();
    NSBezierPath::bezierPathWithRoundedRect_xRadius_yRadius(art, 34.0, 34.0).addClip();
    grad((1.0, 0.42, 0.40), (0.62, 0.24, 0.95)).drawInRect_angle(art, -50.0);
    NSGraphicsContext::restoreGraphicsState_class();

    // waveform bars on the right, purple → pink
    let heights = [70.0, 128.0, 96.0, 150.0, 84.0];
    let (bw, gap) = (30.0, 22.0);
    let total = heights.len() as f64 * bw + (heights.len() - 1) as f64 * gap;
    let x0 = 742.0 - total;
    let cy = 727.0;
    for (i, h) in heights.iter().enumerate() {
        let k = i as f64 / (heights.len() - 1) as f64;
        let col = (0.78 + 0.22 * k, 0.45 - 0.05 * k, 1.0 - 0.3 * k);
        fill_round(rect(x0 + i as f64 * (bw + gap), cy - h / 2.0, bw, *h), bw / 2.0, &rgb(col, 1.0));
    }

    // subtle top highlight
    if let Some(g) = NSGradient::initWithStartingColor_endingColor(
        NSGradient::alloc(),
        &NSColor::colorWithWhite_alpha(1.0, 0.0),
        &NSColor::colorWithWhite_alpha(1.0, 0.10),
    ) {
        g.drawInRect_angle(rect(100.0, 520.0, 824.0, 404.0), 90.0);
    }
    NSGraphicsContext::restoreGraphicsState_class();
    // hairline edge
    NSColor::colorWithWhite_alpha(1.0, 0.12).setStroke();
    shape.setLineWidth(3.0);
    shape.stroke();
}
