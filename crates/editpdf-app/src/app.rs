//! Top-level `eframe::App` state and Word-style WYSIWYG UI shell for EditPDF.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use editpdf_export::{ExportError, PdfExporter, SaveOptions};
use editpdf_import::{ImportError, ImportOptions};
use editpdf_model::{
    AddNodeCommand, AnchorPoint, Color, CropImageCommand, DeleteNodeCommand, DeletePageCommand,
    Document, EditCommand, EditTextCommand, EditableSubpath, ImageNode, ImageResource,
    InsertPageCommand, MoveNodeCommand, NodeId, Page, PageId, PageState, Paint, Paragraph,
    ReflowMode, ReorderPageCommand, ReplaceImageCommand, ReplaceTextBatchCommand,
    ResizeNodeCommand, RotatePageCommand, SceneNode, StrokeStyle, StyleTextCommand, TextAlign,
    TextBlockNode, TextRun, TextStyle, VectorPathNode,
};
use editpdf_render::{AsyncRenderWorker, RenderRequest, RenderedTile, TileKey, render_live_layer};
use editpdf_text::{SearchMatch, build_replace_all, find_in_document, replace_match_in_paragraphs};
use kurbo::{Affine, Point, Rect, Shape};

const THUMBNAIL_SCALE: f32 = 0.25;
const THUMBNAIL_ZOOM_BUCKET: u32 = 25;
const MIN_ZOOM_PERCENT: f32 = 25.0;
const MAX_ZOOM_PERCENT: f32 = 400.0;
const ZOOM_STEP_PERCENT: f32 = 25.0;
const MAX_CACHED_PAGE_TEXTURES: usize = 24;
const A4_WIDTH_PT: f64 = 595.0;
const A4_HEIGHT_PT: f64 = 842.0;
const FONT_FAMILIES: [&str; 5] = [
    "Helvetica",
    "Times New Roman",
    "Courier New",
    "Arial",
    "sans-serif",
];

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

/// Active drag-to-move interaction state on the central canvas.
#[derive(Debug, Clone, Copy)]
struct DragState {
    page_id: PageId,
    node_id: NodeId,
    start_pointer: egui::Pos2,
    current_pointer: egui::Pos2,
    origin_bounds: Rect,
}

/// Cache key identifying the rendered Layer 2 live overlay texture.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct LiveOverlayKey {
    page_id: PageId,
    zoom_bucket: u32,
    version: u64,
}

/// Deferred page-level action emitted from the thumbnails panel.
enum ThumbnailAction {
    Select(usize),
    MoveUp(usize),
    MoveDown(usize),
    RotateCw(PageId),
    Delete(usize),
    InsertBlankAfterCurrent,
}

/// Active in-place text editing session over a [`TextBlockNode`].
#[derive(Debug, Clone)]
struct TextEditSession {
    page_id: PageId,
    node_id: NodeId,
    buffer: String,
    original_text: String,
    request_focus: bool,
}

/// Deferred inspector action emitted from the right inspector panel.
enum InspectorAction {
    SelectNode(NodeId),
    StartEditText(PageId, NodeId),
    ApplyScale { scale_x: f64, scale_y: f64 },
    DeleteSelected,
    ReplaceSelectedImage,
    CropSelectedImage(Option<kurbo::BezPath>),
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

    pending_save_path: Option<PathBuf>,
    scale_x_input: f64,
    scale_y_input: f64,
    drag_state: Option<DragState>,
    editing_text: Option<TextEditSession>,

    search_open: bool,
    search_show_replace: bool,
    search_query: String,
    search_replace: String,
    search_case_sensitive: bool,
    search_matches: Vec<SearchMatch>,
    search_active_index: usize,

    render_worker: Option<AsyncRenderWorker>,
    thumbnail_textures: HashMap<PageId, egui::TextureHandle>,
    page_textures: HashMap<TileKey, egui::TextureHandle>,
    pending_thumbnails: HashSet<PageId>,
    pending_pages: HashSet<TileKey>,

    live_overlay_texture: Option<egui::TextureHandle>,
    live_overlay_version: u64,
    rendered_live_overlay_key: Option<LiveOverlayKey>,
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
            pending_save_path: None,
            scale_x_input: 1.0,
            scale_y_input: 1.0,
            drag_state: None,
            editing_text: None,
            search_open: false,
            search_show_replace: false,
            search_query: String::new(),
            search_replace: String::new(),
            search_case_sensitive: false,
            search_matches: Vec::new(),
            search_active_index: 0,
            render_worker: None,
            thumbnail_textures: HashMap::new(),
            page_textures: HashMap::new(),
            pending_thumbnails: HashSet::new(),
            pending_pages: HashSet::new(),
            live_overlay_texture: None,
            live_overlay_version: 0,
            rendered_live_overlay_key: None,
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
        let file_name = display_file_name(&path);
        let total_pages = doc.pages.len();
        let has_signatures = doc.security.has_digital_signatures;
        let source_bytes = doc.source_bytes.clone();

        self.thumbnail_textures.clear();
        self.page_textures.clear();
        self.pending_thumbnails.clear();
        self.pending_pages.clear();
        self.live_overlay_texture = None;
        self.rendered_live_overlay_key = None;
        self.live_overlay_version = self.live_overlay_version.wrapping_add(1);
        self.drag_state = None;
        self.editing_text = None;
        self.search_matches.clear();
        self.search_active_index = 0;
        self.pending_save_path = None;
        self.selected_node = None;
        self.scale_x_input = 1.0;
        self.scale_y_input = 1.0;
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

    fn invalidate_live_overlay(&mut self) {
        self.live_overlay_version = self.live_overlay_version.wrapping_add(1);
        self.rendered_live_overlay_key = None;
    }

    fn refresh_all_render_caches(&mut self) {
        self.thumbnail_textures.clear();
        self.page_textures.clear();
        self.pending_thumbnails.clear();
        self.pending_pages.clear();
        self.invalidate_live_overlay();
        self.request_all_thumbnails();
        self.request_active_page_render();
    }

    fn sync_page_and_selection_bounds(&mut self) {
        let Some(doc) = self.document.as_ref() else {
            self.total_pages = 0;
            self.current_page = 0;
            self.selected_node = None;
            return;
        };

        self.total_pages = doc.pages.len();
        if self.total_pages == 0 {
            self.current_page = 0;
            self.selected_node = None;
            return;
        }
        self.current_page = self.current_page.clamp(1, self.total_pages);

        if let Some(node_id) = self.selected_node {
            let exists = doc
                .pages
                .get(self.current_page - 1)
                .is_some_and(|p| p.node(node_id).is_some());
            if !exists {
                self.selected_node = None;
            }
        }

        if let Some(session) = self.editing_text.as_ref() {
            let exists = doc
                .page(session.page_id)
                .and_then(|p| p.node(session.node_id))
                .is_some_and(|n| matches!(n, SceneNode::TextBlock(_)));
            if !exists {
                self.editing_text = None;
            }
        }
    }

    fn execute_command(
        &mut self,
        cmd: Box<dyn EditCommand>,
        refresh_pages: bool,
        success_msg: Option<&str>,
    ) -> bool {
        let Some(doc) = self.document.as_mut() else {
            return false;
        };

        match doc.execute_command(cmd) {
            Ok(()) => {
                self.sync_page_and_selection_bounds();
                if refresh_pages {
                    self.refresh_all_render_caches();
                } else {
                    self.invalidate_live_overlay();
                }
                if let Some(msg) = success_msg {
                    self.status_message = String::from(msg);
                }
                true
            }
            Err(err) => {
                tracing::warn!(error = %err, "Errore esecuzione comando");
                self.status_message = format!("Errore comando: {err}");
                false
            }
        }
    }

    fn perform_undo(&mut self) {
        let Some(doc) = self.document.as_mut() else {
            return;
        };

        match doc.undo() {
            Ok(()) => {
                self.drag_state = None;
                self.editing_text = None;
                self.sync_page_and_selection_bounds();
                self.refresh_all_render_caches();
                if self.search_open && !self.search_query.is_empty() {
                    self.run_search();
                }
                self.status_message = String::from("Operazione annullata (Undo)");
            }
            Err(err) => {
                self.status_message = format!("Undo non disponibile: {err}");
            }
        }
    }

    fn perform_redo(&mut self) {
        let Some(doc) = self.document.as_mut() else {
            return;
        };

        match doc.redo() {
            Ok(()) => {
                self.drag_state = None;
                self.editing_text = None;
                self.sync_page_and_selection_bounds();
                self.refresh_all_render_caches();
                if self.search_open && !self.search_query.is_empty() {
                    self.run_search();
                }
                self.status_message = String::from("Operazione ripetuta (Redo)");
            }
            Err(err) => {
                self.status_message = format!("Redo non disponibile: {err}");
            }
        }
    }

