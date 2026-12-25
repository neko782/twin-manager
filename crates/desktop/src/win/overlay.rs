//! The consent prompt and the always-visible "someone is watching" bar.
//!
//! A plain native window on its own thread, so it keeps working while the main window is
//! minimised or busy. It never takes keyboard focus: a stray Enter cannot approve anything.
use anyhow::Result;
use std::{cell::RefCell, sync::{Arc, atomic::{AtomicBool, Ordering}}, time::{Duration, Instant}};
use twin_core::host::{Ask, Host, Live, Status};
use windows::{
    Win32::{
        Foundation::*,
        Graphics::{Dwm::*, Gdi::*},
        System::Diagnostics::Debug::MessageBeep,
        System::LibraryLoader::GetModuleHandleW,
        UI::{Controls::{DRAWITEMSTRUCT, ODS_SELECTED}, HiDpi::GetDpiForSystem, Input::KeyboardAndMouse::*, WindowsAndMessaging::*},
    },
    core::{HSTRING, w},
};

#[derive(Clone, Copy, PartialEq, Debug)]
enum Act {
    Yes(u64, Ask),
    No(u64),
    Stop,
    Pause(bool),
    Revoke,
    /// Everything but watching.
    RevokeAll,
    Shrink,
}

#[derive(Clone, Copy, PartialEq)]
enum Kind {
    Prompt,
    Bar,
    /// The bar, minimised: only its colour is left. A click brings it back.
    Dot,
}

#[derive(Clone, PartialEq)]
struct Button {
    label: String,
    act: Act,
    fill: u32,
    ink: u32,
}

#[derive(Clone, PartialEq)]
struct View {
    kind: Kind,
    /// The state of the session, or the app's name.
    dot: u32,
    head: String,
    title: String,
    text: String,
    number: String,
    buttons: Vec<Button>,
    back: u32,
}

/// What is not in `Status`: how the current session came about, and what was done to the bar.
#[derive(Default)]
struct Track {
    /// Session and how much more than watching it had.
    seen: Option<(u64, usize)>,
    /// The last yes given here. Without one, a session was accepted automatically.
    yes: Option<(Ask, Instant)>,
    auto_view: bool,
    auto_control: bool,
    small: bool,
}

struct Ui {
    host: Arc<Host>,
    track: Track,
    view: Option<View>,
    children: Vec<HWND>,
    hover: HWND,
    shown: Instant,
    /// Where the bar was dragged to: the middle of its top edge.
    place: Option<POINT>,
    drag: Option<Drag>,
}

struct Drag {
    from: POINT,
    window: RECT,
    moved: bool,
}

#[derive(Clone, Copy)]
struct Fonts {
    small: HFONT,
    text: HFONT,
    strong: HFONT,
    title: HFONT,
    number: HFONT,
}

struct Text {
    at: RECT,
    text: String,
    font: HFONT,
    ink: u32,
}

#[derive(Default)]
struct Paint {
    back: u32,
    texts: Vec<Text>,
    dot: Option<(RECT, u32)>,
    buttons: Vec<Button>,
    hover: HWND,
}

thread_local! {
    static UI: RefCell<Option<Ui>> = const { RefCell::new(None) };
    // Separate, because painting can call back into `proc` while UI is borrowed.
    static PAINT: RefCell<Paint> = RefCell::new(Paint::default());
}

const fn rgb(r: u32, g: u32, b: u32) -> u32 {
    r | g << 8 | b << 16
}
/// `t` percent of the way from `a` to `b`.
fn mix(a: u32, b: u32, t: u32) -> u32 {
    let c = |s: u32| (((a >> s & 255) * (100 - t) + (b >> s & 255) * t) / 100) << s;
    c(0) | c(8) | c(16)
}
fn px(n: i32) -> i32 {
    n * unsafe { GetDpiForSystem() } as i32 / 96
}

const WHITE: u32 = 0xffffff;
const WATCHED: u32 = rgb(15, 118, 110);
const CONTROLLED: u32 = rgb(180, 83, 9);
const PAUSED: u32 = rgb(75, 85, 99);
const CARD: u32 = rgb(24, 32, 43);

