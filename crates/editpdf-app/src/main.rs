//! Desktop WYSIWYG GUI entry point for EditPDF (100% Pure Rust, Offline).

#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod app;
mod autosave;

use tracing_subscriber::EnvFilter;

fn main() -> eframe::Result {
    tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info")),
        )
        .init();

    tracing::info!("Avvio di EditPDF (100% Pure Rust Offline)");

    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_inner_size([1280.0, 820.0])
            .with_min_inner_size([800.0, 560.0]),
        ..eframe::NativeOptions::default()
    };

    let initial_file = std::env::args_os().nth(1).map(std::path::PathBuf::from);

    eframe::run_native(
        "EditPDF",
        options,
        Box::new(move |cc| {
            let mut app = app::EditPdfApp::default();
            if let Some(path) = initial_file {
                app.open_pdf_path(path, &cc.egui_ctx);
            }
            Ok(Box::new(app))
        }),
    )
}