    fn save_pdf_dialog(&mut self, force_save_as: bool, ctx: &egui::Context) {
        if self.document.is_none() {
            return;
        }

        let target_path = if !force_save_as && let Some(existing) = self.selected_file.clone() {
            existing
        } else if let Some(path) = rfd::FileDialog::new()
            .add_filter("PDF", &["pdf"])
            .save_file()
        {
            path
        } else {
            return;
        };

        self.save_pdf(target_path, false, ctx);
    }

    fn save_pdf(&mut self, path: PathBuf, allow_invalidate_signatures: bool, ctx: &egui::Context) {
        let Some(doc) = self.document.as_ref() else {
            return;
        };

        let options = SaveOptions {
            allow_invalidate_signatures,
            ..SaveOptions::default()
        };

        match PdfExporter.export_to_path(doc, &path, &options) {
            Ok(()) => {
                let file_name = display_file_name(&path);
                self.pending_save_path = None;
                self.selected_file = Some(path.clone());
                self.status_message = format!("Salvato: {file_name}");
                self.reload_renderer_from_disk(&path, ctx);
            }
            Err(ExportError::SignatureInvalidationBlocked) => {
                tracing::info!(
                    path = %path.display(),
                    "Salvataggio bloccato: richiesta conferma firma digitale"
                );
                self.pending_save_path = Some(path);
                self.status_message =
                    String::from("Attenzione: conferma richiesta per sovrascrivere firma digitale");
            }
            Err(err) => {
                tracing::error!(path = %path.display(), error = %err, "Errore salvataggio PDF");
                self.status_message = format!("Errore salvataggio: {err}");
            }
        }
    }

    fn reload_renderer_from_disk(&mut self, path: &Path, ctx: &egui::Context) {
        match std::fs::read(path) {
            Ok(bytes) if !bytes.is_empty() => {
                match AsyncRenderWorker::spawn(Arc::new(bytes), self.doc_password.clone()) {
                    Ok(worker) => {
                        self.render_worker = Some(worker);
                        self.refresh_all_render_caches();
                        ctx.request_repaint();
                    }
                    Err(err) => {
                        tracing::warn!(
                            path = %path.display(),
                            error = %err,
                            "Impossibile riavviare il worker di rendering dopo il salvataggio"
                        );
                    }
                }
            }
            Ok(_) => {
                tracing::warn!(
                    path = %path.display(),
                    "File salvato vuoto; skip ricaricamento renderer"
                );
            }
            Err(err) => {
                tracing::warn!(
                    path = %path.display(),
                    error = %err,
                    "Impossibile rileggere il PDF salvato per aggiornare la preview"
                );
            }
        }
    }

    fn insert_blank_page(&mut self) {
        let Some(doc) = self.document.as_ref() else {
            return;
        };
        let page_id = doc.next_page_id();
        let insert_idx = self.current_page.min(doc.pages.len());
        let blank_page = Page::new_blank(page_id, Rect::new(0.0, 0.0, A4_WIDTH_PT, A4_HEIGHT_PT));

        if self.execute_command(
            Box::new(InsertPageCommand::new(insert_idx, blank_page)),
            true,
            Some("Pagina vuota A4 inserita"),
        ) {
            self.current_page = (insert_idx + 1).clamp(1, self.total_pages);
            self.selected_node = None;
            self.request_active_page_render();
        }
    }

    fn merge_pdf_dialog(&mut self) {
        if self.document.is_none() {
            return;
        }

        let Some(path) = rfd::FileDialog::new()
            .add_filter("PDF", &["pdf"])
            .pick_file()
        else {
            return;
        };

        let bytes = match std::fs::read(&path) {
            Ok(b) => b,
            Err(err) => {
                tracing::error!(path = %path.display(), error = %err, "Errore lettura PDF da unire");
                self.status_message = format!("Errore lettura PDF: {err}");
                return;
            }
        };

        let options = ImportOptions {
            password: None,
            read_piece_info: true,
        };
        let other_doc = match editpdf_import::load_document(bytes, &options) {
            Ok(doc) => doc,
            Err(err) => {
                tracing::error!(path = %path.display(), error = %err, "Errore importazione PDF da unire");
                self.status_message = format!("Errore unione PDF: {err}");
                return;
            }
        };

        let other_source = other_doc.source_bytes.clone();
        let mut inserted_count = 0usize;

        for mut imported_page in other_doc.pages {
            let Some(doc) = self.document.as_ref() else {
                break;
            };
            let fresh_id = doc.next_page_id();
            let insert_idx = doc.pages.len();
            imported_page.id = fresh_id;
            imported_page.source_bytes_override = Some(other_source.clone());

            if self.execute_command(
                Box::new(InsertPageCommand::new(insert_idx, imported_page)),
                false,
                None,
            ) {
                inserted_count += 1;
            } else {
                break;
            }
        }

        if inserted_count > 0 {
            self.refresh_all_render_caches();
            self.status_message = format!(
                "Unite {inserted_count} pagine da {}",
                display_file_name(&path)
            );
        }
    }

    fn insert_text_node(&mut self) {
        let Some(page_index) = self.active_page_index() else {
            return;
        };
        self.ensure_scene_graph_extracted(page_index);

        let Some(doc) = self.document.as_ref() else {
            return;
        };
        let Some(page_id) = doc.pages.get(page_index).map(|p| p.id) else {
            return;
        };

        let node_id = doc.next_node_id();
        let node = SceneNode::TextBlock(TextBlockNode {
            id: node_id,
            origin: None,
            dirty: true,
            bounds: Rect::new(72.0, 72.0, 232.0, 108.0),
            transform: Affine::IDENTITY,
            paragraphs: vec![Paragraph {
                runs: vec![TextRun {
                    text: String::from("Nuovo testo"),
                    style: TextStyle {
                        font_size: 14.0,
                        color: Color::BLACK,
                        ..TextStyle::default()
                    },
                }],
                ..Paragraph::default()
            }],
            reflow_mode: ReflowMode::AutoWrap,
        });

        if self.execute_command(
            Box::new(AddNodeCommand::new(page_id, node)),
            false,
            Some("Casella di testo inserita"),
        ) {
            self.selected_node = Some(node_id);
        }
    }

    fn insert_shape_node(&mut self) {
        let Some(page_index) = self.active_page_index() else {
            return;
        };
        self.ensure_scene_graph_extracted(page_index);

        let Some(doc) = self.document.as_ref() else {
            return;
        };
        let Some(page_id) = doc.pages.get(page_index).map(|p| p.id) else {
            return;
        };

        let node_id = doc.next_node_id();
        let rect_subpath = EditableSubpath {
            points: vec![
                AnchorPoint::corner(Point::new(100.0, 140.0)),
                AnchorPoint::corner(Point::new(220.0, 140.0)),
                AnchorPoint::corner(Point::new(220.0, 220.0)),
                AnchorPoint::corner(Point::new(100.0, 220.0)),
            ],
            closed: true,
        };
        let node = SceneNode::VectorPath(VectorPathNode {
            id: node_id,
            origin: None,
            dirty: true,
            subpaths: vec![rect_subpath],
            fill: Some(Paint::Solid(Color::rgba(59, 130, 246, 85))),
            stroke: Some(StrokeStyle {
                paint: Paint::Solid(Color::rgb(30, 64, 175)),
                width: 2.0,
                ..StrokeStyle::default()
            }),
            transform: Affine::IDENTITY,
            clip_path: None,
        });

        if self.execute_command(
            Box::new(AddNodeCommand::new(page_id, node)),
            false,
            Some("Forma vettoriale inserita"),
        ) {
            self.selected_node = Some(node_id);
        }
    }

    fn load_image_resource_from_dialog(
        &mut self,
    ) -> Option<(editpdf_model::ImageResourceId, bool)> {
        let path = rfd::FileDialog::new()
            .add_filter("Immagini", &["jpg", "jpeg", "png"])
            .pick_file()?;

        let bytes = match std::fs::read(&path) {
            Ok(b) => b,
            Err(err) => {
                tracing::error!(path = %path.display(), error = %err, "Errore lettura immagine");
                self.status_message = format!("Errore lettura immagine: {err}");
                return None;
            }
        };

        let ext = path
            .extension()
            .and_then(|s| s.to_str())
            .map(str::to_ascii_lowercase)
            .unwrap_or_default();

        let (mime_type, is_png) = match ext.as_str() {
            "jpg" | "jpeg" => (String::from("image/jpeg"), false),
            "png" => (String::from("image/png"), true),
            _ => {
                self.status_message =
                    String::from("Formato immagine non supportato (usa JPG o PNG)");
                return None;
            }
        };

        let (width, height) = if is_png {
            (200, 150)
        } else {
            parse_jpeg_dimensions(&bytes).unwrap_or((200, 150))
        };

        let doc = self.document.as_mut()?;
        let image_id = doc.next_image_id();
        doc.resources.insert_image(ImageResource {
            id: image_id,
            data: Arc::new(bytes),
            width,
            height,
            mime_type,
        });

        Some((image_id, is_png))
    }