fn state(l: &Live) -> (u32, String, &'static str) {
    match (l.paused, l.control) {
        (true, _) => (PAUSED, format!("Paused: {} sees nothing", l.peer), "Paused"),
        (_, true) => (CONTROLLED, format!("{} is controlling this PC", l.peer), "Controlled"),
        _ if !l.uses.is_empty() => (CONTROLLED, format!("{} is using your {}", l.peer, l.uses), "In use"),
        _ => (WATCHED, format!("{} is watching your screen", l.peer), "Watched"),
    }
}

fn view(s: &Status, t: &Track) -> Option<View> {
    let b = |label: &str, act, fill, ink| Button { label: label.into(), act, fill, ink };
    if let Some(p) = &s.prompt {
        let yes = if !matches!(p.ask, Ask::Pair | Ask::View) { CONTROLLED } else { rgb(13, 130, 120) };
        let mut buttons = vec![
            b(&format!("Don't allow ({})", p.seconds_left), Act::No(p.id), rgb(55, 65, 81), WHITE),
            b(&p.yes, Act::Yes(p.id, p.ask), yes, WHITE),
        ];
        // The prompt takes the place of the bar, so it also has to say that somebody is watching.
        let (dot, head) = match &s.live {
            Some(l) => {
                buttons.insert(0, b("Stop sharing", Act::Stop, rgb(110, 32, 32), WHITE));
                let (c, t, _) = state(l);
                (mix(c, WHITE, 25), t)
            }
            None => (rgb(45, 212, 191), "Twin Manager".into()),
        };
        // The number to compare when pairing stands on its own.
        let (text, number) = p.text.split_once("\n\n").unwrap_or((&p.text, ""));
        return Some(View { kind: Kind::Prompt, dot, head, title: p.title.clone(), text: text.into(), number: number.into(), buttons, back: CARD });
    }
    let l = s.live.as_ref()?;
    let (back, title, short) = state(l);
    let auto = if l.control || !l.extras.is_empty() { t.auto_control } else { t.auto_view };
    let new = |kind, title, text, buttons| Some(View { kind, dot: WHITE, head: String::new(), title, text, number: String::new(), buttons, back });
    if t.small {
        // Only read out by screen readers.
        return new(Kind::Dot, if auto { format!("{short} (automatic)") } else { short.into() }, String::new(), vec![]);
    }
    let also = format!("Also using: {}", l.uses);
    let notes = [
        (l.control && !l.extras.is_empty() && !l.paused, also.as_str()),
        (auto, "Accepted automatically"),
        (l.control && !l.paused, "Move your mouse to interrupt"),
        (l.sound && !l.paused, "Sound is shared"),
    ];
    let notes: Vec<&str> = notes.iter().filter(|n| n.0).map(|n| n.1).collect();
    let quiet = mix(back, 0, 28);
    let mut buttons = vec![
        b(if l.paused { "Resume" } else { "Pause" }, Act::Pause(!l.paused), quiet, WHITE),
        b("Stop", Act::Stop, WHITE, mix(back, 0, 15)),
        b("Make this small", Act::Shrink, back, WHITE),
    ];
    if !l.extras.is_empty() {
        buttons.insert(0, b("Take back", Act::RevokeAll, WHITE, mix(back, 0, 15)));
    } else if l.control {
        buttons.insert(0, b("Take back control", Act::Revoke, WHITE, mix(back, 0, 15)));
    }
    new(Kind::Bar, title, notes.join("  ·  "), buttons)
}

impl Track {
    fn update(&mut self, s: &Status) {
        let now = s.live.as_ref().map(|l| (l.id, l.control as usize + l.extras.len()));
        if now == self.seen {
            return;
        }
        let before = self.seen.filter(|b| now.is_some_and(|n| n.0 == b.0));
        // Starting can take a while after a yes, but one that led nowhere must not count for a later session.
        let said = |a| self.yes.is_some_and(|(y, t)| y == a && t.elapsed() < Duration::from_secs(30));
        let (view, control) = (said(Ask::View), [Ask::Control, Ask::Microphone, Ask::Camera, Ask::Shell].into_iter().any(said));
        if before.is_none() {
            self.auto_view = !view;
            self.small = false;
        }
        if now.map_or(0, |n| n.1) > before.map_or(0, |b| b.1) {
            self.auto_control = !control;
            self.small = false;
        }
        self.seen = now;
    }
}

