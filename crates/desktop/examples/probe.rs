//! Test helper: pairs, watches, asks for control, types, and saves what it saw as PPM images.
//! With CLOUDFLARE set, the session goes through a tunnel.
//! Usage: probe <data dir> <code, or - for the last paired device> <output prefix, or pair-only> [command file]
//! The command file is followed like `tail -f`: `save NAME`, or a protocol message as JSON.
#[cfg(not(windows))]
#[path = "../src/decode.rs"]
mod decode;
#[cfg(not(windows))]
mod run {
use super::decode::{self, Decoder};
use std::{sync::Mutex, time::{Duration, Instant}};
use twin_core::{proto::*, viewer::*};

#[tokio::main]
pub async fn main() {
    let a: Vec<String> = std::env::args().collect();
    let name = std::env::var("VIEWER_NAME").unwrap_or("Test viewer".into());
    let v = Viewer::new(a[1].as_ref(), &name, true).unwrap();
    let t = Instant::now();
    let d = if a[2] == "-" { v.devices().pop().expect("nothing paired") } else { v.pair(&a[2], None, |n| println!("compare {n}")).await.unwrap().remove(0) };
    println!("paired with {} in {:?}", d.name, t.elapsed());
    if a[3] == "pair-only" {
        return;
    }
    if std::env::var_os("CLOUDFLARE").is_some() {
        v.set_cloudflare(&tokio::runtime::Handle::current(), true, || {}).unwrap();
        while !matches!(v.tunnel(), Some(twin_core::tunnel::State::Ready(_))) { tokio::time::sleep(Duration::from_millis(100)).await }
        println!("{:?}", v.tunnel());
    }
    let (tx, rx) = tokio::sync::mpsc::channel(64);
    let weak = tx.downgrade();
    let dec = Mutex::new((None::<Decoder>, 0u32, 0usize, None));
    let control = Mutex::new(false);
    let (last, t0) = (Mutex::new(String::new()), Instant::now());
    let codecs = decode::hardware();
    println!("hardware: {codecs:?}");
    let slow = || a.get(4).and_then(|c| std::fs::read_to_string(format!("{c}.kbps")).ok()).and_then(|s| s.trim().parse::<f64>().ok());
    let watch = v.watch(&d, codecs, true, String::new(), None, rx, |e| match e {
        Event::Video(f) => {
            let mut g = dec.lock().unwrap();
            g.1 += 1;
            g.2 += f.data.len();
            // Pretends the link only manages this many kbit/s.
            if let Some(k) = slow() { std::thread::sleep(Duration::from_secs_f64(f.data.len() as f64 / 125.0 / k)); }
            match decode::frame(&mut g.0, &f) {
                Ok(Some((w, h, px))) => g.3 = Some((w, h, px)),
                Ok(None) => println!("no picture for a frame"),
                Err(m) => { println!("decoder: {m:?}"); if let Some(t) = weak.upgrade() { let _ = t.try_send(m); } }
            }
            let d = format!("{:?} {}x{}", f.codec, f.width, f.height);
            let mut l = last.lock().unwrap();
            if *l != d { println!("{:.1}s now {d} hw={}", t0.elapsed().as_secs_f32(), g.0.as_ref().is_some_and(|d| d.hardware)); *l = d; }
            if let Some(t) = weak.upgrade() { let _ = t.try_send(Msg::Ack); }
        }
        Event::Control(c) => { *control.lock().unwrap() = c; println!("control {c}") }
        e => println!("{e:?}"),
    });
    let save = |n: &str| {
        let g = dec.lock().unwrap();
        println!("{n}: {} frames, {} KiB", g.1, g.2 / 1024);
        if let Some((w, h, px)) = &g.3 {
            std::fs::write(format!("{}-{n}.pam", a[3]), [format!("P7\nWIDTH {w}\nHEIGHT {h}\nDEPTH 4\nMAXVAL 255\nTUPLTYPE RGB_ALPHA\nENDHDR\n").as_bytes(), px].concat()).unwrap();
        }
    };
    let script = async {
        let s = |ms| tokio::time::sleep(Duration::from_millis(ms));
        while dec.lock().unwrap().3.is_none() { s(50).await }
        if let Some(file) = a.get(4) {
            let mut done = 0;
            loop {
                let text = std::fs::read_to_string(file).unwrap_or_default();
                for l in text.lines().skip(done) {
                    done += 1;
                    match l.strip_prefix("save ") {
                        Some(n) => save(n),
                        None => tx.send(serde_json::from_str(l).expect(l)).await.unwrap(),
                    }
                }
                s(30).await;
            }
        }
        s(1000).await;
        save("view");
        tx.send(Msg::RequestControl { message: String::new() }).await.unwrap();
        while !*control.lock().unwrap() { s(50).await }
        let b = |x, y, down| Msg::Input { e: InputEvent::Button { x, y, button: 0, down } };
        for m in [b(32768, 45000, true), b(32768, 45000, false)] { tx.send(m).await.unwrap() }
        s(500).await;
        tx.send(Msg::Input { e: InputEvent::Text { s: "hello from linux é 你好".into() } }).await.unwrap();
        tx.send(Msg::Input { e: InputEvent::Key { key: "Enter".into(), ctrl: false, alt: false, shift: false, win: false } }).await.unwrap();
        s(1500).await;
        save("control");
        std::future::pending::<()>().await
    };
    tokio::select! { _ = watch => {}, _ = script => {}, _ = tokio::time::sleep(Duration::from_secs(if a.len() > 4 { 600 } else { 40 })) => println!("timeout") }
}
}
#[cfg(not(windows))]
fn main() {
    run::main();
}
#[cfg(windows)]
fn main() {}
