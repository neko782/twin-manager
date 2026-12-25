//! `twin-manager mcp`: lets agents watch and use paired devices, over the Model Context Protocol on
//! standard input and output. It is one more viewer with its own identity, so a device asks for it
//! like for anybody else, shows the same bar, and can remove it without affecting the app.
use crate::decode::{self, Decoder};
use anyhow::{Context, Result, anyhow, bail, ensure};
use data_encoding::BASE64;
use image::{ExtendedColorType, RgbImage, codecs::jpeg::JpegEncoder, imageops};
use serde_json::{Value, json};
use std::{collections::HashMap, io::{BufRead, Write}, path::PathBuf, sync::{Arc, Mutex, MutexGuard}, time::Duration};
use tokio::{sync::{Notify, mpsc}, time::{Instant, sleep}};
use twin_core::{proto::{Extra, InputEvent, Msg}, viewer::{Event, Viewer, names}};

/// Longest side of a picture for an agent; more only costs.
const SIDE: u32 = 1568;
const OUTPUT_LIMIT: usize = 100_000;

#[derive(Default)]
struct Live {
    accepted: bool,
    android: bool,
    control: bool,
    paused: bool,
    offers: Vec<Extra>,
    extras: Vec<Extra>,
    /// The newest answer to a request, for whoever waits.
    denied: Vec<&'static str>,
    picture: Option<decode::Picture>,
    camera: Option<Vec<u8>>,
    /// Being recorded: from the microphone or not, and what came in.
    record: Option<(bool, Vec<i16>)>,
    output: HashMap<u64, (String, Option<(Option<i32>, String)>)>,
    ended: Option<String>,
    /// Size of the last screenshot, which coordinates refer to.
    shot: (u32, u32),
}

struct Session {
    name: String,
    tx: mpsc::Sender<Msg>,
    live: Mutex<Live>,
    news: Notify,
}

impl Session {
    fn lock(&self) -> MutexGuard<'_, Live> {
        self.live.lock().unwrap_or_else(|e| e.into_inner())
    }
    async fn send(&self, m: Msg) -> Result<()> {
        self.tx.send(m).await.ok().context("The session is over")
    }
    /// Waits until `f` finds something. An ended session is an error.
    async fn until<T>(&self, wait: Duration, what: &str, mut f: impl FnMut(&mut Live) -> Option<T>) -> Result<T> {
        let end = Instant::now() + wait;
        loop {
            let news = self.news.notified();
            tokio::pin!(news);
            news.as_mut().enable();
            {
                let mut l = self.lock();
                if let Some(v) = f(&mut l) {
                    return Ok(v);
                }
                if let Some(e) = &l.ended {
                    bail!("The session is over: {e}");
                }
            }
            if tokio::time::timeout_at(end, news).await.is_err() {
                bail!("{what}");
            }
        }
    }

    fn event(&self, decoder: &Mutex<Option<Decoder>>, e: Event) -> Option<Msg> {
        if let Event::Video(f) = &e {
            let r = decode::frame(&mut decoder.lock().unwrap(), f);
            let mut l = self.lock();
            let reply = match r {
                Ok(p) => {
                    if p.is_some() && !l.paused {
                        l.picture = p;
                    }
                    Msg::Ack
                }
                Err(m) => m,
            };
            drop(l);
            self.news.notify_waiters();
            return Some(reply);
        }
        let mut l = self.lock();
        match e {
            Event::Accepted { android, offers, .. } => {
                l.accepted = true;
                l.android = android;
                l.offers = offers;
            }
            Event::Offers(o) => l.offers = o,
            Event::Control(on) => l.control = on,
            Event::ControlDenied => l.denied.push("control"),
            Event::Extra(x, on) => {
                l.extras.retain(|e| *e != x);
                if on {
                    l.extras.push(x);
                }
            }
            Event::ExtraDenied(x) => l.denied.push(word(x)),
            Event::Paused(p) => {
                l.paused = p;
                l.picture = None;
            }
            Event::Camera(j) => l.camera = Some(j),
            Event::Sound(p) | Event::Microphone(p) if l.record.is_none() => drop(p),
            Event::Sound(p) => if let Some((false, r)) = &mut l.record { r.extend(p) },
            Event::Microphone(p) => if let Some((true, r)) = &mut l.record { r.extend(p) },
            Event::Output { id, text } => if let Some(o) = l.output.get_mut(&id) {
                o.0 += &text;
                if o.0.len() > 2 * OUTPUT_LIMIT {
                    let cut = o.0.ceil_char_boundary(o.0.len() - OUTPUT_LIMIT);
                    o.0.drain(..cut);
                }
            },
            Event::Exit { id, code, dir } => if let Some(o) = l.output.get_mut(&id) { o.1 = Some((code, dir)) },
            Event::Ended(r) => l.ended = Some(r),
            Event::Video(_) => {}
        }
        drop(l);
        self.news.notify_waiters();
        None
    }
}

