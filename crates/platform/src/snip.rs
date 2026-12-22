//! Replace Snipping Tool: a `WH_KEYBOARD_LL` hook that swallows exactly the two Snipping Tool
//! chords, Win+Shift+S (region snip) and Win+Shift+R (screen recording), and reports them so
//! the app can run its own region capture and recording instead.
//!
//! Rules the hook keeps (see `ChordFilter`):
//! - Only the letter key of a chord is swallowed: its first down, its auto-repeats and its
//!   matching up, whatever order the keys are released in. Win, Shift, Ctrl and Alt always
//!   pass through, so no key can be left logically stuck down.
//! - Win+Shift with Ctrl or Alt also held is not a Snipping Tool chord and passes through.
//! - Before deciding on a letter down, the tracked modifier state is checked against
//!   `GetAsyncKeyState`, so a key-up the hook never saw (lock screen, UAC prompt, a hook that
//!   was removed for a while) cannot turn a plain Shift+S into a capture.
//! - A swallowed letter whose up the hook never saw (the secure desktop took input while it
//!   was held, or the hook was removed for a while) is not stuck: a down counts as an
//!   auto-repeat only within `REPEAT_WINDOW_MS` of the previous swallowed event for that
//!   letter, otherwise it is judged as a fresh press. `GetAsyncKeyState` cannot help here,
//!   since a swallowed down never reaches the async key state.
//! - While pass-through is on (`SnipHook::set_pass_through`, used while Settings records a
//!   shortcut), no new chord is swallowed or reported; state is still tracked.
//! - Events injected by this hook (the Start-menu mask key) carry `SNIP_EXTRA_INFO` and are
//!   ignored. Other injected input (AutoHotkey, Stream Deck, tests) is handled like typing.
//! - After swallowing a chord, an unassigned key (VK 0xE8) is injected while Win is still
//!   down, so releasing Win does not open the Start menu (the AutoHotkey "menu mask" trick).
//! - The callback does no more than the state machine, the mask `SendInput` and a
//!   `PostThreadMessageW` to its own thread; the channel send happens in the message loop.
//!   Windows silently removes a low-level hook whose callback times out, so the hook thread
//!   re-installs the hook every 30 s (`hook_thread`).

use std::cell::RefCell;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};
use std::sync::mpsc::Sender;

use windows::Win32::Foundation::{LPARAM, LRESULT, WPARAM};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, INPUT, INPUT_0, INPUT_KEYBOARD, KEYBD_EVENT_FLAGS, KEYBDINPUT,
    KEYEVENTF_KEYUP, SendInput, VIRTUAL_KEY,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CallNextHookEx, KBDLLHOOKSTRUCT, PostThreadMessageW, WH_KEYBOARD_LL, WM_APP, WM_KEYDOWN,
    WM_SYSKEYDOWN,
};

use crate::hook_thread::HookThread;

pub use crate::portable::snip::*;

/// Implemented on this OS (the stand-ins say false).
pub const SUPPORTED: bool = true;

/// Thread message carrying a chord (`wParam` = `SnipChord::index`).
const WM_SNIP_CHORD: u32 = WM_APP + 0x51;
const LLKHF_INJECTED: u32 = 0x10;

// ------------------------------------------------------------------------- the real hook

struct HookCtx {
    filter: ChordFilter,
    thread_id: u32,
    pass_through: Arc<AtomicBool>,
}

thread_local! {
    // The hook procedure runs on the installing thread, so thread-local state is enough.
    static CTX: RefCell<Option<HookCtx>> = const { RefCell::new(None) };
}

fn key_down(vk: i32) -> bool {
    // SAFETY: trivial query.
    (unsafe { GetAsyncKeyState(vk) } as u16 & 0x8000) != 0
}

fn async_mods() -> Mods {
    Mods {
        win: key_down(VK_LWIN as i32) || key_down(VK_RWIN as i32),
        shift: key_down(VK_SHIFT as i32),
        ctrl: key_down(VK_CONTROL as i32),
        alt: key_down(VK_MENU as i32),
    }
}

