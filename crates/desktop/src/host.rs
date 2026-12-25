//! Windows main window: switches, pairing and the list of paired devices.
//! Consent prompts and the live banner are separate native windows, see `win::overlay`.
use crate::{AMBER, TEAL, switch, win};
use eframe::egui::{self, Color32, RichText, Theme, vec2};
use std::{sync::{Arc, atomic::Ordering}, time::Duration};
use twin_core::{host::{Host, Status}, proto::Extra};

pub struct App {
    host: Arc<Host>,
    overlay: Arc<std::sync::atomic::AtomicBool>,
    copied: Option<std::time::Instant>,
    remove: Option<(String, String)>,
    updates: crate::update::Updates,
    note: String,
}

/// How Windows starts the app at sign-in: minimized.
pub const AT_SIGN_IN: &str = "--sign-in";

/// Adds or removes this user's sign-in entry. Turning it off in the Task Manager works too and is kept.
fn open_with_windows(on: bool) -> anyhow::Result<()> {
    use windows::{Win32::{Foundation::ERROR_FILE_NOT_FOUND, System::Registry::*}, core::{HSTRING, w}};
    let (key, name) = (w!(r"Software\Microsoft\Windows\CurrentVersion\Run"), w!("Twin Manager"));
    unsafe {
        if on {
            let v = HSTRING::from(format!("\"{}\" {AT_SIGN_IN}", std::env::current_exe()?.display()));
            RegSetKeyValueW(HKEY_CURRENT_USER, key, name, REG_SZ.0, Some(v.as_ptr().cast()), (v.len() as u32 + 1) * 2).ok()?;
        } else {
            let r = RegDeleteKeyValueW(HKEY_CURRENT_USER, key, name);
            if r != ERROR_FILE_NOT_FOUND {
                r.ok()?;
            }
        }
    }
    Ok(())
}

/// False if the app is already open; that window is brought up instead. Two at once would
/// compete for the same address.
pub fn only_one() -> bool {
    use windows::{Win32::{Foundation::WAIT_TIMEOUT, System::Threading::{CreateMutexW, WaitForSingleObject}, UI::WindowsAndMessaging::*}, core::w};
    unsafe {
        let Ok(m) = CreateMutexW(None, false, w!("TwinManagerRunning")) else { return true };
        // Waits a little: right after an update the old version is still closing.
        // The handle stays open until the app ends.
        if WaitForSingleObject(m, 2000) != WAIT_TIMEOUT {
            return true;
        }
        if let Ok(h) = FindWindowW(w!("Window Class"), w!("Twin Manager")) {
            let _ = ShowWindow(h, SW_RESTORE);
            let _ = SetForegroundWindow(h);
        }
        false
    }
}

impl App {
    pub fn new(cc: &eframe::CreationContext<'_>, rt: tokio::runtime::Handle) -> anyhow::Result<Self> {
        let host = Host::new(rt.clone(), &crate::data_dir(), &crate::device_name(), false, true, &win::boot_id())?;
        style(&cc.egui_ctx);
        let (ctx, mut rx) = (cc.egui_ctx.clone(), host.subscribe());
        rt.spawn(async move {
            while rx.changed().await.is_ok() {
                ctx.request_repaint();
            }
        });
        // Written every time, because the file may have been moved.
        if let Err(e) = open_with_windows(host.status().autostart) {
            eprintln!("autostart: {e}");
        }
        let overlay = win::start(host.clone());
        Ok(Self { updates: crate::update::Updates::new(&rt, &cc.egui_ctx), host, overlay, copied: None, remove: None, note: String::new() })
    }
}

static STRONG: std::sync::LazyLock<egui::FontFamily> = std::sync::LazyLock::new(|| egui::FontFamily::Name("strong".into()));

fn strong(t: impl Into<String>, size: f32) -> RichText {
    RichText::new(t).strong().family(STRONG.clone()).size(size)
}

