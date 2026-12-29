//! Top-level `eframe::App` state and Word-style WYSIWYG UI shell for EditPDF.

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;

use editpdf_import::{ImportError, ImportOptions};
use editpdf_model::{Document, NodeId, PageId, PageState, SceneNode};
use editpdf_render::{AsyncRenderWorker, RenderRequest, RenderedTile, TileKey};

const THUMBNAIL_SCALE: f32 = 0.25;
const THUMBNAIL_ZOOM_BUCKET: u32 = 25;
const MIN_ZOOM_PERCENT: f32 = 25.0;
const MAX_ZOOM_PERCENT: f32 = 400.0;
const ZOOM_STEP_PERCENT: f32 = 25.0;
const MAX_CACHED_PAGE_TEXTURES: usize = 24;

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
    /// Path to the currently loaded PDF file, if any.
    pub selected_file: Option<PathBuf>,
    /// Whether scene-graph bounding-box overlays and z-order inspection are enabled.
    pub inspector_mode: bool,
    /// Currently selected scene graph node on the active page.
    pub selected_node: Option<NodeId>,

    document: Option<Document>,
    doc_password: Option<String>,
    pending_password_pdf: Option<(PathBuf, Vec<u8>)>,
    password_input: String,
    password_error: Option<String>,

    render_worker: Option<AsyncRenderWorker>,
    thumbnail_textures: HashMap<PageId, egui::TextureHandle>,
    page_textures: HashMap<TileKey, egui::TextureHandle>,
    pending_thumbnails: HashSet<PageId>,
    pending_pages: HashSet<TileKey>,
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
            inspector_mode: false,
            selected_node: None,
            document: None,
            doc_password: None,
            pending_password_pdf: None,
            password_input: String::new(),
            password_error: None,
            render_worker: None,
            thumbnail_textures: HashMap::new(),
            page_textures: HashMap::new(),
            pending_thumbnails: HashSet::new(),
            pending_pages: HashSet::new(),
        }
    }
}

impl EditPdfApp {
    fn open_pdf_dialog(&mut self, ctx: &egui::Context) {
        if let Some(path) = rfd::FileDialog::new()
            .add_filter("PDF", &["pdf"])
            .pick_file()
        {
            tracing::info!(path = %path.display(), "File PDF selezionato");
            match std::fs::read(&path) {
                Ok(bytes) => {
                    self.try_load_pdf(path, bytes, None, ctx);
                }
                Err(err) => {
                    tracing::error!(path = %path.display(), error = %err, "Errore lettura file PDF");
                    self.status_message = format!("Errore lettura file: {err}");
                }
            }
        }
    }

    fn try_load_pdf(
        &mut self,
        path: PathBuf,
        bytes: Vec<u8>,
        password: Option<String>,
        ctx: &egui::Context,
    ) {
        let options = ImportOptions {
            password: password.clone(),
            read_piece_info: true,
        };

        match editpdf_import::load_document(bytes.clone(), &options) {
            Ok(doc) => {
                self.pending_password_pdf = None;
                self.password_input.clear();
                self.password_error = None;
                self.activate_document(path, doc, password, ctx);
            }
            Err(ImportError::PasswordRequired) => {
                tracing::info!(path = %path.display(), "Il PDF richiede una password");
                self.pending_password_pdf = Some((path, bytes));
                self.password_input.clear();
                self.password_error = None;
                self.status_message = String::from("Inserire la password del PDF");
            }
            Err(ImportError::InvalidPassword) => {
                tracing::warn!(path = %path.display(), "Password PDF non valida");
                self.pending_password_pdf = Some((path, bytes));
                self.password_error = Some(String::from("Password non valida. Riprova."));
                self.status_message = String::from("Password PDF non valida");
            }
            Err(err) => {
                tracing::error!(path = %path.display(), error = %err, "Impossibile caricare il PDF");
                self.pending_password_pdf = None;
                self.password_error = None;
                self.status_message = format!("Errore apertura PDF: {err}");
            }
        }
    }

