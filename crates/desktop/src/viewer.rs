//! Linux window: paired devices, and the live screen with optional control.
use crate::{AMBER, TEAL, switch};
use anyhow::Result;
use eframe::egui::{self, Color32, Key, Modifiers, Pos2, Rect, RichText, vec2};
use crate::{decode::{self, Decoder}, sound::Player};
use std::sync::{Arc, Mutex, atomic::{AtomicBool, Ordering}};
use tokio::{runtime::Handle, sync::{mpsc, oneshot}};
use twin_core::{proto::{Codec, Extra, InputEvent, Msg}, store::Device, tunnel, viewer::{Event, Invite, Viewer, names}};

const NOT_TEXT: [Key; 26] = [
    Key::Enter, Key::Tab, Key::Backspace, Key::Escape, Key::Insert, Key::Delete, Key::Home, Key::End, Key::PageUp, Key::PageDown,
    Key::ArrowUp, Key::ArrowDown, Key::ArrowLeft, Key::ArrowRight,
    Key::F1, Key::F2, Key::F3, Key::F4, Key::F5, Key::F6, Key::F7, Key::F8, Key::F9, Key::F10, Key::F11, Key::F12,
];

#[derive(Default)]
struct Shared {
    image: Option<egui::ColorImage>,
    accepted: bool,
    android: bool,
    cloudflare: bool,
    control: bool,
    asked: bool,
    paused: bool,
    note: String,
    /// What is being received, shown as a tooltip.
    stream: String,
    /// Some has arrived, so the mute button makes sense.
    sound: bool,
    ended: Option<String>,
    /// What the other device lets one ask for, what is waiting for an answer, and what is on.
    offers: Vec<Extra>,
    asking: Vec<Extra>,
    extras: Vec<Extra>,
    camera: Option<egui::ColorImage>,
    /// Everything commands printed, and where the next one starts.
    log: String,
    folder: String,
    running: bool,
}

const LOG_LIMIT: usize = 200_000;
impl Shared {
    fn print(&mut self, t: &str) {
        self.log += t;
        if self.log.len() > LOG_LIMIT {
            let cut = self.log.ceil_char_boundary(self.log.len() - LOG_LIMIT / 2);
            self.log.drain(..cut);
        }
    }
}

fn label(x: Extra) -> &'static str {
    match x {
        Extra::Microphone => "Microphone",
        Extra::Camera => "Camera",
        Extra::Shell => "Commands",
    }
}

struct Session {
    device: Device,
    tx: mpsc::Sender<Msg>,
    shared: Arc<Mutex<Shared>>,
    texture: Option<egui::TextureHandle>,
    camera: Option<egui::TextureHandle>,
    command: String,
    next: u64,
    /// A text field of ours has the keyboard.
    typing: bool,
    pointer: Option<(u16, u16)>,
    held: [bool; 3],
    /// To send when asking for control.
    message: String,
    muted: Arc<AtomicBool>,
}

enum Pairing {
    Idle,
    Busy(String),
    Done(Result<String, String>),
}

/// Adding another server.
enum Adding {
    No,
    Show(Option<Invite>),
    Done(Result<String, String>),
}

pub struct App {
    rt: Handle,
    ctx: egui::Context,
    viewer: Arc<Viewer>,
    code: String,
    alias: String,
    /// To send when asking to watch.
    message: String,
    pairing: Arc<Mutex<Pairing>>,
    adding: Arc<Mutex<Adding>>,
    /// To end it, and to say whether the numbers match.
    inviting: Option<(tokio::task::AbortHandle, Option<oneshot::Sender<bool>>)>,
    session: Option<Session>,
    note: String,
    remove: Option<Device>,
    muted: Arc<AtomicBool>,
    codecs: Arc<std::sync::OnceLock<Vec<Codec>>>,
    updates: crate::update::Updates,
}

/// Replaces the usual sentence in the other person's prompt.
fn message_box(ui: &mut egui::Ui, text: &mut String, hint: &str, width: f32) {
    ui.add(egui::TextEdit::singleline(text).char_limit(twin_core::MESSAGE_LIMIT).desired_width(width).hint_text(hint))
        .on_hover_text("They see this instead of the usual sentence, with your device's name and what you are asking for.");
}

