//! XeSS FG Unlocker (experimental, off by default): XeSS FG 3x - 6x on NVIDIA and AMD cards.
//!
//! Intel's XeSS FG makes up to three generated frames per rendered one on Intel Arc, one on other
//! makers' cards. MFG-Unlocker, the DLL mfg.rs uses for DLSS FG, lifts that as well, but not on Intel
//! cards: there it refuses on purpose ("intel_adapter_uses_native_provider"), so the switch is not
//! shown. Here it is only loaded once the player has switched it on and selected XeSS FG, so on an
//! RTX 50 nothing changes for anybody else. (On RTX 20 / 30 / 40 mfg.rs has loaded it at start-up
//! already.)
//!
//! Loading takes a few seconds and runs on a thread of its own; the output stays as it is meanwhile.
//! Then the bridge gets the module, and it takes effect with the next XeSS FG swap-chain.
//! Whatever goes wrong leaves XeSS FG at what the card does by itself; a crash switches it off for the next start.
use super::*;
use crate::fg::xefg;
use crate::mfg::Toggle;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicUsize, Ordering::*};

/// `mfg_unlocker` in the ini: the DLL may be loaded at all.
static MAY_LOAD: AtomicBool = AtomicBool::new(false);
/// The player's menu switch (`xess_fg_unlocker`).
static SWITCH: AtomicBool = AtomicBool::new(false);
/// The last session died with it, so it was switched off.
static CRASHED: AtomicBool = AtomicBool::new(false);

static PHASE: AtomicU32 = AtomicU32::new(IDLE);
/// When loading began (ms_since_start).
static SINCE: AtomicU32 = AtomicU32::new(0);
const LOADING_MAX_MS: u32 = 15_000;
const IDLE: u32 = 0;
const LOADING: u32 = 1;
/// The bridge has the module: `xefg::unlocker_state` says the rest.
const HANDED: u32 = 2;
const FAILED: u32 = 3;

/// Highest multiplier seen working (0 = none yet).
static VERIFIED: AtomicU32 = AtomicU32::new(0);
/// A multiplier generated nothing: 2x for the rest of the session, or until the switch is used.
static LOWERED: AtomicBool = AtomicBool::new(false);
/// The check of a multiplier: which one, frames looked at, good ones among them.
static CHECK: Mutex<(u32, u32, u32)> = Mutex::new((0, 0, 0));
const CHECK_GOOD: u32 = 120;
const CHECK_FRAMES: u32 = 900;

/// Highest multiplier seen without the unlocker.
static OWN_MAX: AtomicU32 = AtomicU32::new(2);
/// Highest multiplier the card does by itself: 4 on Intel Arc, else 2.
fn own_max() -> u32 {
    OWN_MAX.load(Relaxed).max(if crate::gpu::game_on_intel() { 4 } else { 2 })
}
/// Can this session have it at all: allowed and installed.
fn possible() -> bool {
    static PRESENT: OnceLock<bool> = OnceLock::new();
    MAY_LOAD.load(Relaxed) && !crate::gpu::game_on_intel() && *PRESENT.get_or_init(|| dirs().1.join("MFGUnlocker.dll").is_file())
}
/// The unlocker works for XeSS FG in this session (whatever the switch says now).
fn in_use() -> bool {
    PHASE.load(Relaxed) == HANDED && xefg::unlocker_state() == xefg::UNLOCKER_IN_USE
}

/// Exists from loading the DLL until frames were seen (and whenever a higher multiplier is tried):
/// still there at the next start means that the game died in between.
fn marker() -> PathBuf {
    dirs().1.join("ens-fg.xess-unlocker-check")
}
static MARKED: AtomicBool = AtomicBool::new(false);
fn mark(on: bool) {
    if MARKED.swap(on, AcqRel) != on {
        let _ = if on { std::fs::write(marker(), "XeSS FG is being switched on with MFG-Unlocker\r\n") } else { std::fs::remove_file(marker()) };
    }
}
/// The game shuts down in order.
pub fn unmark() {
    mark(false);
}

