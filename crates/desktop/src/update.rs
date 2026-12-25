//! Shows and installs updates on Windows and Linux. Finding and checking them is in `twin_core::update`.
use crate::{AMBER, TEAL};
use anyhow::{Context, Result, ensure};
use eframe::egui::{self, RichText};
use std::{path::{Path, PathBuf}, process::Command, sync::{Arc, OnceLock}};
use twin_core::update::{CURRENT, FILE, RELEASES, State, Updater};

pub struct Updates(Arc<Updater>);

/// Asked for at startup: once the file is replaced, Linux reports a different name.
fn exe() -> Result<&'static Path> {
    static EXE: OnceLock<Option<PathBuf>> = OnceLock::new();
    EXE.get_or_init(|| std::env::current_exe().ok()).as_deref().context("Could not find the app's own file")
}

fn beside(exe: &Path, end: &str) -> PathBuf {
    let mut n = exe.file_stem().unwrap_or_default().to_os_string();
    n.push(end);
    exe.with_file_name(n)
}

const NEW: &str = if cfg!(windows) { "-new.exe" } else { "-new" };
#[cfg(windows)]
const OLD: &str = "-old.exe";

/// Removes what the last update left behind. On Windows a running program cannot be deleted.
pub fn clean_up() {
    let Ok(exe) = exe() else { return };
    #[cfg(windows)]
    {
        let old = beside(exe, OLD);
        std::thread::spawn(move || {
            for _ in 0..20 {
                if !old.exists() || std::fs::remove_file(&old).is_ok() {
                    return;
                }
                std::thread::sleep(std::time::Duration::from_millis(500));
            }
        });
    }
    let _ = std::fs::remove_file(beside(exe, NEW));
}

impl Updates {
    pub fn new(rt: &tokio::runtime::Handle, ctx: &egui::Context) -> Self {
        let ctx = ctx.clone();
        Self(Updater::new(rt.clone(), &crate::data_dir(), FILE, move || ctx.request_repaint()))
    }

    /// The version, a button to look for a newer one, and what came of it.
    pub fn check_button(&self, ui: &mut egui::Ui) {
        ui.horizontal_wrapped(|ui| {
            ui.label(RichText::new(format!("Version {CURRENT}")).weak());
            let state = self.0.state();
            if state == State::Checking {
                ui.spinner();
                ui.label("Looking for updates…");
                return;
            }
            // Otherwise the box about the new version says it all.
            if !matches!(state, State::None | State::UpToDate | State::CheckFailed { .. }) {
                return;
            }
            if ui.button("Check for updates").clicked() {
                self.0.check_now();
            }
            match state {
                State::UpToDate => { ui.label(RichText::new("This is the newest version.").color(TEAL)); }
                State::CheckFailed { error } => { ui.label(RichText::new(error).color(AMBER)); }
                _ => {}
            }
        });
    }

    /// `busy`: now is a bad moment to restart. `before` runs right before restarting.
    pub fn show(&self, ui: &mut egui::Ui, busy: bool, before: impl FnOnce()) {
        let (version, text, button) = match self.0.state() {
            State::None | State::Checking | State::UpToDate | State::CheckFailed { .. } => return,
            State::Available { version, notes } => (version, RichText::new(notes), Some("Update and restart")),
            State::Downloading { version, percent } => (version, RichText::new(format!("Downloading… {percent}%")), None),
            State::Failed { version, error } => (version, RichText::new(error).color(AMBER), Some("Try again")),
            State::Ready { version, path } => {
                if !busy {
                    // Only returns if it did not work.
                    if let Err(e) = install(&path, &version, before) {
                        self.0.failed(&format!("{e:#}"));
                    }
                }
                (version, RichText::new("Installs when you are done here."), None)
            }
        };
        ui.group(|ui| {
            ui.set_width(ui.available_width());
            ui.label(RichText::new(format!("Version {version} is available")).color(TEAL).strong());
            if !text.is_empty() {
                ui.label(text);
            }
            if let Some(b) = button {
                ui.horizontal(|ui| {
                    if ui.add_enabled(!busy, egui::Button::new(b)).clicked() {
                        self.0.download();
                    }
                    ui.hyperlink_to("Download it yourself", RELEASES);
                });
            }
        });
    }
}

fn install(file: &Path, version: &str, before: impl FnOnce()) -> Result<()> {
    let exe = exe()?;
    let new = beside(exe, NEW);
    let place = || format!("Could not write to {}", exe.parent().unwrap_or(exe).display());
    std::fs::copy(file, &new).with_context(place)?;
    #[cfg(unix)]
    std::fs::set_permissions(&new, std::os::unix::fs::PermissionsExt::from_mode(0o755))?;
    // Never swap in something that cannot run here, for example because of a missing library.
    let r = Command::new(&new).arg("--version").output();
    let runs = r.is_ok_and(|o| o.status.success() && String::from_utf8_lossy(&o.stdout).trim() == version);
    if !runs {
        let _ = std::fs::remove_file(&new);
    }
    ensure!(runs, "The new version does not run on this computer, so the current one was kept");
    #[cfg(unix)]
    {
        std::fs::rename(&new, exe).with_context(place)?;
        before();
        let e = std::os::unix::process::CommandExt::exec(Command::new(exe).args(std::env::args_os().skip(1)));
        Err(e).context("Updated. Please start the app again")
    }
    #[cfg(windows)]
    {
        let old = beside(exe, OLD);
        let _ = std::fs::remove_file(&old);
        std::fs::rename(exe, &old).with_context(place)?;
        if let Err(e) = std::fs::rename(&new, exe) {
            let _ = std::fs::rename(&old, exe);
            return Err(e).with_context(place);
        }
        before();
        // Without arguments: whoever just asked for the update wants to see the window.
        Command::new(exe).spawn().context("Updated. Please start the app again")?;
        std::process::exit(0);
    }
}
