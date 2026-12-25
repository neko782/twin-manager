//! The consent prompt and the always-visible "someone is watching" bar.
//!
//! A plain native window on its own thread, so it keeps working while the main window is
//! minimised or busy. It never takes keyboard focus: a stray Enter cannot approve anything.
use anyhow::Result;
use std::{cell::{Cell, RefCell}, sync::{Arc, atomic::{AtomicBool, Ordering}}, time::{Duration, Instant}};
use twin_core::host::{Ask, Host, Status};
use windows::{
    Win32::{
        Foundation::*,
        Graphics::Gdi::*,
        System::Diagnostics::Debug::MessageBeep,
        System::LibraryLoader::GetModuleHandleW,
        UI::{HiDpi::GetDpiForSystem, Input::KeyboardAndMouse::*, WindowsAndMessaging::*},
    },
    core::{HSTRING, w},
};

#[derive(Clone, Copy, PartialEq, Debug)]
enum Act {
    Yes(u64),
    No(u64),
    Stop,
    Pause(bool),
    Revoke,
}

#[derive(Clone, PartialEq, Default)]
struct View {
    text: String,
    buttons: Vec<(String, Act)>,
    color: u32,
    prompt: bool,
}

struct Ui {
    host: Arc<Host>,
    view: Option<View>,
    children: Vec<HWND>,
    font: HFONT,
    shown: Instant,
}

thread_local! {
    static UI: RefCell<Option<Ui>> = const { RefCell::new(None) };
    // Separate, because painting can call back into `proc` while UI is borrowed.
    static BRUSH: Cell<HBRUSH> = const { Cell::new(HBRUSH(std::ptr::null_mut())) };
}

const fn rgb(r: u32, g: u32, b: u32) -> u32 {
    r | g << 8 | b << 16
}

fn view(s: &Status) -> Option<View> {
    let b = |t: &str, a| (t.to_string(), a);
    if let Some(p) = &s.prompt {
        let mut buttons = vec![b(&format!("Don't allow ({})", p.seconds_left), Act::No(p.id)), b(&p.yes, Act::Yes(p.id))];
        if p.ask == Ask::Control {
            buttons.push(b("Stop sharing", Act::Stop));
        }
        return Some(View {
            text: format!("{}\n\n{}", p.title, p.text),
            buttons,
            color: rgb(31, 41, 55),
            prompt: true,
        });
    }
    let l = s.live.as_ref()?;
    let (text, color) = match (l.paused, l.control) {
        (true, _) => (format!("Paused: {} sees nothing", l.peer), rgb(75, 85, 99)),
        (_, true) => (format!("{} is IN CONTROL of this PC", l.peer), rgb(180, 83, 9)),
        _ => (format!("{} is watching your screen", l.peer), rgb(15, 118, 110)),
    };
    let mut buttons = vec![b("Stop", Act::Stop), b(if l.paused { "Resume" } else { "Pause" }, Act::Pause(!l.paused))];
    if l.control {
        buttons.push(b("Take back control", Act::Revoke));
    }
    Some(View { text, buttons, color, prompt: false })
}

fn act(h: &Arc<Host>, a: Act) {
    match a {
        Act::Yes(id) => h.answer(id, true),
        Act::No(id) => h.answer(id, false),
        Act::Stop => h.stop(),
        Act::Pause(p) => h.set_paused(p),
        Act::Revoke => h.revoke_control(),
    }
}

unsafe fn refresh(hwnd: HWND) {
    UI.with_borrow_mut(|ui| unsafe {
        let Some(ui) = ui else { return };
        let new = view(&ui.host.status());
        if new == ui.view {
            return;
        }
        let same_buttons = matches!((&new, &ui.view), (Some(a), Some(b)) if a.color == b.color && a.buttons.iter().map(|b| b.1).eq(b.buttons.iter().map(|b| b.1)));
        if same_buttons {
            // Only the countdown moved; keep the windows so a click in progress is not lost.
            if let (Some(a), Some(b)) = (&new, &ui.view) {
                let texts = |v: &View| std::iter::once(v.text.clone()).chain(v.buttons.iter().map(|b| b.0.clone())).collect::<Vec<_>>();
                for (c, (a, b)) in ui.children.iter().zip(texts(a).iter().zip(&texts(b))) {
                    if a != b {
                        let _ = SetWindowTextW(*c, &HSTRING::from(a));
                    }
                }
            }
            ui.view = new;
            return;
        }
        for c in ui.children.drain(..) {
            let _ = DestroyWindow(c);
        }
        ui.shown = Instant::now();
        let was_prompt = ui.view.as_ref().is_some_and(|v| v.prompt);
        ui.view = new;
        let Some(v) = &ui.view else {
            let _ = ShowWindow(hwnd, SW_HIDE);
            return;
        };
        let _ = DeleteObject(BRUSH.replace(CreateSolidBrush(COLORREF(v.color))).into());
        let px = |n: i32| n * GetDpiForSystem() as i32 / 96;
        let bw = |t: &str| px(30 + 8 * t.chars().count() as i32);
        let buttons: i32 = v.buttons.iter().map(|b| bw(&b.0) + px(8)).sum();
        let (width, height) = if v.prompt { (px(460), px(200)) } else { (px(470) + buttons, px(46)) };
        let child = |class, text: &str, style: u32, id: usize, r: [i32; 4]| {
            CreateWindowExW(
                WINDOW_EX_STYLE(0), class, &HSTRING::from(text), WS_CHILD | WS_VISIBLE | WINDOW_STYLE(style),
                r[0], r[1], r[2], r[3], Some(hwnd), Some(HMENU(id as *mut _)), None, None,
            )
        };
        let label = if v.prompt { [px(20), px(16), width - px(40), px(120)] } else { [px(16), px(13), px(446), px(24)] };
        // SS_NOPREFIX, plus SS_ENDELLIPSIS for the one-line bar.
        ui.children.extend(child(w!("STATIC"), &v.text, if v.prompt { 0x80 } else { 0x4080 }, 0, label));
        let mut x = width - buttons - px(12);
        for (i, (t, _)) in v.buttons.iter().enumerate() {
            let y = if v.prompt { height - px(48) } else { px(8) };
            ui.children.extend(child(w!("BUTTON"), t, 0, i + 1, [x, y, bw(t), px(30)]));
            x += bw(t) + px(8);
        }
        for c in &ui.children {
            SendMessageW(*c, WM_SETFONT, Some(WPARAM(ui.font.0 as usize)), Some(LPARAM(1)));
        }
        let left = (GetSystemMetrics(SM_CXSCREEN) - width) / 2;
        let _ = SetWindowPos(hwnd, Some(HWND_TOPMOST), left, if v.prompt { px(80) } else { 0 }, width, height, SWP_NOACTIVATE | SWP_SHOWWINDOW);
        let _ = InvalidateRect(Some(hwnd), None, true);
        if v.prompt && !was_prompt {
            let _ = MessageBeep(MB_ICONEXCLAMATION);
        }
    });
}