/// Start-up, with both ini settings.
pub fn start(may_load: bool, switch: bool) {
    let died = marker().is_file();
    if died {
        let _ = std::fs::remove_file(marker());
    }
    let crashed = died && switch;
    if crashed {
        log("CRASH GUARD: the game ended early while XeSS FG was being switched on with MFG-Unlocker -> \"XeSS FG Unlocker\" is off now");
        save_switch(false);
    }
    MAY_LOAD.store(may_load, SeqCst);
    CRASHED.store(crashed, SeqCst);
    SWITCH.store(switch && !crashed, SeqCst);
}
fn save_switch(on: bool) {
    fg::set_ini("xess_fg_unlocker", if on { "1" } else { "0" }, crate::ini_comment("xess_fg_unlocker"));
}

fn fail(why: &str) {
    PHASE.store(FAILED, SeqCst);
    mark(false);
    log(&format!("XeSS FG Unlocker: {why} -> XeSS FG goes on without it"));
}

/// The loaded module, for good.
static MODULE: AtomicUsize = AtomicUsize::new(0);

/// Once per frame, whichever frame generation runs.
pub fn tick() {
    let phase = PHASE.load(Relaxed);
    if !SWITCH.load(Relaxed) {
        if phase == HANDED && xefg::unlocker_state() == xefg::UNLOCKER_OFFERED {
            xefg::offer_unlocker(0); // switched off before it was started
        }
        return;
    }
    if phase == HANDED {
        if fg::effective_backend() != fg::Backend::Xess {
            // nothing is being tried; `check` starts again when XeSS FG comes back
            if MARKED.load(Relaxed) {
                if let Ok(mut c) = CHECK.lock() {
                    *c = (0, 0, 0);
                }
                mark(false);
            }
        } else {
            if xefg::unlocker_state() == xefg::UNLOCKER_NONE {
                xefg::offer_unlocker(MODULE.load(Relaxed)); // switched on again
            }
            if VERIFIED.load(Relaxed) == 0 && !LOWERED.load(Relaxed) {
                mark(true);
            }
        }
    }
    match phase {
        IDLE if fg::effective_backend() == fg::Backend::Xess && possible() => {
            if PHASE.compare_exchange(IDLE, LOADING, SeqCst, SeqCst).is_ok() {
                SINCE.store(ms_since_start() as u32, SeqCst);
                mark(true);
                let t = std::thread::Builder::new().name("ens-xess-unlock".into()).spawn(|| match catch_unwind(load) {
                    Ok(Ok(module)) => {
                        MODULE.store(module, SeqCst);
                        if SWITCH.load(SeqCst) {
                            xefg::offer_unlocker(module);
                        }
                        PHASE.store(HANDED, SeqCst);
                    }
                    Ok(Err(e)) => fail(&e),
                    Err(_) => fail("panic while loading"),
                });
                if t.is_err() {
                    fail("no thread to load it");
                }
            }
        }
        HANDED if xefg::unlocker_state() == xefg::UNLOCKER_REFUSED => fail("MFG-Unlocker does not work here"),
        // the bridge gave XeSS FG up before the first good frames
        HANDED if in_use() && xefg::failed() && VERIFIED.load(Relaxed) == 0 => {
            fail("XeSS FG failed with it; it is switched off");
            SWITCH.store(false, SeqCst);
            save_switch(false);
        }
        _ => {}
    }
}

/// It is about to be ready: the switch to XeSS FG waits for it (not for ever). Making the output
/// while the DLL loads takes seconds, as both need Windows' loader, and it would be made twice.
pub fn loading() -> bool {
    match PHASE.load(Relaxed) {
        LOADING => (ms_since_start() as u32).wrapping_sub(SINCE.load(Relaxed)) < LOADING_MAX_MS,
        IDLE => SWITCH.load(Relaxed) && possible(), // the next `tick` starts it
        _ => false,
    }
}

