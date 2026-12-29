//! Top-level `eframe::App` state and Word-style WYSIWYG UI shell for EditPDF.

use std::path::PathBuf;

/// Primary ribbon tabs displayed in the top menu bar.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum RibbonTab {
    #[default]
    File,
    Home,
    Insert,
    Table,
    Vector,
    View,
}

impl RibbonTab {
    /// All ribbon tabs in display order.
    pub const ALL: [Self; 6] = [
        Self::File,
        Self::Home,
        Self::Insert,
        Self::Table,
        Self::Vector,
        Self::View,
    ];

    /// Human-readable UI label for the ribbon tab.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::File => "File",
            Self::Home => "Home",
            Self::Insert => "Inserisci",
            Self::Table => "Tabella",
            Self::Vector => "Vettori",
            Self::View => "Visualizza",
        }
    }
}

/// Top-level application state for the EditPDF desktop editor.
#[derive(Debug)]
pub struct EditPdfApp {
    /// Canvas zoom factor expressed as a percentage (e.g. `100.0` = 100%).
    pub zoom_percent: f32,
    /// Currently active 1-based page number.
    pub current_page: usize,
    /// Total number of pages in the currently loaded document (`0` when no file is open).
    pub total_pages: usize,
    /// Currently selected ribbon tab.
    pub active_tab: RibbonTab,
    /// Message displayed in the bottom status bar.
    pub status_message: String,
    /// Path to the currently selected PDF file, if any.
    pub selected_file: Option<PathBuf>,
}

impl Default for EditPdfApp {
    fn default() -> Self {
        Self {
            zoom_percent: 100.0,
            current_page: 1,
            total_pages: 0,
            active_tab: RibbonTab::Home,
            status_message: String::from("Pronto — 100% Pure Rust Offline"),
            selected_file: None,
        }
    }
}

impl EditPdfApp {
    fn open_pdf_dialog(&mut self) {
        if let Some(path) = rfd::FileDialog::new()
            .add_filter("PDF", &["pdf"])
            .pick_file()
        {
            tracing::info!(path = %path.display(), "File PDF selezionato");
            let file_name = path.file_name().map_or_else(
                || path.display().to_string(),
                |n| n.to_string_lossy().into_owned(),
            );
            self.status_message = format!("Selezionato: {file_name} — 100% Pure Rust Offline");
            self.current_page = 1;
            self.total_pages = 1;
            self.selected_file = Some(path);
        }
    }

    fn adjust_zoom(&mut self, delta: f32) {
        self.zoom_percent = (self.zoom_percent + delta).clamp(25.0, 400.0);
    }

    fn render_top_ribbon(&mut self, ui: &mut egui::Ui) {
        egui::Panel::top("top_ribbon_panel").show(ui, |ui| {
            ui.add_space(4.0);
            ui.horizontal(|ui| {
                for tab in RibbonTab::ALL {
                    if ui
                        .selectable_label(self.active_tab == tab, tab.label())
                        .clicked()
                    {
                        self.active_tab = tab;
                    }
                }

                ui.separator();

                if ui.button("Undo").clicked() {
                    self.status_message = String::from("Undo (Milestone 2)");
                }
                if ui.button("Redo").clicked() {
                    self.status_message = String::from("Redo (Milestone 2)");
                }
            });

            ui.separator();

            ui.horizontal_wrapped(|ui| {
                if ui.button("Apri PDF...").clicked() {
                    self.open_pdf_dialog();
                }

                let has_file = self.selected_file.is_some();
                if ui.add_enabled(has_file, egui::Button::new("Salva")).clicked() {
                    self.status_message =
                        String::from("Salvataggio chirurgico disponibile in Milestone 2");
                }

                ui.separator();

                if ui.button("Zoom -").clicked() {
                    self.adjust_zoom(-25.0);
                }
                ui.label(format!("{:.0}%", self.zoom_percent));
                if ui.button("Zoom +").clicked() {
                    self.adjust_zoom(25.0);
                }

                ui.separator();

                match self.active_tab {
                    RibbonTab::File => {
                        ui.label("Gestione documento PDF locale offline");
                    }
                    RibbonTab::Home => {
                        let _ = ui.button("B");
                        let _ = ui.button("I");
                        let _ = ui.button("U");
                        ui.label("Font / Stile paragrafo");
                    }
                    RibbonTab::Insert => {
                        let _ = ui.button("+ Testo");
                        let _ = ui.button("+ Immagine");
                        let _ = ui.button("+ Tabella");
                        let _ = ui.button("+ Bézier");
                    }
                    RibbonTab::Table => {
                        let _ = ui.button("+ Riga");
                        let _ = ui.button("+ Colonna");
                        ui.label("Bordi & Padding celle");
                    }
                    RibbonTab::Vector => {
                        let _ = ui.button("Modifica Nodi Bézier");
                        let _ = ui.button("Traccia / Riempimento");
                    }
                    RibbonTab::View => {
                        if ui.button("100%").clicked() {
                            self.zoom_percent = 100.0;
                        }
                        ui.label("Guide magnetiche & Ispettore Scene Graph");
                    }
                }
            });
            ui.add_space(4.0);
        });
    }

