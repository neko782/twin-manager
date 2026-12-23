pub mod capture;
pub mod encode;
pub mod input;
pub mod overlay;

use std::{sync::{Arc, atomic::{AtomicBool, Ordering}}, time::Duration};
use twin_core::host::Host;
use windows::Win32::UI::HiDpi::{DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetProcessDpiAwarenessContext};

pub fn dpi_aware() {
    unsafe {
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
    }
}

/// Starts the overlay, capture and input threads. The returned flag is true while the overlay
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