/// On the loading thread: the module, ready to be used.
fn load() -> Result<usize, String> {
    let t = std::time::Instant::now();
    let since = std::time::SystemTime::now();
    let (module, fresh) = crate::mfg::load_late()?;
    if fresh {
        wait_ready(since);
    }
    log(&format!("XeSS FG Unlocker: MFG-Unlocker {} after {} ms", if fresh { "loaded and ready" } else { "was loaded already, ready" }, t.elapsed().as_millis()));
    Ok(module)
}

/// Its worker thread sets up the XeSS part some time after loading, and asking it too early makes it
/// refuse for good. There is no signal; right afterwards it writes its status file (with our process
/// id) in the MFG-Unlocker folder beside the game's exe. Without one (folder not writable): 8 s.
fn wait_ready(since: std::time::SystemTime) {
    let dir = dirs().0.join("MFG-Unlocker");
    let pid = format!("\"pid\":{},", std::process::id());
    let ready = || {
        let fresh = |e: &std::fs::DirEntry| e.metadata().and_then(|m| m.modified()).is_ok_and(|m| m >= since - std::time::Duration::from_secs(2));
        std::fs::read_dir(&dir).is_ok_and(|d| {
            d.flatten().any(|e| e.file_name().to_string_lossy().ends_with(".status.json") && fresh(&e) && std::fs::read_to_string(e.path()).is_ok_and(|t| t.contains(&pid)))
        })
    };
    for _ in 0..160 {
        if ready() {
            return;
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    log("XeSS FG Unlocker: no status file from MFG-Unlocker after 8 s, going on without it");
}

/// The module waits for a new swap-chain while XeSS FG already has the window: ask the game for one
/// (once in a while, until it comes).
pub fn rebuild_wanted() -> bool {
    static WAIT: AtomicU32 = AtomicU32::new(0);
    if PHASE.load(Relaxed) != HANDED || !SWITCH.load(Relaxed) || xefg::unlocker_state() != xefg::UNLOCKER_OFFERED {
        return false;
    }
    let ask = WAIT.fetch_add(1, Relaxed) % 120 == 0;
    if ask {
        log("XeSS FG Unlocker: asking the game to re-create its swap-chain");
    }
    ask
}

/// Highest XeSS FG multiplier to offer, from the one the bridge reports.
pub fn limit(reported: u32) -> u32 {
    let in_use = in_use();
    if !in_use {
        OWN_MAX.fetch_max(reported, Relaxed);
    }
    limit_for(in_use, SWITCH.load(Relaxed), LOWERED.load(Relaxed), reported, own_max())
}
fn limit_for(in_use: bool, on: bool, lowered: bool, reported: u32, own: u32) -> u32 {
    match (in_use, on, lowered) {
        (false, ..) | (true, true, false) => reported,
        (true, false, _) => reported.min(own),
        (true, true, true) => reported.min(2),
    }
}

/// A frame with everything XeSS FG needs was handed over at `mult`; the one before put `shown`
/// images on the screen. Watches each multiplier until it is known to work.
pub fn check(mult: u32, shown: u32) {
    if !in_use() || mult <= VERIFIED.load(Relaxed) {
        // back to one that works: nothing is being tried any more
        if VERIFIED.load(Relaxed) > 0 {
            mark(false);
        }
        return;
    }
    if mult <= 2 && LOWERED.load(Relaxed) {
        mark(false);
        return; // not even 2x works: tried again when the switch is used
    }
    let Ok(mut c) = CHECK.lock() else { return };
    if c.0 != mult {
        *c = (mult, 0, 0);
        mark(true);
        return; // `shown` still belongs to the multiplier before
    }
    c.1 += 1;
    c.2 += (shown >= mult) as u32;
    match verdict(c.1, c.2) {
        None => {}
        Some(true) => {
            VERIFIED.store(mult, SeqCst);
            mark(false);
            log(&format!("XeSS FG Unlocker: {mult}x works ({} of {} frames)", c.2, c.1));
        }
        Some(false) => {
            mark(false);
            log(&format!("XeSS FG Unlocker: {mult}x did not work ({} good of {} frames) -> limited to 2x", c.2, c.1));
            *c = (0, 0, 0);
            LOWERED.store(true, SeqCst);
        }
    }
}
fn verdict(frames: u32, good: u32) -> Option<bool> {
    if good >= CHECK_GOOD {
        Some(true)
    } else if frames >= CHECK_FRAMES {
        Some(false)
    } else {
        None
    }
}

macro_rules! desc {
    ($state:literal) => {
        concat!("EXPERIMENTAL, may cause crashes or visual glitches. Unlocks up to 6x Intel XeSS Frame Generation. Not tested on AMD cards yet.", $state).as_bytes()
    };
}
const DESC: [&[u8]; 5] = [
    desc!(""),
    desc!("\nIt is being loaded."),
    desc!("\nIt could not be used (see ens-fg.log)."),
    desc!("\nToo few generated frames appeared, so XeSS FG was limited to 2x. To try again, switch this off and on."),
    desc!("\nIt was switched off, because the game ended early with it."),
];

/// The menu row, or None where it must not appear: only with XeSS FG selected.
pub fn toggle() -> Option<Toggle> {
    if fg::effective_backend() != fg::Backend::Xess || !possible() {
        return None;
    }
    let phase = PHASE.load(Relaxed);
    let on = SWITCH.load(Relaxed);
    let waits = phase == LOADING || phase == HANDED && xefg::unlocker_state() == xefg::UNLOCKER_OFFERED;
    Some(toggle_for(on, phase == FAILED, waits, LOWERED.load(Relaxed), CRASHED.load(Relaxed)))
}
fn toggle_for(on: bool, failed: bool, waits: bool, lowered: bool, crashed: bool) -> Toggle {
    let text = match on {
        _ if failed => 2,
        true if waits => 1,
        true if lowered => 3,
        false if crashed => 4,
        _ => 0,
    };
    Toggle { on: on && !failed, usable: !failed, desc: DESC[text] }
}
/// The player changed the switch. On: loaded in the background. Off: at once what
/// the card does by itself.
pub fn set_toggle(on: bool) {
    CRASHED.store(false, SeqCst);
    LOWERED.store(false, SeqCst);
    SWITCH.store(on, SeqCst);
    save_switch(on);
    log(&format!("MENU: XeSS FG Unlocker -> {}", if on { "On" } else { "Off" }));
}

pub fn selftest() -> bool {
    // without it Intel's own maximum counts (4x on Arc); with it the switch and the check do
    let limits = limit_for(false, false, false, 4, 4) == 4
        && limit_for(false, true, true, 4, 4) == 4
        && limit_for(true, true, false, 6, 2) == 6
        && limit_for(true, false, false, 6, 2) == 2
        && limit_for(true, false, true, 6, 4) == 4
        && limit_for(true, true, true, 6, 4) == 2;
    let checks = verdict(119, 119).is_none() && verdict(130, 120) == Some(true) && verdict(899, 119).is_none() && verdict(900, 119) == Some(false);
    let row = |t: Toggle| (t.on, t.usable, t.desc);
    let menu = row(toggle_for(false, false, false, false, false)) == (false, true, DESC[0])
        && row(toggle_for(true, false, true, false, false)) == (true, true, DESC[1])
        && row(toggle_for(true, true, false, false, false)) == (false, false, DESC[2])
        && row(toggle_for(true, false, false, true, false)) == (true, true, DESC[3])
        && row(toggle_for(false, false, false, false, true)) == (false, true, DESC[4]);
    log(&format!("SELFTEST xess-unlock: limits={limits} checks={checks} menu={menu}"));
    limits && checks && menu
}
