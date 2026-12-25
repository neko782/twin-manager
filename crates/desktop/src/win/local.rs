//! Notices when the person at the PC uses the mouse while somebody else has control.
//!
//! All mouse input of the whole PC waits for the hook, so its thread does nothing else and never
//! waits for a lock. Another thread tells the host.
use std::{cell::RefCell, sync::{OnceLock, atomic::{AtomicBool, Ordering::*}}, thread::{self, Thread}, time::{Duration, Instant}};
use twin_core::host::Host;
use windows::Win32::{
    Foundation::{LPARAM, LRESULT, POINT, WPARAM},
    System::{LibraryLoader::GetModuleHandleW, Threading::{GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_TIME_CRITICAL}},
    UI::WindowsAndMessaging::*,
};

static USED: AtomicBool = AtomicBool::new(false);
static WANTED: AtomicBool = AtomicBool::new(false);
static TELLER: OnceLock<Thread> = OnceLock::new();

/// Tells moving the mouse from noise: a sensor that trembles, or a bump against the desk.
/// Trembling goes back and forth, so only how far it gets within a moment counts.
#[derive(Default)]
struct Travel {
    since: u32,
    x: i32,
    y: i32,
}
impl Travel {
    const FAR: i32 = 8; // pixels
    const MOMENT: u32 = 400; // ms

    /// `time` in ms, which starts over at some point. True: somebody is moving the mouse.
    fn moved(&mut self, dx: i32, dy: i32, time: u32) -> bool {
        if time.wrapping_sub(self.since) > Self::MOMENT {
            *self = Travel { since: time, x: 0, y: 0 };
        }
        self.x += dx;
        self.y += dy;
        if self.x.pow(2) + self.y.pow(2) < Self::FAR.pow(2) {
            return false;
        }
        *self = Travel { since: time, x: 0, y: 0 };
        true
    }
}
thread_local!(static TRAVEL: RefCell<Travel> = RefCell::default());

unsafe extern "system" fn hook(code: i32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    unsafe {
        if code >= 0 {
            let e = &*(lp.0 as *const MSLLHOOKSTRUCT);
            let mut p = POINT::default();
            // The cursor itself only moves after this. Buttons and the wheel always count.
            let mut meant = || {
                wp.0 as u32 != WM_MOUSEMOVE
                    || GetCursorPos(&mut p).is_err()
                    || TRAVEL.with_borrow_mut(|t| t.moved(e.pt.x - p.x, e.pt.y - p.y, e.time))
            };
            if e.flags & (LLMHF_INJECTED | LLMHF_LOWER_IL_INJECTED) == 0 && meant() && !USED.swap(true, Relaxed) && let Some(t) = TELLER.get() {
                t.unpark();
            }
        }
        CallNextHookEx(None, code, wp, lp)
    }
}

fn listen() {
    unsafe {
        let _ = SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_TIME_CRITICAL);
        let module = GetModuleHandleW(None).ok().map(Into::into);
        let set = || SetWindowsHookExW(WH_MOUSE_LL, Some(hook), module, 0).inspect_err(|e| eprintln!("mouse hook: {e}")).ok();
        let (mut h, mut since) = (set(), Instant::now());
        SetTimer(None, 0, 100, None);
        let mut m = MSG::default();
        while WANTED.load(Relaxed) && GetMessageW(&mut m, None, 0, 0).as_bool() {
            // Windows drops a hook without a word if it was once too slow.
            if h.is_none() || since.elapsed() > Duration::from_secs(5) {
                let old = std::mem::replace(&mut h, set());
                old.map(|o| UnhookWindowsHookEx(o));
                since = Instant::now();
            }
        }
        h.map(|h| UnhookWindowsHookEx(h));
    }
}

/// Never returns.
pub fn run(host: &Host) {
    let _ = TELLER.set(thread::current());
    let mut listener = None;
    loop {
        let control = host.status().live.is_some_and(|l| l.control);
        WANTED.store(control, Relaxed);
        if control && listener.is_none() {
            USED.store(false, Relaxed);
            listener = Some(thread::spawn(listen));
        } else if !control && let Some(l) = listener.take() {
            let _ = l.join();
        }
        thread::park_timeout(Duration::from_millis(100));
        if USED.swap(false, Relaxed) {
            host.local_input();
            thread::sleep(Duration::from_millis(50));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::Travel;

    #[test]
    fn noise_is_not_movement() {
        let mut t = Travel::default();
        // Trembling at a high rate, for ten seconds.
        assert!(!(0..10_000).any(|n| t.moved([1, -1, 2, -2][n % 4], [0, 1, 0, -1][n % 4], n as u32)));
        // Drifting by a pixel now and then.
        assert!(!(0..100).any(|n| t.moved(1, 0, 20_000 + n * 100)));
        // One bump.
        assert!(!t.moved(5, 3, 40_000));
        // Slowly on purpose, also while the clock starts over.
        assert!((0..10u32).any(|n| t.moved(1, 0, (u32::MAX - 100).wrapping_add(n * 30))));
        // Quickly: at once.
        assert!(t.moved(-6, 7, 50_000));
    }
}