fn word(x: Extra) -> &'static str {
    match x {
        Extra::Microphone => "microphone",
        Extra::Camera => "camera",
        Extra::Shell => "shell",
    }
}

struct Server {
    viewer: Arc<Viewer>,
    session: Mutex<Option<Arc<Session>>>,
    next: std::sync::atomic::AtomicU64,
}

fn text(t: impl Into<String>) -> Value {
    json!([{ "type": "text", "text": t.into() }])
}

fn jpeg(i: &RgbImage) -> Result<Value> {
    let mut out = vec![];
    JpegEncoder::new_with_quality(&mut out, 80).encode(i, i.width(), i.height(), ExtendedColorType::Rgb8)?;
    Ok(json!({ "type": "image", "mimeType": "image/jpeg", "data": BASE64.encode(&out) }))
}

/// The size a picture gets for an agent.
fn fit(w: u32, h: u32) -> (u32, u32) {
    let k = (SIDE as f32 / w.max(h) as f32).min(1.0);
    (((w as f32 * k) as u32).max(1), ((h as f32 * k) as u32).max(1))
}

/// 48 kHz stereo to a 16 kHz mono file: enough for speech, a sixth of the size.
fn wav(pcm: &[i16]) -> Vec<u8> {
    let mono: Vec<u8> = pcm.chunks_exact(6).flat_map(|s| ((s.iter().map(|s| *s as i32).sum::<i32>() / 6) as i16).to_le_bytes()).collect();
    let mut w = b"RIFF".to_vec();
    w.extend((36 + mono.len() as u32).to_le_bytes());
    w.extend(b"WAVEfmt \x10\0\0\0\x01\0\x01\0");
    w.extend(16_000u32.to_le_bytes());
    w.extend(32_000u32.to_le_bytes());
    w.extend(b"\x02\0\x10\0data");
    w.extend((mono.len() as u32).to_le_bytes());
    w.extend(mono);
    w
}

/// "ctrl+shift+a" or "Enter", in the words the other side knows.
fn key(s: &str) -> Result<InputEvent> {
    let (mut ctrl, mut alt, mut shift, mut win, mut key) = (false, false, false, false, None);
    for p in s.split('+').map(str::trim).filter(|p| !p.is_empty()) {
        match p.to_lowercase().as_str() {
            "ctrl" | "control" => ctrl = true,
            "alt" => alt = true,
            "shift" => shift = true,
            "win" | "super" | "meta" | "cmd" => win = true,
            _ if key.is_some() => bail!("Only one key at a time, besides ctrl, alt, shift and win"),
            l => key = Some(match l {
                "return" => "Enter".into(),
                "esc" => "Escape".into(),
                "del" => "Delete".into(),
                "arrowup" => "Up".into(),
                "arrowdown" => "Down".into(),
                "arrowleft" => "Left".into(),
                "arrowright" => "Right".into(),
                "pageup" | "pgup" => "PageUp".into(),
                "pagedown" | "pgdn" => "PageDown".into(),
                "home_screen" | "homescreen" => "HomeScreen".into(),
                l => l.chars().take(1).flat_map(char::to_uppercase).chain(l.chars().skip(1)).collect(),
            }),
        }
    }
    if key.is_none() && win {
        (win, key) = (false, Some("Win".to_string()));
    }
    Ok(InputEvent::Key { key: key.context("No key was named")?, ctrl, alt, shift, win })
}