impl Act {
    fn run(self, h: &Arc<Host>) {
        match self {
            Act::Yes(id, _) => h.answer(id, true),
            Act::No(id) => h.answer(id, false),
            Act::Stop => h.stop(),
            Act::Pause(p) => h.set_paused(p),
            Act::Revoke => h.revoke_control(),
            Act::RevokeAll => h.revoke_all(),
            Act::Shrink => {}
        }
    }
}

const WRAP: DRAW_TEXT_FORMAT = DRAW_TEXT_FORMAT(DT_WORDBREAK.0 | DT_EDITCONTROL.0 | DT_NOPREFIX.0);

/// Lays a view out. Everything is measured, because fonts, names and messages vary a lot.
/// Returns the window's size and the place of each button.
unsafe fn arrange(dc: HDC, f: &Fonts, v: &View) -> ((i32, i32), Vec<RECT>, Vec<Text>, RECT) {
    let measure = |font: HFONT, t: &str, max: i32| unsafe {
        if t.is_empty() {
            return (0, 0); // not something to give to DrawText
        }
        let old = SelectObject(dc, font.into());
        let mut r = RECT { right: max, ..Default::default() };
        DrawTextW(dc, &mut t.encode_utf16().collect::<Vec<_>>(), &mut r, WRAP | DT_CALCRECT);
        SelectObject(dc, old);
        (r.right.min(max), r.bottom)
    };
    let rect = |x, y, (w, h): (i32, i32)| RECT { left: x, top: y, right: x + w, bottom: y + h };
    let dot = |x, middle: i32, size: i32| rect(x, middle - size / 2, (size, size));
    let mut texts = vec![];
    let mut put = |x, y, size, t: &str, font, ink| {
        if !t.is_empty() {
            texts.push(Text { at: rect(x, y, size), text: t.into(), font, ink });
        }
    };
    let screen = unsafe { GetSystemMetrics(SM_CXSCREEN) };
    let high = px(if v.kind == Kind::Prompt { 36 } else { 30 });
    let wide: Vec<i32> = v.buttons.iter().map(|b| if b.act == Act::Shrink { high } else { measure(f.strong, &b.label, screen).0 + px(28) }).collect();
    let gap = px(8);
    let all = wide.iter().sum::<i32>() + gap * (wide.len() as i32 - 1).max(0);
    let row = |right: i32, y| {
        let mut x = right - all;
        wide.iter().map(|w| { let r = rect(x, y, (*w, high)); x += w + gap; r }).collect::<Vec<_>>()
    };
    match v.kind {
        Kind::Prompt => {
            let pad = px(24);
            let width = px(480).max(all + 2 * pad);
            let inner = width - 2 * pad;
            let mut y = px(20);
            let size = measure(f.small, &v.head, inner - px(16));
            let d = dot(pad, y + measure(f.small, "X", inner).1 / 2, px(8));
            put(pad + px(16), y, size, &v.head, f.small, rgb(156, 170, 188));
            y += size.1 + px(12);
            for (t, font, ink, below) in [(&v.title, f.title, WHITE, 8), (&v.text, f.text, rgb(209, 217, 228), 12), (&v.number, f.number, WHITE, 8)] {
                let size = measure(font, t, inner);
                put(pad, y, size, t, font, ink);
                y += size.1 + if t.is_empty() { 0 } else { px(below) };
            }
            y += px(10);
            ((width, y + high + px(20)), row(width - pad, y), texts, d)
        }
        Kind::Bar => {
            let (pad, lead) = (px(16), px(20));
            let max = px(440).min(screen - all - 3 * pad - lead - px(20)).max(px(120));
            let (a, b) = (measure(f.strong, &v.title, max), measure(f.small, &v.text, max));
            let tall = a.1 + b.1;
            let height = (tall + px(16)).max(px(48));
            let y = (height - tall) / 2;
            put(pad + lead, y, a, &v.title, f.strong, WHITE);
            put(pad + lead, y + a.1, b, &v.text, f.small, mix(v.back, WHITE, 85));
            let width = pad + lead + a.0.max(b.0) + px(20) + all + px(10);
            ((width, height), row(width - px(10), (height - high) / 2), texts, dot(pad, height / 2, px(10)))
        }
        Kind::Dot => {
            let size = px(20);
            let inner = size - 2 * px(6);
            ((size, size), vec![], texts, dot(px(6), size / 2, inner))
        }
    }
}