    fn activate_document(
        &mut self,
        path: PathBuf,
        doc: Document,
        password: Option<String>,
        ctx: &egui::Context,
    ) {
        let file_name = path.file_name().map_or_else(
            || path.display().to_string(),
            |n| n.to_string_lossy().into_owned(),
        );

        let total_pages = doc.pages.len();
        let has_signatures = doc.security.has_digital_signatures;
        let source_bytes = doc.source_bytes.clone();

        self.thumbnail_textures.clear();
        self.page_textures.clear();
        self.pending_thumbnails.clear();
        self.pending_pages.clear();
        self.selected_node = None;
        self.current_page = usize::from(total_pages > 0);
        self.total_pages = total_pages;
        self.zoom_percent = 100.0;
        self.selected_file = Some(path);
        self.doc_password = password.clone();
        self.document = Some(doc);

        match AsyncRenderWorker::spawn(source_bytes, password) {
            Ok(worker) => {
                self.render_worker = Some(worker);
                self.request_all_thumbnails();
                if total_pages > 0 {
                    self.request_active_page_render();
                }
                ctx.request_repaint();
            }
            Err(err) => {
                tracing::error!(error = %err, "Impossibile avviare il worker di rendering");
                self.render_worker = None;
                self.status_message = format!("Errore renderer: {err}");
                return;
            }
        }

        if self.inspector_mode && total_pages > 0 {
            self.ensure_scene_graph_extracted(0);
        }

        if has_signatures {
            self.status_message = format!("Aperto: {file_name} (firma digitale rilevata)");
        } else {
            self.status_message = format!("Aperto: {file_name} — 100% Pure Rust Offline");
        }
    }

    fn request_all_thumbnails(&mut self) {
        let (Some(doc), Some(worker)) = (self.document.as_ref(), self.render_worker.as_ref()) else {
            return;
        };

        for (page_index, page) in doc.pages.iter().enumerate() {
            if self.thumbnail_textures.contains_key(&page.id)
                || !self.pending_thumbnails.insert(page.id)
            {
                continue;
            }
            worker.request_render(RenderRequest {
                page_id: page.id,
                page_index,
                zoom_bucket: THUMBNAIL_ZOOM_BUCKET,
                scale: THUMBNAIL_SCALE,
                is_thumbnail: true,
            });
        }
    }

    fn request_active_page_render(&mut self) {
        let Some(page_index) = self.active_page_index() else {
            return;
        };
        let (Some(doc), Some(worker)) = (self.document.as_ref(), self.render_worker.as_ref()) else {
            return;
        };
        let Some(page) = doc.pages.get(page_index) else {
            return;
        };

        let zoom_bucket = quantized_zoom_bucket(self.zoom_percent);
        let key = TileKey {
            page_id: page.id,
            zoom_bucket,
            tile_x: 0,
            tile_y: 0,
        };

        if self.page_textures.contains_key(&key) || !self.pending_pages.insert(key) {
            return;
        }

        worker.request_render(RenderRequest {
            page_id: page.id,
            page_index,
            zoom_bucket,
            scale: bucket_scale(zoom_bucket),
            is_thumbnail: false,
        });
    }

    fn poll_render_worker(&mut self, ctx: &egui::Context) {
        let mut received_any = false;
        let mut errors = Vec::new();

        let responses: Vec<_> = self
            .render_worker
            .as_ref()
            .map(|worker| std::iter::from_fn(|| worker.try_recv()).collect())
            .unwrap_or_default();

        for response in responses {
            received_any = true;
            if response.is_thumbnail {
                self.pending_thumbnails.remove(&response.key.page_id);
                match response.result {
                    Ok(tile) => {
                        let name = format!("thumb_page_{}", response.key.page_id.0);
                        let tex = upload_tile_texture(ctx, name, &tile);
                        self.thumbnail_textures.insert(response.key.page_id, tex);
                    }
                    Err(err) => {
                        tracing::warn!(
                            page_id = response.key.page_id.0,
                            error = %err,
                            "Errore rendering miniatura"
                        );
                        errors.push(format!("Errore miniatura: {err}"));
                    }
                }
            } else {
                self.pending_pages.remove(&response.key);
                match response.result {
                    Ok(tile) => {
                        let name = format!(
                            "page_{}_z{}_{}_{}",
                            response.key.page_id.0,
                            response.key.zoom_bucket,
                            response.key.tile_x,
                            response.key.tile_y
                        );
                        let tex = upload_tile_texture(ctx, name, &tile);
                        self.page_textures.insert(response.key, tex);
                        self.prune_stale_page_textures(response.key);
                    }
                    Err(err) => {
                        tracing::warn!(
                            page_id = response.key.page_id.0,
                            zoom_bucket = response.key.zoom_bucket,
                            error = %err,
                            "Errore rendering pagina"
                        );
                        errors.push(format!("Errore rendering pagina: {err}"));
                    }
                }
            }
        }

        if let Some(msg) = errors.into_iter().last() {
            self.status_message = msg;
        }

        if received_any || !self.pending_thumbnails.is_empty() || !self.pending_pages.is_empty() {
            ctx.request_repaint();
        }
    }

