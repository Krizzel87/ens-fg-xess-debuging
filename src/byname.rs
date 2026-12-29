//! Windows' vulkan-1.dll is in the process before this mod. The mod works because everyone who asks
//! for "vulkan-1.dll" gets the module loaded first under that name. In a manual install that is this
//! one: it lies next to the game's exe. Kiln loads it from its own library instead, and when a tool
//! that started earlier (OptiScaler) has loaded Windows' DLL by then, the game gets that one and never
//! calls the mod: no frame generation, no menu rows, not even a log.
//!
//! So when the mod is loaded and the name leads to System32, the lookups of that name are answered
//! with this mod for those who have to come through it: the game, Streamline, and AMD's frame
//! generation library, which imports the functions directly. Everyone else keeps Windows' DLL.
//! In every other case nothing is changed.
use std::ffi::{c_void, CStr};
use std::os::windows::ffi::OsStringExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, AtomicUsize, Ordering::*};

use crate::{coexist, log, module_of, own_module, proc, wide, GetModuleHandleExW, GetModuleHandleW, GetSystemDirectoryW, HMODULE};

/// This mod's module while the lookups are redirected, else 0.
static OURS: AtomicUsize = AtomicUsize::new(0);
/// Import slots of the game changed.
static SLOTS: AtomicU32 = AtomicU32::new(0);

pub fn active() -> bool {
    OURS.load(Relaxed) != 0
}

fn is_vulkan(name: &[u8]) -> bool {
    name.eq_ignore_ascii_case(b"vulkan-1.dll") || name.eq_ignore_ascii_case(b"vulkan-1")
}
/// The bare name only: a full path means that very file.
unsafe fn wants_a(name: *const u8) -> bool {
    // SAFETY: a NUL-terminated name, as Windows' function requires (NULL is allowed there).
    !name.is_null() && is_vulkan(unsafe { CStr::from_ptr(name as *const _) }.to_bytes())
}
unsafe fn wants_w(name: *const u16) -> bool {
    if name.is_null() {
        return false;
    }
    let mut b = [0u8; 13];
    for i in 0..b.len() {
        // SAFETY: a NUL-terminated name: read up to its end at most.
        match unsafe { *name.add(i) } {
            0 => return is_vulkan(&b[..i]),
            c if c < 0x80 => b[i] = c as u8,
            _ => return false,
        }
    }
    false
}

/// What the slots of the game (0) and Streamline (1) held: Windows' functions or another tool's hooks,
/// called for every other name.
type Next = [AtomicUsize; 2];
static LOAD_A: Next = [const { AtomicUsize::new(0) }; 2];
static LOAD_W: Next = [const { AtomicUsize::new(0) }; 2];
static LOAD_EX: Next = [const { AtomicUsize::new(0) }; 2];
static GET_A: Next = [const { AtomicUsize::new(0) }; 2];
static GET_W: Next = [const { AtomicUsize::new(0) }; 2];

macro_rules! lookup {
    ($f:ident, $next:ident, $wants:ident, $c:ty $(, $a:ident: $t:ty)*) => {
        unsafe extern "system" fn $f<const K: usize>(name: *const $c $(, $a: $t)*) -> HMODULE {
            // SAFETY: the caller's name, valid for this call.
            if unsafe { $wants(name) } {
                return OURS.load(Relaxed) as HMODULE; // stays loaded, see `start`
            }
            type F = unsafe extern "system" fn(*const $c $(, $t)*) -> HMODULE;
            // SAFETY: what the import slot held before (set before the slot was changed), same arguments.
            unsafe { std::mem::transmute::<usize, F>($next[K].load(Acquire))(name $(, $a)*) }
        }
    };
}
lookup!(load_a, LOAD_A, wants_a, u8);
lookup!(load_w, LOAD_W, wants_w, u16);
lookup!(load_ex, LOAD_EX, wants_w, u16, file: *mut c_void, flags: u32);
lookup!(get_a, GET_A, wants_a, u8);
lookup!(get_w, GET_W, wants_w, u16);

