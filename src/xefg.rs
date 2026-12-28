//! XeSS FG through ensxefg_bridge.dll (mod folder). Without that DLL nothing happens.
//! Step 1: report whether D3D12, XeFG and XeLL start. Step 2 (ens-fg.ini: xefg_present=1):
//! the game's frames reach its window through D3D12. Step 3: XeSS frame generation on that
//! output, switched in the graphics menu (xefg_fg=0 removes it, 2x to 4x in the menu).

use std::ffi::{c_char, c_void, CStr, CString};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicUsize, Ordering::Relaxed};
use std::sync::Mutex;
use std::sync::{Once, OnceLock};

type Hook = unsafe extern "C" fn(*const c_char, usize) -> usize;
type Init = unsafe extern "C" fn(*const BridgeInit);

/// EnsxInit (ensxefg_bridge.h)
#[repr(C)]
struct BridgeInit {
    instance: usize,
    physical: usize,
    device: usize,
    gipa: unsafe extern "system" fn(usize, *const c_char) -> crate::Pfn,
    log: unsafe extern "C" fn(*const c_char),
    acquire_queue: usize,
    frame: unsafe extern "C" fn(u32, u32, *mut Frame) -> i32,
    interpolated: u32,
    swapchain: unsafe extern "C" fn(u32, u32, u32, u32, *const u64, u32),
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

/// ensx_state of the bridge (0 until it is loaded).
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

/// The bridge can change the XeLL frame limit while the game runs.
pub fn has_limit() -> bool {
    LIMIT_FN.load(Relaxed) != 0
}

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
        f => unsafe { std::mem::transmute::<usize, unsafe extern "C" fn() -> i32>(f)() }.clamp(1, 3) as u32,
    }
}

static SHOWN_FN: AtomicUsize = AtomicUsize::new(0);

/// Images the last present put on the screen (1 = no generated one).
fn last_shown() -> u32 {
    match SHOWN_FN.load(Relaxed) {
        0 => 1,
        // SAFETY: ensx_last_shown of ensxefg_bridge.h; it only reads an atomic.
        f => unsafe { std::mem::transmute::<usize, unsafe extern "C" fn() -> i32>(f)() }.clamp(0, 4) as u32,
    }
}

/// The window is fed by the bridge: DLSS FG and FSR FG cannot work on it.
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

/// XeSS FG can be switched on (the XeFG swap-chain exists).
pub fn available() -> bool {
    state() == 2
}

/// Generated frames per rendered frame (0 = off), from ens-fg.ini.
static INTERPOLATED: AtomicU32 = AtomicU32::new(1);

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