/// Only here, so that the Linux viewer keeps its own look.
fn style(ctx: &egui::Context) {
    use egui::{FontFamily::Proportional, FontId, Stroke, TextStyle};
    // Windows' own typeface is easier to read than the light one that egui brings along.
    let mut fonts = egui::FontDefinitions::default();
    let mut strong = fonts.families[&Proportional].clone();
    let dir = std::path::PathBuf::from(std::env::var_os("SystemRoot").unwrap_or_else(|| r"C:\Windows".into())).join("Fonts");
    for (file, list) in [("segoeui.ttf", fonts.families.get_mut(&Proportional).unwrap()), ("seguisb.ttf", &mut strong)] {
        if let Ok(f) = std::fs::read(dir.join(file)) {
            fonts.font_data.insert(file.into(), Arc::new(egui::FontData::from_owned(f)));
            list.insert(0, file.into());
        }
    }
    fonts.families.insert(STRONG.clone(), strong);
    ctx.set_fonts(fonts);
    let gray = Color32::from_gray;
    for (theme, back, card, line, button, over, text, weak) in [
        (Theme::Dark, Color32::from_rgb(16, 21, 27), Color32::from_rgb(25, 32, 40), Color32::from_rgb(44, 54, 65), Color32::from_rgb(47, 58, 70), Color32::from_rgb(60, 73, 88), gray(236), Color32::from_rgb(158, 171, 185)),
        (Theme::Light, Color32::from_rgb(241, 245, 246), Color32::WHITE, Color32::from_rgb(218, 226, 230), Color32::from_rgb(230, 236, 239), Color32::from_rgb(215, 224, 229), Color32::from_rgb(20, 28, 36), Color32::from_rgb(84, 98, 112)),
    ] {
        ctx.style_mut_of(theme, |s| {
            for (t, size) in [(TextStyle::Body, 14.5), (TextStyle::Button, 14.5), (TextStyle::Heading, 20.0), (TextStyle::Small, 12.5)] {
                s.text_styles.insert(t, FontId::new(size, Proportional));
            }
            s.spacing.item_spacing = vec2(8.0, 6.0);
            s.spacing.button_padding = vec2(14.0, 7.0);
            let v = &mut s.visuals;
            v.panel_fill = back;
            v.window_fill = card;
            v.window_stroke = Stroke::new(1.0, line);
            v.window_corner_radius = 12.into();
            v.extreme_bg_color = back;
            v.weak_text_color = Some(weak);
            v.hyperlink_color = accent(theme == Theme::Dark);
            v.selection.bg_fill = TEAL.gamma_multiply(0.5);
            v.widgets.noninteractive.bg_stroke = Stroke::new(1.0, line);
            v.widgets.noninteractive.fg_stroke.color = text;
            v.widgets.noninteractive.corner_radius = 12.into();
            for (w, fill) in [(&mut v.widgets.inactive, button), (&mut v.widgets.hovered, over), (&mut v.widgets.active, over)] {
                w.weak_bg_fill = fill;
                w.fg_stroke.color = text;
                w.bg_stroke = Stroke::NONE;
                w.corner_radius = 8.into();
                w.expansion = 0.0;
            }
        });
    }
}

/// Teal and amber that can be read as text on a card.
fn accent(dark: bool) -> Color32 {
    if dark { Color32::from_rgb(45, 200, 184) } else { Color32::from_rgb(11, 115, 106) }
}
fn warning(dark: bool) -> Color32 {
    if dark { Color32::from_rgb(251, 180, 70) } else { Color32::from_rgb(160, 78, 4) }
}

/// A box across the whole width. `tint` colours it.
fn card<R>(ui: &mut egui::Ui, tint: Option<Color32>, add: impl FnOnce(&mut egui::Ui) -> R) -> R {
    let v = ui.visuals();
    let (fill, line) = match tint {
        Some(t) => (v.window_fill.lerp_to_gamma(t, 0.13), t.gamma_multiply(0.7)),
        None => (v.window_fill, v.window_stroke.color),
    };
    let r = egui::Frame::new().fill(fill).stroke(egui::Stroke::new(1.0, line)).corner_radius(12).inner_margin(16).show(ui, |ui| {
        ui.set_width(ui.available_width());
        add(ui)
    });
    ui.add_space(6.0);
    r.inner
}