    fn prune_stale_page_textures(&mut self, newest: TileKey) {
        if self.page_textures.len() <= MAX_CACHED_PAGE_TEXTURES {
            return;
        }
        // Keep the freshly uploaded tile and evict older zoom buckets for the same page.
        self.page_textures
            .retain(|key, _| key.page_id != newest.page_id || *key == newest);
    }

    fn ensure_scene_graph_extracted(&mut self, page_index: usize) {
        let Some(doc) = self.document.as_mut() else {
            return;
        };
        let Some(page) = doc.pages.get(page_index) else {
            return;
        };
        if page.state != PageState::Pristine {
            return;
        }

        match editpdf_import::extract_page_scene_graph(
            doc,
            page_index,
            self.doc_password.as_deref(),
        ) {
            Ok(()) => {
                let count = doc.pages.get(page_index).map_or(0, |p| p.nodes.len());
                self.status_message = format!(
                    "Scene graph estratto: {count} nodi (Pag. {})",
                    page_index + 1
                );
            }
            Err(err) => {
                tracing::error!(
                    page_index,
                    error = %err,
                    "Errore estrazione scene graph pagina"
                );
                self.status_message = format!("Errore ispettore pagina: {err}");
            }
        }
    }

    fn toggle_inspector_mode(&mut self) {
        self.inspector_mode = !self.inspector_mode;
        if self.inspector_mode {
            if let Some(page_index) = self.active_page_index() {
                self.ensure_scene_graph_extracted(page_index);
            }
        } else {
            self.selected_node = None;
        }
    }

    fn select_page(&mut self, page_number: usize) {
        if self.total_pages == 0 {
            return;
        }
        let clamped = page_number.clamp(1, self.total_pages);
        if self.current_page == clamped {
            return;
        }
        self.current_page = clamped;
        self.selected_node = None;
        self.request_active_page_render();
        if self.inspector_mode {
            self.ensure_scene_graph_extracted(clamped - 1);
        }
    }

    fn active_page_index(&self) -> Option<usize> {
        let doc = self.document.as_ref()?;
        if doc.pages.is_empty() || self.current_page == 0 {
            return None;
        }
        let idx = self.current_page - 1;
        (idx < doc.pages.len()).then_some(idx)
    }

    fn adjust_zoom(&mut self, delta: f32) {
        let next = (self.zoom_percent + delta).clamp(MIN_ZOOM_PERCENT, MAX_ZOOM_PERCENT);
        if (next - self.zoom_percent).abs() > f32::EPSILON {
            self.zoom_percent = next;
            self.request_active_page_render();
        }
    }

    fn set_zoom(&mut self, value: f32) {
        let next = value.clamp(MIN_ZOOM_PERCENT, MAX_ZOOM_PERCENT);
        if (next - self.zoom_percent).abs() > f32::EPSILON {
            self.zoom_percent = next;
            self.request_active_page_render();
        }
    }

    fn find_best_page_texture(&self, page_id: PageId, target_bucket: u32) -> Option<&egui::TextureHandle> {
        let exact = TileKey {
            page_id,
            zoom_bucket: target_bucket,
            tile_x: 0,
            tile_y: 0,
        };
        if let Some(tex) = self.page_textures.get(&exact) {
            return Some(tex);
        }

        self.page_textures
            .iter()
            .filter(|(k, _)| k.page_id == page_id)
            .min_by_key(|(k, _)| k.zoom_bucket.abs_diff(target_bucket))
            .map(|(_, tex)| tex)
    }

