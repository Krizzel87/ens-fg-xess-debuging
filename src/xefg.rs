//! XeSS FG through ensxefg_bridge.dll (mod folder). Without that DLL nothing happens.
//! XeSS FG only exists for Direct3D 12: while it is selected, the bridge gives the game swap-chain
//! images of its own and shows them in the game's window through D3D12 (swapchain.cpp). Any other
//! choice in the graphics menu gives the window back to Vulkan; both ways without a restart.
//! `xess=0` in ens-fg.ini leaves the bridge out.

use std::ffi::{c_char, c_void, CStr, CString};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicUsize, Ordering::Relaxed};
use std::sync::Mutex;
use std::sync::OnceLock;

type Hook = unsafe extern "C" fn(*const c_char, usize) -> usize;
type Init = unsafe extern "C" fn(*const BridgeInit);

/// EnsxInit (ensxefg_bridge.h)
#[repr(C)]
struct BridgeInit {
    size: u32,
    frame_size: u32,
    instance: usize,
    physical: usize,
    device: usize,
    gipa: unsafe extern "system" fn(usize, *const c_char) -> crate::Pfn,
    log: unsafe extern "C" fn(*const c_char),
    acquire_queue: usize,
    frame: unsafe extern "C" fn(usize, u32, u32, *mut Frame) -> i32,
    swapchain: unsafe extern "C" fn(u32, u32, u32, u32, *const u64, u32),
    wanted: unsafe extern "C" fn() -> i32,
    release: unsafe extern "C" fn(usize, u64, *const c_void),
    leave: unsafe extern "C" fn() -> i32,
}

/// EnsxFrame (ensxefg_bridge.h)
#[repr(C)]
struct Frame {
    depth: u64,
    motion: u64,
    depth_format: u32,
    motion_format: u32,
    depth_layout: u32,
    motion_layout: u32,
    depth_size: [u32; 2],
    motion_size: [u32; 2],
    render_size: [u32; 2],
    jitter: [f32; 2],
    motion_scale: [f32; 2],
    reset: u32,
    view: [f32; 16],
    proj: [f32; 16],
    hudless: u64,
    hudless_format: u32,
    hudless_layout: u32,
    interpolated: u32,
}

/// ensx_state of the bridge (0 until it is loaded): 0 = Vulkan shows the picture, 2 = the bridge
/// does, -1 = Vulkan does and XeSS FG is not possible.
static STATE_FN: AtomicUsize = AtomicUsize::new(0);

fn state() -> i32 {
    match STATE_FN.load(Relaxed) {
        0 => 0,
        // SAFETY: ensx_state of ensxefg_bridge.h; it only reads an atomic.
        f => unsafe { std::mem::transmute::<usize, unsafe extern "C" fn() -> i32>(f)() },
    }
}

static MAX_FN: AtomicUsize = AtomicUsize::new(0);
static LIMIT_FN: AtomicUsize = AtomicUsize::new(0);

/// Frame limit in frames shown per second (0 = off); the bridge applies it when it changes.
fn set_limit(fps: u32) {
    let f = LIMIT_FN.load(Relaxed);
    if f != 0 {
        // SAFETY: ensx_set_limit of ensxefg_bridge.h; it only stores an atomic.
        unsafe { std::mem::transmute::<usize, unsafe extern "C" fn(u32)>(f)(fps) }
    }
}

/// Most generated frames per rendered frame the GPU can do (at least 1).
pub fn max_interpolated() -> u32 {
    match MAX_FN.load(Relaxed) {
        0 => 1,
        // SAFETY: ensx_max_interpolated of ensxefg_bridge.h; it only reads an atomic.
        f => unsafe { std::mem::transmute::<usize, unsafe extern "C" fn() -> i32>(f)() }.clamp(1, 5) as u32,
    }
}

static SHOWN_FN: AtomicUsize = AtomicUsize::new(0);

/// Images the last present put on the screen (1 = no generated one).
fn last_shown() -> u32 {
    match SHOWN_FN.load(Relaxed) {
        0 => 1,
        // SAFETY: ensx_last_shown of ensxefg_bridge.h; it only reads an atomic.
        f => unsafe { std::mem::transmute::<usize, unsafe extern "C" fn() -> i32>(f)() }.clamp(0, 6) as u32,
    }
}

