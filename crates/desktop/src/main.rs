#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]
//! Windows: the host. Linux: the viewer.
use eframe::egui;
use std::path::PathBuf;

#[cfg(not(windows))]
mod decode;
#[cfg(not(windows))]
mod mcp;
#[cfg(not(windows))]
mod sound;
#[cfg(not(windows))]
mod viewer;
mod update;
#[cfg(windows)]
mod host;
#[cfg(windows)]
mod win;

pub const TEAL: egui::Color32 = egui::Color32::from_rgb(13, 148, 136);
pub const AMBER: egui::Color32 = egui::Color32::from_rgb(217, 119, 6);

fn data_dir() -> PathBuf {
    if let Some(d) = std::env::var_os("TWIN_MANAGER_DIR") {
        return d.into();
    }
    #[cfg(windows)]
    let base = std::env::var_os("LOCALAPPDATA").map(PathBuf::from);
    #[cfg(not(windows))]
    let base = std::env::var_os("XDG_DATA_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".local/share")));
    base.unwrap_or_else(|| ".".into()).join("twin-manager")
}

fn device_name() -> String {
    std::env::var("COMPUTERNAME")
        .ok()
        .or_else(|| std::fs::read_to_string("/etc/hostname").ok())
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "Computer".into())
}

/// A sliding on/off switch.
pub fn switch(ui: &mut egui::Ui, on: bool, enabled: bool, label: &str) -> egui::Response {
    let sense = if enabled { egui::Sense::click() } else { egui::Sense::hover() };
    let (rect, r) = ui.allocate_exact_size(egui::vec2(44.0, 24.0), sense);
    r.widget_info(|| egui::WidgetInfo::selected(egui::Role::CheckBox, enabled, on, label));
    let t = ui.ctx().animate_bool(r.id, on);
    let mut c = if on { TEAL } else { egui::Color32::from_gray(120) };
    if !enabled {
        c = c.gamma_multiply(0.4);
    }
    ui.painter().rect_filled(rect, 12.0, c);
    if r.has_focus() {
        ui.painter().rect_stroke(rect.expand(2.0), 14.0, ui.visuals().selection.stroke, egui::StrokeKind::Outside);
    }
    let x = egui::lerp(rect.left() + 12.0..=rect.right() - 12.0, t);
    ui.painter().circle_filled(egui::pos2(x, rect.center().y), 9.0, egui::Color32::WHITE);
    r
}

fn main() -> eframe::Result {
    // The updater runs a new version once like this, to see that it starts at all here.
    if std::env::args().nth(1).as_deref() == Some("--version") {
        use std::io::Write;
        let _ = writeln!(std::io::stdout(), "{}", twin_core::update::CURRENT);
        return Ok(());
    }
    #[cfg(not(windows))]
    {
        let args: Vec<String> = std::env::args().skip(1).collect();
        if args.first().is_some_and(|a| a == "mcp") {
            if let Err(e) = mcp::main(&args[1..]) {
                eprintln!("{e:#}");
                std::process::exit(1);
            }
            return Ok(());
        }
    }
    #[cfg(windows)]
    if !host::only_one() {
        return Ok(());
    }
    update::clean_up();
    let rt = tokio::runtime::Runtime::new().expect("async runtime");
    #[cfg(windows)]
    let size = [480.0, 720.0];
    #[cfg(not(windows))]
    let size = [1100.0, 720.0];
    let icon = eframe::icon_data::from_png_bytes(include_bytes!("../../../assets/icon.png")).expect("bundled icon");
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default().with_inner_size(size).with_min_inner_size([420.0, 480.0]).with_app_id("twin-manager").with_icon(icon),
        ..Default::default()
    };
    #[cfg(windows)]
    win::dpi_aware();
    let handle = rt.handle().clone();
    eframe::run_native(
        "Twin Manager",
        options,
        Box::new(move |cc| {
            cc.egui_ctx.options_mut(|o| o.zoom_with_keyboard = false); // Ctrl +/- belongs to the remote side
            cc.egui_ctx.all_styles_mut(|s| {
                s.spacing.button_padding = egui::vec2(12.0, 7.0);
                s.spacing.item_spacing.y = 8.0;
            });
            #[cfg(windows)]
            if std::env::args().nth(1).as_deref() == Some(host::AT_SIGN_IN) {
                cc.egui_ctx.send_viewport_cmd(egui::ViewportCommand::Minimized(true));
            }
            #[cfg(windows)]
            return Ok(Box::new(host::App::new(cc, handle)?));
            #[cfg(not(windows))]
            Ok(Box::new(viewer::App::new(cc, handle)?))
        }),
    )
}