    fn render_password_modal(&mut self, ctx: &egui::Context) {
        if self.pending_password_pdf.is_none() {
            return;
        }

        let mut submit = false;
        let mut cancel = false;

        egui::Window::new("Password PDF")
            .collapsible(false)
            .resizable(false)
            .anchor(egui::Align2::CENTER_CENTER, egui::vec2(0.0, 0.0))
            .show(ctx, |ui| {
                ui.set_min_width(300.0);
                ui.label("Questo documento PDF è protetto da password.");
                ui.add_space(6.0);

                let response = ui.add(
                    egui::TextEdit::singleline(&mut self.password_input)
                        .password(true)
                        .hint_text("Inserisci password"),
                );

                if response.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                    submit = true;
                }

                if let Some(err) = &self.password_error {
                    ui.add_space(4.0);
                    ui.colored_label(egui::Color32::from_rgb(220, 38, 38), err);
                }

                ui.add_space(10.0);
                ui.horizontal(|ui| {
                    if ui.button("Apri").clicked() {
                        submit = true;
                    }
                    if ui.button("Annulla").clicked() {
                        cancel = true;
                    }
                });
            });

        if cancel {
            self.pending_password_pdf = None;
            self.password_input.clear();
            self.password_error = None;
            self.status_message = String::from("Apertura PDF annullata");
        } else if submit && let Some((path, bytes)) = self.pending_password_pdf.take() {
            let pw = std::mem::take(&mut self.password_input);
            self.try_load_pdf(path, bytes, Some(pw), ctx);
        }
    }

    fn render_top_ribbon(&mut self, ui: &mut egui::Ui) {
        let ctx = ui.ctx().clone();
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
                    self.open_pdf_dialog(&ctx);
                }

                let has_file = self.document.is_some();
                if ui.add_enabled(has_file, egui::Button::new("Salva")).clicked() {
                    self.status_message =
                        String::from("Salvataggio chirurgico disponibile in Milestone 2");
                }

                ui.separator();

                if ui.button("Zoom -").clicked() {
                    self.adjust_zoom(-ZOOM_STEP_PERCENT);
                }
                ui.label(format!("{:.0}%", self.zoom_percent));
                if ui.button("Zoom +").clicked() {
                    self.adjust_zoom(ZOOM_STEP_PERCENT);
                }

                ui.separator();

                let inspector_btn = egui::Button::new("Ispettore").selected(self.inspector_mode);
                if ui
                    .add_enabled(has_file, inspector_btn)
                    .on_hover_text("Mostra overlay bounding-box dello Scene Graph")
                    .clicked()
                {
                    self.toggle_inspector_mode();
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
                            self.set_zoom(100.0);
                        }
                        if ui
                            .add_enabled(
                                has_file,
                                egui::Button::new("Modalità Ispettore")
                                    .selected(self.inspector_mode),
                            )
                            .clicked()
                        {
                            self.toggle_inspector_mode();
                        }
                        ui.label("Guide magnetiche & Scene Graph");
                    }
                }
            });
            ui.add_space(4.0);
        });
    }

    fn render_bottom_status_bar(&self, ui: &mut egui::Ui) {
        let has_signatures = self
            .document
            .as_ref()
            .is_some_and(|d| d.security.has_digital_signatures);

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

                if has_signatures {
                    ui.separator();
                    ui.colored_label(
                        egui::Color32::from_rgb(217, 119, 6),
                        "⚠ Firma digitale rilevata",
                    );
                }

                if !self.pending_pages.is_empty() || !self.pending_thumbnails.is_empty() {
                    ui.separator();
                    ui.spinner();
                    ui.weak("Rendering...");
                }
            });
        });
    }

    fn render_left_thumbnails(&mut self, ui: &mut egui::Ui) {
        let mut clicked_page: Option<usize> = None;

        egui::Panel::left("left_thumbnails_panel")
            .resizable(true)
            .default_size(170.0)
            .min_size(130.0)
            .show(ui, |ui| {
                ui.heading("Miniature");
                ui.separator();

                egui::ScrollArea::vertical().show(ui, |ui| {
                    let Some(doc) = self.document.as_ref() else {
                        ui.weak("Nessuna pagina caricata.");
                        return;
                    };

                    for (idx, page) in doc.pages.iter().enumerate() {
                        let page_num = idx + 1;
                        let is_selected = self.current_page == page_num;
                        let aspect = {
                            let w = page.media_box.width().max(1.0) as f32;
                            let h = page.media_box.height().max(1.0) as f32;
                            (h / w).clamp(0.4, 2.0)
                        };
                        let thumb_w = (ui.available_width() - 16.0).clamp(90.0, 140.0);
                        let thumb_h = thumb_w * aspect;

                        let stroke = if is_selected {
                            egui::Stroke::new(2.0, egui::Color32::from_rgb(37, 99, 235))
                        } else {
                            egui::Stroke::new(1.0, egui::Color32::from_gray(180))
                        };

                        let frame_resp = egui::Frame::new()
                            .stroke(stroke)
                            .fill(if is_selected {
                                egui::Color32::from_rgb(239, 246, 255)
                            } else {
                                egui::Color32::TRANSPARENT
                            })
                            .inner_margin(egui::Margin::same(4))
                            .show(ui, |ui| {
                                ui.vertical_centered(|ui| {
                                    let (rect, img_resp) = ui.allocate_exact_size(
                                        egui::vec2(thumb_w, thumb_h),
                                        egui::Sense::click(),
                                    );
                                    if let Some(tex) = self.thumbnail_textures.get(&page.id) {
                                        ui.painter().image(
                                            tex.id(),
                                            rect,
                                            egui::Rect::from_min_max(
                                                egui::pos2(0.0, 0.0),
                                                egui::pos2(1.0, 1.0),
                                            ),
                                            egui::Color32::WHITE,
                                        );
                                    } else {
                                        ui.painter().rect_filled(rect, 2.0, egui::Color32::WHITE);
                                        ui.painter().rect_stroke(
                                            rect,
                                            2.0,
                                            egui::Stroke::new(0.5, egui::Color32::from_gray(210)),
                                            egui::StrokeKind::Inside,
                                        );
                                        ui.painter().text(
                                            rect.center(),
                                            egui::Align2::CENTER_CENTER,
                                            "...",
                                            egui::FontId::proportional(13.0),
                                            egui::Color32::from_gray(140),
                                        );
                                    }

                                    ui.add_space(2.0);
                                    let badge_resp = ui.selectable_label(
                                        is_selected,
                                        format!("Pag. {page_num}"),
                                    );

                                    if img_resp.clicked() || badge_resp.clicked() {
                                        clicked_page = Some(page_num);
                                    }
                                });
                            });

                        if frame_resp.response.interact(egui::Sense::click()).clicked() {
                            clicked_page = Some(page_num);
                        }

                        ui.add_space(6.0);
                    }
                });
            });

        if let Some(page_num) = clicked_page {
            self.select_page(page_num);
        }
    }

    fn render_right_inspector(&mut self, ui: &mut egui::Ui) {
        let mut clicked_node: Option<NodeId> = None;

        egui::Panel::right("right_inspector_panel")
            .resizable(true)
            .default_size(250.0)
            .min_size(190.0)
            .show(ui, |ui| {
                ui.heading("Ispettore");
                ui.label("Proprietà nodo");
                ui.separator();

                let active_page = self
                    .active_page_index()
                    .and_then(|idx| self.document.as_ref().and_then(|d| d.pages.get(idx)));

                let selected_scene_node = active_page.and_then(|page| {
                    self.selected_node.and_then(|id| page.node(id))
                });

                egui::Grid::new("inspector_properties_grid")
                    .num_columns(2)
                    .spacing([10.0, 6.0])
                    .striped(true)
                    .show(ui, |ui| {
                        ui.label("NodeId");
                        if let Some(node) = selected_scene_node {
                            ui.monospace(format!("#{}", node.id().0));
                        } else {
                            ui.weak("—");
                        }
                        ui.end_row();

                        ui.label("Tipo");
                        if let Some(node) = selected_scene_node {
                            ui.strong(node.kind_name());
                        } else {
                            ui.weak("Nessuna selezione");
                        }
                        ui.end_row();

                        ui.label("Posizione X / Y");
                        if let Some(bounds) = selected_scene_node.and_then(SceneNode::bounds) {
                            ui.monospace(format!("{:.1} / {:.1}", bounds.x0, bounds.y0));
                        } else {
                            ui.weak("— / —");
                        }
                        ui.end_row();

                        ui.label("Largh. / Alt.");
                        if let Some(bounds) = selected_scene_node.and_then(SceneNode::bounds) {
                            ui.monospace(format!("{:.1} / {:.1}", bounds.width(), bounds.height()));
                        } else {
                            ui.weak("— / —");
                        }
                        ui.end_row();

                        ui.label("StreamOrigin");
                        if let Some(origin) = selected_scene_node.and_then(SceneNode::origin) {
                            ui.monospace(format!(
                                "s{} [{}..{}]",
                                origin.content_stream_index,
                                origin.op_range.start,
                                origin.op_range.end
                            ));
                        } else {
                            ui.weak("—");
                        }
                        ui.end_row();

                        ui.label("Modificato");
                        if let Some(node) = selected_scene_node {
                            ui.label(if node.is_dirty() { "Sì" } else { "No" });
                        } else {
                            ui.weak("—");
                        }
                        ui.end_row();
                    });

                if let (Some(node), Some(doc)) = (selected_scene_node, self.document.as_ref()) {
                    ui.add_space(8.0);
                    ui.separator();
                    ui.strong("Dettagli");
                    ui.add_space(4.0);
                    render_node_extra_details(ui, node, doc);
                }

                if self.inspector_mode
                    && let Some(page) = active_page
                {
                    ui.add_space(10.0);
                    ui.separator();
                    ui.strong(format!("Scene Graph ({} nodi)", page.nodes.len()));
                    ui.add_space(4.0);

                    if page.nodes.is_empty() {
                        ui.weak("Nessun nodo estratto su questa pagina.");
                    } else {
                        egui::ScrollArea::vertical()
                            .id_salt("inspector_z_order_list")
                            .show(ui, |ui| {
                                for (idx, node) in page.nodes.iter().enumerate() {
                                    let is_selected = self.selected_node == Some(node.id());
                                    let label = format!(
                                        "[#{idx}] {} ({})",
                                        node.kind_name(),
                                        node.id().0
                                    );
                                    if ui.selectable_label(is_selected, label).clicked() {
                                        clicked_node = Some(node.id());
                                    }
                                }
                            });
                    }
                }
            });

        if let Some(node_id) = clicked_node {
            self.selected_node = Some(node_id);
        }
    }

    fn render_central_canvas(&mut self, ui: &mut egui::Ui) {
        let ctx = ui.ctx().clone();
        let mut clicked_node: Option<Option<NodeId>> = None;

        egui::CentralPanel::default().show(ui, |ui| {
            if self.document.is_none() {
                ui.vertical_centered(|ui| {
                    ui.add_space(60.0);
                    egui::Frame::group(ui.style()).show(ui, |ui| {
                        ui.set_max_width(480.0);
                        ui.add_space(12.0);
                        ui.vertical_centered(|ui| {
                            ui.heading("EditPDF — Canvas WYSIWYG");
                            ui.add_space(8.0);
                            ui.label(
                                "Apri un file PDF per iniziare a visualizzare e ispezionare \
                                 testo, tabelle dinamiche, immagini e curve di Bézier.",
                            );
                            ui.add_space(12.0);
                            if ui.button("Apri PDF...").clicked() {
                                self.open_pdf_dialog(&ctx);
                            }
                        });
                        ui.add_space(12.0);
                    });
                });
                return;
            }

            // Handle Ctrl + Scroll zoom when hovering over the central canvas.
            if ui.rect_contains_pointer(ui.max_rect()) {
                let scroll_delta = ctx.input(|i| {
                    if (i.modifiers.ctrl || i.modifiers.command)
                        && i.smooth_scroll_delta.y.abs() > 0.0
                    {
                        Some(i.smooth_scroll_delta.y)
                    } else {
                        None
                    }
                });
                if let Some(dy) = scroll_delta {
                    self.adjust_zoom(dy * 0.25);
                }
            }

            let Some(page_index) = self.active_page_index() else {
                ui.centered_and_justified(|ui| {
                    ui.weak("Documento vuoto (0 pagine).");
                });
                return;
            };

            self.request_active_page_render();
            if self.inspector_mode {
                self.ensure_scene_graph_extracted(page_index);
            }

            let target_bucket = quantized_zoom_bucket(self.zoom_percent);
            let scale = self.zoom_percent / 100.0;

            let Some(page) = self.document.as_ref().and_then(|d| d.pages.get(page_index)) else {
                return;
            };
            let page_id = page.id;
            let media_box = page.media_box;
            let page_w = media_box.width().max(1.0) as f32;
            let page_h = media_box.height().max(1.0) as f32;
            let display_size = egui::vec2(page_w * scale, page_h * scale);

            let texture_id = self
                .find_best_page_texture(page_id, target_bucket)
                .map(egui::TextureHandle::id);

            egui::ScrollArea::both().show(ui, |ui| {
                ui.vertical_centered(|ui| {
                    ui.add_space(16.0);
                    let (page_rect, response) =
                        ui.allocate_exact_size(display_size, egui::Sense::click());

                    let painter = ui.painter();

                    // Subtle drop shadow behind the page.
                    let shadow_rect = page_rect.translate(egui::vec2(3.0, 3.0));
                    painter.rect_filled(
                        shadow_rect,
                        0.0,
                        egui::Color32::from_rgba_unmultiplied(0, 0, 0, 40),
                    );

                    // White page background or rendered raster tile.
                    painter.rect_filled(page_rect, 0.0, egui::Color32::WHITE);
                    if let Some(tex_id) = texture_id {
                        painter.image(
                            tex_id,
                            page_rect,
                            egui::Rect::from_min_max(
                                egui::pos2(0.0, 0.0),
                                egui::pos2(1.0, 1.0),
                            ),
                            egui::Color32::WHITE,
                        );
                    } else {
                        painter.text(
                            page_rect.center(),
                            egui::Align2::CENTER_CENTER,
                            "Rendering pagina...",
                            egui::FontId::proportional(15.0),
                            egui::Color32::from_gray(120),
                        );
                    }

                    painter.rect_stroke(
                        page_rect,
                        0.0,
                        egui::Stroke::new(1.0, egui::Color32::from_gray(160)),
                        egui::StrokeKind::Outside,
                    );

                    if self.inspector_mode {
                        for node in &page.nodes {
                            let Some(bounds) = node.bounds() else {
                                continue;
                            };
                            let screen_rect = page_rect_to_screen(bounds, media_box, page_rect);
                            let base_color = node_overlay_color(node);
                            let is_selected = self.selected_node == Some(node.id());
                            let fill_alpha = if is_selected { 52 } else { 26 };
                            let stroke_width = if is_selected { 2.6 } else { 1.2 };
                            let stroke_color = if is_selected {
                                brighten_color(base_color)
                            } else {
                                base_color
                            };

                            painter.rect_filled(
                                screen_rect,
                                0.0,
                                egui::Color32::from_rgba_unmultiplied(
                                    base_color.r(),
                                    base_color.g(),
                                    base_color.b(),
                                    fill_alpha,
                                ),
                            );
                            painter.rect_stroke(
                                screen_rect,
                                0.0,
                                egui::Stroke::new(stroke_width, stroke_color),
                                egui::StrokeKind::Inside,
                            );
                        }

                        if response.clicked()
                            && let Some(pointer_pos) = response.interact_pointer_pos()
                        {
                            let hit = page.nodes.iter().rev().find_map(|node| {
                                let bounds = node.bounds()?;
                                let screen_rect =
                                    page_rect_to_screen(bounds, media_box, page_rect);
                                screen_rect.contains(pointer_pos).then_some(node.id())
                            });
                            clicked_node = Some(hit);
                        }
                    }

                    ui.add_space(16.0);
                });
            });
        });

        if let Some(hit) = clicked_node {
            self.selected_node = hit;
        }
    }
}