fn mask_input(up: bool) -> INPUT {
    INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT {
                wVk: VIRTUAL_KEY(MASK_VK as u16),
                wScan: 0,
                dwFlags: if up {
                    KEYEVENTF_KEYUP
                } else {
                    KEYBD_EVENT_FLAGS(0)
                },
                time: 0,
                dwExtraInfo: SNIP_EXTRA_INFO,
            },
        },
    }
}

unsafe extern "system" fn snip_proc(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if code >= 0 {
        // SAFETY: for WH_KEYBOARD_LL, lparam points to a valid KBDLLHOOKSTRUCT during the call.
        let info = unsafe { &*(lparam.0 as *const KBDLLHOOKSTRUCT) };
        let ours = info.flags.0 & LLKHF_INJECTED != 0 && info.dwExtraInfo == SNIP_EXTRA_INFO;
        if !ours {
            let down = matches!(wparam.0 as u32, WM_KEYDOWN | WM_SYSKEYDOWN);
            let ev = KeyEvent {
                vk: info.vkCode,
                down,
                time: info.time,
            };
            let verdict = CTX.with(|c| {
                let mut c = c.borrow_mut();
                let c = c.as_mut()?;
                if down && SnipChord::from_vk(ev.vk).is_some() {
                    c.filter.sync(async_mods());
                    let through = c.pass_through.load(Ordering::Relaxed);
                    c.filter.set_pass_through(through);
                }
                Some((c.filter.on_key(ev), c.thread_id))
            });
            if let Some((v, tid)) = verdict {
                if v.mask_win {
                    // SAFETY: the INPUT array outlives the call; injection is asynchronous.
                    unsafe {
                        SendInput(
                            &[mask_input(false), mask_input(true)],
                            std::mem::size_of::<INPUT>() as i32,
                        );
                    }
                }
                if let Some(chord) = v.fire {
                    // SAFETY: posting to this hook thread's own queue.
                    let _ = unsafe {
                        PostThreadMessageW(tid, WM_SNIP_CHORD, WPARAM(chord.index()), LPARAM(0))
                    };
                }
                if v.swallow {
                    return LRESULT(1);
                }
            }
        }
    }
    // SAFETY: standard hook chaining.
    unsafe { CallNextHookEx(None, code, wparam, lparam) }
}

/// The installed Snipping Tool hook. Dropping it removes the hook and joins its thread.
pub struct SnipHook {
    _thread: HookThread,
    pass_through: Arc<AtomicBool>,
}

impl SnipHook {
    /// Install the hook on a dedicated thread. Every chord it swallows is sent to `tx`
    /// from that thread's message loop (never from inside the hook callback).
    pub fn install(tx: Sender<SnipChord>) -> anyhow::Result<SnipHook> {
        let pass_through = Arc::new(AtomicBool::new(false));
        let flag = pass_through.clone();
        let thread = HookThread::start(
            "stinkshot-snip-hook",
            &[(WH_KEYBOARD_LL, Some(snip_proc))],
            move |thread_id| {
                CTX.with(|c| {
                    *c.borrow_mut() = Some(HookCtx {
                        filter: ChordFilter::new(),
                        thread_id,
                        pass_through: flag,
                    })
                })
            },
            move |msg, wparam| {
                if msg == WM_SNIP_CHORD
                    && let Some(chord) = SnipChord::ALL.get(wparam)
                {
                    let _ = tx.send(*chord);
                }
            },
        )?;
        Ok(SnipHook {
            _thread: thread,
            pass_through,
        })
    }

    /// Let the chords through untouched (Win+Shift+S opens the Snipping Tool again) and
    /// report none, e.g. while Settings records a shortcut. The hook stays installed.
    pub fn set_pass_through(&self, on: bool) {
        self.pass_through.store(on, Ordering::Relaxed);
    }
}

// ----------------------------------------------------------------- the PrintScreen hook