fn tools() -> Value {
    let t = |name: &str, about: &str, props: Value, need: &[&str]| json!({
        "name": name, "description": about, "inputSchema": { "type": "object", "properties": props, "required": need },
    });
    let (s, n, b) = (|d: &str| json!({ "type": "string", "description": d }), |d: &str| json!({ "type": "number", "description": d }), |d: &str| json!({ "type": "boolean", "description": d }));
    json!([
        t("devices", "Lists the paired devices and the state of the current session.", json!({}), &[]),
        t("connect", "Asks a paired device to share its screen and waits for the person there to answer (up to about a minute). Ends any other session.",
            json!({ "device": s("Its name or key; may be left out if only one is paired"), "message": s("Shown to the person, up to 160 characters. Say who you are and why you ask.") }), &[]),
        t("disconnect", "Ends the session.", json!({}), &[]),
        t("request", "Asks for more than watching and waits for the person's answer. Each has to be allowed once per session: control (mouse, touch, keyboard), microphone, camera, shell (commands).",
            json!({ "what": { "type": "string", "enum": ["control", "microphone", "camera", "shell"] }, "message": s("Shown to the person: what you want to do") }), &["what"]),
        t("release", "Gives back what was allowed by `request`. Do this as soon as it is no longer needed.",
            json!({ "what": { "type": "string", "enum": ["control", "microphone", "camera", "shell"] } }), &["what"]),
        t("screenshot", "The screen as it is now. Coordinates for the other tools are pixels in this picture.", json!({ "wait_ms": n("Wait this long first, for something to finish. Default 300.") }), &[]),
        t("click", "Clicks, or taps on a phone. Needs control. If the person there uses the device themselves, remote input is ignored for a moment: check with a screenshot.",
            json!({ "x": n("From the left"), "y": n("From the top"), "button": { "type": "string", "enum": ["left", "right", "middle"] }, "double": b("Double click") }), &["x", "y"]),
        t("drag", "Presses at one point, moves to another and lets go. On a phone this swipes. Needs control.",
            json!({ "from_x": n(""), "from_y": n(""), "to_x": n(""), "to_y": n("") }), &["from_x", "from_y", "to_x", "to_y"]),
        t("scroll", "Turns the mouse wheel. Needs control.", json!({ "x": n(""), "y": n(""), "down": n("Notches down; negative is up"), "right": n("Notches to the right") }), &["x", "y"]),
        t("type", "Types text where the cursor is. Needs control.", json!({ "text": s("") }), &["text"]),
        t("key", "Presses a key, such as Enter, Escape, F5, ctrl+c, alt+F4 or win. On phones: Back, HomeScreen, Recents. Needs control.", json!({ "key": s("") }), &["key"]),
        t("run", "Runs a command and returns its output and exit code. PowerShell on Windows, sh on Android (there with the few rights of an app). Each one is a new process without input; the folder carries over. Needs shell.",
            json!({ "command": s(""), "timeout": n("Seconds until it is ended. Default 60, at most 3600.") }), &["command"]),
        t("photo", "A picture from the camera. Needs camera.", json!({}), &[]),
        t("listen", "Records for some seconds. Silence is left out.",
            json!({ "seconds": n("1 to 30, default 5"), "source": { "type": "string", "enum": ["microphone", "sound"], "description": "microphone needs to be allowed; sound is what the device plays" } }), &["source"]),
    ])
}

impl Server {
    fn session(&self) -> Result<Arc<Session>> {
        let s = self.session.lock().unwrap().clone().context("Not connected. Use `connect` first.")?;
        if let Some(e) = &s.lock().ended {
            bail!("The session is over: {e}");
        }
        Ok(s)
    }
    fn with(&self, ok: impl Fn(&Live) -> bool, need: &str) -> Result<Arc<Session>> {
        let s = self.session()?;
        let l = s.lock();
        ensure!(!l.paused, "The person at the device paused sharing");
        ensure!(ok(&l), "Not allowed. Use `request` with \"{need}\" first.");
        drop(l);
        Ok(s)
    }