fn title(ui: &mut egui::Ui, t: &str) {
    ui.label(strong(t, 16.0));
}
fn hint(ui: &mut egui::Ui, t: impl Into<String>) {
    ui.add(egui::Label::new(RichText::new(t).weak().size(13.0)).wrap());
}
fn main_button(t: &str, color: Color32) -> egui::Button<'_> {
    egui::Button::new(strong(t, 14.5).color(Color32::WHITE)).fill(color)
}

/// Text on the left that wraps, a switch on the right. True if it was clicked.
fn setting(ui: &mut egui::Ui, on: bool, enabled: bool, name: &str, text: &str) -> bool {
    ui.horizontal_top(|ui| {
        let width = ui.available_width() - 44.0 - 16.0;
        ui.vertical(|ui| {
            ui.set_width(width);
            ui.label(strong(name, 14.5));
            hint(ui, text);
        });
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Min), |ui| switch(ui, on, enabled, name).clicked()).inner
    }).inner
}

impl eframe::App for App {
    fn on_exit(&mut self) {
        self.host.set_enabled(false);
        std::thread::sleep(Duration::from_millis(350)); // lets the viewer hear about it
    }

    fn ui(&mut self, ui: &mut egui::Ui, _: &mut eframe::Frame) {
        let s = self.host.status();
        let back = egui::Frame::new().fill(ui.visuals().panel_fill);
        egui::CentralPanel::default().frame(back).show(ui, |ui| {
            egui::ScrollArea::vertical().auto_shrink(false).show(ui, |ui| {
                ui.add_space(14.0);
                // Lines get hard to read, and switches end up far from their text, in a wide window.
                let width = (ui.available_width() - 32.0).min(640.0);
                let side = (ui.available_width() - width) / 2.0;
                ui.horizontal_top(|ui| {
                    ui.spacing_mut().item_spacing.x = 0.0;
                    ui.add_space(side);
                    ui.vertical(|ui| {
                        ui.spacing_mut().item_spacing.x = 8.0;
                        ui.set_width(width);
                        self.page(ui, &s);
                    });
                });
                ui.add_space(14.0);
            });
        });
        if let Some((key, name)) = self.remove.clone() {
            let frame = egui::Frame::popup(ui.style()).inner_margin(18).corner_radius(12);
            let m = egui::Modal::new(egui::Id::unique("remove")).frame(frame).show(ui.ctx(), |ui| {
                ui.set_width(300.0);
                title(ui, &format!("Remove {name}?"));
                ui.label("It will need a new pairing code to connect again.");
                ui.add_space(8.0);
                ui.horizontal(|ui| {
                    if ui.add(main_button("Remove", RED)).clicked() {
                        self.host.remove_device(&key);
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

/// Teal that white text can be read on.
const DEEP: Color32 = Color32::from_rgb(15, 118, 110);
const RED: Color32 = Color32::from_rgb(185, 40, 40);

impl App {
    fn page(&mut self, ui: &mut egui::Ui, s: &Status) {
        self.top(ui, s);
        let busy = s.live.is_some() || s.prompt.is_some() || s.pairing_code.is_some();
        self.updates.show(ui, busy, || {
            self.host.set_enabled(false);
            std::thread::sleep(Duration::from_millis(350));
        });
        ui.add_space(4.0);
        self.pairing(ui, s);
        self.settings(ui, s);
        hint(ui, "Ctrl+Alt+F12 turns sharing off from anywhere.");
        self.updates.check_button(ui);
    }

    /// What is going on, and the main switch.
    fn top(&mut self, ui: &mut egui::Ui, s: &Status) {
        let ready = self.overlay.load(Ordering::Relaxed);
        let dark = ui.visuals().dark_mode;
        let (tint, head, text) = match (&s.live, ready, s.enabled, s.online) {
            (_, false, ..) => (Some(AMBER), "Sharing is not possible".into(), "The bar that shows when someone is watching could not start. Close the app and open it again."),
            (_, _, false, _) => (None, "Sharing is off".into(), "Nobody can connect or ask to connect."),
            (Some(l), ..) if l.paused => (Some(Color32::GRAY), "Paused".into(), "They stay connected but see and hear nothing."),
            (Some(l), ..) if l.control => (Some(AMBER), format!("{} is controlling this PC", l.peer), "Move your own mouse to interrupt."),
            (Some(l), ..) if !l.extras.is_empty() => (Some(AMBER), format!("{} is watching your screen", l.peer), "They can do more than that:"),
            (Some(l), ..) => (Some(TEAL), format!("{} is watching your screen", l.peer), if l.sound { "They also hear what this PC plays." } else { "They cannot click or type." }),
            (None, .., false) => (None, "Connecting…".into(), "Waiting for the internet."),
            _ if s.auto_accept => (Some(AMBER), "Sharing is on".into(), "Paired devices are let in without asking you."),
            _ => (Some(TEAL), "Sharing is on".into(), "Paired devices can ask to see your screen. You are asked every time."),
        };
        card(ui, tint, |ui| {
            ui.horizontal(|ui| {
                let (r, _) = ui.allocate_exact_size(vec2(10.0, 10.0), egui::Sense::hover());
                ui.painter().circle_filled(r.center(), 5.0, tint.unwrap_or(Color32::GRAY));
                ui.label(RichText::new("Twin Manager").weak().size(13.0));
            });
            ui.horizontal_top(|ui| {
                let width = ui.available_width() - 44.0 - 16.0;
                ui.vertical(|ui| {
                    ui.set_width(width);
                    ui.add(egui::Label::new(strong(head, 20.0)).wrap());
                    ui.add(egui::Label::new(text).wrap());
                });
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Min), |ui| {
                    if switch(ui, s.enabled, ready, "Sharing").clicked() {
                        if s.enabled {
                            self.host.stop(); // also ends accepting automatically
                        }
                        self.host.set_enabled(!s.enabled);
                    }
                });
            });
            if let Some(l) = &s.live {
                if !l.uses.is_empty() {
                    ui.label(format!("Also using: {}", l.uses));
                }
                ui.add_space(6.0);
                ui.horizontal_wrapped(|ui| {
                    if ui.add(main_button("Stop sharing", RED)).clicked() {
                        self.host.stop();
                    }
                    if ui.button(if l.paused { "Resume" } else { "Pause" }).clicked() {
                        self.host.set_paused(!l.paused);
                    }
                    if l.control && ui.button("Take back control").clicked() {
                        self.host.revoke_control();
                    }
                    for x in &l.extras {
                        let t = match x {
                            Extra::Microphone => "Stop microphone",
                            Extra::Camera => "Stop camera",
                            Extra::Shell => "Stop commands",
                        };
                        if ui.button(t).clicked() {
                            self.host.revoke(*x);
                        }
                    }
                });
            }
            if let Some(l) = s.live.as_ref().filter(|l| !l.command.is_empty()) {
                hint(ui, format!("Last command: {}", l.command));
            }
            if !s.message.is_empty() {
                ui.add_space(2.0);
                ui.add(egui::Label::new(RichText::new(&s.message).color(accent(dark))).wrap());
            }
        });
    }

    fn pairing(&mut self, ui: &mut egui::Ui, s: &Status) {
        card(ui, None, |ui| {
            title(ui, "Paired devices");
            if s.devices.is_empty() {
                hint(ui, "None yet. Create a code and send it to the person who should see your screen.");
            }
            for d in &s.devices {
                ui.horizontal(|ui| {
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if ui.button("Remove").clicked() {
                            self.remove = Some((d.key.clone(), d.name.clone()));
                        }
                        ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
                            ui.add(egui::Label::new(&d.name).wrap()).on_hover_text(format!("Key {}…", &d.key[..16]));
                        });
                    });
                });
            }
            ui.add_space(4.0);
            if let Some(code) = &s.pairing_code {
                ui.separator();
                ui.label("Send this code only to the person you trust. It works once.");
                egui::Frame::new().fill(ui.visuals().extreme_bg_color).corner_radius(8).inner_margin(10).show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.add(egui::Label::new(RichText::new(code).monospace().size(12.0)).wrap());
                });
                ui.horizontal_wrapped(|ui| {
                    let done = self.copied.is_some_and(|t| t.elapsed() < Duration::from_secs(2));
                    if ui.add(main_button(if done { "Copied" } else { "Copy code" }, DEEP)).clicked() {
                        ui.ctx().copy_text(code.clone());
                        self.copied = Some(std::time::Instant::now());
                    }
                    if ui.button("Cancel").clicked() {
                        self.host.cancel_pairing();
                    }
                    ui.label(RichText::new(format!("Expires in {}:{:02}", s.pairing_seconds / 60, s.pairing_seconds % 60)).weak());
                });
                ui.ctx().request_repaint_after(Duration::from_secs(1));
            } else {
                if ui.add_enabled(s.enabled && s.online, main_button("Create pairing code", DEEP)).clicked() {
                    self.host.start_pairing();
                }
                if !s.enabled {
                    hint(ui, "Turn sharing on first.");
                }
            }
        });
    }

