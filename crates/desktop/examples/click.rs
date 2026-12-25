//! Test helper (Windows): presses a button of the overlay by its text, or prints a window's text.
#[cfg(windows)]
fn main() {
    use windows::{Win32::UI::WindowsAndMessaging::*, core::*};
    let want = std::env::args().nth(1).unwrap();
    if want == "order" {
        unsafe {
            let o = FindWindowW(w!("TwinManagerOverlay"), None).unwrap();
            let mut r = Default::default();
            GetWindowRect(o, &mut r).unwrap();
            let p = windows::Win32::Foundation::POINT { x: r.left + 20, y: r.top + 20 };
            let top = GetWindowLongW(o, GWL_EXSTYLE) as u32 & WS_EX_TOPMOST.0 != 0;
            println!("overlay {r:?} visible={} topmost={top} hit={} first={}", IsWindowVisible(o).as_bool(), GetAncestor(WindowFromPoint(p), GA_ROOT) == o, GetTopWindow(None).is_ok_and(|t| t == o));
        }
        return;
    }
    // `at X Y`: clicks inside the main window.
    if want == "at" {
        let n: Vec<isize> = std::env::args().skip(2).map(|a| a.parse().unwrap()).collect();
        let at = windows::Win32::Foundation::LPARAM(n[1] << 16 | n[0]);
        unsafe {
            let w = FindWindowW(w!("Window Class"), w!("Twin Manager")).unwrap();
            for m in [WM_MOUSEMOVE, WM_LBUTTONDOWN, WM_LBUTTONUP] {
                PostMessageW(Some(w), m, Default::default(), at).unwrap();
                std::thread::sleep(std::time::Duration::from_millis(100));
            }
        }
        return;
    }
    if want == "cursor" {
        let mut p = Default::default();
        unsafe { GetCursorPos(&mut p).unwrap() };
        println!("{} {}", p.x, p.y);
        return;
    }
    // `size W H`: resizes the main window.
    if want == "size" {
        let n: Vec<i32> = std::env::args().skip(2).map(|a| a.parse().unwrap()).collect();
        unsafe {
            let w = FindWindowW(w!("Window Class"), w!("Twin Manager")).unwrap();
            SetWindowPos(w, None, 0, 0, n[0], n[1], SWP_NOMOVE | SWP_NOZORDER).unwrap();
        }
        return;
    }
    'wait: for _ in 0..300 {
        unsafe {
            let Ok(o) = FindWindowW(w!("TwinManagerOverlay"), None) else { continue };
            let mut b = None;
            while IsWindowVisible(o).as_bool() {
                let Ok(n) = FindWindowExW(Some(o), b, w!("BUTTON"), None) else { break };
                let mut t = [0; 64];
                let l = GetWindowTextW(n, &mut t) as usize;
                if String::from_utf16_lossy(&t[..l]).starts_with(&want) {
                    // Approving is ignored for a moment after a prompt appears.
                    std::thread::sleep(std::time::Duration::from_millis(900));
                    let _ = PostMessageW(Some(n), BM_CLICK, Default::default(), Default::default());
                    println!("clicked {want}");
                    break 'wait;
                }
                b = Some(n);
            }
        }
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
}
#[cfg(not(windows))]
fn main() {}
