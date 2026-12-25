pub mod camera;
pub mod capture;
pub mod encode;
pub mod input;
pub mod local;
pub mod overlay;
pub mod sound;

use std::{sync::{Arc, atomic::{AtomicBool, Ordering}}, time::Duration};
use twin_core::host::Host;
use windows::{
    Win32::{System::Registry::*, UI::HiDpi::{DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetProcessDpiAwarenessContext}},
    core::{GUID, HSTRING, PCWSTR, w},
};

pub fn dpi_aware() {
    unsafe {
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
    }
}

fn text(root: HKEY, key: PCWSTR, name: PCWSTR) -> Option<String> {
    let mut v = [0u16; 64];
    let mut len = size_of_val(&v) as u32;
    unsafe { RegGetValueW(root, key, name, RRF_RT_REG_SZ, None, Some(v.as_mut_ptr().cast()), Some(&mut len)) }.ok().ok()?;
    Some(String::from_utf16_lossy(&v[..(len as usize / 2).checked_sub(1)?]))
}

pub fn build_number() -> u32 {
    text(HKEY_LOCAL_MACHINE, w!(r"SOFTWARE\Microsoft\Windows NT\CurrentVersion"), w!("CurrentBuildNumber")).and_then(|t| t.parse().ok()).unwrap_or(0)
}

/// Text that changes with every restart, or is empty if that cannot be told. It is kept in a registry
/// key that Windows only holds in memory. Signing out also removes it, which is on the safe side.
pub fn boot_id() -> String {
    const KEY: PCWSTR = w!(r"Software\TwinManagerThisStart");
    let make = || -> windows::core::Result<()> {
        unsafe {
            let mut key = HKEY::default();
            RegCreateKeyExW(HKEY_CURRENT_USER, KEY, None, None, REG_OPTION_VOLATILE, KEY_WRITE, None, &mut key, None).ok()?;
            let id = HSTRING::from(format!("{:?}", GUID::new()?));
            let r = RegSetKeyValueW(key, None, w!("Id"), REG_SZ.0, Some(id.as_ptr().cast()), (id.len() as u32 + 1) * 2);
            let _ = RegCloseKey(key);
            r.ok()
        }
    };
    let read = || text(HKEY_CURRENT_USER, KEY, w!("Id")).filter(|t| !t.is_empty());
    read().or_else(|| make().ok().and_then(|()| read())).unwrap_or_default()
}

/// Starts the overlay, capture, sound and input threads. The returned flag is true while the overlay
/// works; without it nobody could see prompts or that they are being watched, so sharing is cut.
pub fn start(host: Arc<Host>) -> Arc<AtomicBool> {
    let ready = Arc::new(AtomicBool::new(false));
    let (h, r) = (host.clone(), ready.clone());
    std::thread::spawn(move || {
        struct Guard(Arc<Host>, Arc<AtomicBool>);
        impl Drop for Guard {
            fn drop(&mut self) {
                self.1.store(false, Ordering::Relaxed);
                self.0.set_enabled(false);
            }
        }
        let g = Guard(h, r);
        if let Err(e) = overlay::run(&g.0, &g.1) {
            eprintln!("overlay: {e}");
        }
    });
    let h = host.clone();
    std::thread::spawn(move || {
        let mut injector = input::Injector::default();
        loop {
            if let Some(e) = h.next_input(Duration::from_secs(1)) {
                injector.apply(e);
            }
        }
    });
    let h = host.clone();
    std::thread::spawn(move || local::run(&h));
    let h = host.clone();
    std::thread::spawn(move || sound::run(&h, false));
    let h = host.clone();
    std::thread::spawn(move || sound::run(&h, true));
    let h = host.clone();
    std::thread::spawn(move || camera::run(&h));
    host.set_extras(&twin_core::proto::Extra::ALL);
    std::thread::spawn(move || {
        let hardware = encode::hardware();
        host.set_encoders(hardware.clone());
        loop {
            match host.status().live {
                Some(l) => {
                    if let Err(e) = capture::run(&host, l.id, &hardware) {
                        host.fail(&format!("Screen capture failed: {e}"));
                    }
                }
                None => std::thread::sleep(Duration::from_millis(100)),
            }
        }
    });
    ready
}