impl App {
    pub fn new(cc: &eframe::CreationContext<'_>, rt: Handle) -> Result<Self> {
        // Tries each codec on the graphics card once; takes a moment.
        let codecs = Arc::new(std::sync::OnceLock::new());
        let c = codecs.clone();
        std::thread::spawn(move || {
            c.get_or_init(decode::hardware);
        });
        let viewer = Viewer::new(&crate::data_dir(), &crate::device_name(), true)?;
        if viewer.cloudflare() {
            let ctx = cc.egui_ctx.clone();
            viewer.set_cloudflare(&rt, true, move || ctx.request_repaint())?;
        }
        Ok(Self {
            codecs,
            updates: crate::update::Updates::new(&rt, &cc.egui_ctx),
            rt,
            ctx: cc.egui_ctx.clone(),
            code: String::new(),
            alias: viewer.alias(),
            message: String::new(),
            pairing: Arc::new(Mutex::new(Pairing::Idle)),
            adding: Arc::new(Mutex::new(Adding::No)),
            inviting: None,
            viewer,
            session: None,
            note: String::new(),
            remove: None,
            muted: Default::default(),
        })
    }

    fn pair(&mut self) {
        let (v, p, ctx, code) = (self.viewer.clone(), self.pairing.clone(), self.ctx.clone(), std::mem::take(&mut self.code));
        *p.lock().unwrap() = Pairing::Busy(String::new());
        self.rt.spawn(async move {
            let show = |n| {
                *p.lock().unwrap() = Pairing::Busy(n);
                ctx.request_repaint();
            };
            let r = v.pair(&code, None, show).await.map(|d| names(&d)).map_err(|e| e.to_string());
            *p.lock().unwrap() = Pairing::Done(r);
            ctx.request_repaint();
        });
    }

    fn invite(&mut self) {
        let (v, a, ctx, (tx, rx)) = (self.viewer.clone(), self.adding.clone(), self.ctx.clone(), oneshot::channel());
        *a.lock().unwrap() = Adding::Show(None);
        let task = self.rt.spawn(async move {
            let show = |i| {
                *a.lock().unwrap() = Adding::Show(Some(i));
                ctx.request_repaint();
            };
            let r = v.invite(show, rx).await.map_err(|e| e.to_string());
            *a.lock().unwrap() = Adding::Done(r);
            ctx.request_repaint();
        });
        self.inviting = Some((task.abort_handle(), Some(tx)));
    }

    fn add_server(&mut self, ui: &mut egui::Ui) {
        ui.label(RichText::new("Add another server").strong());
        ui.label("Passes your paired devices on to Twin Manager on another computer or phone, so it needs no code from each of them.");
        let (mut start, mut cancel) = (false, false);
        match &*self.adding.lock().unwrap() {
            Adding::Show(None) => { ui.spinner(); }
            Adding::Show(Some(Invite::Code(c))) => {
                ui.label("Enter this code there under “Pair a device”. It works once, for ten minutes. Only give it to someone you trust with all of your devices.");
                ui.add(egui::Label::new(RichText::new(c).monospace()).wrap());
                ui.horizontal(|ui| {
                    if ui.button("Copy code").clicked() {
                        ui.ctx().copy_text(c.clone());
                    }
                    cancel = ui.button("Cancel").clicked();
                });
            }
            Adding::Show(Some(Invite::Compare { name, number })) => {
                let answer = self.inviting.as_mut().and_then(|i| i.1.take());
                if let Some(tx) = answer {
                    ui.label(format!("“{name}” entered the code. Only add it if its screen shows this same number:"));
                    ui.label(RichText::new(number).monospace().size(28.0).strong());
                    let mut say = None;
                    ui.horizontal(|ui| {
                        if ui.add(egui::Button::new(RichText::new("Add").color(Color32::WHITE)).fill(TEAL)).clicked() {
                            say = Some(true);
                        }
                        if ui.button("Don't add").clicked() {
                            say = Some(false);
                        }
                    });
                    if let Some(yes) = say {
                        let _ = tx.send(yes);
                    } else if let Some(i) = &mut self.inviting {
                        i.1 = Some(tx);
                    }
                } else {
                    ui.spinner();
                }
            }
            a => {
                if let Adding::Done(r) = a {
                    match r {
                        Ok(n) => ui.label(RichText::new(format!("Added {n}. Each device asks once when {n} first connects.")).color(TEAL)),
                        Err(e) => ui.label(RichText::new(e).color(AMBER)),
                    };
                }
                start = ui.button("Create code").clicked();
            }
        }
        if start {
            self.invite();
        }
        if cancel {
            if let Some((task, _)) = self.inviting.take() {
                task.abort();
            }
            *self.adding.lock().unwrap() = Adding::No;
        }
    }