    fn insert_image_dialog(&mut self) {
        let Some(page_index) = self.active_page_index() else {
            return;
        };
        self.ensure_scene_graph_extracted(page_index);

        let Some((image_id, is_png)) = self.load_image_resource_from_dialog() else {
            return;
        };

        let Some(doc) = self.document.as_ref() else {
            return;
        };
        let Some(page_id) = doc.pages.get(page_index).map(|p| p.id) else {
            return;
        };

        let node_id = doc.next_node_id();
        let node = SceneNode::Image(ImageNode {
            id: node_id,
            origin: None,
            dirty: true,
            image_ref: image_id,
            transform: Affine::translate((80.0, 180.0)) * Affine::scale_non_uniform(200.0, 150.0),
            clip_path: None,
            opacity: 1.0,
        });

        let msg = if is_png {
            "Immagine PNG inserita (nota: l'esportazione PDF nativa in Milestone 2 supporta JPEG)"
        } else {
            "Immagine JPEG inserita"
        };

        if self.execute_command(
            Box::new(AddNodeCommand::new(page_id, node)),
            false,
            Some(msg),
        ) {
            self.selected_node = Some(node_id);
        }
    }

    fn replace_selected_image_dialog(&mut self) {
        let Some(page_index) = self.active_page_index() else {
            return;
        };
        let Some(node_id) = self.selected_node else {
            return;
        };
        let Some(page_id) = self
            .document
            .as_ref()
            .and_then(|d| d.pages.get(page_index))
            .filter(|p| matches!(p.node(node_id), Some(SceneNode::Image(_))))
            .map(|p| p.id)
        else {
            return;
        };

        let Some((new_image_id, is_png)) = self.load_image_resource_from_dialog() else {
            return;
        };

        let msg = if is_png {
            "Immagine sostituita con PNG (nota: esportazione PDF nativa supporta JPEG)"
        } else {
            "Immagine sostituita"
        };

        self.execute_command(
            Box::new(ReplaceImageCommand::new(page_id, node_id, new_image_id)),
            false,
            Some(msg),
        );
    }

    fn delete_selected_node(&mut self) {
        let Some(page_index) = self.active_page_index() else {
            return;
        };
        let Some(node_id) = self.selected_node else {
            return;
        };
        let Some(page_id) = self
            .document
            .as_ref()
            .and_then(|d| d.pages.get(page_index).map(|p| p.id))
        else {
            return;
        };

        if self.execute_command(
            Box::new(DeleteNodeCommand::new(page_id, node_id)),
            false,
            Some("Oggetto eliminato"),
        ) {
            self.selected_node = None;
            self.drag_state = None;
            if self
                .editing_text
                .as_ref()
                .is_some_and(|s| s.node_id == node_id)
            {
                self.editing_text = None;
            }
        }
    }

    fn begin_text_edit(&mut self, page_id: PageId, node_id: NodeId) {
        let Some(text) = self
            .document
            .as_ref()
            .and_then(|d| d.page(page_id))
            .and_then(|p| p.node(node_id))
            .and_then(|n| match n {
                SceneNode::TextBlock(tb) => Some(text_block_plain_text(tb)),
                _ => None,
            })
        else {
            return;
        };

        self.selected_node = Some(node_id);
        self.drag_state = None;
        self.editing_text = Some(TextEditSession {
            page_id,
            node_id,
            buffer: text.clone(),
            original_text: text,
            request_focus: true,
        });
        self.invalidate_live_overlay();
    }

    fn commit_text_edit(&mut self) {
        let Some(session) = self.editing_text.take() else {
            return;
        };
        if session.buffer == session.original_text {
            return;
        }

        let Some(existing) = self
            .document
            .as_ref()
            .and_then(|d| d.page(session.page_id))
            .and_then(|p| p.node(session.node_id))
            .and_then(|n| match n {
                SceneNode::TextBlock(tb) => Some(tb.paragraphs.clone()),
                _ => None,
            })
        else {
            return;
        };

        let new_paragraphs = rebuild_paragraphs_from_buffer(&existing, &session.buffer);
        if self.execute_command(
            Box::new(EditTextCommand::new(
                session.page_id,
                session.node_id,
                new_paragraphs,
            )),
            false,
            Some("Testo modificato"),
        ) && self.search_open
            && !self.search_query.is_empty()
        {
            self.run_search();
        }
    }

    fn cancel_text_edit(&mut self) {
        self.editing_text = None;
        self.status_message = String::from("Modifica testo annullata");
    }

    fn active_text_style_and_target(&self) -> Option<(PageId, NodeId, TextStyle, TextAlign)> {
        let (page_id, node_id) = if let Some(session) = self.editing_text.as_ref() {
            (session.page_id, session.node_id)
        } else {
            let page_index = self.active_page_index()?;
            let page_id = self.document.as_ref()?.pages.get(page_index)?.id;
            let node_id = self.selected_node?;
            (page_id, node_id)
        };

        let node = self.document.as_ref()?.page(page_id)?.node(node_id)?;
        let SceneNode::TextBlock(tb) = node else {
            return None;
        };
        let first_para = tb.paragraphs.first();
        let style = first_para
            .and_then(|p| p.runs.first())
            .map(|r| r.style.clone())
            .unwrap_or_default();
        let align = first_para.map_or(TextAlign::Left, |p| p.alignment);
        Some((page_id, node_id, style, align))
    }

    fn ensure_all_scene_graphs_extracted(&mut self) {
        let page_count = self.document.as_ref().map_or(0, |d| d.pages.len());
        for idx in 0..page_count {
            self.ensure_scene_graph_extracted(idx);
        }
    }

    fn run_search(&mut self) {
        if self.search_query.is_empty() {
            self.search_matches.clear();
            self.search_active_index = 0;
            return;
        }
        self.ensure_all_scene_graphs_extracted();

        let Some(doc) = self.document.as_ref() else {
            self.search_matches.clear();
            self.search_active_index = 0;
            return;
        };

        let matches = find_in_document(doc, &self.search_query, self.search_case_sensitive);
        let count = matches.len();
        self.search_matches = matches;
        if count == 0 {
            self.search_active_index = 0;
            self.status_message = format!("0 risultati per \"{}\"", self.search_query);
        } else {
            self.search_active_index = self.search_active_index.min(count - 1);
            self.status_message = format!("{count} risultati per \"{}\"", self.search_query);
        }
    }

    fn navigate_search_match(&mut self, index: usize) {
        let Some(m) = self.search_matches.get(index).cloned() else {
            return;
        };
        self.search_active_index = index;
        self.select_page(m.page_index + 1);
        self.selected_node = Some(m.node_id);
        self.invalidate_live_overlay();
    }

    fn replace_active_match(&mut self) {
        let Some(m) = self.search_matches.get(self.search_active_index).cloned() else {
            return;
        };
        let Some(existing_paragraphs) = self
            .document
            .as_ref()
            .and_then(|d| d.page(m.page_id))
            .and_then(|p| p.node(m.node_id))
            .and_then(|n| match n {
                SceneNode::TextBlock(tb) => Some(tb.paragraphs.clone()),
                _ => None,
            })
        else {
            return;
        };

        let Some(updated_paragraphs) = replace_match_in_paragraphs(
            &existing_paragraphs,
            m.paragraph_index,
            m.byte_range.clone(),
            &self.search_replace,
        ) else {
            return;
        };

        if self.execute_command(
            Box::new(EditTextCommand::new(
                m.page_id,
                m.node_id,
                updated_paragraphs,
            )),
            false,
            Some("Occorrenza sostituita"),
        ) {
            self.run_search();
            self.status_message = String::from("Occorrenza sostituita");
        }
    }

    fn replace_all_matches(&mut self) {
        if self.search_query.is_empty() {
            return;
        }
        self.ensure_all_scene_graphs_extracted();

        let replacements = {
            let Some(doc) = self.document.as_ref() else {
                return;
            };
            build_replace_all(
                doc,
                &self.search_query,
                &self.search_replace,
                self.search_case_sensitive,
            )
        };

        if replacements.is_empty() {
            self.status_message = String::from("Nessuna occorrenza da sostituire");
            return;
        }

        let node_count = replacements.len();
        let msg = format!("Sostituito in {node_count} blocchi di testo");
        if self.execute_command(
            Box::new(ReplaceTextBatchCommand::new(replacements)),
            false,
            Some(&msg),
        ) {
            self.run_search();
            self.status_message = msg;
        }
    }