/// A smooth rounded rectangle, which GDI cannot draw by itself.
unsafe fn round(dc: HDC, r: &RECT, radius: i32, color: u32, back: u32) {
    unsafe {
        let b = CreateSolidBrush(COLORREF(color));
        FillRect(dc, r, b);
        let _ = DeleteObject(b.into());
        for (x, y) in (0..radius).flat_map(|x| (0..radius).map(move |y| (x, y))) {
            let far = |n: i32| (radius - n) as f32 - 0.5;
            let inside = (radius as f32 - far(x).hypot(far(y)) + 0.5).clamp(0.0, 1.0);
            if inside < 1.0 {
                let c = COLORREF(mix(back, color, (inside * 100.0) as u32));
                for x in [r.left + x, r.right - 1 - x] {
                    for y in [r.top + y, r.bottom - 1 - y] {
                        let _ = SetPixelV(dc, x, y, c);
                    }
                }
            }
        }
    }
}

/// Draws in memory first, so that nothing flashes.
unsafe fn buffered(dc: HDC, r: &RECT, draw: impl FnOnce(HDC)) {
    unsafe {
        let mem = CreateCompatibleDC(Some(dc));
        let bitmap = CreateCompatibleBitmap(dc, r.right, r.bottom);
        let old = SelectObject(mem, bitmap.into());
        SetBkMode(mem, TRANSPARENT);
        draw(mem);
        let _ = BitBlt(dc, 0, 0, r.right, r.bottom, Some(mem), 0, 0, SRCCOPY);
        SelectObject(mem, old);
        let _ = DeleteObject(bitmap.into());
        let _ = DeleteDC(mem);
    }
}

unsafe fn write(dc: HDC, t: &str, font: HFONT, ink: u32, mut at: RECT, how: DRAW_TEXT_FORMAT) {
    unsafe {
        let old = SelectObject(dc, font.into());
        SetTextColor(dc, COLORREF(ink));
        DrawTextW(dc, &mut t.encode_utf16().collect::<Vec<_>>(), &mut at, how);
        SelectObject(dc, old);
    }
}

unsafe fn paint(dc: HDC, r: &RECT) {
    PAINT.with_borrow(|p| unsafe {
        buffered(dc, r, |dc| {
            let b = CreateSolidBrush(COLORREF(p.back));
            FillRect(dc, r, b);
            let _ = DeleteObject(b.into());
            if let Some((d, c)) = &p.dot {
                round(dc, d, (d.right - d.left) / 2, *c, p.back);
            }
            for t in &p.texts {
                write(dc, &t.text, t.font, t.ink, t.at, WRAP);
            }
        });
    })
}

unsafe fn paint_button(d: &DRAWITEMSTRUCT, font: HFONT) {
    PAINT.with_borrow(|p| unsafe {
        let Some(b) = (d.CtlID as usize).checked_sub(1).and_then(|i| p.buttons.get(i)) else { return };
        let toward = if b.fill == WHITE { 0 } else { WHITE };
        let fill = match (d.itemState.0 & ODS_SELECTED.0 != 0, d.hwndItem == p.hover) {
            (true, _) => mix(b.fill, 0, 25),
            (_, true) => mix(b.fill, toward, 14),
            _ => b.fill,
        };
        let r = d.rcItem;
        buffered(d.hDC, &r, |dc| {
            round(dc, &r, px(7), fill, p.back);
            if b.act == Act::Shrink {
                let (x, y) = (r.right / 2, r.bottom / 2 + px(4));
                round(dc, &RECT { left: x - px(6), top: y, right: x + px(6), bottom: y + px(2) }, 0, b.ink, fill);
            } else {
                write(dc, &b.label, font, b.ink, r, DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX);
            }
        });
    })
}