    fn connect(&mut self, device: Device) {
        self.note.clear();
        let wanted = self.viewer.cloudflare();
        let (tx, rx) = mpsc::channel(256);
        let shared = Arc::new(Mutex::new(Shared::default()));
        let (v, d, s, ctx) = (self.viewer.clone(), device.clone(), shared.clone(), self.ctx.clone());
        // Weak, so that dropping the session in the UI really disconnects.
        let reply = tx.downgrade();
        let codecs = self.codecs.clone();
        let message = self.message.clone();
        let muted = self.muted.clone();
        self.rt.spawn(async move {
            let codecs = tokio::task::spawn_blocking(move || codecs.get_or_init(decode::hardware).clone()).await.unwrap_or_default();
            let decoder = Mutex::new(None::<Decoder>);
            // Sound has its own thread: opening an output can take a while, and the picture must not wait.
            let speaker = |muted: Arc<AtomicBool>| {
            let (sound, pieces) = std::sync::mpsc::channel::<Vec<i16>>();
            std::thread::spawn(move || {
                let mut player = None::<Player>;
                let mut retry = std::time::Instant::now();
                for p in pieces {
                    if player.as_ref().is_none_or(Player::failed) && retry <= std::time::Instant::now() {
                        retry = std::time::Instant::now() + std::time::Duration::from_secs(3);
                        player = Player::new(muted.clone()).inspect_err(|e| eprintln!("sound: {e:#}")).ok();
                    }
                    if let Some(o) = &player {
                        o.play(&p);
                    }
                }
            });
            sound
            };
            let (sound, room) = (speaker(muted.clone()), speaker(muted));
            let send = |m| {
                if let Some(t) = reply.upgrade() {
                    let _ = t.try_send(m);
                }
            };
            v.watch(&d, codecs, true, message, None, rx, |mut e| {
                if let Event::Sound(p) = &mut e {
                    let _ = sound.send(std::mem::take(p));
                    if std::mem::replace(&mut s.lock().unwrap().sound, true) {
                        return;
                    }
                }
                if let Event::Microphone(p) = &mut e {
                    let _ = room.send(std::mem::take(p));
                    return;
                }
                if let Event::Camera(j) = &e {
                    let i = image::load_from_memory_with_format(j, image::ImageFormat::Jpeg).ok().map(|i| i.to_rgb8());
                    let mut s = s.lock().unwrap();
                    if let Some(i) = i.filter(|_| s.extras.contains(&Extra::Camera)) {
                        s.camera = Some(egui::ColorImage::from_rgb([i.width() as usize, i.height() as usize], &i));
                    }
                }
                if let Event::Video(f) = &e {
                    let mut slot = decoder.lock().unwrap();
                    let img = match decode::frame(&mut slot, f) {
                        Ok(i) => i.map(|(w, h, px)| egui::ColorImage::from_rgba_unmultiplied([w, h], &px)),
                        Err(fallback) => {
                            send(fallback);
                            None
                        }
                    };
                    send(Msg::Ack);
                    let mut s = s.lock().unwrap();
                    let by = if slot.as_ref().is_some_and(|d| d.hardware) { "graphics card" } else { "processor" };
                    let route = if s.cloudflare { ", through Cloudflare" } else { "" };
                    s.stream = format!("{} {}x{}, decoded by the {by}{route}", decode::name(f.codec), f.width, f.height);
                    if img.is_some() && !s.paused {
                        s.image = img;
                    }
                }
                let mut s = s.lock().unwrap();
                match e {
                    Event::Video(_) | Event::Sound(_) | Event::Microphone(_) | Event::Camera(_) => {}
                    Event::Offers(o) => s.offers = o,
                    Event::Extra(x, on) => {
                        s.asking.retain(|e| *e != x);
                        s.extras.retain(|e| *e != x);
                        if on {
                            s.extras.push(x);
                        } else if x == Extra::Camera {
                            s.camera = None;
                        }
                        s.note = format!("{} {}", label(x), if on { "on" } else { "off" });
                        if x == Extra::Shell && !on {
                            s.running = false;
                        }
                    }
                    Event::ExtraDenied(x) => {
                        s.asking.retain(|e| *e != x);
                        s.note = format!("{} was not allowed", label(x));
                    }
                    Event::Output { text, .. } => s.print(&text),
                    Event::Exit { code, dir, .. } => {
                        s.running = false;
                        s.folder = dir;
                        match code {
                            Some(0) => {}
                            Some(c) => s.print(&format!("[ended with code {c}]\n")),
                            None => s.print("[stopped]\n"),
                        }
                    }
                    Event::Accepted { android, cloudflare, offers, .. } => {
                        s.offers = offers;
                        s.cloudflare = cloudflare;
                        if cloudflare {
                            s.note = "Through Cloudflare".into();
                        } else if wanted {
                            s.note = "Cloudflare did not work, connected the usual way".into();
                        }
                        s.accepted = true;
                        s.android = android;
                    }
                    Event::Control(on) => {
                        s.note = if on { "You have control" } else { "Control ended" }.into();
                        s.control = on;
                        s.asked = false;
                    }
                    Event::ControlDenied => {
                        s.asked = false;
                        s.note = "Control was not allowed".into();
                    }
                    Event::Paused(p) => {
                        s.paused = p;
                        s.image = None;
                    }
                    Event::Ended(r) => s.ended = Some(r),
                }
                ctx.request_repaint();
            }).await;
        });
        self.session = Some(Session { device, tx, shared, texture: None, camera: None, command: String::new(), next: 0, typing: false, pointer: None, held: [false; 3], message: String::new(), muted: self.muted.clone() });
    }

