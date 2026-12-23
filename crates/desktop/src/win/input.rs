//! Performs the viewer's mouse and keyboard input.
use twin_core::proto::InputEvent;
use windows::Win32::{
    Foundation::POINT,
    System::Threading::GetCurrentProcessId,
    UI::{Input::KeyboardAndMouse::*, WindowsAndMessaging::*},
};

#[derive(Default)]
pub struct Injector {
    held: [bool; 3],
}

const BUTTONS: [(MOUSE_EVENT_FLAGS, MOUSE_EVENT_FLAGS); 3] = [
    (MOUSEEVENTF_LEFTDOWN, MOUSEEVENTF_LEFTUP),
    (MOUSEEVENTF_RIGHTDOWN, MOUSEEVENTF_RIGHTUP),
    (MOUSEEVENTF_MIDDLEDOWN, MOUSEEVENTF_MIDDLEUP),
];

fn ours(w: windows::Win32::Foundation::HWND) -> bool {
    let mut pid = 0;
    unsafe {
        GetWindowThreadProcessId(w, Some(&mut pid));
        pid == GetCurrentProcessId()
    }
}

fn mouse(x: u16, y: u16, flags: MOUSE_EVENT_FLAGS, data: i32) -> INPUT {
    INPUT {
        r#type: INPUT_MOUSE,
        Anonymous: INPUT_0 {
            mi: MOUSEINPUT { dx: x as i32, dy: y as i32, mouseData: data as u32, dwFlags: flags, time: 0, dwExtraInfo: 0 },
        },
    }
}
fn at(x: u16, y: u16) -> INPUT {
    mouse(x, y, MOUSEEVENTF_MOVE | MOUSEEVENTF_ABSOLUTE, 0)
}
fn vk(k: VIRTUAL_KEY, up: bool) -> INPUT {
    let extended = matches!(k.0, 0x21..=0x28 | 0x2D | 0x2E | 0x5B);
    let mut f = KEYBD_EVENT_FLAGS(0);
    if up {
        f |= KEYEVENTF_KEYUP;
    }
    if extended {
        f |= KEYEVENTF_EXTENDEDKEY;
    }
    let scan = unsafe { MapVirtualKeyW(k.0 as u32, MAPVK_VK_TO_VSC) } as u16;
    INPUT { r#type: INPUT_KEYBOARD, Anonymous: INPUT_0 { ki: KEYBDINPUT { wVk: k, wScan: scan, dwFlags: f, time: 0, dwExtraInfo: 0 } } }
}
fn send(i: &[INPUT]) {
    unsafe {
        SendInput(i, size_of::<INPUT>() as i32);
    }
}

pub fn key_code(name: &str) -> Option<VIRTUAL_KEY> {
    let b = name.as_bytes();
    if let [c @ (b'A'..=b'Z' | b'0'..=b'9')] = b {
        return Some(VIRTUAL_KEY(*c as u16));
    }
    if let Some(n) = name.strip_prefix('F').and_then(|n| n.parse::<u16>().ok()).filter(|n| (1..=12).contains(n)) {
        return Some(VIRTUAL_KEY(VK_F1.0 + n - 1));
    }
    Some(match name {
        "Enter" => VK_RETURN,
        "Backspace" => VK_BACK,
        "Tab" => VK_TAB,
        "Escape" => VK_ESCAPE,
        "Space" => VK_SPACE,
        "Delete" => VK_DELETE,
        "Insert" => VK_INSERT,
        "Home" => VK_HOME,
        "End" => VK_END,
        "PageUp" => VK_PRIOR,
        "PageDown" => VK_NEXT,
        "Up" => VK_UP,
        "Down" => VK_DOWN,
        "Left" => VK_LEFT,
        "Right" => VK_RIGHT,
        "Win" => VK_LWIN,
        "Plus" => VK_OEM_PLUS,
        "Minus" => VK_OEM_MINUS,
        "Comma" => VK_OEM_COMMA,
        "Period" => VK_OEM_PERIOD,
        _ => return None,
    })
}

impl Injector {
    /// The viewer may never operate this app: that would let it approve its own requests.
    pub fn apply(&mut self, e: InputEvent) {
        match e {
            InputEvent::Move { x, y } => send(&[at(x, y)]),
            InputEvent::Button { x, y, button, down } => {
                let Some(&(d, u)) = BUTTONS.get(button as usize) else { return };
                send(&[at(x, y)]);
                if down {
                    let (w, h) = unsafe { (GetSystemMetrics(SM_CXSCREEN), GetSystemMetrics(SM_CYSCREEN)) };
                    let p = POINT { x: (x as i64 * w as i64 / 65536) as i32, y: (y as i64 * h as i64 / 65536) as i32 };
                    if ours(unsafe { WindowFromPoint(p) }) {
                        return;
                    }
                }
                if down != self.held[button as usize] {
                    self.held[button as usize] = down;
                    send(&[mouse(0, 0, if down { d } else { u }, 0)]);
                }
            }
            InputEvent::Wheel { x, y, dx, dy } => {
                send(&[at(x, y)]);
                if dy != 0 {
                    send(&[mouse(0, 0, MOUSEEVENTF_WHEEL, dy as i32)]);
                }
                if dx != 0 {
                    send(&[mouse(0, 0, MOUSEEVENTF_HWHEEL, dx as i32)]);
                }
            }
            InputEvent::Key { key, ctrl, alt, shift, win } => {
                if ours(unsafe { GetForegroundWindow() }) {
                    return;
                }
                let Some(k) = key_code(&key) else { return };
                let mods: Vec<_> = [(ctrl, VK_CONTROL), (alt, VK_MENU), (shift, VK_SHIFT), (win, VK_LWIN)]
                    .into_iter().filter(|m| m.0).map(|m| m.1).collect();
                let mut i: Vec<INPUT> = mods.iter().map(|m| vk(*m, false)).collect();
                i.extend([vk(k, false), vk(k, true)]);
                i.extend(mods.iter().rev().map(|m| vk(*m, true)));
                send(&i);
            }
            InputEvent::Text { s } => {
                if ours(unsafe { GetForegroundWindow() }) {
                    return;
                }
                let i: Vec<INPUT> = s
                    .chars().filter(|c| !c.is_control()).collect::<String>()
                    .encode_utf16()
                    .flat_map(|u| [KEYEVENTF_UNICODE, KEYEVENTF_UNICODE | KEYEVENTF_KEYUP].map(|f| INPUT {
                        r#type: INPUT_KEYBOARD,
                        Anonymous: INPUT_0 { ki: KEYBDINPUT { wVk: VIRTUAL_KEY(0), wScan: u, dwFlags: f, time: 0, dwExtraInfo: 0 } },
                    }))
                    .collect();
                if !i.is_empty() {
                    send(&i);
                }
            }
            InputEvent::ReleaseAll => {
                for (held, (_, up)) in self.held.iter_mut().zip(BUTTONS) {
                    if std::mem::take(held) {
                        send(&[mouse(0, 0, up, 0)]);
                    }
                }
            }
        }
    }
}
