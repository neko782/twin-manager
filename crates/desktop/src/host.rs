//! Windows main window: switches, pairing and the list of paired devices.
//! Consent prompts and the live banner are separate native windows, see `win::overlay`.
use crate::{AMBER, TEAL, switch, win};
use eframe::egui::{self, RichText};
use std::{sync::{Arc, atomic::Ordering}, time::Duration};
use twin_core::host::Host;

pub struct App {
    host: Arc<Host>,
    overlay: Arc<std::sync::atomic::AtomicBool>,
    copied: Option<std::time::Instant>,
    remove: Option<(String, String)>,
    updates: crate::update::Updates,
}

impl App {
    pub fn new(cc: &eframe::CreationContext<'_>, rt: tokio::runtime::Handle) -> anyhow::Result<Self> {
        let host = Host::new(rt.clone(), &crate::data_dir(), &crate::device_name(), false, true)?;
        let (ctx, mut rx) = (cc.egui_ctx.clone(), host.subscribe());
        rt.spawn(async move {
            while rx.changed().await.is_ok() {
                ctx.request_repaint();
            }
        });
        let overlay = win::start(host.clone());
        Ok(Self { updates: crate::update::Updates::new(&rt, &cc.egui_ctx), host, overlay, copied: None, remove: None })
    }
}

impl eframe::App for App {
    fn on_exit(&mut self) {
        self.host.set_enabled(false);
        std::thread::sleep(Duration::from_millis(350)); // lets the viewer hear about it
    }

    fn ui(&mut self, ui: &mut egui::Ui, _: &mut eframe::Frame) {
        let s = self.host.status();
        let ready = self.overlay.load(Ordering::Relaxed);
        egui::CentralPanel::default().show(ui, |ui| {
            egui::ScrollArea::vertical().show(ui, |ui| {
                ui.heading("Twin Manager");
                ui.add_space(4.0);
                let busy = s.live.is_some() || s.prompt.is_some() || s.pairing_code.is_some();
                self.updates.show(ui, busy, || {
                    self.host.set_enabled(false);
                    std::thread::sleep(Duration::from_millis(350));
                });
                ui.group(|ui| {
                    ui.set_width(ui.available_width());
                    ui.horizontal(|ui| {
                        if switch(ui, s.enabled, ready, "Sharing").clicked() {
                            self.host.set_enabled(!s.enabled);
                        }
                        ui.label(RichText::new(if s.enabled { "Sharing is on" } else { "Sharing is off" }).strong().size(17.0));
                    });
                    ui.label(match (ready, s.enabled, s.online) {
                        (false, ..) => "The on-screen warning bar could not start, so sharing is disabled. Restart the app.",
                        (_, false, _) => "Nobody can connect or ask to connect.",
                        (_, true, false) => "Connecting to the internet…",
                        _ => "Paired devices can ask to see this screen. You are asked every time.",
                    });
                });

                if let Some(l) = &s.live {
                    ui.group(|ui| {
                        ui.set_width(ui.available_width());
                        let (c, t) = match (l.paused, l.control) {
                            (true, _) => (egui::Color32::GRAY, format!("Paused. {} sees nothing.", l.peer)),
                            (_, true) => (AMBER, format!("{} is controlling this computer", l.peer)),
                            _ => (TEAL, format!("{} is watching your screen", l.peer)),
                        };
                        ui.label(RichText::new(t).color(c).strong());
                        ui.horizontal_wrapped(|ui| {
                            if ui.button("Stop sharing").clicked() {
                                self.host.stop();
                            }
                            if ui.button(if l.paused { "Resume" } else { "Pause" }).clicked() {
                                self.host.set_paused(!l.paused);
                            }
                            if l.control && ui.button("Take back control").clicked() {
                                self.host.revoke_control();
                            }
                        });
                    });
                }

                ui.horizontal(|ui| {
                    if switch(ui, s.allow_control, true, "Allow control requests").clicked() {
                        self.host.set_allow_control(!s.allow_control);
                    }
                    ui.label("Allow requests to control mouse and keyboard");
                });
                ui.label(RichText::new("Ctrl+Alt+F12 turns everything off from anywhere.").weak());
                if !s.message.is_empty() {
                    ui.label(&s.message);
                }
                ui.separator();

                ui.label(RichText::new("Pair a device").strong());
                if let Some(code) = &s.pairing_code {
                    ui.label("Send this code only to the person you trust. It works once.");
                    ui.add(egui::Label::new(RichText::new(code).monospace().size(12.0)).wrap());
                    ui.horizontal(|ui| {
                        let done = self.copied.is_some_and(|t| t.elapsed() < Duration::from_secs(2));
                        if ui.button(if done { "Copied" } else { "Copy code" }).clicked() {
                            ui.ctx().copy_text(code.clone());
                            self.copied = Some(std::time::Instant::now());
                        }
                        if ui.button("Cancel").clicked() {
                            self.host.cancel_pairing();
                        }
                        ui.label(RichText::new(format!("Expires in {}:{:02}", s.pairing_seconds / 60, s.pairing_seconds % 60)).weak());
                    });
                    ui.ctx().request_repaint_after(Duration::from_secs(1));
                } else if ui.add_enabled(s.enabled && s.online, egui::Button::new("Create pairing code")).clicked() {
                    self.host.start_pairing();
                }
                if !s.enabled {
                    ui.label(RichText::new("Turn sharing on first.").weak());
                }
                ui.separator();

                ui.label(RichText::new("Paired devices").strong());
                if s.devices.is_empty() {
                    ui.label(RichText::new("None yet.").weak());
                }
                for d in &s.devices {
                    ui.horizontal(|ui| {
                        ui.label(&d.name).on_hover_text(format!("Key {}…", &d.key[..16]));
                        if ui.button("Remove").clicked() {
                            self.remove = Some((d.key.clone(), d.name.clone()));
                        }
                    });
                }
            });
        });
        if let Some((key, name)) = self.remove.clone() {
            let m = egui::Modal::new(egui::Id::unique("remove")).show(ui.ctx(), |ui| {
                ui.label(format!("Remove {name}? It will need a new pairing code to connect again."));
                ui.horizontal(|ui| {
                    if ui.button("Remove").clicked() {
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