    fn home(&mut self, ui: &mut egui::Ui) {
        ui.heading("Twin Manager");
        if !self.note.is_empty() {
            ui.label(RichText::new(&self.note).color(AMBER));
        }
        ui.add_space(8.0);
        ui.label(RichText::new("Paired devices").strong());
        let devices = self.viewer.devices();
        // The others do not know this one yet.
        let can_add = devices.iter().any(|d| d.intro.is_none());
        if devices.is_empty() {
            ui.label(RichText::new("None yet. Pair one below.").weak());
        }
        if !devices.is_empty() {
            message_box(ui, &mut self.message, "Your message when asking to watch (optional)", 520.0);
        }
        for d in devices {
            ui.horizontal(|ui| {
                if ui.add(egui::Button::new(RichText::new("Ask to watch").color(Color32::WHITE)).fill(TEAL)).clicked() {
                    self.connect(d.clone());
                }
                ui.label(&d.name).on_hover_text(format!("Key {}…", &d.key[..16.min(d.key.len())]));
                if d.intro.is_some() {
                    ui.label(RichText::new("asks there once to pair").weak());
                }
                if ui.button("Remove").clicked() {
                    self.remove = Some(d);
                }
            });
        }
        ui.add_space(16.0);
        ui.label(RichText::new("Pair a device").strong());
        ui.label("On the other device: turn sharing on, tap “Create pairing code”, and send you the code. A code from another server adds all of its devices.");
        let busy = matches!(*self.pairing.lock().unwrap(), Pairing::Busy(_));
        ui.add_enabled(!busy, egui::TextEdit::multiline(&mut self.code).desired_rows(3).desired_width(520.0).hint_text("Paste the pairing code").font(egui::TextStyle::Monospace));
        ui.horizontal(|ui| {
            if ui.add_enabled(!busy && !self.code.trim().is_empty(), egui::Button::new("Pair")).clicked() {
                self.pair();
            }
            match &*self.pairing.lock().unwrap() {
                Pairing::Idle => {}
                Pairing::Busy(_) => {
                    ui.spinner();
                    ui.label("Waiting for them to accept…");
                }
                Pairing::Done(Ok(n)) => { ui.label(RichText::new(format!("Paired with {n}")).color(TEAL)); }
                Pairing::Done(Err(e)) => { ui.label(RichText::new(e).color(AMBER)); }
            }
        });
        if let Pairing::Busy(n) = &*self.pairing.lock().unwrap() && !n.is_empty() {
            ui.label("They should only accept if their screen shows this same number:");
            ui.label(RichText::new(n).monospace().size(28.0).strong());
        }
        if can_add {
            ui.add_space(16.0);
            self.add_server(ui);
        }
        ui.add_space(16.0);
        ui.label(RichText::new("Your name").strong());
        let edit = egui::TextEdit::singleline(&mut self.alias).char_limit(32).desired_width(260.0).hint_text(self.viewer.name());
        if ui.add(edit).changed() && let Err(e) = self.viewer.set_alias(&self.alias) {
            self.note = e.to_string();
        }
        ui.label(RichText::new("What others see when you ask. Devices you paired under another name show that one too, in brackets.").weak());
        ui.add_space(16.0);
        ui.label(RichText::new("Connection").strong());
        let state = self.viewer.tunnel();
        ui.horizontal(|ui| {
            let on = state.is_some();
            if switch(ui, on, true, "Go through Cloudflare").clicked() {
                let ctx = self.ctx.clone();
                if let Err(e) = self.viewer.set_cloudflare(&self.rt, !on, move || ctx.request_repaint()) {
                    self.note = e.to_string();
                }
            }
            ui.label("Go through Cloudflare");
        });
        match state {
            None => ui.label(RichText::new("For when the usual connection is slow or blocked. Cloudflare only passes on encrypted data and cannot see your screens. Uses cloudflared, which is downloaded once (39 MB) if it is not installed.").weak()),
            Some(tunnel::State::Downloading(p)) => ui.label(format!("Downloading cloudflared… {p}%")),
            Some(tunnel::State::Starting) => ui.label("Starting the tunnel…"),
            Some(tunnel::State::Ready(_)) => ui.label(RichText::new("Ready. New sessions go through Cloudflare, encrypted from device to device.").color(TEAL)),
            Some(tunnel::State::Failed(e)) => ui.label(RichText::new(format!("No tunnel, trying again: {e}. Sessions connect the usual way until then.")).color(AMBER)),
        };
        ui.add_space(16.0);
        self.updates.check_button(ui);
        if let Some(d) = self.remove.clone() {
            let m = egui::Modal::new(egui::Id::unique("remove")).show(ui.ctx(), |ui| {
                ui.label(format!("Remove {}? You will need a new pairing code to watch it again.", d.name));
                ui.horizontal(|ui| {
                    if ui.button("Remove").clicked() {
                        if let Err(e) = self.viewer.remove(&d.key) {
                            self.note = e.to_string();
                        }
                        self.remove = None;
                    }
                    if ui.button("Cancel").clicked() {
                        self.remove = None;
                    }
                });
            });
            if m.should_close() {
                self.remove = None;
            }
        }
    }
}