static OFFER_FN: AtomicUsize = AtomicUsize::new(0);
static UNLOCKER_FN: AtomicUsize = AtomicUsize::new(0);
pub const UNLOCKER_REFUSED: i32 = -1;
pub const UNLOCKER_NONE: i32 = 0;
/// waits for the next XeSS FG swap-chain
pub const UNLOCKER_OFFERED: i32 = 1;
pub const UNLOCKER_IN_USE: i32 = 2;

/// Hand MFG-Unlocker (loaded and ready) to the bridge, which starts it with its next swap-chain.
/// 0 takes it back, if it has not been started yet.
pub fn offer_unlocker(module: usize) {
    let f = OFFER_FN.load(Relaxed);
    if f != 0 {
        // SAFETY: ensx_offer_unlocker of ensxefg_bridge.h; the module stays loaded for good.
        unsafe { std::mem::transmute::<usize, unsafe extern "C" fn(usize)>(f)(module) }
    }
}
pub fn unlocker_state() -> i32 {
    match UNLOCKER_FN.load(Relaxed) {
        0 => 0,
        // SAFETY: ensx_unlocker_state of ensxefg_bridge.h; it only reads an atomic.
        f => unsafe { std::mem::transmute::<usize, unsafe extern "C" fn() -> i32>(f)() },
    }
}
/// XeSS FG does not work (any more) in this session.
pub fn failed() -> bool {
    state() < 0
}

/// The bridge shows the picture.
pub fn owns_output() -> bool {
    state() > 0
}

/// The bridge numbers its swap-chains itself from here (nextHandle in swapchain.cpp). A driver's
/// handles are small numbers or user-space addresses (below 2^47), so they never look like this.
const HANDLE_TAG: u64 = 0xE5F0;

/// A swap-chain of the bridge, alive or not: the driver does not know it. Passing it on (the
/// game's own Reflex, VK_NV_low_latency2) would make the driver follow a made-up handle.
pub fn owns(sc: u64) -> bool {
    sc >> 48 == HANDLE_TAG
}

/// The bridge knows the game's device.
static READY: AtomicBool = AtomicBool::new(false);
/// Does XeSS FG start on this graphics card? See `want_probe`.
static PROBE: AtomicU32 = AtomicU32::new(NOT_ASKED);
const NOT_ASKED: u32 = 0;
const RUNNING: u32 = 1;
const YES: u32 = 2;
const NO: u32 = 3;

/// XeSS FG can be selected.
pub fn available() -> bool {
    READY.load(Relaxed)
        && state() >= 0
        && match PROBE.load(Relaxed) {
            YES => true,
            // still selected from the last session: tried right away, without asking first
            NOT_ASKED => crate::fg::requested_backend() == crate::fg::XESS,
            _ => false,
        }
}

/// It could be selected, but nobody has asked yet whether it works here.
pub fn untried() -> bool {
    READY.load(Relaxed) && state() >= 0 && PROBE.load(Relaxed) == NOT_ASKED
}

/// The graphics menu is open: find out once whether to offer XeSS FG. It starts D3D12 and Intel's
/// DLLs for a moment, on a thread of its own; whoever never opens that menu never gets that far.
pub fn want_probe() {
    if READY.load(Relaxed) && state() == 0 && !available() && PROBE.compare_exchange(NOT_ASKED, RUNNING, Relaxed, Relaxed).is_ok() {
        let ok = std::thread::Builder::new().name("ens-xefg-probe".into()).spawn(|| {
            let ok = std::panic::catch_unwind(probe).unwrap_or(false);
            PROBE.store(if ok { YES } else { NO }, Relaxed);
        });
        if ok.is_err() {
            PROBE.store(NO, Relaxed);
        }
    }
}

// ---------------------------------------------- layouts of the depth / motion-vector images
/// The game alternates between several depth images, so each one seen is followed by itself.
static TRACKED: [AtomicU64; 8] = [const { AtomicU64::new(0) }; 8];
static LAYOUTS: [AtomicU32; 8] = [const { AtomicU32::new(u32::MAX) }; 8];
static TRACK_NEXT: AtomicUsize = AtomicUsize::new(0);
static TRACKING: AtomicBool = AtomicBool::new(false);

pub fn tracking() -> bool {
    TRACKING.load(Relaxed)
}

pub fn note_layout(img: u64, layout: u32) {
    if img == 0 || !tracking() {
        return;
    }
    for (t, l) in TRACKED.iter().zip(&LAYOUTS) {
        if t.load(Relaxed) == img {
            l.store(layout, Relaxed);
        }
    }
}

