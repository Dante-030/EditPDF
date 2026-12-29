//! Desktop WYSIWYG GUI entry point for EditPDF (100% Pure Rust, Offline).

mod app;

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

    eframe::run_native(
        "EditPDF",
        options,
        Box::new(|_cc| Ok(Box::new(app::EditPdfApp::default()))),
    )
}