/// Called by the bridge at present, on the game's present thread.
unsafe extern "C" fn frame(swap_w: u32, swap_h: u32, out: *mut Frame) -> i32 {
    std::panic::catch_unwind(|| {
        crate::fg::xefg_set_swap_size(swap_w, swap_h);
        crate::fg::xefg_hotkey();
        // the limit belongs to XeSS FG: none while it is off
        set_limit(if crate::fg::effective_backend() == crate::fg::XESS { crate::fg::xess_limit() } else { 0 });
        let filled = if crate::fg::effective_backend() == crate::fg::XESS {
            // SAFETY: the bridge passes a writable EnsxFrame.
            unsafe { out.as_mut() }.is_some_and(|out| frame_data(out).is_some())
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
    });
}

/// The bridge's two entry points, only when D3D12 output is switched on.
fn present_fns() -> Option<(Hook, Init)> {
    static FNS: OnceLock<Option<(Hook, Init)>> = OnceLock::new();
    *FNS.get_or_init(|| {
        let dir = &crate::dirs().1;
        let dll = dir.join("ensxefg_bridge.dll");
        if !dll.is_file() {
            return None;
        }
        let ini = dir.join("ens-fg.ini");
        let txt = match crate::read_ini(&ini) {
            Ok((t, _)) => t,
            Err(e) => {
                crate::log(&format!("XeFG: stage 5 build; {} cannot be read ({e}) -> D3D12 output off", ini.display()));
                return None;
            }
        };
        let on = txt.lines().filter_map(|l| l.split_once('=')).any(|(k, v)| k.trim() == "xefg_present" && v.trim() == "1");
        // always one line, so the log shows which build runs and what it read
        let value = |key: &str| txt.lines().filter_map(|l| l.split_once('=')).find(|(k, _)| k.trim() == key).and_then(|(_, v)| v.trim().parse::<u32>().ok());
        // 2x / 3x / 4x is chosen in the graphics menu; xefg_fg=0 removes XeSS FG
        let frames = if value("xefg_fg") == Some(0) { 0 } else { 1 };
        INTERPOLATED.store(frames, Relaxed);
        crate::log(&format!("XeFG: stage 5 build; xefg_present=1 {} {}; XeSS FG {}", if on { "found in" } else { "NOT found in" }, ini.display(), if frames > 0 { "in the graphics menu" } else { "removed (xefg_fg=0)" }));
        if !on {
            return None;
        }
        // SAFETY: NUL-terminated path.
        let m = unsafe { crate::LoadLibraryW(crate::wide(&dll).as_ptr()) };
        if m.is_null() {
            crate::log("XeFG: ensxefg_bridge.dll does not load");
            return None;
        }
        // SAFETY: valid module, NUL-terminated names.
        let (h, i) = unsafe { (crate::GetProcAddress(m, c"ensx_hook".as_ptr() as *const u8), crate::GetProcAddress(m, c"ensx_present_init".as_ptr() as *const u8)) };
        if h.is_null() || i.is_null() {
            crate::log("XeFG: this ensxefg_bridge.dll is too old for xefg_present=1");
            return None;
        }
        // SAFETY: valid module, NUL-terminated name.
        let st = unsafe { crate::GetProcAddress(m, c"ensx_state".as_ptr() as *const u8) };
        if st.is_null() {
            crate::log("XeFG: ensxefg_bridge.dll is older than this vulkan-1.dll (take both from the same build)");
            return None;
        }
        // SAFETY: as above.
        let max = unsafe { crate::GetProcAddress(m, c"ensx_max_interpolated".as_ptr() as *const u8) };
        if max.is_null() {
            crate::log("XeFG: ensxefg_bridge.dll is older than this vulkan-1.dll (take both from the same build)");
            return None;
        }
        // SAFETY: as above.
        let shown = unsafe { crate::GetProcAddress(m, c"ensx_last_shown".as_ptr() as *const u8) };
        if shown.is_null() {
            crate::log("XeFG: ensxefg_bridge.dll is older than this vulkan-1.dll (take both from the same build)");
            return None;
        }
        SHOWN_FN.store(shown as usize, Relaxed);
        MAX_FN.store(max as usize, Relaxed);
        // SAFETY: as above.
        let limit = unsafe { crate::GetProcAddress(m, c"ensx_set_limit".as_ptr() as *const u8) };
        if limit.is_null() {
            crate::log("XeFG: ensxefg_bridge.dll is older than this vulkan-1.dll: no frame limit (take both from the same build)");
        }
        LIMIT_FN.store(limit as usize, Relaxed);
        STATE_FN.store(st as usize, Relaxed);
        // SAFETY: signatures of ensxefg_bridge.h.
        Some(unsafe { (std::mem::transmute::<*mut c_void, Hook>(h), std::mem::transmute::<*mut c_void, Init>(i)) })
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
        instance: crate::coexist::instance(),
        physical,
        device,
        gipa: crate::b_gipa,
        log: bridge_log,
        acquire_queue: crate::fg::fsr::acquire_queue(),
        frame,
        interpolated: INTERPOLATED.load(Relaxed),
        swapchain,
    };
    // SAFETY: the struct matches EnsxInit and is copied by the bridge.
    unsafe { init(&info) };
}

pub fn probe() {
    static ONCE: Once = Once::new();
    // its own thread: nothing D3D12 runs inside the game's vkCreateDevice
    ONCE.call_once(|| {
        let _ = std::thread::Builder::new().name("ens-xefg-probe".into()).spawn(run);
    });
}

fn run() {
    let dir = &crate::dirs().1;
    let dll = dir.join("ensxefg_bridge.dll");
    if !dll.is_file() {
        return;
    }
    // SAFETY: NUL-terminated path.
    let m = unsafe { crate::LoadLibraryW(crate::wide(&dll).as_ptr()) };
    if m.is_null() {
        crate::log("XeFG: ensxefg_bridge.dll does not load");
        return;
    }
    // SAFETY: valid module, NUL-terminated name.
    let f = unsafe { crate::GetProcAddress(m, c"ensx_probe".as_ptr() as *const u8) };
    if f.is_null() {
        crate::log("XeFG: ensx_probe missing in ensxefg_bridge.dll");
        return;
    }
    type Probe = unsafe extern "C" fn(*const u16, *mut u8, i32) -> i32;
    let mut out = vec![0u8; 4096];
    // SAFETY: signature of ensx_probe (probe.cpp); both buffers outlive the call.
    let rc = unsafe { std::mem::transmute::<*mut std::ffi::c_void, Probe>(f)(crate::wide(dir).as_ptr(), out.as_mut_ptr(), out.len() as i32) };
    let n = out.iter().position(|&b| b == 0).unwrap_or(out.len());
    for line in String::from_utf8_lossy(&out[..n]).lines() {
        crate::log(&format!("XeFG: {line}"));
    }
    crate::log(&format!("XeFG: probe -> {rc} (0 = available)"));
}