/// Keeps a window of this size completely on the screen it is mostly on.
unsafe fn fit(x: i32, y: i32, w: i32, h: i32) -> (i32, i32) {
    unsafe {
        let m = MonitorFromPoint(POINT { x: x + w / 2, y: y + h / 2 }, MONITOR_DEFAULTTONEAREST);
        let mut i = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
        if !GetMonitorInfoW(m, &mut i).as_bool() {
            return (x, y);
        }
        let r = i.rcMonitor;
        (x.min(r.right - w).max(r.left), y.min(r.bottom - h).max(r.top))
    }
}

unsafe fn refresh(hwnd: HWND) {
    UI.with_borrow_mut(|ui| unsafe {
        let Some(ui) = ui else { return };
        let s = ui.host.status();
        ui.track.update(&s);
        let new = view(&s, &ui.track);
        if new == ui.view {
            return;
        }
        if let (Some(a), Some(b)) = (&new, &mut ui.view) {
            let count = |v: &View| { let mut v = v.clone(); v.buttons.iter_mut().for_each(|b| b.label.clear()); v };
            if count(a) == count(b) {
                // Only the countdown moved; keep the windows so a click in progress is not lost.
                PAINT.with_borrow_mut(|p| p.buttons = a.buttons.clone());
                for (c, (a, b)) in ui.children.iter().zip(a.buttons.iter().zip(&b.buttons)) {
                    if a != b {
                        let _ = SetWindowTextW(*c, &HSTRING::from(&a.label));
                        let _ = InvalidateRect(Some(*c), None, false);
                    }
                }
                ui.view = new;
                return;
            }
        }
        for c in ui.children.drain(..) {
            let _ = DestroyWindow(c);
        }
        ui.shown = Instant::now();
        ui.drag = None;
        let was_prompt = ui.view.as_ref().is_some_and(|v| v.kind == Kind::Prompt);
        ui.view = new;
        let Some(v) = &ui.view else {
            let _ = ShowWindow(hwnd, SW_HIDE);
            return;
        };
        let dc = GetDC(Some(hwnd));
        let ((w, h), rects, texts, dot) = arrange(dc, &fonts(), v);
        ReleaseDC(Some(hwnd), dc);
        PAINT.set(Paint { back: v.back, texts, dot: Some((dot, v.dot)), buttons: v.buttons.clone(), hover: HWND::default() });
        ui.hover = HWND::default();
        for (i, (b, r)) in v.buttons.iter().zip(rects).enumerate() {
            ui.children.extend(CreateWindowExW(
                WINDOW_EX_STYLE(0), w!("BUTTON"), &HSTRING::from(&b.label), WS_CHILD | WS_VISIBLE | WINDOW_STYLE(BS_OWNERDRAW as u32),
                r.left, r.top, r.right - r.left, r.bottom - r.top, Some(hwnd), Some(HMENU((i + 1) as *mut _)), None, None,
            ));
        }
        // For screen readers.
        let _ = SetWindowTextW(hwnd, &HSTRING::from([&v.title, &v.text, &v.number].map(|s| s.as_str()).join(" ").trim()));
        let middle = GetSystemMetrics(SM_CXSCREEN) / 2;
        let at = match (v.kind, ui.place) {
            (Kind::Prompt, _) => POINT { x: middle, y: px(80) },
            (_, Some(p)) => p,
            _ => POINT { x: middle, y: px(6) },
        };
        let (x, y) = fit(at.x - w / 2, at.y, w, h);
        // Windows 11 rounds the corners itself, and smoothly, but not enough for a dot.
        let corners = DWMWCP_ROUND;
        if v.kind == Kind::Dot {
            SetWindowRgn(hwnd, Some(CreateEllipticRgn(0, 0, w + 1, h + 1)), false);
        } else if windows_11() && DwmSetWindowAttribute(hwnd, DWMWA_WINDOW_CORNER_PREFERENCE, (&raw const corners).cast(), 4).is_ok() {
            SetWindowRgn(hwnd, None, false);
        } else {
            SetWindowRgn(hwnd, Some(CreateRoundRectRgn(0, 0, w + 1, h + 1, px(20), px(20))), false);
        }
        let _ = SetWindowPos(hwnd, Some(HWND_TOPMOST), x, y, w, h, SWP_NOACTIVATE | SWP_SHOWWINDOW | SWP_NOCOPYBITS);
        let _ = InvalidateRect(Some(hwnd), None, false);
        if v.kind == Kind::Prompt && !was_prompt {
            let _ = MessageBeep(MB_ICONEXCLAMATION);
        }
    });
}