impl eframe::App for EditPdfApp {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        self.poll_render_worker(&ctx);
        self.render_top_ribbon(ui);
        self.render_bottom_status_bar(ui);
        self.render_left_thumbnails(ui);
        self.render_right_inspector(ui);
        self.render_central_canvas(ui);
        self.render_password_modal(&ctx);
    }
}

fn quantized_zoom_bucket(zoom_percent: f32) -> u32 {
    let clamped = zoom_percent.clamp(MIN_ZOOM_PERCENT, MAX_ZOOM_PERCENT);
    (((clamped / ZOOM_STEP_PERCENT).round() as u32) * 25).clamp(25, 400)
}

fn bucket_scale(zoom_bucket: u32) -> f32 {
    (zoom_bucket as f32 / 100.0).clamp(0.25, 4.0)
}

fn upload_tile_texture(
    ctx: &egui::Context,
    name: String,
    tile: &RenderedTile,
) -> egui::TextureHandle {
    let image = egui::ColorImage::from_rgba_unmultiplied(
        [tile.width as usize, tile.height as usize],
        &tile.pixels_rgba,
    );
    ctx.load_texture(name, image, egui::TextureOptions::LINEAR)
}

fn page_rect_to_screen(
    bounds: kurbo::Rect,
    media_box: kurbo::Rect,
    screen_page_rect: egui::Rect,
) -> egui::Rect {
    let page_w = media_box.width().max(1.0) as f32;
    let page_h = media_box.height().max(1.0) as f32;
    let scale_x = screen_page_rect.width() / page_w;
    let scale_y = screen_page_rect.height() / page_h;

    let x0 = screen_page_rect.left() + (bounds.x0 - media_box.x0) as f32 * scale_x;
    let y0 = screen_page_rect.top() + (bounds.y0 - media_box.y0) as f32 * scale_y;
    let x1 = screen_page_rect.left() + (bounds.x1 - media_box.x0) as f32 * scale_x;
    let y1 = screen_page_rect.top() + (bounds.y1 - media_box.y0) as f32 * scale_y;

    egui::Rect::from_min_max(
        egui::pos2(x0.min(x1), y0.min(y1)),
        egui::pos2(x0.max(x1), y0.max(y1)),
    )
}