/// The game destroyed `img`: its handle may come back as another image, whose layout is unknown.
pub fn forget_image(img: u64) {
    for (t, l) in TRACKED.iter().zip(&LAYOUTS) {
        if img != 0 && t.compare_exchange(img, 0, Relaxed, Relaxed).is_ok() {
            l.store(u32::MAX, Relaxed);
        }
    }
}

/// Layout the game's last barrier left `img` in (SHADER_READ_ONLY if none was seen); None the
/// first time an image shows up, so its barriers can be watched for a frame.
fn layout_of(img: u64) -> Option<u32> {
    for (t, l) in TRACKED.iter().zip(&LAYOUTS) {
        if t.load(Relaxed) == img {
            return Some(match l.load(Relaxed) {
                u32::MAX => 5,
                v => v,
            });
        }
    }
    let i = TRACK_NEXT.fetch_add(1, Relaxed) % TRACKED.len();
    LAYOUTS[i].store(u32::MAX, Relaxed);
    TRACKED[i].store(img, Relaxed);
    TRACKING.store(true, Relaxed);
    None
}

// ---------------------------------------------- per frame
struct History {
    anchor: [i64; 3],
    cam: crate::fg::Cam,
    render: [u32; 2],
}
static HISTORY: Mutex<Option<History>> = Mutex::new(None);

/// Why a frame has no depth / motion data, counted and logged (main menu, loading screens).
const WHY: [&str; 5] = ["no upscaler inputs", "no camera", "depth image not tracked", "motion-vector image not tracked", "waiting for the image layouts"];
static MISSED: [AtomicU32; 5] = [const { AtomicU32::new(0) }; 5];

fn missed(why: usize) -> Option<()> {
    let n = MISSED[why].fetch_add(1, Relaxed) + 1;
    if n == 1 || n % 1800 == 0 {
        crate::log(&format!("XeFG: no depth / motion data: {} (#{n})", WHY[why]));
    }
    None
}

fn frame_data(out: &mut Frame) -> Option<()> {
    let Some(inp) = crate::fg::xefg_take_inputs() else {
        // no input with a camera
        missed(0)?;
        return None;
    };
    let Some(cam) = inp.cam else {
        missed(1)?;
        return None;
    };
    let Some((depth_format, dw, dh, du)) = crate::fg::xefg_image(inp.depth.img) else {
        missed(2)?;
        return None;
    };
    let Some((motion_format, mw, mh, mu)) = crate::fg::xefg_image(inp.mv.img) else {
        missed(3)?;
        return None;
    };
    static USAGE: AtomicBool = AtomicBool::new(false);
    if (du & mu & 1) == 0 && !USAGE.swap(true, Relaxed) {
        crate::log(&format!("XeFG: depth / motion vectors without TRANSFER_SRC (usage {du:#x} / {mu:#x})"));
    }
    let (depth_layout, motion_layout) = (layout_of(inp.depth.img), layout_of(inp.mv.img));
    let (Some(depth_layout), Some(motion_layout)) = (depth_layout, motion_layout) else {
        missed(4)?;
        return None;
    };
    let render = [inp.rw.min(dw).min(mw), inp.rh.min(dh).min(mh)];

    let mut history = HISTORY.lock().ok()?;
    let mut reset = inp.reset;
    let mut anchor = cam.pos;
    if let Some(h) = history.as_ref() {
        // the anchor keeps the view matrix small; a new one 2 km away counts as a cut
        let far = (0..3).any(|i| (cam.pos[i].wrapping_sub(h.anchor[i]) >> 32).unsigned_abs() > 2000);
        reset |= far || h.render != render || crate::fg::camera::is_cut(&h.cam, &cam);
        if !far {
            anchor = h.anchor;
        }
    } else {
        reset = true;
    }
    *history = Some(History { anchor, cam, render });

    let (view, proj) = crate::fg::xefg_matrices(&cam, &anchor);
    *out = Frame {
        depth: inp.depth.img,
        motion: inp.mv.img,
        depth_format,
        motion_format,
        depth_layout,
        motion_layout,
        depth_size: [dw, dh],
        motion_size: [mw, mh],
        render_size: render,
        jitter: inp.jitter,
        // the game stores UV offsets, current -> previous
        motion_scale: [inp.rw as f32, inp.rh as f32],
        reset: reset as u32,
        view,
        proj,
        hudless: 0,
        hudless_format: 0,
        hudless_layout: 0,
        interpolated: crate::fg::xess_mult() - 1,
    };
    if let Some((image, format, layout)) = crate::fg::xefg_hudless() {
        (out.hudless, out.hudless_format, out.hudless_layout) = (image, format, layout);
    }
    Some(())
}