    async fn call(self: &Arc<Self>, name: &str, a: &Value) -> Result<Value> {
        let str = |k: &str| a[k].as_str().unwrap_or_default().to_string();
        let num = |k: &str| a[k].as_f64().with_context(|| format!("`{k}` has to be a number"));
        let control = || self.with(|l| l.control, "control");
        // Pixels of the last screenshot to the 65536 steps of the protocol.
        let point = |s: &Session, x: f64, y: f64| -> Result<(u16, u16)> {
            let (w, h) = s.lock().shot;
            ensure!(w > 0, "Take a screenshot first; coordinates refer to it");
            ensure!((0.0..w as f64).contains(&x) && (0.0..h as f64).contains(&y), "That is outside the {w}x{h} screenshot");
            Ok((((x + 0.5) / w as f64 * 65535.0) as u16, ((y + 0.5) / h as f64 * 65535.0) as u16))
        };
        let pause = || sleep(Duration::from_millis(40));
        match name {
            "devices" => {
                self.viewer.reload();
                let d: Vec<_> = self.viewer.devices().into_iter().map(|d| json!({ "name": d.name, "key": d.key })).collect();
                let now = self.session.lock().unwrap().clone().map(|s| {
                    let l = s.lock();
                    json!({
                        "device": s.name, "ended": l.ended, "accepted": l.accepted, "paused": l.paused, "control": l.control,
                        "allowed": l.extras.iter().map(|x| word(*x)).collect::<Vec<_>>(), "can_ask_for": l.offers.iter().map(|x| word(*x)).collect::<Vec<_>>(),
                    })
                });
                let hint = if d.is_empty() { "Nothing is paired. The user has to run `twin-manager mcp pair CODE` with a code from the device, or from \"Add another server\" in Twin Manager." } else { "" };
                Ok(text(serde_json::to_string_pretty(&json!({ "devices": d, "session": now, "hint": hint }))?))
            }
            "connect" => self.connect(&str("device"), str("message")).await,
            "disconnect" => {
                *self.session.lock().unwrap() = None;
                Ok(text("Disconnected"))
            }
            "request" | "release" => {
                let what = str("what");
                let x = Extra::ALL.into_iter().find(|x| word(*x) == what);
                ensure!(x.is_some() || what == "control", "`what` has to be control, microphone, camera or shell");
                let s = self.session()?;
                let on = |l: &Live| x.map_or(l.control, |x| l.extras.contains(&x));
                if name == "release" {
                    s.send(x.map_or(Msg::ReleaseControl, |what| Msg::Release { what })).await?;
                    s.until(Duration::from_secs(10), "No answer", |l| (!on(l)).then_some(())).await?;
                    return Ok(text("Done"));
                }
                {
                    let mut l = s.lock();
                    if on(&l) {
                        return Ok(text("Already allowed"));
                    }
                    ensure!(x.is_none_or(|x| l.offers.contains(&x)), "Requests for the {what} are switched off on the device. The person there can allow them in the settings of Twin Manager.");
                    l.denied.retain(|d| *d != what);
                }
                let message = str("message");
                s.send(x.map_or(Msg::RequestControl { message: message.clone() }, |what| Msg::Request { what, message })).await?;
                let yes = s.until(Duration::from_secs(60), "Nobody answered", |l| if on(l) { Some(true) } else { l.denied.contains(&what.as_str()).then_some(false) }).await?;
                ensure!(yes, "It was not allowed. Do not ask again right away.");
                Ok(text("Allowed"))
            }
            "screenshot" => {
                let s = self.session()?;
                sleep(Duration::from_millis(a["wait_ms"].as_u64().unwrap_or(300).min(30_000))).await;
                ensure!(!s.lock().paused, "The person at the device paused sharing");
                let (w, h, px) = s.until(Duration::from_secs(15), "No picture arrived", |l| l.picture.clone()).await?;
                let (w2, h2) = fit(w as u32, h as u32);
                let i = tokio::task::spawn_blocking(move || {
                    let rgb = px.chunks_exact(4).flat_map(|p| [p[0], p[1], p[2]]).collect();
                    let i = RgbImage::from_raw(w as u32, h as u32, rgb).context("odd picture")?;
                    jpeg(&if (w2, h2) == i.dimensions() { i } else { imageops::resize(&i, w2, h2, imageops::FilterType::Triangle) })
                }).await??;
                s.lock().shot = (w2, h2);
                Ok(json!([i, { "type": "text", "text": format!("{w2}x{h2}") }]))
            }
            "click" => {
                let s = control()?;
                let (x, y) = point(&s, num("x")?, num("y")?)?;
                let button = match str("button").as_str() { "right" => 1, "middle" => 2, _ => 0 };
                for _ in 0..if a["double"] == true { 2 } else { 1 } {
                    for down in [true, false] {
                        s.send(Msg::Input { e: InputEvent::Button { x, y, button, down } }).await?;
                        pause().await;
                    }
                }
                Ok(text("Clicked"))
            }
            "drag" => {
                let s = control()?;
                let from = point(&s, num("from_x")?, num("from_y")?)?;
                let to = point(&s, num("to_x")?, num("to_y")?)?;
                s.send(Msg::Input { e: InputEvent::Button { x: from.0, y: from.1, button: 0, down: true } }).await?;
                for i in 1..=12 {
                    pause().await;
                    let at = |a: u16, b: u16| (a as i32 + (b as i32 - a as i32) * i / 12) as u16;
                    s.send(Msg::Input { e: InputEvent::Move { x: at(from.0, to.0), y: at(from.1, to.1) } }).await?;
                }
                pause().await;
                s.send(Msg::Input { e: InputEvent::Button { x: to.0, y: to.1, button: 0, down: false } }).await?;
                Ok(text("Dragged"))
            }
            "scroll" => {
                let s = control()?;
                let (x, y) = point(&s, num("x")?, num("y")?)?;
                let turn = |k: &str| (a[k].as_f64().unwrap_or(0.0).clamp(-100.0, 100.0) * 120.0) as i16;
                s.send(Msg::Input { e: InputEvent::Move { x, y } }).await?;
                s.send(Msg::Input { e: InputEvent::Wheel { x, y, dx: turn("right"), dy: -turn("down") } }).await?;
                Ok(text("Scrolled"))
            }
            "type" => {
                let s = control()?;
                let all: Vec<char> = str("text").chars().collect();
                // The other side limits the size of a message.
                for c in all.chunks(500) {
                    s.send(Msg::Input { e: InputEvent::Text { s: c.iter().collect() } }).await?;
                    pause().await;
                }
                Ok(text("Typed"))
            }
            "key" => {
                let s = control()?;
                s.send(Msg::Input { e: key(&str("key"))? }).await?;
                Ok(text("Pressed"))
            }
            "run" => {
                let s = self.with(|l| l.extras.contains(&Extra::Shell), "shell")?;
                let command = str("command");
                ensure!(!command.trim().is_empty() && command.len() < 12_000, "`command` is empty or too long");
                let id = self.next.fetch_add(1, std::sync::atomic::Ordering::Relaxed) + 1;
                ensure!(s.lock().output.is_empty(), "Another command is still running");
                s.lock().output.insert(id, Default::default());
                // Whatever happens, the next command must be possible.
                struct Done<'a>(&'a Session, u64);
                impl Drop for Done<'_> {
                    fn drop(&mut self) {
                        self.0.lock().output.remove(&self.1);
                    }
                }
                let _done = Done(&s, id);
                s.send(Msg::Run { id, command }).await?;
                let wait = Duration::from_secs_f64(a["timeout"].as_f64().unwrap_or(60.0).clamp(1.0, 3600.0));
                let ended = s.until(wait, "", |l| l.output[&id].1.clone().map(Ok).or_else(|| (!l.extras.contains(&Extra::Shell)).then(|| Err("Commands are not allowed any more")))).await;
                let how = match ended {
                    Ok(Ok((Some(c), dir))) => format!("[exit code {c}, folder {dir}]"),
                    Ok(Ok((None, _))) => "[it was ended or could not start]".into(),
                    Ok(Err(e)) => format!("[{e}]"),
                    Err(_) if s.lock().ended.is_none() => {
                        s.send(Msg::StopRun).await?;
                        let _ = s.until(Duration::from_secs(5), "", |l| l.output[&id].1.clone()).await;
                        "[ended: it took too long]".into()
                    }
                    Err(e) => format!("[{e}]"),
                };
                let mut out = s.lock().output[&id].0.clone();
                if out.len() > OUTPUT_LIMIT {
                    out = format!("[only the end]\n{}", &out[out.ceil_char_boundary(out.len() - OUTPUT_LIMIT)..]);
                }
                if !out.is_empty() && !out.ends_with('\n') {
                    out.push('\n');
                }
                Ok(text(out + &how))
            }
            "photo" => {
                let s = self.with(|l| l.extras.contains(&Extra::Camera), "camera")?;
                s.lock().camera = None;
                let j = s.until(Duration::from_secs(15), "The camera sent nothing", |l| match l.camera.take() {
                    Some(j) => Some(Ok(j)),
                    None if !l.extras.contains(&Extra::Camera) => Some(Err(anyhow!("The camera was switched off there, or there is none"))),
                    None => None,
                }).await??;
                Ok(json!([{ "type": "image", "mimeType": "image/jpeg", "data": BASE64.encode(&j) }]))
            }
            "listen" => {
                let room = str("source") == "microphone";
                let s = self.with(|l| !room || l.extras.contains(&Extra::Microphone), "microphone")?;
                {
                    let mut l = s.lock();
                    ensure!(l.record.is_none(), "Already listening");
                    l.record = Some((room, vec![]));
                }
                sleep(Duration::from_secs_f64(a["seconds"].as_f64().unwrap_or(5.0).clamp(1.0, 30.0))).await;
                let (_, pcm) = s.lock().record.take().context("nothing")?;
                if pcm.is_empty() {
                    return Ok(text("It was silent"));
                }
                Ok(json!([{ "type": "audio", "mimeType": "audio/wav", "data": BASE64.encode(&wav(&pcm)) }]))
            }
            _ => bail!("There is no tool called {name}"),
        }
    }

    async fn connect(self: &Arc<Self>, device: &str, message: String) -> Result<Value> {
        self.viewer.reload();
        let all = self.viewer.devices();
        let mut found = all.iter().filter(|d| device.is_empty() || d.key == device || d.name.eq_ignore_ascii_case(device));
        let d = match (found.next(), found.next()) {
            (Some(d), None) => d.clone(),
            (None, _) => bail!("No paired device has that name. Paired: {}", if all.is_empty() { "nothing".into() } else { names(&all) }),
            _ => bail!("Several devices fit. Use the key from `devices`."),
        };
        let (tx, rx) = mpsc::channel(256);
        let s = Arc::new(Session { name: d.name.clone(), tx: tx.clone(), live: Mutex::default(), news: Notify::new() });
        // Leaves the old one, if any.
        *self.session.lock().unwrap() = Some(s.clone());
        let (v, weak, back) = (self.viewer.clone(), Arc::downgrade(&s), tx.downgrade());
        drop(tx);
        tokio::spawn(async move {
            let decoder = Mutex::new(None);
            v.watch(&d, vec![], true, message, None, rx, |e| {
                // Weak, so that dropping the session really disconnects.
                if let Some(s) = weak.upgrade() && let Some(m) = s.event(&decoder, e) && let Some(t) = back.upgrade() {
                    let _ = t.try_send(m);
                }
            }).await;
        });
        s.until(Duration::from_secs(150), "Nobody answered", |l| l.accepted.then_some(())).await?;
        let l = s.lock();
        let can: Vec<_> = ["control"].into_iter().chain(l.offers.iter().map(|x| word(*x))).collect();
        Ok(text(format!("Connected to {} ({}). Can be asked for with `request`: {}.", s.name, if l.android { "Android" } else { "Windows" }, can.join(", "))))
    }

    async fn answer(self: Arc<Self>, m: Value) -> Option<Value> {
        let id = m.get("id")?.clone();
        let result = match m["method"].as_str()? {
            "initialize" => Ok(json!({
                "protocolVersion": m["params"]["protocolVersion"].as_str().unwrap_or("2025-06-18"),
                "capabilities": { "tools": {} },
                "serverInfo": { "name": "twin-manager", "version": twin_core::update::CURRENT },
                "instructions": "Watches and uses paired PCs and phones that belong to real people. They are asked for everything and can end it at any time; a no is a no. Start with `devices`, then `connect` and `screenshot`. Ask only for what the task needs, and release it afterwards.",
            })),
            "ping" => Ok(json!({})),
            "tools/list" => Ok(json!({ "tools": tools() })),
            "tools/call" => {
                let p = &m["params"];
                Ok(match self.call(p["name"].as_str().unwrap_or_default(), &p["arguments"]).await {
                    Ok(c) => json!({ "content": c }),
                    Err(e) => json!({ "content": text(format!("{e:#}")), "isError": true }),
                })
            }
            _ => Err(json!({ "code": -32601, "message": "Unknown method" })),
        };
        Some(match result {
            Ok(r) => json!({ "jsonrpc": "2.0", "id": id, "result": r }),
            Err(e) => json!({ "jsonrpc": "2.0", "id": id, "error": e }),
        })
    }
}