/// Thread message carrying a PrtSc press (`wParam` = `prtsc_combo` value).
const WM_PRTSC: u32 = WM_APP + 0x52;

struct PrtScCtx {
    filter: PrtScFilter,
    thread_id: u32,
    wanted: Arc<AtomicU8>,
    pass_through: Arc<AtomicBool>,
}

thread_local! {
    static PRTSC_CTX: RefCell<Option<PrtScCtx>> = const { RefCell::new(None) };
}

unsafe extern "system" fn prtsc_proc(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if code >= 0 {
        // SAFETY: for WH_KEYBOARD_LL, lparam points to a valid KBDLLHOOKSTRUCT during the call.
        let info = unsafe { &*(lparam.0 as *const KBDLLHOOKSTRUCT) };
        if info.vkCode == VK_SNAPSHOT {
            let down = matches!(wparam.0 as u32, WM_KEYDOWN | WM_SYSKEYDOWN);
            let ev = KeyEvent {
                vk: info.vkCode,
                down,
                time: info.time,
            };
            let verdict = PRTSC_CTX.with(|c| {
                let mut c = c.borrow_mut();
                let c = c.as_mut()?;
                let v = c.filter.on_key(
                    ev,
                    async_mods(),
                    c.wanted.load(Ordering::Relaxed),
                    c.pass_through.load(Ordering::Relaxed),
                );
                Some((v, c.thread_id))
            });
            if let Some((v, tid)) = verdict {
                if let Some(combo) = v.fire {
                    // SAFETY: posting to this hook thread's own queue.
                    let _ = unsafe {
                        PostThreadMessageW(tid, WM_PRTSC, WPARAM(combo as usize), LPARAM(0))
                    };
                }
                if v.swallow {
                    return LRESULT(1);
                }
            }
        }
    }
    // SAFETY: standard hook chaining.
    unsafe { CallNextHookEx(None, code, wparam, lparam) }
}

/// Store build: takes PrintScreen with a `WH_KEYBOARD_LL` hook instead of changing the
/// Windows "Use the Print screen key to open screen capture" setting, which a packaged app
/// cannot change (its registry writes are virtualized). Swallows PrtSc only with the
/// modifier combos set in `set_wanted` (see `PrtScFilter`) and reports each press. Dropping
/// it removes the hook and joins its thread.
pub struct PrtScHook {
    _thread: HookThread,
    wanted: Arc<AtomicU8>,
    pass_through: Arc<AtomicBool>,
}

impl PrtScHook {
    /// Install the hook on a dedicated thread; every press it takes is sent to `tx` as its
    /// `prtsc_combo` value, from that thread's message loop.
    pub fn install(tx: Sender<u8>, wanted: u8) -> anyhow::Result<PrtScHook> {
        let wanted = Arc::new(AtomicU8::new(wanted));
        let pass_through = Arc::new(AtomicBool::new(false));
        let (w, p) = (wanted.clone(), pass_through.clone());
        let thread = HookThread::start(
            "stinkshot-prtsc-hook",
            &[(WH_KEYBOARD_LL, Some(prtsc_proc))],
            move |thread_id| {
                PRTSC_CTX.with(|c| {
                    *c.borrow_mut() = Some(PrtScCtx {
                        filter: PrtScFilter::new(),
                        thread_id,
                        wanted: w,
                        pass_through: p,
                    })
                })
            },
            move |msg, wparam| {
                if msg == WM_PRTSC {
                    let _ = tx.send(wparam as u8);
                }
            },
        )?;
        Ok(PrtScHook {
            _thread: thread,
            wanted,
            pass_through,
        })
    }

    /// The modifier combos to take (a bit per `prtsc_combo` value).
    pub fn set_wanted(&self, wanted: u8) {
        self.wanted.store(wanted, Ordering::Relaxed);
    }

    /// Let PrtSc through untouched, e.g. while Settings records a shortcut.
    pub fn set_pass_through(&self, on: bool) {
        self.pass_through.store(on, Ordering::Relaxed);
    }
}