    fn handle_keyboard_shortcuts(&mut self, ctx: &egui::Context) {
        if self.document.is_none() || self.pending_password_pdf.is_some() {
            return;
        }

        let (find_pressed, replace_pressed) = ctx.input(|i| {
            let cmd = i.modifiers.ctrl || i.modifiers.command;
            let find = cmd && !i.modifiers.shift && i.key_pressed(egui::Key::F);
            let replace = cmd && !i.modifiers.shift && i.key_pressed(egui::Key::H);
            (find, replace)
        });

        if find_pressed {
            self.search_open = true;
            self.search_show_replace = false;
            return;
        }
        if replace_pressed {
            self.search_open = true;
            self.search_show_replace = true;
            return;
        }

        if ctx.egui_wants_keyboard_input() || self.editing_text.is_some() {
            return;
        }

        let (undo_pressed, redo_pressed, delete_pressed) = ctx.input(|i| {
            let cmd = i.modifiers.ctrl || i.modifiers.command;
            let undo = cmd && !i.modifiers.shift && i.key_pressed(egui::Key::Z);
            let redo = (cmd && i.key_pressed(egui::Key::Y))
                || (cmd && i.modifiers.shift && i.key_pressed(egui::Key::Z));
            let delete = i.key_pressed(egui::Key::Delete);
            (undo, redo, delete)
        });

        if undo_pressed {
            self.perform_undo();
        } else if redo_pressed {
            self.perform_redo();
        } else if delete_pressed && self.selected_node.is_some() {
            self.delete_selected_node();
        }
    }

    fn update_live_overlay_if_needed(&mut self, ctx: &egui::Context) {
        let Some(page_index) = self.active_page_index() else {
            self.live_overlay_texture = None;
            self.rendered_live_overlay_key = None;
            return;
        };
        let Some(doc) = self.document.as_ref() else {
            return;
        };
        let Some(page) = doc.pages.get(page_index) else {
            return;
        };

        let has_dirty_node = page.nodes.iter().any(SceneNode::is_dirty);
        if !has_dirty_node && self.selected_node.is_none() {
            self.live_overlay_texture = None;
            self.rendered_live_overlay_key = None;
            return;
        }

        let target_bucket = quantized_zoom_bucket(self.zoom_percent);
        let key = LiveOverlayKey {
            page_id: page.id,
            zoom_bucket: target_bucket,
            version: self.live_overlay_version,
        };
        if self.rendered_live_overlay_key == Some(key) {
            return;
        }

        let active_nodes: Vec<NodeId> = self.selected_node.into_iter().collect();
        let scale = bucket_scale(target_bucket);

        match render_live_layer(page, &doc.resources, scale, &active_nodes) {
            Ok(tile) => {
                let name = format!("live_overlay_page_{}_v{}", page.id.0, key.version);
                let tex = upload_tile_texture(ctx, name, &tile);
                self.live_overlay_texture = Some(tex);
                self.rendered_live_overlay_key = Some(key);
            }
            Err(err) => {
                tracing::warn!(
                    page_id = page.id.0,
                    error = %err,
                    "Errore rendering live overlay"
                );
            }
        }
    }

    fn request_all_thumbnails(&mut self) {
        let (Some(doc), Some(worker)) = (self.document.as_ref(), self.render_worker.as_ref())
        else {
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
        let (Some(doc), Some(worker)) = (self.document.as_ref(), self.render_worker.as_ref())
        else {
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
            self.invalidate_live_overlay();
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
        self.drag_state = None;
        self.editing_text = None;
        self.invalidate_live_overlay();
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
            self.invalidate_live_overlay();
            self.request_active_page_render();
        }
    }

    fn set_zoom(&mut self, value: f32) {
        let next = value.clamp(MIN_ZOOM_PERCENT, MAX_ZOOM_PERCENT);
        if (next - self.zoom_percent).abs() > f32::EPSILON {
            self.zoom_percent = next;
            self.invalidate_live_overlay();
            self.request_active_page_render();
        }
    }

    fn find_best_page_texture(
        &self,
        page_id: PageId,
        target_bucket: u32,
    ) -> Option<&egui::TextureHandle> {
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

    fn render_signature_warning_modal(&mut self, ctx: &egui::Context) {
        if self.pending_save_path.is_none() {
            return;
        }

        let mut save_anyway = false;
        let mut save_as = false;
        let mut cancel = false;

        egui::Window::new("Attenzione: Firma digitale")
            .collapsible(false)
            .resizable(false)
            .anchor(egui::Align2::CENTER_CENTER, egui::vec2(0.0, 0.0))
            .show(ctx, |ui| {
                ui.set_min_width(360.0);
                ui.colored_label(
                    egui::Color32::from_rgb(217, 119, 6),
                    "Questo documento contiene una firma digitale crittografica.",
                );
                ui.add_space(6.0);
                ui.label(
                    "Il salvataggio delle modifiche invaliderà la firma digitale esistente. \
                     Vuoi salvare comunque oppure salvare una copia con un altro nome?",
                );
                ui.add_space(12.0);
                ui.horizontal(|ui| {
                    if ui.button("Salva comunque").clicked() {
                        save_anyway = true;
                    }
                    if ui.button("Salva con nome...").clicked() {
                        save_as = true;
                    }
                    if ui.button("Annulla").clicked() {
                        cancel = true;
                    }
                });
            });

        if cancel {
            self.pending_save_path = None;
            self.status_message = String::from("Salvataggio annullato");
        } else if save_anyway && let Some(path) = self.pending_save_path.take() {
            self.save_pdf(path, true, ctx);
        } else if save_as {
            self.pending_save_path = None;
            if let Some(new_path) = rfd::FileDialog::new()
                .add_filter("PDF", &["pdf"])
                .save_file()
            {
                self.save_pdf(new_path, true, ctx);
            }
        }
    }

    fn render_top_ribbon(&mut self, ui: &mut egui::Ui) {
        let ctx = ui.ctx().clone();
        let can_undo = self.document.as_ref().is_some_and(Document::can_undo);
        let can_redo = self.document.as_ref().is_some_and(Document::can_redo);
        let has_file = self.document.is_some();

        let mut do_undo = false;
        let mut do_redo = false;
        let mut do_open = false;
        let mut do_save = false;
        let mut do_save_as = false;
        let mut do_merge = false;
        let mut do_insert_blank_page = false;
        let mut do_insert_text = false;
        let mut do_insert_shape = false;
        let mut do_insert_image = false;
        let mut zoom_delta: Option<f32> = None;
        let mut zoom_exact: Option<f32> = None;
        let mut do_toggle_inspector = false;
        let mut pending_style: Option<(PageId, NodeId, TextStyle, Option<TextAlign>)> = None;
        let mut do_run_search = false;
        let mut do_nav_match: Option<usize> = None;
        let mut do_replace_one = false;
        let mut do_replace_all = false;

        let text_style_target = self.active_text_style_and_target();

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

                if ui
                    .add_enabled(can_undo, egui::Button::new("Undo"))
                    .on_hover_text("Annulla (Ctrl+Z)")
                    .clicked()
                {
                    do_undo = true;
                }
                if ui
                    .add_enabled(can_redo, egui::Button::new("Redo"))
                    .on_hover_text("Ripeti (Ctrl+Y)")
                    .clicked()
                {
                    do_redo = true;
                }
            });

            ui.separator();

            ui.horizontal_wrapped(|ui| {
                if ui.button("Apri PDF...").clicked() {
                    do_open = true;
                }

                if ui
                    .add_enabled(has_file, egui::Button::new("Salva"))
                    .clicked()
                {
                    do_save = true;
                }
                if ui
                    .add_enabled(has_file, egui::Button::new("Salva con nome..."))
                    .clicked()
                {
                    do_save_as = true;
                }

                ui.separator();

                if ui.button("Zoom -").clicked() {
                    zoom_delta = Some(-ZOOM_STEP_PERCENT);
                }
                ui.label(format!("{:.0}%", self.zoom_percent));
                if ui.button("Zoom +").clicked() {
                    zoom_delta = Some(ZOOM_STEP_PERCENT);
                }

                ui.separator();

                let inspector_btn = egui::Button::new("Ispettore").selected(self.inspector_mode);
                if ui
                    .add_enabled(has_file, inspector_btn)
                    .on_hover_text("Mostra overlay bounding-box dello Scene Graph")
                    .clicked()
                {
                    do_toggle_inspector = true;
                }

                ui.separator();

                match self.active_tab {
                    RibbonTab::File => {
                        if ui
                            .add_enabled(has_file, egui::Button::new("Unisci PDF..."))
                            .clicked()
                        {
                            do_merge = true;
                        }
                        ui.label("Gestione documento PDF locale offline");
                    }
                    RibbonTab::Home => {
                        if let Some((page_id, node_id, style, align)) = text_style_target.as_ref() {
                            let mut next_style = style.clone();
                            let mut next_align: Option<TextAlign> = None;
                            let mut style_changed = false;

                            egui::ComboBox::from_id_salt("ribbon_font_family")
                                .selected_text(&next_style.font_family)
                                .width(120.0)
                                .show_ui(ui, |ui| {
                                    for family in FONT_FAMILIES {
                                        if ui
                                            .selectable_value(
                                                &mut next_style.font_family,
                                                String::from(family),
                                                family,
                                            )
                                            .clicked()
                                        {
                                            style_changed = true;
                                        }
                                    }
                                });

                            let size_resp = ui.add(
                                egui::DragValue::new(&mut next_style.font_size)
                                    .speed(0.5)
                                    .range(6.0..=144.0)
                                    .suffix(" pt"),
                            );
                            if size_resp.changed() {
                                style_changed = true;
                            }

                            ui.separator();

                            if ui
                                .add(
                                    egui::Button::new(egui::RichText::new("B").strong())
                                        .selected(next_style.bold),
                                )
                                .on_hover_text("Grassetto")
                                .clicked()
                            {
                                next_style.bold = !next_style.bold;
                                style_changed = true;
                            }
                            if ui
                                .add(
                                    egui::Button::new(egui::RichText::new("I").italics())
                                        .selected(next_style.italic),
                                )
                                .on_hover_text("Corsivo")
                                .clicked()
                            {
                                next_style.italic = !next_style.italic;
                                style_changed = true;
                            }
                            if ui
                                .add(
                                    egui::Button::new(egui::RichText::new("U").underline())
                                        .selected(next_style.underline),
                                )
                                .on_hover_text("Sottolineato")
                                .clicked()
                            {
                                next_style.underline = !next_style.underline;
                                style_changed = true;
                            }

                            let mut rgba = egui::Color32::from_rgba_unmultiplied(
                                next_style.color.r,
                                next_style.color.g,
                                next_style.color.b,
                                next_style.color.a,
                            );
                            if ui.color_edit_button_srgba(&mut rgba).changed() {
                                next_style.color =
                                    Color::rgba(rgba.r(), rgba.g(), rgba.b(), rgba.a());
                                style_changed = true;
                            }

                            ui.separator();

                            for (label, target_align, tooltip) in [
                                ("L", TextAlign::Left, "Allinea a sinistra"),
                                ("C", TextAlign::Center, "Centra"),
                                ("R", TextAlign::Right, "Allinea a destra"),
                                ("J", TextAlign::Justify, "Giustifica"),
                            ] {
                                if ui
                                    .add(egui::Button::new(label).selected(*align == target_align))
                                    .on_hover_text(tooltip)
                                    .clicked()
                                {
                                    next_align = Some(target_align);
                                    style_changed = true;
                                }
                            }

                            if style_changed {
                                pending_style = Some((*page_id, *node_id, next_style, next_align));
                            }
                        } else {
                            ui.weak("Seleziona un blocco di testo per formattare");
                        }

                        ui.separator();

                        let search_btn =
                            egui::Button::new("Trova / Sostituisci").selected(self.search_open);
                        if ui
                            .add_enabled(has_file, search_btn)
                            .on_hover_text("Apri barra Trova / Sostituisci (Ctrl+F / Ctrl+H)")
                            .clicked()
                        {
                            self.search_open = !self.search_open;
                            if self.search_open {
                                self.search_show_replace = true;
                            }
                        }
                    }
                    RibbonTab::Insert => {
                        if ui
                            .add_enabled(has_file, egui::Button::new("+ Testo"))
                            .clicked()
                        {
                            do_insert_text = true;
                        }
                        if ui
                            .add_enabled(has_file, egui::Button::new("+ Forma"))
                            .clicked()
                        {
                            do_insert_shape = true;
                        }
                        if ui
                            .add_enabled(has_file, egui::Button::new("+ Immagine"))
                            .clicked()
                        {
                            do_insert_image = true;
                        }
                        if ui
                            .add_enabled(has_file, egui::Button::new("+ Pagina"))
                            .clicked()
                        {
                            do_insert_blank_page = true;
                        }
                        if ui
                            .add_enabled(has_file, egui::Button::new("Unisci PDF..."))
                            .clicked()
                        {
                            do_merge = true;
                        }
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
                            zoom_exact = Some(100.0);
                        }
                        if ui
                            .add_enabled(
                                has_file,
                                egui::Button::new("Modalità Ispettore")
                                    .selected(self.inspector_mode),
                            )
                            .clicked()
                        {
                            do_toggle_inspector = true;
                        }
                        ui.label("Guide magnetiche & Scene Graph");
                    }
                }
            });