fn windows_11() -> bool {
    static YES: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *YES.get_or_init(|| super::build_number() >= 22000)
}

fn fonts() -> Fonts {
    thread_local!(static FONTS: Fonts = {
        let f = |size, weight| unsafe {
            CreateFontW(-px(size), 0, 0, 0, weight, 0, 0, 0, DEFAULT_CHARSET, OUT_DEFAULT_PRECIS, CLIP_DEFAULT_PRECIS, CLEARTYPE_QUALITY, 0, w!("Segoe UI"))
        };
        Fonts { small: f(13, 400), text: f(16, 400), strong: f(15, 600), title: f(22, 600), number: f(34, 700) }
    });
    FONTS.with(|f| *f)
}

/// Whether another window covers part of this one. Putting this one in front all the time, needed or
/// not, would make Windows look at the mouse cursor again each time.
unsafe fn covered(hwnd: HWND) -> bool {
    unsafe {
        let (mut me, mut r, mut both) = (RECT::default(), RECT::default(), RECT::default());
        let _ = GetWindowRect(hwnd, &mut me);
        let mut above = hwnd;
        while let Ok(w) = GetWindow(above, GW_HWNDPREV) {
            above = w;
            let mut cloaked = 0u32;
            let _ = DwmGetWindowAttribute(w, DWMWA_CLOAKED, (&raw mut cloaked).cast(), 4);
            if IsWindowVisible(w).as_bool() && cloaked == 0 && GetWindowRect(w, &mut r).is_ok() && IntersectRect(&mut both, &me, &r).as_bool() {
                return true;
            }
        }
        // Somebody may also have taken away that it stays in front.
        GetWindowLongW(hwnd, GWL_EXSTYLE) as u32 & WS_EX_TOPMOST.0 == 0
    }
}

/// Ten times a second: always in front, always on the screen, and buttons that light up under the mouse.
unsafe fn tend(hwnd: HWND) {
    unsafe {
        let mut p = POINT::default();
        let _ = GetCursorPos(&mut p);
        let under = WindowFromPoint(p);
        let Some((dragging, old, new)) = UI.with_borrow_mut(|ui| {
            let ui = ui.as_mut().filter(|u| u.view.is_some())?;
            let new = ui.children.iter().copied().find(|c| *c == under).unwrap_or_default();
            Some((ui.drag.is_some(), std::mem::replace(&mut ui.hover, new), new))
        }) else { return };
        if old != new {
            PAINT.with_borrow_mut(|p| p.hover = new);
            for h in [old, new].into_iter().filter(|h| !h.is_invalid()) {
                let _ = InvalidateRect(Some(h), None, false);
            }
        }
        if !IsWindowVisible(hwnd).as_bool() {
            let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
        }
        if covered(hwnd) {
            let _ = SetWindowPos(hwnd, Some(HWND_TOPMOST), 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE);
        }
        let mut r = RECT::default();
        if !dragging && GetWindowRect(hwnd, &mut r).is_ok() {
            let (x, y) = fit(r.left, r.top, r.right - r.left, r.bottom - r.top);
            if (x, y) != (r.left, r.top) {
                let _ = SetWindowPos(hwnd, None, x, y, 0, 0, SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE);
            }
        }
    }
}

/// Moves the window along with the mouse. Windows' own way needs an active window to look right.
unsafe fn drag(hwnd: HWND) {
    unsafe {
        let mut p = POINT::default();
        let _ = GetCursorPos(&mut p);
        let to = UI.with_borrow_mut(|ui| {
            let ui = ui.as_mut()?;
            let d = ui.drag.as_mut()?;
            let (dx, dy) = (p.x - d.from.x, p.y - d.from.y);
            d.moved |= dx.abs().max(dy.abs()) > px(4);
            if !d.moved {
                return None;
            }
            let (w, h) = (d.window.right - d.window.left, d.window.bottom - d.window.top);
            let (x, y) = fit(d.window.left + dx, d.window.top + dy, w, h);
            if ui.view.as_ref().is_some_and(|v| v.kind != Kind::Prompt) {
                ui.place = Some(POINT { x: x + w / 2, y });
            }
            Some((x, y))
        });
        if let Some((x, y)) = to {
            let _ = SetWindowPos(hwnd, None, x, y, 0, 0, SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE);
        }
    }
}