fn node_overlay_color(node: &SceneNode) -> egui::Color32 {
    match node {
        SceneNode::TextBlock(_) => egui::Color32::from_rgb(37, 99, 235),
        SceneNode::Image(_) => egui::Color32::from_rgb(22, 163, 74),
        SceneNode::VectorPath(_) => egui::Color32::from_rgb(234, 88, 12),
        SceneNode::Table(_) => egui::Color32::from_rgb(147, 51, 234),
        SceneNode::Group(_) => egui::Color32::from_rgb(107, 114, 128),
    }
}

fn brighten_color(color: egui::Color32) -> egui::Color32 {
    egui::Color32::from_rgb(
        color.r().saturating_add(45),
        color.g().saturating_add(45),
        color.b().saturating_add(45),
    )
}

fn render_node_extra_details(ui: &mut egui::Ui, node: &SceneNode, doc: &Document) {
    match node {
        SceneNode::TextBlock(tb) => {
            let mut preview = String::new();
            for para in &tb.paragraphs {
                if !preview.is_empty() {
                    preview.push('\n');
                }
                for run in &para.runs {
                    preview.push_str(&run.text);
                }
            }
            let truncated: String = preview.chars().take(160).collect();
            ui.label(format!("Paragrafi: {}", tb.paragraphs.len()));
            ui.label(format!("Reflow: {:?}", tb.reflow_mode));
            ui.add_space(4.0);
            if truncated.is_empty() {
                ui.weak("(testo vuoto)");
            } else {
                egui::Frame::group(ui.style()).show(ui, |ui| {
                    ui.label(truncated);
                });
            }
        }
        SceneNode::VectorPath(vp) => {
            let anchor_count: usize = vp.subpaths.iter().map(|s| s.points.len()).sum();
            ui.label(format!("Subpath: {}", vp.subpaths.len()));
            ui.label(format!("Nodi Bézier: {anchor_count}"));
            ui.label(format!(
                "Fill: {} | Stroke: {}",
                if vp.fill.is_some() { "Sì" } else { "No" },
                if vp.stroke.is_some() { "Sì" } else { "No" }
            ));
        }
        SceneNode::Image(img) => {
            ui.monospace(format!("ImageRef: #{}", img.image_ref.0));
            if let Some(res) = doc.resources.image(img.image_ref) {
                ui.label(format!("Dimensioni: {} × {} px", res.width, res.height));
                ui.label(format!("MIME: {}", res.mime_type));
            }
            ui.label(format!("Opacità: {:.0}%", img.opacity * 100.0));
        }
        SceneNode::Table(tbl) => {
            ui.label(format!(
                "Griglia: {} righe × {} colonne",
                tbl.row_count(),
                tbl.col_count()
            ));
            ui.label(format!("Origini stream: {}", tbl.origins.len()));
        }
        SceneNode::Group(grp) => {
            ui.label(format!("Figli: {}", grp.children.len()));
            ui.label(format!("Opacità: {:.0}%", grp.opacity * 100.0));
        }
    }
}