            if self.search_open && has_file {
                ui.separator();
                ui.horizontal_wrapped(|ui| {
                    ui.label("Trova:");
                    let query_resp = ui.add(
                        egui::TextEdit::singleline(&mut self.search_query)
                            .hint_text("Cerca nel documento...")
                            .desired_width(180.0),
                    );
                    if query_resp.changed()
                        || (query_resp.lost_focus()
                            && ui.input(|i| i.key_pressed(egui::Key::Enter)))
                    {
                        do_run_search = true;
                    }

                    if ui
                        .checkbox(&mut self.search_case_sensitive, "Maiusc./minusc.")
                        .changed()
                    {
                        do_run_search = true;
                    }

                    if ui.button("Cerca").clicked() {
                        do_run_search = true;
                    }

                    let total_matches = self.search_matches.len();
                    let match_label = if total_matches == 0 {
                        String::from("0 risultati")
                    } else {
                        format!(
                            "{} di {total_matches}",
                            self.search_active_index.min(total_matches - 1) + 1
                        )
                    };
                    ui.weak(match_label);

                    if ui
                        .add_enabled(total_matches > 0, egui::Button::new("Prec."))
                        .clicked()
                    {
                        let prev = if self.search_active_index == 0 {
                            total_matches - 1
                        } else {
                            self.search_active_index - 1
                        };
                        do_nav_match = Some(prev);
                    }
                    if ui
                        .add_enabled(total_matches > 0, egui::Button::new("Succ."))
                        .clicked()
                    {
                        let next = (self.search_active_index + 1) % total_matches;
                        do_nav_match = Some(next);
                    }

                    if self.search_show_replace {
                        ui.separator();
                        ui.label("Sostituisci:");
                        ui.add(
                            egui::TextEdit::singleline(&mut self.search_replace)
                                .hint_text("Nuovo testo...")
                                .desired_width(150.0),
                        );
                        if ui
                            .add_enabled(total_matches > 0, egui::Button::new("Sostituisci"))
                            .clicked()
                        {
                            do_replace_one = true;
                        }
                        if ui
                            .add_enabled(
                                !self.search_query.is_empty(),
                                egui::Button::new("Sostituisci tutto"),
                            )
                            .clicked()
                        {
                            do_replace_all = true;
                        }
                    } else if ui.small_button("Sostituisci...").clicked() {
                        self.search_show_replace = true;
                    }

                    if ui
                        .small_button("✕")
                        .on_hover_text("Chiudi ricerca")
                        .clicked()
                    {
                        self.search_open = false;
                    }
                });
            }