    fn settings(&mut self, ui: &mut egui::Ui, s: &Status) {
        card(ui, None, |ui| {
            title(ui, "Settings");
            ui.add_space(4.0);
            if setting(ui, s.share_sound, true, "Share sound", "Whoever watches also hears what this PC plays. This is not the microphone.") {
                self.host.set_share_sound(!s.share_sound);
            }
            ui.separator();
            if setting(ui, s.allow_control, true, "Allow control requests", "Paired devices can ask to use your mouse and keyboard.") {
                self.host.set_allow_control(!s.allow_control);
            }
            ui.separator();
            if setting(ui, s.autostart, true, "Open with Windows", "Opens minimized when you sign in, with sharing on.") {
                match open_with_windows(!s.autostart) {
                    Ok(()) => {
                        self.note.clear();
                        self.host.set_autostart(!s.autostart);
                    }
                    Err(e) => self.note = format!("Could not change it: {e}"),
                }
            }
            if !self.note.is_empty() {
                ui.add(egui::Label::new(RichText::new(&self.note).color(warning(ui.visuals().dark_mode))).wrap());
            }
        });
        card(ui, None, |ui| {
            let all = Extra::ALL.iter().all(|x| s.allowed_extras.contains(x));
            if setting(ui, all, true, "Microphone, camera and commands", "Switches all three on or off. Paired devices can then ask for them, and you are asked each time, like for control.") {
                Extra::ALL.into_iter().for_each(|x| self.host.allow_extra(x, !all));
            }
            for (x, name, text) in [
                (Extra::Microphone, "Allow microphone requests", "They hear you and everything around this PC."),
                (Extra::Camera, "Allow camera requests", "They see what your camera sees."),
                (Extra::Shell, "Allow command requests", "They can run PowerShell commands as you. That can read, change and delete your files."),
            ] {
                ui.separator();
                let on = s.allowed_extras.contains(&x);
                if setting(ui, on, true, name, text) {
                    self.host.allow_extra(x, !on);
                }
            }
        });
        card(ui, s.auto_accept.then_some(AMBER), |ui| {
            let mut can = vec!["watch"];
            can.extend(s.allow_control.then_some("control"));
            for (x, t) in [(Extra::Microphone, "listen to the microphone of"), (Extra::Camera, "see the camera of"), (Extra::Shell, "run commands on")] {
                can.extend(s.allowed_extras.contains(&x).then_some(t));
            }
            let last = can.pop().unwrap_or_default();
            let what = if can.is_empty() { format!("{last} this PC") } else { format!("{} and {last} this PC", can.join(", ")) };
            let text = format!(
                "Anyone you paired with can {what} without asking you. Pairing still asks. \
                It stays on through one restart, then turns itself off. Stopping a session or taking back control also turns it off."
            );
            if setting(ui, s.auto_accept, true, "Accept requests automatically", &text) {
                self.host.set_auto_accept(!s.auto_accept);
            }
            if s.auto_accept {
                let left = if s.auto_accept_restarts > 0 { "On. It stays on through one more restart." } else { "On. It turns itself off at the next restart." };
                ui.add(egui::Label::new(strong(left, 14.5).color(warning(ui.visuals().dark_mode))).wrap());
            }
        });
    }
}
