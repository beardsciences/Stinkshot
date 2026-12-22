//! A thread that owns low-level input hooks: installs them, pumps the messages their
//! callbacks need, and removes them when dropped.
//!
//! Windows silently removes a low-level hook whose callback once took too long (a paused
//! process, a very busy PC), so the hooks are installed again every `REFRESH_MS`.

use std::sync::mpsc::Sender;

use windows::Win32::Foundation::{LPARAM, WPARAM};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Threading::GetCurrentThreadId;
use windows::Win32::UI::WindowsAndMessaging::{
    DispatchMessageW, GetMessageW, HHOOK, HOOKPROC, KillTimer, MSG, PM_NOREMOVE, PeekMessageW,
    PostThreadMessageW, SetTimer, SetWindowsHookExW, TranslateMessage, UnhookWindowsHookEx,
    WINDOWS_HOOK_ID, WM_APP, WM_QUIT, WM_TIMER, WM_USER,
};

const REFRESH_MS: u32 = 30_000;

/// The hooks a thread owns: which kind, and the procedure (it runs on that thread, so its
/// state can be thread-local).
pub(crate) type Hooks = &'static [(WINDOWS_HOOK_ID, HOOKPROC)];

/// Dropping it removes the hooks and joins the thread.
pub(crate) struct HookThread {
    name: &'static str,
    thread_id: u32,
    join: Option<std::thread::JoinHandle<()>>,
}

impl HookThread {
    /// Start the thread and wait until its hooks are in place. `setup` runs on it first, with
    /// its thread id (for `PostThreadMessageW` from a hook procedure); `on_message` gets the
    /// thread messages from `WM_APP` up, as message and `wParam`.
    pub fn start(
        name: &'static str,
        hooks: Hooks,
        setup: impl FnOnce(u32) + Send + 'static,
        on_message: impl FnMut(u32, usize) + Send + 'static,
    ) -> anyhow::Result<HookThread> {
        let (ready_tx, ready_rx) = std::sync::mpsc::channel::<anyhow::Result<u32>>();
        let join = std::thread::Builder::new()
            .name(name.into())
            .spawn(move || run(name, hooks, setup, on_message, ready_tx))
            .map_err(|e| anyhow::anyhow!("{name}: could not start the thread: {e}"))?;
        match ready_rx.recv_timeout(std::time::Duration::from_secs(5)) {
            Ok(Ok(thread_id)) => Ok(HookThread {
                name,
                thread_id,
                join: Some(join),
            }),
            Ok(Err(e)) => {
                let _ = join.join();
                Err(e)
            }
            // `ready_rx` is dropped on return, so if the thread installs its hooks later its
            // `ready.send` fails and it removes them and exits on its own.
            Err(e) => Err(anyhow::anyhow!("{name}: the thread did not start: {e}")),
        }
    }
}

impl Drop for HookThread {
    fn drop(&mut self) {
        // SAFETY: posting WM_QUIT to our own hook thread.
        let posted =
            unsafe { PostThreadMessageW(self.thread_id, WM_QUIT, WPARAM(0), LPARAM(0)) }.is_ok();
        if let Some(j) = self.join.take() {
            if posted {
                let _ = j.join();
            } else {
                // Without a quit message the thread would never leave GetMessageW and a
                // join would hang the caller; leave it detached.
                log::warn!("{}: the thread could not be told to quit", self.name);
            }
        }
    }
}

struct Installed(Vec<HHOOK>);

impl Installed {
    fn new(hooks: Hooks) -> anyhow::Result<Installed> {
        let mut installed = Installed(Vec::with_capacity(hooks.len()));
        for &(kind, proc) in hooks {
            // SAFETY: the procedures live in this module for the process lifetime.
            let h = unsafe {
                let module = GetModuleHandleW(None).ok().map(|m| m.into());
                SetWindowsHookExW(kind, proc, module, 0)
            };
            installed
                .0
                .push(h.map_err(|e| anyhow::anyhow!("SetWindowsHookExW: {e}"))?);
        }
        Ok(installed)
    }
}

impl Drop for Installed {
    fn drop(&mut self) {
        for h in self.0.drain(..) {
            // SAFETY: a hook this thread installed.
            let _ = unsafe { UnhookWindowsHookEx(h) };
        }
    }
}

fn run(
    name: &str,
    hooks: Hooks,
    setup: impl FnOnce(u32),
    mut on_message: impl FnMut(u32, usize),
    ready: Sender<anyhow::Result<u32>>,
) {
    // SAFETY: trivial query.
    let thread_id = unsafe { GetCurrentThreadId() };
    setup(thread_id);
    let mut installed = match Installed::new(hooks) {
        Ok(i) => i,
        Err(e) => {
            let _ = ready.send(Err(e));
            return;
        }
    };
    // SAFETY: the hooks, the timer and the message queue all belong to this thread.
    unsafe {
        // Create this thread's message queue before announcing the thread id, so a WM_QUIT
        // posted right after the start cannot fail with ERROR_INVALID_THREAD_ID.
        let mut msg = MSG::default();
        let _ = PeekMessageW(&mut msg, None, WM_USER, WM_USER, PM_NOREMOVE);
        if ready.send(Ok(thread_id)).is_err() {
            // The starter gave up waiting: nobody owns these hooks.
            return;
        }
        let timer = SetTimer(None, 0, REFRESH_MS, None);
        while GetMessageW(&mut msg, None, 0, 0).as_bool() {
            let own = msg.hwnd.is_invalid();
            if own && msg.message == WM_TIMER && msg.wParam.0 == timer {
                // Hook procedures only run while this thread waits for messages, so no event
                // is seen twice between installing the new hooks and removing the old ones.
                match Installed::new(hooks) {
                    Ok(fresh) => installed = fresh,
                    Err(e) => log::warn!("{name}: refresh failed: {e}"),
                }
            } else if own && msg.message >= WM_APP {
                on_message(msg.message, msg.wParam.0);
            } else {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }
        if timer != 0 {
            let _ = KillTimer(None, timer);
        }
    }
    drop(installed);
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::Foundation::LRESULT;
    use windows::Win32::UI::WindowsAndMessaging::{CallNextHookEx, WH_KEYBOARD_LL, WH_MOUSE_LL};

    unsafe extern "system" fn pass(code: i32, w: WPARAM, l: LPARAM) -> LRESULT {
        // SAFETY: standard hook chaining.
        unsafe { CallNextHookEx(None, code, w, l) }
    }

    #[test]
    #[ignore = "needs a desktop session"]
    fn delivers_messages_and_stops() {
        let (id_tx, id_rx) = std::sync::mpsc::channel();
        let (tx, rx) = std::sync::mpsc::channel();
        let t = HookThread::start(
            "test-hook",
            &[(WH_KEYBOARD_LL, Some(pass)), (WH_MOUSE_LL, Some(pass))],
            move |id| id_tx.send(id).unwrap(),
            move |msg, w| tx.send((msg, w)).unwrap(),
        )
        .unwrap();
        let id = id_rx.recv().unwrap();
        assert_eq!(id, t.thread_id);
        // SAFETY: posting to the thread started above.
        unsafe { PostThreadMessageW(id, WM_APP + 7, WPARAM(42), LPARAM(0)) }.unwrap();
        let got = rx.recv_timeout(std::time::Duration::from_secs(5)).unwrap();
        assert_eq!(got, (WM_APP + 7, 42));
        drop(t);
        // The thread is gone, and with it the sender.
        assert!(rx.recv().is_err());
    }
}