            ui.add_space(4.0);
        });

        if do_undo {
            self.perform_undo();
        }
        if do_redo {
            self.perform_redo();
        }
        if do_open {
            self.open_pdf_dialog(&ctx);
        }
        if do_save {
            self.save_pdf_dialog(false, &ctx);
        }
        if do_save_as {
            self.save_pdf_dialog(true, &ctx);
        }
        if do_merge {
            self.merge_pdf_dialog();
        }
        if do_insert_blank_page {
            self.insert_blank_page();
        }
        if do_insert_text {
            self.insert_text_node();
        }
        if do_insert_shape {
            self.insert_shape_node();
        }
        if do_insert_image {
            self.insert_image_dialog();
        }
        if let Some(delta) = zoom_delta {
            self.adjust_zoom(delta);
        }
        if let Some(exact) = zoom_exact {
            self.set_zoom(exact);
        }
        if do_toggle_inspector {
            self.toggle_inspector_mode();
        }
        if let Some((page_id, node_id, style, align)) = pending_style {
            self.execute_command(
                Box::new(StyleTextCommand::new(page_id, node_id, style, align)),
                false,
                Some("Stile testo aggiornato"),
            );
        }
        if do_run_search {
            self.run_search();
        }
        if let Some(idx) = do_nav_match {
            self.navigate_search_match(idx);
        }
        if do_replace_one {
            self.replace_active_match();
        }
        if do_replace_all {
            self.replace_all_matches();
        }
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
        let mut action: Option<ThumbnailAction> = None;
        let has_doc = self.document.is_some();

        egui::Panel::left("left_thumbnails_panel")
            .resizable(true)
            .default_size(185.0)
            .min_size(145.0)
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.heading("Miniature");
                    if ui
                        .add_enabled(has_doc, egui::Button::new("+ Pagina").small())
                        .on_hover_text("Inserisci pagina vuota A4 dopo la pagina corrente")
                        .clicked()
                    {
                        action = Some(ThumbnailAction::InsertBlankAfterCurrent);
                    }
                });
                ui.separator();

                egui::ScrollArea::vertical().show(ui, |ui| {
                    let Some(doc) = self.document.as_ref() else {
                        ui.weak("Nessuna pagina caricata.");
                        return;
                    };

                    let page_count = doc.pages.len();
                    for (idx, page) in doc.pages.iter().enumerate() {
                        let page_num = idx + 1;
                        let is_selected = self.current_page == page_num;
                        let aspect = {
                            let w = page.media_box.width().max(1.0) as f32;
                            let h = page.media_box.height().max(1.0) as f32;
                            (h / w).clamp(0.4, 2.0)
                        };
                        let thumb_w = (ui.available_width() - 16.0).clamp(90.0, 145.0);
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
                                        format!("Pag. {page_num} ({}°)", page.rotation.degrees()),
                                    );

                                    if img_resp.clicked() || badge_resp.clicked() {
                                        action = Some(ThumbnailAction::Select(page_num));
                                    }

                                    ui.horizontal(|ui| {
                                        ui.spacing_mut().item_spacing.x = 3.0;
                                        if ui
                                            .add_enabled(idx > 0, egui::Button::new("▲").small())
                                            .on_hover_text("Sposta pagina su")
                                            .clicked()
                                        {
                                            action = Some(ThumbnailAction::MoveUp(idx));
                                        }
                                        if ui
                                            .add_enabled(
                                                idx + 1 < page_count,
                                                egui::Button::new("▼").small(),
                                            )
                                            .on_hover_text("Sposta pagina giù")
                                            .clicked()
                                        {
                                            action = Some(ThumbnailAction::MoveDown(idx));
                                        }
                                        if ui
                                            .add(egui::Button::new("↻").small())
                                            .on_hover_text("Ruota +90° in senso orario")
                                            .clicked()
                                        {
                                            action = Some(ThumbnailAction::RotateCw(page.id));
                                        }
                                        if ui
                                            .add_enabled(
                                                page_count > 1,
                                                egui::Button::new("🗑").small(),
                                            )
                                            .on_hover_text("Elimina pagina")
                                            .clicked()
                                        {
                                            action = Some(ThumbnailAction::Delete(idx));
                                        }
                                    });
                                });
                            });

                        if action.is_none()
                            && frame_resp.response.interact(egui::Sense::click()).clicked()
                        {
                            action = Some(ThumbnailAction::Select(page_num));
                        }

                        ui.add_space(6.0);
                    }
                });
            });

        if let Some(act) = action {
            match act {
                ThumbnailAction::Select(page_num) => {
                    self.select_page(page_num);
                }
                ThumbnailAction::MoveUp(idx) if idx > 0 => {
                    let was_current = self.current_page == idx + 1;
                    if self.execute_command(
                        Box::new(ReorderPageCommand::new(idx, idx - 1)),
                        true,
                        Some("Pagina spostata su"),
                    ) && was_current
                    {
                        self.current_page = idx;
                    }
                }
                ThumbnailAction::MoveDown(idx) if idx + 1 < self.total_pages => {
                    let was_current = self.current_page == idx + 1;
                    if self.execute_command(
                        Box::new(ReorderPageCommand::new(idx, idx + 1)),
                        true,
                        Some("Pagina spostata giù"),
                    ) && was_current
                    {
                        self.current_page = idx + 2;
                    }
                }
                ThumbnailAction::RotateCw(page_id) => {
                    self.execute_command(
                        Box::new(RotatePageCommand::new(page_id, 1)),
                        true,
                        Some("Pagina ruotata +90°"),
                    );
                }
                ThumbnailAction::Delete(idx) if self.total_pages > 1 => {
                    self.execute_command(
                        Box::new(DeletePageCommand::new(idx)),
                        true,
                        Some("Pagina eliminata"),
                    );
                }
                ThumbnailAction::InsertBlankAfterCurrent => {
                    self.insert_blank_page();
                }
                _ => {}
            }
        }
    }

    fn render_right_inspector(&mut self, ui: &mut egui::Ui) {
        let mut action: Option<InspectorAction> = None;

        egui::Panel::right("right_inspector_panel")
            .resizable(true)
            .default_size(265.0)
            .min_size(200.0)
            .show(ui, |ui| {
                ui.heading("Ispettore");
                ui.label("Proprietà nodo");
                ui.separator();

                let active_page = self
                    .active_page_index()
                    .and_then(|idx| self.document.as_ref().and_then(|d| d.pages.get(idx)));

                let selected_scene_node =
                    active_page.and_then(|page| self.selected_node.and_then(|id| page.node(id)));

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
                    ui.strong("Trasformazione & Azioni");
                    ui.add_space(4.0);

                    ui.horizontal(|ui| {
                        ui.label("Scala X");
                        ui.add(
                            egui::DragValue::new(&mut self.scale_x_input)
                                .speed(0.05)
                                .range(0.1..=10.0),
                        );
                        ui.label("Y");
                        ui.add(
                            egui::DragValue::new(&mut self.scale_y_input)
                                .speed(0.05)
                                .range(0.1..=10.0),
                        );
                    });

                    ui.horizontal(|ui| {
                        if ui.button("Applica scala").clicked() {
                            action = Some(InspectorAction::ApplyScale {
                                scale_x: self.scale_x_input,
                                scale_y: self.scale_y_input,
                            });
                        }
                        if ui
                            .button("Elimina oggetto")
                            .on_hover_text("Elimina nodo selezionato (Canc/Delete)")
                            .clicked()
                        {
                            action = Some(InspectorAction::DeleteSelected);
                        }
                    });

                    if matches!(node, SceneNode::TextBlock(_))
                        && let Some(page) = active_page
                    {
                        ui.add_space(6.0);
                        ui.separator();
                        ui.strong("Azioni testo");
                        ui.add_space(4.0);
                        if ui.button("Modifica testo").clicked() {
                            action = Some(InspectorAction::StartEditText(page.id, node.id()));
                        }
                    }

                    if let SceneNode::Image(img_node) = node {
                        ui.add_space(6.0);
                        ui.separator();
                        ui.strong("Azioni immagine");
                        ui.add_space(4.0);
                        if ui.button("Sostituisci immagine...").clicked() {
                            action = Some(InspectorAction::ReplaceSelectedImage);
                        }
                        ui.horizontal(|ui| {
                            if ui.button("Ritaglia (10%)").clicked() {
                                let inset = Rect::new(0.1, 0.1, 0.9, 0.9).to_path(0.1);
                                action = Some(InspectorAction::CropSelectedImage(Some(inset)));
                            }
                            if ui
                                .add_enabled(
                                    img_node.clip_path.is_some(),
                                    egui::Button::new("Rimuovi ritaglio"),
                                )
                                .clicked()
                            {
                                action = Some(InspectorAction::CropSelectedImage(None));
                            }
                        });
                    }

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
                    if !page.removed_origins.is_empty() {
                        ui.colored_label(
                            egui::Color32::from_rgb(217, 119, 6),
                            format!("Origini rimosse: {}", page.removed_origins.len()),
                        );
                    }
                    ui.add_space(4.0);

                    if page.nodes.is_empty() {
                        ui.weak("Nessun nodo estratto su questa pagina.");
                    } else {
                        egui::ScrollArea::vertical()
                            .id_salt("inspector_z_order_list")
                            .show(ui, |ui| {
                                for (idx, node) in page.nodes.iter().enumerate() {
                                    let is_selected = self.selected_node == Some(node.id());
                                    let dirty_mark = if node.is_dirty() { "*" } else { "" };
                                    let label = format!(
                                        "[#{idx}] {} ({}){dirty_mark}",
                                        node.kind_name(),
                                        node.id().0
                                    );
                                    if ui.selectable_label(is_selected, label).clicked() {
                                        action = Some(InspectorAction::SelectNode(node.id()));
                                    }
                                }
                            });
                    }
                }
            });

        if let Some(act) = action {
            match act {
                InspectorAction::SelectNode(node_id) => {
                    self.selected_node = Some(node_id);
                    self.invalidate_live_overlay();
                }
                InspectorAction::StartEditText(page_id, node_id) => {
                    self.begin_text_edit(page_id, node_id);
                }
                InspectorAction::ApplyScale { scale_x, scale_y } => {
                    if let (Some(page_index), Some(node_id)) =
                        (self.active_page_index(), self.selected_node)
                        && let Some(page_id) = self
                            .document
                            .as_ref()
                            .and_then(|d| d.pages.get(page_index).map(|p| p.id))
                    {
                        self.execute_command(
                            Box::new(ResizeNodeCommand::new(page_id, node_id, scale_x, scale_y)),
                            false,
                            Some("Scala applicata"),
                        );
                    }
                }
                InspectorAction::DeleteSelected => {
                    self.delete_selected_node();
                }
                InspectorAction::ReplaceSelectedImage => {
                    self.replace_selected_image_dialog();
                }
                InspectorAction::CropSelectedImage(clip_path) => {
                    if let (Some(page_index), Some(node_id)) =
                        (self.active_page_index(), self.selected_node)
                        && let Some(page_id) = self
                            .document
                            .as_ref()
                            .and_then(|d| d.pages.get(page_index).map(|p| p.id))
                    {
                        let msg = if clip_path.is_some() {
                            "Ritaglio immagine applicato (10%)"
                        } else {
                            "Ritaglio immagine rimosso"
                        };
                        self.execute_command(
                            Box::new(CropImageCommand::new(page_id, node_id, clip_path)),
                            false,
                            Some(msg),
                        );
                    }
                }
            }
        }
    }

    fn render_central_canvas(&mut self, ui: &mut egui::Ui) {
        let ctx = ui.ctx().clone();
        let mut pending_extract_page: Option<usize> = None;
        let mut new_selected_node: Option<Option<NodeId>> = None;
        let mut pending_move: Option<(PageId, NodeId, f64, f64)> = None;
        let mut pending_start_edit: Option<(PageId, NodeId)> = None;
        let mut pending_editor_area: Option<(egui::Rect, f32)> = None;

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
            self.update_live_overlay_if_needed(&ctx);

            let target_bucket = quantized_zoom_bucket(self.zoom_percent);
            let scale = self.zoom_percent / 100.0;

            let Some(page) = self.document.as_ref().and_then(|d| d.pages.get(page_index)) else {
                return;
            };
            let page_id = page.id;
            let media_box = page.media_box;
            let page_is_pristine = page.state == PageState::Pristine;
            let page_w = media_box.width().max(1.0) as f32;
            let page_h = media_box.height().max(1.0) as f32;
            let display_size = egui::vec2(page_w * scale, page_h * scale);

            let texture_id = self
                .find_best_page_texture(page_id, target_bucket)
                .map(egui::TextureHandle::id);
            let live_overlay_tex_id = self
                .live_overlay_texture
                .as_ref()
                .map(egui::TextureHandle::id);

            egui::ScrollArea::both().show(ui, |ui| {
                ui.vertical_centered(|ui| {
                    ui.add_space(16.0);
                    let (page_rect, response) =
                        ui.allocate_exact_size(display_size, egui::Sense::click_and_drag());

                    let painter = ui.painter();

                    // Subtle drop shadow behind the page.
                    let shadow_rect = page_rect.translate(egui::vec2(3.0, 3.0));
                    painter.rect_filled(
                        shadow_rect,
                        0.0,
                        egui::Color32::from_rgba_unmultiplied(0, 0, 0, 40),
                    );

                    // Layer 1: White page background + hayro raster tile.
                    painter.rect_filled(page_rect, 0.0, egui::Color32::WHITE);
                    if let Some(tex_id) = texture_id {
                        painter.image(
                            tex_id,
                            page_rect,
                            egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0)),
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

                    // Layer 2: Live overlay for dirty and active selected nodes.
                    if let Some(overlay_id) = live_overlay_tex_id {
                        painter.image(
                            overlay_id,
                            page_rect,
                            egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0)),
                            egui::Color32::WHITE,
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
                            let stroke_width: f32 = if is_selected { 2.6 } else { 1.2 };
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
                            if node.is_dirty() {
                                draw_dashed_rect(
                                    painter,
                                    screen_rect,
                                    egui::Stroke::new(
                                        stroke_width.max(1.8),
                                        egui::Color32::from_rgb(217, 119, 6),
                                    ),
                                    6.0,
                                    4.0,
                                );
                            } else {
                                painter.rect_stroke(
                                    screen_rect,
                                    0.0,
                                    egui::Stroke::new(stroke_width, stroke_color),
                                    egui::StrokeKind::Inside,
                                );
                            }
                        }

                        if !page.removed_origins.is_empty() {
                            draw_dashed_rect(
                                painter,
                                page_rect.shrink(2.0),
                                egui::Stroke::new(1.2, egui::Color32::from_rgb(217, 119, 6)),
                                8.0,
                                5.0,
                            );
                        }
                    } else if let Some(selected_id) = self.selected_node
                        && let Some(bounds) = page.node(selected_id).and_then(SceneNode::bounds)
                    {
                        let screen_rect = page_rect_to_screen(bounds, media_box, page_rect);
                        painter.rect_stroke(
                            screen_rect,
                            0.0,
                            egui::Stroke::new(1.8, egui::Color32::from_rgb(37, 99, 235)),
                            egui::StrokeKind::Inside,
                        );
                    }

                    // Highlight active search match node on the current page.
                    if self.search_open
                        && let Some(active_match) =
                            self.search_matches.get(self.search_active_index)
                        && active_match.page_id == page_id
                        && let Some(bounds) =
                            page.node(active_match.node_id).and_then(SceneNode::bounds)
                    {
                        let match_rect = page_rect_to_screen(bounds, media_box, page_rect);
                        painter.rect_filled(
                            match_rect,
                            2.0,
                            egui::Color32::from_rgba_unmultiplied(250, 204, 21, 55),
                        );
                        painter.rect_stroke(
                            match_rect,
                            2.0,
                            egui::Stroke::new(2.2, egui::Color32::from_rgb(202, 138, 4)),
                            egui::StrokeKind::Outside,
                        );
                    }

                    // Compute overlay bounds if an in-place text edit session is active on this page.
                    if let Some(session) = self.editing_text.as_ref()
                        && session.page_id == page_id
                        && let Some(node @ SceneNode::TextBlock(tb)) = page.node(session.node_id)
                        && let Some(bounds) = node.bounds()
                    {
                        let screen_rect = page_rect_to_screen(bounds, media_box, page_rect);
                        let font_size = tb
                            .paragraphs
                            .first()
                            .and_then(|p| p.runs.first())
                            .map_or(12.0_f32, |r| r.style.font_size);
                        pending_editor_area = Some((screen_rect, font_size));
                    }

                    // Double-click a TextBlockNode to begin in-place editing.
                    if response.double_clicked()
                        && let Some(pointer_pos) = response.interact_pointer_pos()
                    {
                        if page_is_pristine {
                            pending_extract_page = Some(page_index);
                        }
                        let hit_text = page.nodes.iter().rev().find_map(|node| {
                            let SceneNode::TextBlock(tb) = node else {
                                return None;
                            };
                            let bounds = node.bounds()?;
                            let screen_rect = page_rect_to_screen(bounds, media_box, page_rect);
                            screen_rect.contains(pointer_pos).then_some(tb.id)
                        });
                        if let Some(node_id) = hit_text {
                            pending_start_edit = Some((page_id, node_id));
                        }
                    }

                    // Click to select (extracting scene graph automatically on demand).
                    if self.editing_text.is_none()
                        && response.clicked()
                        && let Some(pointer_pos) = response.interact_pointer_pos()
                    {
                        if page_is_pristine {
                            pending_extract_page = Some(page_index);
                        }
                        let hit = page.nodes.iter().rev().find_map(|node| {
                            let bounds = node.bounds()?;
                            let screen_rect = page_rect_to_screen(bounds, media_box, page_rect);
                            screen_rect.contains(pointer_pos).then_some(node.id())
                        });
                        new_selected_node = Some(hit);
                    }

                    // Drag-to-move interaction.
                    if self.editing_text.is_none()
                        && response.drag_started()
                        && let Some(start_pos) = response.interact_pointer_pos()
                    {
                        if page_is_pristine {
                            pending_extract_page = Some(page_index);
                        }
                        let hit_node = self
                            .selected_node
                            .and_then(|id| {
                                let node = page.node(id)?;
                                let bounds = node.bounds()?;
                                let screen_rect = page_rect_to_screen(bounds, media_box, page_rect);
                                screen_rect
                                    .contains(start_pos)
                                    .then_some((node.id(), bounds))
                            })
                            .or_else(|| {
                                page.nodes.iter().rev().find_map(|node| {
                                    let bounds = node.bounds()?;
                                    let screen_rect =
                                        page_rect_to_screen(bounds, media_box, page_rect);
                                    screen_rect
                                        .contains(start_pos)
                                        .then_some((node.id(), bounds))
                                })
                            });

                        if let Some((node_id, origin_bounds)) = hit_node {
                            self.drag_state = Some(DragState {
                                page_id,
                                node_id,
                                start_pointer: start_pos,
                                current_pointer: start_pos,
                                origin_bounds,
                            });
                            new_selected_node = Some(Some(node_id));
                        }
                    }

                    if response.dragged()
                        && let Some(drag) = self.drag_state.as_mut()
                    {
                        if let Some(pos) = response.interact_pointer_pos() {
                            drag.current_pointer = pos;
                        }
                        let delta = drag.current_pointer - drag.start_pointer;
                        let preview_rect =
                            page_rect_to_screen(drag.origin_bounds, media_box, page_rect)
                                .translate(delta);
                        painter.rect_filled(
                            preview_rect,
                            0.0,
                            egui::Color32::from_rgba_unmultiplied(37, 99, 235, 36),
                        );
                        draw_dashed_rect(
                            painter,
                            preview_rect,
                            egui::Stroke::new(2.0, egui::Color32::from_rgb(37, 99, 235)),
                            6.0,
                            4.0,
                        );
                    }

                    if response.drag_stopped()
                        && let Some(drag) = self.drag_state.take()
                    {
                        let end_pos = response
                            .interact_pointer_pos()
                            .unwrap_or(drag.current_pointer);
                        let dx_screen = end_pos.x - drag.start_pointer.x;
                        let dy_screen = end_pos.y - drag.start_pointer.y;
                        let pts_per_px = f64::from(100.0 / self.zoom_percent.max(1.0));
                        let dx_pt = f64::from(dx_screen) * pts_per_px;
                        let dy_pt = f64::from(dy_screen) * pts_per_px;
                        if dx_pt.abs() > 0.5 || dy_pt.abs() > 0.5 {
                            pending_move = Some((drag.page_id, drag.node_id, dx_pt, dy_pt));
                        }
                    }

                    ui.add_space(16.0);
                });
            });
        });

        if let Some(idx) = pending_extract_page {
            self.ensure_scene_graph_extracted(idx);
        }
        if let Some(hit) = new_selected_node
            && self.selected_node != hit
        {
            self.selected_node = hit;
            self.invalidate_live_overlay();
        }
        if let Some((page_id, node_id, dx, dy)) = pending_move {
            self.execute_command(
                Box::new(MoveNodeCommand::new(page_id, node_id, dx, dy)),
                false,
                Some("Oggetto spostato"),
            );
        }
        if let Some((page_id, node_id)) = pending_start_edit {
            self.begin_text_edit(page_id, node_id);
        }

        // Render floating in-place text editor over the active TextBlockNode.
        if let Some((screen_rect, font_size)) = pending_editor_area {
            let scale = self.zoom_percent / 100.0;
            let mut commit_edit = false;
            let mut cancel_edit = false;

            if let Some(session) = self.editing_text.as_mut() {
                let skipped_first_frame = session.request_focus;
                let area_resp = egui::Area::new(egui::Id::unique("inplace_text_editor"))
                    .order(egui::Order::Foreground)
                    .fixed_pos(screen_rect.min)
                    .show(&ctx, |ui| {
                        egui::Frame::new()
                            .fill(egui::Color32::WHITE)
                            .stroke(egui::Stroke::new(2.0, egui::Color32::from_rgb(37, 99, 235)))
                            .inner_margin(egui::Margin::same(4))
                            .show(ui, |ui| {
                                let text_resp = ui.add(
                                    egui::TextEdit::multiline(&mut session.buffer)
                                        .desired_width(screen_rect.width().max(120.0))
                                        .font(egui::FontId::proportional(
                                            (font_size * scale).clamp(10.0, 72.0),
                                        )),
                                );
                                if session.request_focus {
                                    text_resp.request_focus();
                                    session.request_focus = false;
                                }

                                ui.add_space(4.0);
                                ui.horizontal(|ui| {
                                    if ui.button("Conferma").clicked() {
                                        commit_edit = true;
                                    }
                                    if ui.button("Annulla").clicked() {
                                        cancel_edit = true;
                                    }
                                });
                            });
                    });

                if !commit_edit && !cancel_edit {
                    let escape_pressed = ctx.input(|i| i.key_pressed(egui::Key::Escape));
                    if escape_pressed {
                        cancel_edit = true;
                    } else if !skipped_first_frame {
                        let clicked_outside = ctx.input(|i| {
                            i.pointer.primary_clicked()
                                && i.pointer
                                    .interact_pos()
                                    .is_some_and(|pos| !area_resp.response.rect.contains(pos))
                        });
                        if clicked_outside {
                            commit_edit = true;
                        }
                    }
                }
            }

            if cancel_edit {
                self.cancel_text_edit();
            } else if commit_edit {
                self.commit_text_edit();
            }
        }
    }
}