/// The limit for XeLL in frames shown per second (0 = none): the menu row's, else the game's, which
/// means rendered frames. XeLL takes 20 to 1000.
fn shown_limit(row: u32, game: u32, images: u32) -> u32 {
    match (row, game * images) {
        (0, g) if (20..=1000).contains(&g) => g,
        (0, _) => 0,
        (r, _) => r,
    }
}
#[test]
fn limits() {
    assert_eq!((shown_limit(120, 60, 4), shown_limit(0, 60, 4), shown_limit(0, 0, 4), shown_limit(0, 400, 4), shown_limit(0, 30, 1)), (120, 240, 0, 0, 30));
}

/// Called by the bridge at present, on the game's present thread.
unsafe extern "C" fn frame(queue: usize, swap_w: u32, swap_h: u32, out: *mut Frame) -> i32 {
    /// the frame before had depth / motion data
    static FILLED: AtomicBool = AtomicBool::new(false);
    std::panic::catch_unwind(|| {
        crate::fg::fsr::note_present_queue(queue); // for a switch to FSR FG
        crate::fg::xefg_set_swap_size(swap_w, swap_h);
        crate::fg::xefg_begin_frame();
        let on = crate::fg::effective_backend() == crate::fg::XESS;
        // the menu row belongs to XeSS FG; without it the game's own limit counts, as elsewhere
        let images = if on && FILLED.load(Relaxed) { crate::fg::xess_mult() } else { 1 };
        set_limit(shown_limit(if on { crate::fg::xess_limit() } else { 0 }, crate::fg::reflex::game_limit(), images));
        let filled = if on {
            // SAFETY: the bridge passes a writable EnsxFrame.
            let filled = unsafe { out.as_mut() }.is_some_and(|out| frame_data(out).is_some());
            if filled {
                crate::xess_unlock::check(crate::fg::xess_mult(), last_shown());
            }
            filled
        } else {
            // off in the menu: drop the queued inputs, start fresh when it is switched on
            let _ = crate::fg::xefg_take_inputs();
            if let Ok(mut h) = HISTORY.lock() {
                *h = None;
            }
            false
        };
        // counts the frame for the HUD-less image (after it was read above)
        crate::fg::xefg_end_frame(last_shown());
        FILLED.store(filled, Relaxed);
        filled as i32
    })
    .unwrap_or(0)
}

unsafe extern "C" fn swapchain(w: u32, h: u32, format: u32, colour_space: u32, images: *const u64, count: u32) {
    let _ = std::panic::catch_unwind(|| {
        if images.is_null() {
            return;
        }
        // SAFETY: the bridge passes `count` image handles, valid during the call.
        let images = unsafe { std::slice::from_raw_parts(images, count as usize) };
        crate::fg::xefg_swapchain(w, h, format, colour_space, images);
        PROBE.store(YES, Relaxed);
        if let Ok(mut history) = HISTORY.lock() {
            *history = None;
        }
    });
}

unsafe extern "C" fn wanted() -> i32 {
    std::panic::catch_unwind(crate::fg::xefg_wanted).unwrap_or(0)
}

unsafe extern "C" fn release(dev: usize, old: u64, alloc: *const c_void) {
    let _ = std::panic::catch_unwind(|| crate::fg::xefg_release_window(dev, old, alloc));
}

unsafe extern "C" fn leave() -> i32 {
    std::panic::catch_unwind(crate::fg::xefg_leave).unwrap_or(false) as i32
}

/// ensxefg_bridge.dll is there and allowed.
pub fn installed() -> bool {
    crate::fg::xess_allowed() && crate::dirs().1.join("ensxefg_bridge.dll").is_file()
}