    fn render_bottom_status_bar(&self, ui: &mut egui::Ui) {
        egui::Panel::bottom("bottom_status_panel").show(ui, |ui| {
            ui.horizontal(|ui| {
                let displayed_page = if self.total_pages == 0 {
                    0
                } else {
                    self.current_page
                };
                ui.label(format!(
                    "Pagina {} di {} | {} | Zoom {:.0}%",
                    displayed_page, self.total_pages, self.status_message, self.zoom_percent
                ));
            });
        });
    }

    fn render_left_thumbnails(&mut self, ui: &mut egui::Ui) {
        egui::Panel::left("left_thumbnails_panel")
            .resizable(true)
            .default_size(170.0)
            .min_size(130.0)
            .show(ui, |ui| {
                ui.heading("Miniature");
                ui.separator();

                egui::ScrollArea::vertical().show(ui, |ui| {
                    if self.total_pages == 0 {
                        ui.weak("Nessuna pagina caricata.");
                    } else {
                        for page_idx in 1..=self.total_pages {
                            let selected = self.current_page == page_idx;
                            if ui
                                .selectable_label(selected, format!("Pag. {page_idx}"))
                                .clicked()
                            {
                                self.current_page = page_idx;
                            }
                        }
                    }

                    ui.add_space(8.0);
                    if ui.button("+ Pagina").clicked() {
                        self.total_pages += 1;
                        self.current_page = self.total_pages;
                        self.status_message = format!(
                            "Aggiunta pagina {} (placeholder) — 100% Pure Rust Offline",
                            self.total_pages
                        );
                    }
                });
            });
    }

    fn render_right_inspector(&self, ui: &mut egui::Ui) {
        egui::Panel::right("right_inspector_panel")
            .resizable(true)
            .default_size(230.0)
            .min_size(180.0)
            .show(ui, |ui| {
                ui.heading("Ispettore");
                ui.label("Proprietà");
                ui.separator();

                egui::Grid::new("inspector_properties_grid")
                    .num_columns(2)
                    .spacing([12.0, 8.0])
                    .striped(true)
                    .show(ui, |ui| {
                        ui.label("Posizione X / Y");
                        ui.weak("— / —");
                        ui.end_row();

                        ui.label("Larghezza / Altezza");
                        ui.weak("— / —");
                        ui.end_row();

                        ui.label("Font / Fallback");
                        ui.weak("Nessuna selezione");
                        ui.end_row();

                        ui.label("Bordi Tabella");
                        ui.weak("—");
                        ui.end_row();

                        ui.label("Nodi Bézier");
                        ui.weak("0 selezionati");
                        ui.end_row();

                        ui.label("Opacità / Z-Order");
                        ui.weak("100% / —");
                        ui.end_row();
                    });
            });
    }

    fn render_central_canvas(&mut self, ui: &mut egui::Ui) {
        egui::CentralPanel::default().show(ui, |ui| {
            ui.vertical_centered(|ui| {
                ui.add_space(60.0);
                egui::Frame::group(ui.style()).show(ui, |ui| {
                    ui.set_max_width(480.0);
                    ui.add_space(12.0);
                    ui.vertical_centered(|ui| {
                        ui.heading("EditPDF — Canvas WYSIWYG");
                        ui.add_space(8.0);

                        if let Some(path) = &self.selected_file {
                            ui.label(format!("Documento selezionato: {}", path.display()));
                            ui.add_space(4.0);
                            ui.weak(
                                "Il rendering ibrido a 2 livelli (hayro + tiny-skia) \
                                 verrà attivato nella Milestone 1.",
                            );
                        } else {
                            ui.label(
                                "Apri un file PDF per iniziare a modificare testo, \
                                 tabelle dinamiche, immagini e curve di Bézier.",
                            );
                            ui.add_space(12.0);
                            if ui.button("Apri PDF...").clicked() {
                                self.open_pdf_dialog();
                            }
                        }
                    });
                    ui.add_space(12.0);
                });
            });
        });
    }
}

impl eframe::App for EditPdfApp {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        self.render_top_ribbon(ui);
        self.render_bottom_status_bar(ui);
        self.render_left_thumbnails(ui);
        self.render_right_inspector(ui);
        self.render_central_canvas(ui);
    }
}