impl eframe::App for App {
    fn ui(&mut self, ui: &mut egui::Ui, _: &mut eframe::Frame) {
        if let Some(s) = &mut self.session {
            if let Some(r) = s.show(ui) {
                self.note = format!("{}: {r}", s.device.name);
                self.session = None;
            }
        } else {
            egui::CentralPanel::default().show(ui, |ui| {
                let busy = matches!(*self.pairing.lock().unwrap(), Pairing::Busy(_));
                egui::ScrollArea::vertical().auto_shrink(false).show(ui, |ui| {
                    self.updates.show(ui, busy, || {});
                    self.home(ui)
                });
            });
        }
    }
}

impl Session {
    fn send(&self, m: Msg) {
        let _ = self.tx.try_send(m);
    }
    fn key(&self, key: &str, m: Modifiers, win: bool) {
        self.send(Msg::Input { e: InputEvent::Key { key: key.into(), ctrl: m.ctrl, alt: m.alt, shift: m.shift, win } });
    }

    fn extras(&mut self, ui: &mut egui::Ui, offers: &[Extra], asking: &[Extra], extras: &[Extra]) {
        for x in Extra::ALL {
            if extras.contains(&x) {
                if ui.add(egui::Button::new(RichText::new(format!("Stop {}", label(x).to_lowercase())).color(Color32::WHITE)).fill(AMBER)).clicked() {
                    self.send(Msg::Release { what: x });
                }
            } else if offers.contains(&x) {
                let waiting = asking.contains(&x);
                let t = if waiting { format!("{}: waiting…", label(x)) } else { format!("Ask for {}", label(x).to_lowercase()) };
                if ui.add_enabled(!waiting, egui::Button::new(t)).clicked() {
                    self.shared.lock().unwrap().asking.push(x);
                    self.send(Msg::Request { what: x, message: self.message.clone() });
                }
            }
        }
    }