/// The bridge's two entry points, if it is installed.
fn present_fns() -> Option<(Hook, Init)> {
    static FNS: OnceLock<Option<(Hook, Init)>> = OnceLock::new();
    *FNS.get_or_init(|| {
        if !installed() {
            crate::log("XeFG: not offered (xess=0 in ens-fg.ini, or ensxefg_bridge.dll is missing)");
            return None;
        }
        let dll = crate::dirs().1.join("ensxefg_bridge.dll");
        // SAFETY: NUL-terminated path.
        let m = unsafe { crate::LoadLibraryW(crate::wide(&dll).as_ptr()) };
        if m.is_null() {
            crate::log("XeFG: ensxefg_bridge.dll does not load");
            return None;
        }
        let names = [c"ensx_hook", c"ensx_present_init", c"ensx_state", c"ensx_max_interpolated", c"ensx_last_shown", c"ensx_set_limit", c"ensx_probe", c"ensx_offer_unlocker", c"ensx_unlocker_state"];
        // SAFETY: valid module, NUL-terminated names.
        let f = names.map(|n| unsafe { crate::GetProcAddress(m, n.as_ptr() as *const u8) } as usize);
        if let Some(i) = f.iter().position(|f| *f == 0) {
            crate::log(&format!("XeFG: {:?} is missing in ensxefg_bridge.dll (take it and vulkan-1.dll from the same build)", names[i]));
            return None;
        }
        for (slot, f) in [&STATE_FN, &MAX_FN, &SHOWN_FN, &LIMIT_FN, &PROBE_FN, &OFFER_FN, &UNLOCKER_FN].into_iter().zip(&f[2..]) {
            slot.store(*f, Relaxed);
        }
        // SAFETY: signatures of ensxefg_bridge.h.
        Some(unsafe { (std::mem::transmute::<usize, Hook>(f[0]), std::mem::transmute::<usize, Init>(f[1])) })
    })
}

/// What the game gets for the Vulkan function `name`: the bridge's replacement for the window
/// and swap-chain functions (it calls `next` for anything that is not its own), else `next`.
pub fn hook(name: &str, next: crate::Pfn) -> crate::Pfn {
    if next == 0 {
        return next;
    }
    let Some((hook, _)) = present_fns() else { return next };
    let Ok(name) = CString::new(name) else { return next };
    // SAFETY: NUL-terminated name; `next` is the function the game would have got.
    unsafe { hook(name.as_ptr(), next) }
}

unsafe extern "C" fn bridge_log(line: *const c_char) {
    if !line.is_null() {
        // SAFETY: NUL-terminated string from the bridge, valid during the call.
        let s = unsafe { CStr::from_ptr(line) }.to_string_lossy();
        crate::log(&format!("XeFG: {s}"));
    }
}

/// After the game's vkCreateDevice succeeded.
pub fn device_created(physical: usize, device: usize) {
    let Some((_, init)) = present_fns() else { return };
    let info = BridgeInit {
        size: std::mem::size_of::<BridgeInit>() as u32,
        frame_size: std::mem::size_of::<Frame>() as u32,
        instance: crate::coexist::instance(),
        physical,
        device,
        gipa: crate::b_gipa,
        log: bridge_log,
        acquire_queue: crate::fg::fsr::acquire_queue(),
        frame,
        swapchain,
        wanted,
        release,
        leave,
    };
    // SAFETY: the struct matches EnsxInit and is copied by the bridge.
    unsafe { init(&info) };
    if state() < 0 {
        crate::log("XeFG: ensxefg_bridge.dll and vulkan-1.dll are not from the same build -> no XeSS FG");
    } else {
        READY.store(true, Relaxed);
        crate::xess_unlock::tick(); // XeSS FG selected since the last session: load it behind the loading screen
    }
}

static PROBE_FN: AtomicUsize = AtomicUsize::new(0);

fn probe() -> bool {
    type Probe = unsafe extern "C" fn(*const u16, *mut u8, i32) -> i32;
    let f = PROBE_FN.load(Relaxed);
    if f == 0 {
        return false;
    }
    let t = std::time::Instant::now();
    let mut out = vec![0u8; 4096];
    // SAFETY: signature of ensx_probe (probe.cpp); both buffers outlive the call.
    let rc = unsafe { std::mem::transmute::<usize, Probe>(f)(crate::wide(&crate::dirs().1).as_ptr(), out.as_mut_ptr(), out.len() as i32) };
    let n = out.iter().position(|&b| b == 0).unwrap_or(out.len());
    for line in String::from_utf8_lossy(&out[..n]).lines() {
        crate::log(&format!("XeFG: {line}"));
    }
    crate::log(&format!("XeFG: {} on this graphics card ({} ms)", if rc == 0 { "available" } else { "not available" }, t.elapsed().as_millis()));
    rc == 0
}