/// Apart from the app's own folder, so that it has an identity of its own.
fn dir() -> PathBuf {
    let d = crate::data_dir();
    d.with_file_name(format!("{}-mcp", d.file_name().unwrap_or_default().to_string_lossy()))
}

fn say(v: &Value) {
    let mut o = std::io::stdout().lock();
    let _ = writeln!(o, "{v}").and_then(|()| o.flush());
}

pub fn main(args: &[String]) -> Result<()> {
    let rt = tokio::runtime::Runtime::new()?;
    let name = std::env::var("TWIN_MANAGER_NAME").unwrap_or_else(|_| format!("Agent on {}", crate::device_name()));
    let viewer = Viewer::new(&dir(), &name, true)?;
    match args {
        [] => {}
        [a, code] if a == "pair" => {
            println!("Connecting…");
            let show = |n| println!("Accept on the other device if it shows this same number:\n\n    {n}\n");
            let d = rt.block_on(viewer.pair(code, None, show))?;
            println!("Paired with {}", names(&d));
            return Ok(());
        }
        _ => bail!("Usage: twin-manager mcp            serve agents on standard input and output\n       twin-manager mcp pair CODE  pair with a code from a device, or from \"Add another server\""),
    }
    let server = Arc::new(Server { viewer, session: Mutex::default(), next: Default::default() });
    for line in std::io::stdin().lock().lines() {
        let line = line?;
        if line.trim().is_empty() {
            continue;
        }
        let Ok(m) = serde_json::from_str::<Value>(&line) else {
            say(&json!({ "jsonrpc": "2.0", "id": null, "error": { "code": -32700, "message": "Not JSON" } }));
            continue;
        };
        let s = server.clone();
        rt.spawn(async move {
            if let Some(a) = s.answer(m).await {
                say(&a);
            }
        });
    }
    // The agent is gone. Says goodbye, so that the device does not wait for the connection to time out.
    *server.session.lock().unwrap() = None;
    std::thread::sleep(Duration::from_millis(400));
    rt.shutdown_background();
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys() {
        let k = |s: &str| match key(s).unwrap() {
            InputEvent::Key { key, ctrl, alt, shift, win } => (key, [ctrl, alt, shift, win]),
            _ => unreachable!(),
        };
        assert_eq!(k("ctrl+shift+c"), ("C".into(), [true, false, true, false]));
        assert_eq!(k("Alt+F4"), ("F4".into(), [false, true, false, false]));
        assert_eq!(k("win"), ("Win".into(), [false; 4]));
        assert_eq!(k("win+r"), ("R".into(), [false, false, false, true]));
        assert_eq!(k("return").0, "Enter");
        assert_eq!(k("Back").0, "Back");
        assert!(key("a+b").is_err() && key("").is_err());
    }

    #[test]
    fn sizes() {
        assert_eq!(fit(1280, 900), (1280, 900));
        assert_eq!(fit(3136, 1568), (1568, 784));
        let w = wav(&[1000; 96_000]);
        assert_eq!(w.len(), 44 + 32_000);
        assert_eq!(&w[44..46], 1000i16.to_le_bytes());
    }
}