unsafe extern "system" fn proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    unsafe {
        match msg {
            WM_TIMER => {
                refresh(hwnd);
                // Other windows may push themselves in front; this one must always be seen.
                if IsWindowVisible(hwnd).as_bool() {
                    let _ = SetWindowPos(hwnd, Some(HWND_TOPMOST), 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE);
                }
                LRESULT(0)
            }
            WM_COMMAND => {
                let hit = UI.with_borrow(|ui| {
                    let ui = ui.as_ref()?;
                    let a = ui.view.as_ref()?.buttons.get((wp.0 & 0xffff).checked_sub(1)?)?.1;
                    // It can appear under a click that was meant for something else.
                    if matches!(a, Act::Yes(_)) && ui.shown.elapsed() < Duration::from_millis(700) {
                        return None;
                    }
                    Some((ui.host.clone(), a))
                });
                if let Some((h, a)) = hit {
                    act(&h, a);
                    refresh(hwnd);
                }
                LRESULT(0)
            }
            WM_HOTKEY => {
                if let Some(h) = UI.with_borrow(|u| u.as_ref().map(|u| u.host.clone())) {
                    h.set_enabled(false);
                    refresh(hwnd);
                }
                LRESULT(0)
            }
            WM_CTLCOLORSTATIC => {
                let dc = HDC(wp.0 as *mut _);
                SetTextColor(dc, COLORREF(0xffffff));
                SetBkMode(dc, TRANSPARENT);
                LRESULT(BRUSH.get().0 as isize)
            }
            WM_ERASEBKGND => {
                let mut r = RECT::default();
                let _ = GetClientRect(hwnd, &mut r);
                FillRect(HDC(wp.0 as *mut _), &r, BRUSH.get());
                LRESULT(1)
            }
            // Drag it by its background if it is in the way.
            WM_NCHITTEST => LRESULT(HTCAPTION as isize),
            WM_MOUSEACTIVATE => LRESULT(MA_NOACTIVATE as isize),
            // Closing it by any route means "stop", never "hide".
            WM_CLOSE => {
                if let Some(h) = UI.with_borrow(|u| u.as_ref().map(|u| u.host.clone())) {
                    h.stop();
                }
                LRESULT(0)
            }
            WM_DESTROY => {
                PostQuitMessage(0);
                LRESULT(0)
            }
            _ => DefWindowProcW(hwnd, msg, wp, lp),
        }
    }
}

pub fn run(host: &Arc<Host>, ready: &AtomicBool) -> Result<()> {
    unsafe {
        let instance: HINSTANCE = GetModuleHandleW(None)?.into();
        let class = w!("TwinManagerOverlay");
        RegisterClassW(&WNDCLASSW {
            lpfnWndProc: Some(proc),
            hInstance: instance,
            lpszClassName: class,
            hCursor: LoadCursorW(None, IDC_ARROW)?,
            ..Default::default()
        });
        let size = -(15 * GetDpiForSystem() as i32 / 96);
        let font = CreateFontW(size, 0, 0, 0, 600, 0, 0, 0, DEFAULT_CHARSET, OUT_DEFAULT_PRECIS, CLIP_DEFAULT_PRECIS, CLEARTYPE_QUALITY, 0, w!("Segoe UI"));
        UI.set(Some(Ui { host: host.clone(), view: None, children: vec![], font, shown: Instant::now() }));
        let hwnd = CreateWindowExW(
            WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE, class, w!("Twin Manager"), WS_POPUP | WS_CLIPCHILDREN,
            0, 0, 10, 10, None, None, Some(instance), None,
        )?;
        if let Err(e) = RegisterHotKey(Some(hwnd), 1, MOD_CONTROL | MOD_ALT | MOD_NOREPEAT, VK_F12.0 as u32) {
            eprintln!("hotkey: {e}");
        }
        SetTimer(Some(hwnd), 1, 100, None);
        ready.store(true, Ordering::Relaxed);
        // Sharing is on from the start, but only once prompts and the banner can be shown.
        host.set_enabled(true);
        let mut m = MSG::default();
        while GetMessageW(&mut m, None, 0, 0).as_bool() {
            let _ = TranslateMessage(&m);
            DispatchMessageW(&m);
        }
    }
    Ok(())
}
