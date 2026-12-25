//! Test helper (Windows): the real overlay, capture and input code without the main window.
//! Usage: winhost <data dir> [extras]. Prints a pairing code. Prompts still have to be answered on screen.
#[cfg(windows)]
#[path = "../src/win/mod.rs"]
mod win;
#[cfg(windows)]
fn main() {
    use std::time::Duration;
    win::dpi_aware();
    let rt = tokio::runtime::Runtime::new().unwrap();
    let h = twin_core::host::Host::new(rt.handle().clone(), std::path::Path::new(&std::env::args().nth(1).unwrap()), "Wine PC", false, true, &win::boot_id()).unwrap();
    let ready = win::start(h.clone());
    for _ in 0..100 { if ready.load(std::sync::atomic::Ordering::Relaxed) { break } std::thread::sleep(Duration::from_millis(100)); }
    assert!(ready.load(std::sync::atomic::Ordering::Relaxed), "overlay failed");
    // `extras` as the second argument: microphone, camera and commands may be asked for.
    if std::env::args().nth(2).is_some() { twin_core::proto::Extra::ALL.into_iter().for_each(|x| h.allow_extra(x, true)); }
    h.set_enabled(true);
    while !h.status().online { std::thread::sleep(Duration::from_millis(50)); }
    h.start_pairing();
    println!("CODE {}", h.status().pairing_code.unwrap());
    let mut last = String::new();
    for _ in 0..6000 {
        let s = h.status();
        // Another code once somebody has used the last one.
        if s.pairing_code.is_none() && s.prompt.is_none() && s.live.is_some() { h.start_pairing(); println!("CODE {}", h.status().pairing_code.unwrap_or_default()); }
        let t = format!("enabled={} prompt={:?} live={:?}", s.enabled, s.prompt.map(|p| p.ask), s.live);
        if t != last { println!("{t}"); last = t; }
        std::thread::sleep(Duration::from_millis(50));
    }
}
#[cfg(not(windows))]
fn main() {}