unsafe extern "system" fn proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    let host = || UI.with_borrow(|u| u.as_ref().map(|u| u.host.clone()));
    unsafe {
        match msg {
            WM_TIMER => {
                refresh(hwnd);
                tend(hwnd);
                LRESULT(0)
            }
            WM_COMMAND if (wp.0 >> 16) as u32 & 0xffff == BN_CLICKED => {
                let hit = UI.with_borrow_mut(|ui| {
                    let ui = ui.as_mut()?;
                    let a = ui.view.as_ref()?.buttons.get((wp.0 & 0xffff).checked_sub(1)?)?.act;
                    match a {
                        // It can appear under a click that was meant for something else.
                        Act::Yes(..) if ui.shown.elapsed() < Duration::from_millis(700) => return None,
                        Act::Yes(_, ask) => ui.track.yes = Some((ask, Instant::now())),
                        Act::Shrink => ui.track.small = true,
                        _ => {}
                    }
                    Some((ui.host.clone(), a))
                });
                if let Some((h, a)) = hit {
                    a.run(&h);
                    refresh(hwnd);
                }
                LRESULT(0)
            }
            WM_HOTKEY => {
                if let Some(h) = host() {
                    h.stop(); // also ends accepting automatically
                    h.set_enabled(false);
                    refresh(hwnd);
                }
                LRESULT(0)
            }
            WM_DRAWITEM => {
                paint_button(&*(lp.0 as *const DRAWITEMSTRUCT), fonts().strong);
                LRESULT(1)
            }
            WM_ERASEBKGND => LRESULT(1),
            WM_PAINT => {
                let mut p = PAINTSTRUCT::default();
                let dc = BeginPaint(hwnd, &mut p);
                let mut r = RECT::default();
                let _ = GetClientRect(hwnd, &mut r);
                paint(dc, &r);
                let _ = EndPaint(hwnd, &p);
                LRESULT(0)
            }
            // Drag it by its background if it is in the way.
            WM_LBUTTONDOWN => {
                let mut d = Drag { from: POINT::default(), window: RECT::default(), moved: false };
                let _ = GetCursorPos(&mut d.from);
                let _ = GetWindowRect(hwnd, &mut d.window);
                SetCapture(hwnd);
                UI.with_borrow_mut(|u| if let Some(u) = u { u.drag = Some(d) });
                LRESULT(0)
            }
            WM_MOUSEMOVE => {
                drag(hwnd);
                LRESULT(0)
            }
            WM_LBUTTONUP => {
                drag(hwnd);
                UI.with_borrow_mut(|u| {
                    let Some(u) = u else { return };
                    if u.drag.take().is_some_and(|d| !d.moved) && u.view.as_ref().is_some_and(|v| v.kind == Kind::Dot) {
                        u.track.small = false;
                    }
                });
                let _ = ReleaseCapture();
                refresh(hwnd);
                LRESULT(0)
            }
            WM_CAPTURECHANGED => {
                UI.with_borrow_mut(|u| if let Some(u) = u { u.drag = None });
                LRESULT(0)
            }
            WM_MOUSEACTIVATE => LRESULT(MA_NOACTIVATE as isize),
            // Closing it by any route means "stop", never "hide".
            WM_CLOSE => {
                if let Some(h) = host() {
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
        UI.set(Some(Ui {
            host: host.clone(), track: Track::default(), view: None, children: vec![], hover: HWND::default(), shown: Instant::now(), place: None, drag: None,
        }));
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
            // Clicking a button can still give it the focus. The keyboard must never press one.
            if !(WM_KEYFIRST..=WM_KEYLAST).contains(&m.message) {
                DispatchMessageW(&m);
            }
        }
    }
    Ok(())
}