impl eframe::App for EditPdfApp {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        self.poll_render_worker(&ctx);
        self.handle_keyboard_shortcuts(&ctx);
        self.render_top_ribbon(ui);
        self.render_bottom_status_bar(ui);
        self.render_left_thumbnails(ui);
        self.render_right_inspector(ui);
        self.render_central_canvas(ui);
        self.render_password_modal(&ctx);
        self.render_signature_warning_modal(&ctx);
    }
}

fn display_file_name(path: &Path) -> String {
    path.file_name().map_or_else(
        || path.display().to_string(),
        |n| n.to_string_lossy().into_owned(),
    )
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

fn page_rect_to_screen(bounds: Rect, media_box: Rect, screen_page_rect: egui::Rect) -> egui::Rect {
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

fn draw_dashed_rect(
    painter: &egui::Painter,
    rect: egui::Rect,
    stroke: egui::Stroke,
    dash: f32,
    gap: f32,
) {
    draw_dashed_segment(
        painter,
        rect.left_top(),
        rect.right_top(),
        stroke,
        dash,
        gap,
    );
    draw_dashed_segment(
        painter,
        rect.right_top(),
        rect.right_bottom(),
        stroke,
        dash,
        gap,
    );
    draw_dashed_segment(
        painter,
        rect.right_bottom(),
        rect.left_bottom(),
        stroke,
        dash,
        gap,
    );
    draw_dashed_segment(
        painter,
        rect.left_bottom(),
        rect.left_top(),
        stroke,
        dash,
        gap,
    );
}

fn draw_dashed_segment(
    painter: &egui::Painter,
    start: egui::Pos2,
    end: egui::Pos2,
    stroke: egui::Stroke,
    dash: f32,
    gap: f32,
) {
    let delta = end - start;
    let len = delta.length();
    if len <= f32::EPSILON {
        return;
    }
    let dir = delta / len;
    let step = (dash + gap).max(1.0);
    let mut dist = 0.0_f32;
    while dist < len {
        let seg_end = (dist + dash).min(len);
        painter.line_segment([start + dir * dist, start + dir * seg_end], stroke);
        dist += step;
    }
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

fn parse_jpeg_dimensions(data: &[u8]) -> Option<(u32, u32)> {
    if data.len() < 4 || data[0] != 0xFF || data[1] != 0xD8 {
        return None;
    }
    let mut i = 2;
    while i + 9 < data.len() {
        if data[i] != 0xFF {
            i += 1;
            continue;
        }
        let marker = data[i + 1];
        if marker == 0xD8 || marker == 0xD9 || marker == 0x00 || (0xD0..=0xD7).contains(&marker) {
            i += 2;
            continue;
        }
        let len = u16::from_be_bytes([data[i + 2], data[i + 3]]) as usize;
        if len < 2 || i + 2 + len > data.len() {
            return None;
        }
        if matches!(
            marker,
            0xC0 | 0xC1
                | 0xC2
                | 0xC3
                | 0xC5
                | 0xC6
                | 0xC7
                | 0xC9
                | 0xCA
                | 0xCB
                | 0xCD
                | 0xCE
                | 0xCF
        ) && len >= 7
        {
            let height = u16::from_be_bytes([data[i + 5], data[i + 6]]) as u32;
            let width = u16::from_be_bytes([data[i + 7], data[i + 8]]) as u32;
            return (width > 0 && height > 0).then_some((width, height));
        }
        i += 2 + len;
    }
    None
}

fn text_block_plain_text(tb: &TextBlockNode) -> String {
    let mut out = String::new();
    for (idx, para) in tb.paragraphs.iter().enumerate() {
        if idx > 0 {
            out.push('\n');
        }
        for run in &para.runs {
            out.push_str(&run.text);
        }
    }
    out
}

fn rebuild_paragraphs_from_buffer(existing: &[Paragraph], buffer: &str) -> Vec<Paragraph> {
    buffer
        .split('\n')
        .enumerate()
        .map(|(idx, line)| {
            let template = existing.get(idx).or_else(|| existing.last());
            let style = template
                .and_then(|p| p.runs.first())
                .map(|r| r.style.clone())
                .unwrap_or_default();
            Paragraph {
                runs: vec![TextRun {
                    text: line.to_owned(),
                    style,
                }],
                alignment: template.map_or(TextAlign::Left, |p| p.alignment),
                line_height: template.map_or(1.2_f32, |p| p.line_height),
                space_before: template.map_or(0.0_f32, |p| p.space_before),
                space_after: template.map_or(0.0_f32, |p| p.space_after),
            }
        })
        .collect()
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
            ui.label(format!(
                "Ritaglio: {}",
                if img.clip_path.is_some() {
                    "Attivo"
                } else {
                    "No"
                }
            ));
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