    fn windows(&mut self, ui: &mut egui::Ui, extras: &[Extra]) {
        self.typing = false;
        if !extras.contains(&Extra::Camera) {
            self.camera = None;
        } else if let Some(i) = self.shared.lock().unwrap().camera.take() {
            match &mut self.camera {
                Some(t) => t.set(i, egui::TextureOptions::LINEAR),
                t => *t = Some(ui.ctx().load_texture("camera", i, egui::TextureOptions::LINEAR)),
            }
        }
        if let Some(t) = &self.camera {
            egui::Window::new("Camera").default_width(360.0).show(ui.ctx(), |ui| {
                let k = ui.available_width() / t.resolution_vec2().x;
                ui.image((t.id(), t.resolution_vec2() * k));
            });
        }
        if !extras.contains(&Extra::Shell) {
            return;
        }
        egui::Window::new("Commands").default_size([620.0, 380.0]).show(ui.ctx(), |ui| {
            let mut s = self.shared.lock().unwrap();
            let high = (ui.available_height() - 40.0).max(80.0);
            egui::ScrollArea::both().auto_shrink(false).max_height(high).stick_to_bottom(true).show(ui, |ui| {
                // Can be selected and copied, not changed.
                ui.add(egui::TextEdit::multiline(&mut s.log.as_str()).font(egui::TextStyle::Monospace).desired_width(f32::INFINITY).frame(egui::Frame::NONE))
            });
            let mut run = false;
            ui.horizontal(|ui| {
                let hint = if s.folder.is_empty() { "Command".to_string() } else { s.folder.clone() };
                let wide = ui.available_width() - 80.0;
                let r = ui.add(egui::TextEdit::singleline(&mut self.command).font(egui::TextStyle::Monospace).desired_width(wide).hint_text(hint));
                self.typing = r.has_focus();
                let enter = r.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter));
                if s.running {
                    if ui.button("Stop").clicked() {
                        let _ = self.tx.try_send(Msg::StopRun);
                    }
                } else {
                    run = ui.button("Run").clicked() || enter;
                }
                if enter {
                    r.request_focus();
                    self.typing = true;
                }
            });
            if run && !self.command.trim().is_empty() {
                let command = std::mem::take(&mut self.command);
                let folder = s.folder.clone();
                s.print(&format!("{folder}> {command}\n"));
                s.running = true;
                self.next += 1;
                let _ = self.tx.try_send(Msg::Run { id: self.next, command });
            }
        });
    }

    /// Returns the reason once the session is over.
    fn show(&mut self, ui: &mut egui::Ui) -> Option<String> {
        let (image, accepted, android, control, asked, paused, note, ended, stream, sound, (offers, asking, extras)) = {
            let mut s = self.shared.lock().unwrap();
            (s.image.take(), s.accepted, s.android, s.control, s.asked, s.paused, s.note.clone(), s.ended.take(), s.stream.clone(), s.sound, (s.offers.clone(), s.asking.clone(), s.extras.clone()))
        };
        if ended.is_some() {
            return ended;
        }
        if paused {
            self.texture = None;
        }
        if let Some(i) = image {
            match &mut self.texture {
                Some(t) => t.set(i, egui::TextureOptions::LINEAR),
                t => *t = Some(ui.ctx().load_texture("screen", i, egui::TextureOptions::LINEAR)),
            }
        }
        let mut leave = false;
        egui::Panel::top("bar").show(ui, |ui| {
            ui.horizontal_wrapped(|ui| {
                leave = ui.button("Disconnect").clicked();
                ui.label(RichText::new(&self.device.name).strong()).on_hover_text(stream);
                if !accepted {
                    return;
                }
                if control {
                    if ui.add(egui::Button::new(RichText::new("Release control").color(Color32::WHITE)).fill(AMBER)).clicked() {
                        self.send(Msg::ReleaseControl);
                    }
                    if android {
                        for (t, k) in [("Back", "Back"), ("Home", "HomeScreen"), ("Recent apps", "Recents")] {
                            if ui.button(t).clicked() {
                                self.key(k, Modifiers::NONE, false);
                            }
                        }
                    } else {
                        if ui.button("Windows key").clicked() {
                            self.key("Win", Modifiers::NONE, false);
                        }
                        if ui.button("Alt+F4").clicked() {
                            self.key("F4", Modifiers::ALT, false);
                        }
                    }
                } else {
                    if ui.add_enabled(!asked && !paused, egui::Button::new(if asked { "Waiting for an answer…" } else { "Ask for control" })).clicked() {
                        self.shared.lock().unwrap().asked = true;
                        self.send(Msg::RequestControl { message: self.message.clone() });
                    }
                    if !asked {
                        message_box(ui, &mut self.message, "Your message (optional)", 260.0);
                    }
                }
                self.extras(ui, &offers, &asking, &extras);
                if sound || extras.contains(&Extra::Microphone) {
                    let muted = self.muted.load(Ordering::Relaxed);
                    if ui.button(if muted { "Unmute" } else { "Mute" }).clicked() {
                        self.muted.store(!muted, Ordering::Relaxed);
                    }
                }
                ui.label(RichText::new(note).weak());
            });
        });
        self.windows(ui, &extras);
        egui::CentralPanel::default().frame(egui::Frame::new().fill(Color32::BLACK)).show(ui, |ui| {
            let Some(t) = &self.texture else {
                let text = match (accepted, paused) {
                    (false, _) => "Waiting for them to accept…",
                    (_, true) => "They paused sharing",
                    _ => "Waiting for the picture…",
                };
                ui.centered_and_justified(|ui| ui.label(RichText::new(text).color(Color32::LIGHT_GRAY).size(18.0)));
                return;
            };
            let area = ui.available_rect_before_wrap();
            let size = t.resolution_vec2();
            let scale = (area.width() / size.x).min(area.height() / size.y);
            let rect = Rect::from_center_size(area.center(), size * scale);
            ui.painter().image(t.id(), rect, Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0)), Color32::WHITE);
            let r = ui.interact(rect, ui.scope_id().with("screen"), egui::Sense::click_and_drag());
            if control && !paused && !self.typing {
                // Keep Tab, arrows and Escape for the remote side.
                ui.memory_mut(|m| {
                    m.request_focus(r.id);
                    m.set_focus_lock_filter(r.id, egui::EventFilter { tab: true, horizontal_arrows: true, vertical_arrows: true, escape: true });
                });
                self.forward(ui, rect, r.hovered());
            }
        });
        leave.then(|| "Disconnected".into())
    }

    fn forward(&mut self, ui: &egui::Ui, rect: Rect, hovered: bool) {
        let pos = |p: Pos2| {
            let v = ((p - rect.min) / rect.size()).clamp(vec2(0.0, 0.0), vec2(1.0, 1.0)) * 65535.0;
            (v.x as u16, v.y as u16)
        };
        let input = |e| Msg::Input { e };
        let events = ui.input(|i| i.events.clone());
        let mut moved = None;
        for e in events {
            match e {
                egui::Event::PointerMoved(p) if hovered || self.held.contains(&true) => moved = Some(pos(p)),
                egui::Event::PointerButton { pos: p, button, pressed, .. } => {
                    let b = match button {
                        egui::PointerButton::Primary => 0,
                        egui::PointerButton::Secondary => 1,
                        egui::PointerButton::Middle => 2,
                        _ => continue,
                    };
                    if (pressed && hovered) || (!pressed && self.held[b as usize]) {
                        self.held[b as usize] = pressed;
                        let (x, y) = pos(p);
                        self.pointer = Some((x, y));
                        moved = None;
                        self.send(input(InputEvent::Button { x, y, button: b, down: pressed }));
                    }
                }
                egui::Event::MouseWheel { unit, delta, .. } if hovered => {
                    let k = if unit == egui::MouseWheelUnit::Point { 2.4 } else { 120.0 };
                    let (x, y) = self.pointer.unwrap_or((32768, 32768));
                    self.send(input(InputEvent::Wheel { x, y, dx: (-delta.x * k) as i16, dy: (delta.y * k) as i16 }));
                }
                egui::Event::Text(s) => self.send(input(InputEvent::Text { s })),
                // The clipboard's contents stay here; only the shortcut is sent.
                egui::Event::Copy => self.key("C", Modifiers::CTRL, false),
                egui::Event::Cut => self.key("X", Modifiers::CTRL, false),
                egui::Event::Paste(_) | egui::Event::PasteImage(_) => self.key("V", Modifiers::CTRL, false),
                egui::Event::Key { key, pressed: true, modifiers: m, .. } => {
                    // Characters arrive as text, which respects the keyboard layout.
                    if m.ctrl || m.alt || NOT_TEXT.contains(&key) {
                        self.key(key.name(), m, false);
                    }
                }
                _ => {}
            }
        }
        if let Some(p) = moved.filter(|p| self.pointer != Some(*p)) {
            self.pointer = Some(p);
            self.send(input(InputEvent::Move { x: p.0, y: p.1 }));
        }
    }
}
