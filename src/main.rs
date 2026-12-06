#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod activity;
mod index;
mod ui;

use eframe::egui;
use std::path::PathBuf;

fn main() -> eframe::Result<()> {
    let data_dir = std::env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir)
        .join("Porzadnik");
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_inner_size([1020.0, 690.0])
            .with_min_inner_size([790.0, 560.0]),
        ..Default::default()
    };
    eframe::run_native(
        "Porządnik",
        options,
        Box::new(move |context| {
            Ok(Box::new(ui::Window::new(
                context.egui_ctx.clone(),
                data_dir,
            )))
        }),
    )
}