/// Points the imports of the lookup functions of the game (K = 0) or Streamline (1) here. Number of
/// slots changed.
fn redirect<const K: usize>(base: usize) -> u32 {
    let list: [(&[u8], &Next, usize); 5] = [
        (b"LoadLibraryA", &LOAD_A, load_a::<K> as *const () as usize),
        (b"LoadLibraryW", &LOAD_W, load_w::<K> as *const () as usize),
        (b"LoadLibraryExW", &LOAD_EX, load_ex::<K> as *const () as usize),
        (b"GetModuleHandleA", &GET_A, get_a::<K> as *const () as usize),
        (b"GetModuleHandleW", &GET_W, get_w::<K> as *const () as usize),
    ];
    let mut n = 0;
    for (name, next, hook) in list {
        for at in coexist::import_slots(base, name) {
            // SAFETY: an import slot of a loaded module (import_slots): 8 bytes, aligned.
            let old = unsafe { *(at as *const usize) };
            if old == 0 || old == hook {
                continue;
            }
            match next[K].compare_exchange(0, old, AcqRel, Acquire) {
                Err(other) if other != old => continue, // a second slot with another hook: left alone
                _ => n += coexist::swap_slot(at, hook).is_some() as u32,
            }
        }
    }
    n
}

/// Windows' vulkan-1.dll, if a lookup by name finds that one instead of this mod.
fn windows_first() -> Option<PathBuf> {
    // SAFETY: NUL-terminated name, no refcount change.
    let h = unsafe { GetModuleHandleW(wide(Path::new("vulkan-1.dll")).as_ptr()) };
    if h.is_null() || h as usize == own_module() {
        return None;
    }
    let first = proc(h, "vkGetInstanceProcAddr");
    let path = module_path(h)?;
    let mut b = vec![0u16; 512];
    // SAFETY: buffer valid for its length.
    let n = unsafe { GetSystemDirectoryW(b.as_mut_ptr(), b.len() as u32) } as usize;
    let system = PathBuf::from(std::ffi::OsString::from_wide(b.get(..n)?));
    // any other DLL of that name (another copy of this mod, a proxy) is there on purpose
    let same = path.parent()?.as_os_str().eq_ignore_ascii_case(system.as_os_str());
    (first != 0 && same).then_some(path)
}
fn module_path(h: HMODULE) -> Option<PathBuf> {
    module_of(h as usize).map(|m| m.1)
}

/// From DllMain, inside the loader lock: only lookups of loaded modules and writes to import slots.
pub fn start() {
    let me = own_module();
    if me == 0 || windows_first().is_none() {
        return;
    }
    let mut pinned: HMODULE = std::ptr::null_mut();
    // The game counts loads and frees of what it got from LoadLibrary, and the hooks do not count.
    // SAFETY: PIN | FROM_ADDRESS with an address inside this module.
    if unsafe { GetModuleHandleExW(0x1 | 0x4, start as *const () as *const u16, &mut pinned) } == 0 {
        return;
    }
    OURS.store(me, SeqCst);
    // SAFETY: NULL = the exe.
    let exe = unsafe { GetModuleHandleW(std::ptr::null()) } as usize;
    SLOTS.store(redirect::<0>(exe), SeqCst);
}

/// For the log, once it is open.
pub fn report() {
    if active() {
        log(&format!(
            "LOOKUP: Windows' vulkan-1.dll was loaded before this mod (by OptiScaler or another tool); the game's lookups now lead here ({} of its imports changed)",
            SLOTS.load(Relaxed)
        ));
    }
}

/// Streamline, before it is started: it looks "vulkan-1.dll" up by name.
pub fn streamline(module: usize) {
    if active() {
        log(&format!("LOOKUP: {} of Streamline's imports changed as well", redirect::<1>(module)));
    }
}

/// A library that imports Vulkan functions directly got Windows': gives it this mod's exports.
pub fn rebind(module: usize) {
    if !active() {
        return;
    }
    let (mut n, mut all) = (0, 0);
    for (name, at) in coexist::imports(module, |dll| dll == b"vulkan-1.dll") {
        all += 1;
        let ours = std::str::from_utf8(&name).map(|f| proc(OURS.load(Relaxed) as HMODULE, f)).unwrap_or(0);
        n += (ours != 0 && coexist::swap_slot(at, ours).is_some()) as u32;
    }
    log(&format!("LOOKUP: {n} of {all} Vulkan imports of AMD's library lead to this mod now"));
}

#[test]
fn names() {
    let w = |s: &str| s.encode_utf16().chain([0]).collect::<Vec<u16>>();
    let is = |s: &str| unsafe { wants_w(w(s).as_ptr()) };
    assert!(is("vulkan-1.dll") && is("VULKAN-1.DLL") && is("vulkan-1"));
    assert!(!is("C:\\Windows\\System32\\vulkan-1.dll") && !is("vulkan-1.dllx") && !is("vulkan") && !is(""));
    assert!(unsafe { wants_a(c"Vulkan-1.dll".as_ptr() as *const u8) && !wants_a(c"sl.common.dll".as_ptr() as *const u8) && !wants_a(std::ptr::null()) });
}
