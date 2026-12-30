//! Top-level `eframe::App` state and Word-style WYSIWYG UI shell for EditPDF.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Instant;

use crate::autosave::{AutoSaveManager, RecoveryInfo};

use editpdf_export::{ExportError, PdfExporter, SaveOptions};
use editpdf_import::{ImportError, ImportOptions};
use editpdf_model::{
    AddNodeCommand, AnchorPoint, BorderStyle, CellBorders, CellPadding, Color, CropImageCommand,
    DeleteBezierPointCommand, DeleteNodeCommand, DeletePageCommand, DeleteTableColumnCommand,
    DeleteTableRowCommand, Document, EditBezierPointCommand, EditCommand, EditTableCellCommand,
    EditTextCommand, EditableSubpath, ImageNode, ImageResource, InsertBezierPointCommand,
    InsertPageCommand, InsertTableColumnCommand, InsertTableRowCommand, MoveNodeCommand, NodeId,
    Page, PageId, PageState, Paint, Paragraph, ReflowMode, ReorderNodeZOrderCommand,
    ReorderPageCommand, ReplaceImageCommand, ReplaceTextBatchCommand, ResizeNodeCommand,
    ResizeTableColumnCommand, ResizeTableRowCommand, ResizeTextBlockCommand, RotatePageCommand,
    SceneNode, StrokeStyle, StyleTableCellCommand, StyleTextCommand, StyleVectorCommand, TableCell,
    TableNode, TextAlign, TextBlockNode, TextRun, TextStyle, VectorPathNode, hit_test_page,
    is_text_block_visible,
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
const FONT_FAMILIES: [&str; 16] = [
    "Helvetica",
    "Arial",
    "Times New Roman",
    "Georgia",
    "Courier New",
    "Calibri",
    "Cambria",
    "Verdana",
    "Tahoma",
    "Trebuchet MS",
    "Segoe UI",
    "Consolas",
    "Garamond",
    "sans-serif",
    "serif",
    "monospace",
];
const FONT_SIZE_PRESETS: [f32; 14] = [
    8.0, 9.0, 10.0, 11.0, 12.0, 14.0, 16.0, 18.0, 20.0, 24.0, 28.0, 36.0, 48.0, 72.0,
];
const LINE_HEIGHT_PRESETS: [f32; 5] = [1.0, 1.15, 1.2, 1.5, 2.0];

/// Rasterization quality mode controlling supersampling / HiDPI clarity.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum RenderQuality {
    /// 1× logical scale (72 DPI at 100% zoom, fastest).
    Standard,
    /// HiDPI-aware crisp rendering (at least 1.5× logical scale).
    #[default]
    HighDpi,
    /// Ultra-sharp 2× supersampling (best for dense tables and small diacritics).
    Ultra,
}

impl RenderQuality {
    const ALL: [Self; 3] = [Self::Standard, Self::HighDpi, Self::Ultra];

    const fn label(self) -> &'static str {
        match self {
            Self::Standard => "Standard (1×)",
            Self::HighDpi => "Alta (HiDPI)",
            Self::Ultra => "Ultra (2×)",
        }
    }

    fn supersample(self, pixels_per_point: f32) -> f32 {
        let ppp = pixels_per_point.clamp(1.0, 3.0);
        match self {
            Self::Standard => 1.0,
            Self::HighDpi => ppp.max(1.5),
            Self::Ultra => (ppp * 1.5).clamp(2.0, 3.0),
        }
    }
}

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

/// Which horizontal edge of a [`TextBlockNode`] is being dragged to resize its width.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TextResizeEdge {
    Left,
    Right,
}

/// Active drag-to-resize-width state for a selected [`TextBlockNode`].
#[derive(Debug, Clone, Copy)]
struct TextBoxResizeDrag {
    page_id: PageId,
    node_id: NodeId,
    edge: TextResizeEdge,
    start_pointer_x: f32,
    current_pointer_x: f32,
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

/// Which divider of a [`TableNode`] is currently being dragged.
#[derive(Debug, Clone, Copy)]
enum TableDividerDrag {
    Column {
        page_id: PageId,
        node_id: NodeId,
        col_index: usize,
        start_pointer_x: f32,
        current_pointer_x: f32,
        start_width: f64,
    },
    Row {
        page_id: PageId,
        node_id: NodeId,
        row_index: usize,
        start_pointer_y: f32,
        current_pointer_y: f32,
        start_height: f64,
    },
}

/// Which control handle of a Bézier [`AnchorPoint`] is being dragged.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum BezierHandleKind {
    Anchor,
    HandleIn,
    HandleOut,
}

/// Active drag state for editing a Bézier anchor or control handle.
#[derive(Debug, Clone, Copy)]
struct BezierDragState {
    page_id: PageId,
    node_id: NodeId,
    subpath_index: usize,
    point_index: usize,
    kind: BezierHandleKind,
    start_pointer: egui::Pos2,
    current_pointer: egui::Pos2,
    origin_point: AnchorPoint,
    node_transform: Affine,
}

/// Active in-place text editing session over a [`TextBlockNode`] or [`TableNode`] cell.
#[derive(Debug, Clone)]
struct TextEditSession {
    page_id: PageId,
    node_id: NodeId,
    /// When `Some((row, col))`, edits that cell of a `TableNode` instead of a `TextBlockNode`.
    table_cell: Option<(usize, usize)>,
    buffer: String,
    original_text: String,
    /// Live Word-like style applied to the edited text (defaults to the original text's style).
    style: TextStyle,
    original_style: TextStyle,
    alignment: TextAlign,
    original_alignment: TextAlign,
    line_height: f32,
    original_line_height: f32,
    request_focus: bool,
}

/// Deferred inspector action emitted from the right inspector panel.
enum InspectorAction {
    SelectNode(NodeId),
    StartEditText(PageId, NodeId),
    ResizeTextBoxWidth {
        page_id: PageId,
        node_id: NodeId,
        new_width: f64,
    },
    StartEditTableCell(PageId, NodeId, usize, usize),
    ApplyScale {
        scale_x: f64,
        scale_y: f64,
    },
    DeleteSelected,
    ReplaceSelectedImage,
    CropSelectedImage(Option<kurbo::BezPath>),
    ReorderNode {
        page_id: PageId,
        node_id: NodeId,
        new_index: usize,
    },
    TableInsertRow {
        page_id: PageId,
        node_id: NodeId,
        row_index: usize,
        height: f64,
    },
    TableDeleteRow {
        page_id: PageId,
        node_id: NodeId,
        row_index: usize,
    },
    TableInsertCol {
        page_id: PageId,
        node_id: NodeId,
        col_index: usize,
        width: f64,
    },
    TableDeleteCol {
        page_id: PageId,
        node_id: NodeId,
        col_index: usize,
    },
    StyleTableCell {
        page_id: PageId,
        node_id: NodeId,
        row: usize,
        col: usize,
        fill: Option<Color>,
        borders: CellBorders,
    },
    ToggleBezierEdit,
    BezierInsertPoint {
        page_id: PageId,
        node_id: NodeId,
    },
    BezierDeletePoint {
        page_id: PageId,
        node_id: NodeId,
    },
    BezierToggleSmooth {
        page_id: PageId,
        node_id: NodeId,
    },
    StyleVector {
        page_id: PageId,
        node_id: NodeId,
        fill: Option<Paint>,
        stroke: Option<StrokeStyle>,
    },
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
    text_width_input: f64,
    text_width_input_node: Option<NodeId>,
    drag_state: Option<DragState>,
    text_resize_drag: Option<TextBoxResizeDrag>,
    editing_text: Option<TextEditSession>,

    selected_table_cell: Option<(usize, usize)>,
    table_divider_drag: Option<TableDividerDrag>,
    bezier_edit_mode: bool,
    selected_bezier_point: Option<(usize, usize)>,
    bezier_drag_state: Option<BezierDragState>,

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

    render_quality: RenderQuality,
    last_pixels_per_point: f32,
    highlight_text_blocks: bool,
    last_canvas_size: egui::Vec2,

    autosave: AutoSaveManager,
    pending_recovery: Option<RecoveryInfo>,
    dirty_since_autosave: bool,
    last_autosave: Instant,
    save_succeeded_cleanly: bool,
}

impl Default for EditPdfApp {
    fn default() -> Self {
        let autosave = AutoSaveManager::default_location();
        let pending_recovery = autosave.find_pending_recovery();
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
            text_width_input: 200.0,
            text_width_input_node: None,
            drag_state: None,
            text_resize_drag: None,
            editing_text: None,
            selected_table_cell: None,
            table_divider_drag: None,
            bezier_edit_mode: false,
            selected_bezier_point: None,
            bezier_drag_state: None,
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
            render_quality: RenderQuality::HighDpi,
            last_pixels_per_point: 1.5,
            highlight_text_blocks: false,
            last_canvas_size: egui::vec2(900.0, 700.0),
            autosave,
            pending_recovery,
            dirty_since_autosave: false,
            last_autosave: Instant::now(),
            save_succeeded_cleanly: false,
        }
    }
}

impl EditPdfApp {
    /// Opens a PDF file directly from disk (e.g. from a CLI argument or OS file association).
    pub fn open_pdf_path(&mut self, path: PathBuf, ctx: &egui::Context) {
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

    fn open_pdf_dialog(&mut self, ctx: &egui::Context, frame: &eframe::Frame) {
        if let Some(path) = rfd::FileDialog::new()
            .set_parent(frame)
            .add_filter("PDF", &["pdf"])
            .pick_file()
        {
            self.open_pdf_path(path, ctx);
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
        self.text_resize_drag = None;
        self.editing_text = None;
        self.selected_table_cell = None;
        self.table_divider_drag = None;
        self.bezier_edit_mode = false;
        self.selected_bezier_point = None;
        self.bezier_drag_state = None;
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
                if total_pages > 0 {
                    self.request_active_page_render();
                }
                self.request_all_thumbnails();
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
        self.request_active_page_render();
        self.request_all_thumbnails();
    }

    fn clear_sub_selection(&mut self) {
        self.selected_table_cell = None;
        self.table_divider_drag = None;
        self.text_resize_drag = None;
        self.bezier_edit_mode = false;
        self.selected_bezier_point = None;
        self.bezier_drag_state = None;
    }

    fn set_selected_node(&mut self, node_id: Option<NodeId>) {
        if self.selected_node != node_id {
            self.selected_node = node_id;
            self.clear_sub_selection();
            self.invalidate_live_overlay();
        }
    }

    fn sync_page_and_selection_bounds(&mut self) {
        let Some(doc) = self.document.as_ref() else {
            self.total_pages = 0;
            self.current_page = 0;
            self.selected_node = None;
            self.clear_sub_selection();
            return;
        };

        self.total_pages = doc.pages.len();
        if self.total_pages == 0 {
            self.current_page = 0;
            self.selected_node = None;
            self.clear_sub_selection();
            return;
        }
        self.current_page = self.current_page.clamp(1, self.total_pages);

        let selected_scene_node = self
            .selected_node
            .and_then(|id| doc.pages.get(self.current_page - 1)?.node(id));

        let mut should_clear_sub_selection = false;
        if self.selected_node.is_some() && selected_scene_node.is_none() {
            self.selected_node = None;
            should_clear_sub_selection = true;
        } else if let Some(node) = selected_scene_node {
            match node {
                SceneNode::Table(tbl) => {
                    self.bezier_edit_mode = false;
                    self.selected_bezier_point = None;
                    self.bezier_drag_state = None;
                    if let Some((r, c)) = self.selected_table_cell
                        && (r >= tbl.row_count() || c >= tbl.col_count())
                    {
                        self.selected_table_cell = None;
                    }
                }
                SceneNode::VectorPath(vp) => {
                    self.selected_table_cell = None;
                    self.table_divider_drag = None;
                    if let Some((sp_idx, pt_idx)) = self.selected_bezier_point {
                        let valid = vp
                            .subpaths
                            .get(sp_idx)
                            .is_some_and(|sp| pt_idx < sp.points.len());
                        if !valid {
                            self.selected_bezier_point = None;
                        }
                    }
                }
                _ => {
                    should_clear_sub_selection = true;
                }
            }
        }

        if let Some(session) = self.editing_text.as_ref() {
            let exists = doc
                .page(session.page_id)
                .and_then(|p| p.node(session.node_id))
                .is_some_and(|n| match (n, session.table_cell) {
                    (SceneNode::TextBlock(_), None) => true,
                    (SceneNode::Table(tbl), Some((r, c))) => {
                        tbl.cells.get(r).and_then(|row| row.get(c)).is_some()
                    }
                    _ => false,
                });
            if !exists {
                self.editing_text = None;
            }
        }

        if should_clear_sub_selection {
            self.clear_sub_selection();
        }
    }

    fn resync_render_worker_from_document(&mut self, refresh_thumbnails: bool) {
        let Some(doc) = self.document.as_ref() else {
            return;
        };

        let options = SaveOptions {
            embed_piece_info: false,
            atomic_write: false,
            allow_invalidate_signatures: true,
        };

        match PdfExporter.export_to_bytes(doc, &options) {
            Ok(bytes) => match AsyncRenderWorker::spawn(Arc::new(bytes), None) {
                Ok(worker) => {
                    self.render_worker = Some(worker);
                    self.page_textures.clear();
                    self.pending_pages.clear();
                    if refresh_thumbnails {
                        self.thumbnail_textures.clear();
                        self.pending_thumbnails.clear();
                    }
                    self.invalidate_live_overlay();
                    self.request_active_page_render();
                    if refresh_thumbnails {
                        self.request_all_thumbnails();
                    }
                }
                Err(err) => {
                    tracing::warn!(
                        error = %err,
                        "Impossibile riavviare il worker di rendering dopo la modifica"
                    );
                }
            },
            Err(err) => {
                tracing::warn!(
                    error = %err,
                    "Impossibile riesportare il documento in memoria per sincronizzare la preview"
                );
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
                self.dirty_since_autosave = true;
                self.save_succeeded_cleanly = false;
                self.sync_page_and_selection_bounds();
                self.invalidate_live_overlay();
                self.resync_render_worker_from_document(refresh_pages);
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
                self.dirty_since_autosave = true;
                self.save_succeeded_cleanly = false;
                self.drag_state = None;
                self.table_divider_drag = None;
                self.bezier_drag_state = None;
                self.editing_text = None;
                self.sync_page_and_selection_bounds();
                self.invalidate_live_overlay();
                self.resync_render_worker_from_document(true);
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
                self.dirty_since_autosave = true;
                self.save_succeeded_cleanly = false;
                self.drag_state = None;
                self.table_divider_drag = None;
                self.bezier_drag_state = None;
                self.editing_text = None;
                self.sync_page_and_selection_bounds();
                self.invalidate_live_overlay();
                self.resync_render_worker_from_document(true);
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

    fn save_pdf_dialog(&mut self, force_save_as: bool, ctx: &egui::Context, frame: &eframe::Frame) {
        if self.document.is_none() {
            return;
        }

        let target_path = if !force_save_as && let Some(existing) = self.selected_file.clone() {
            existing
        } else if let Some(path) = rfd::FileDialog::new()
            .set_parent(frame)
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
                self.dirty_since_autosave = false;
                self.save_succeeded_cleanly = true;
                self.autosave.clear_recovery();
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

    fn merge_pdf_dialog(&mut self, frame: &eframe::Frame) {
        if self.document.is_none() {
            return;
        }

        let Some(path) = rfd::FileDialog::new()
            .set_parent(frame)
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
            extra_origins: Vec::new(),
            dirty: true,
            bounds: Rect::new(72.0, 72.0, 272.0, 112.0),
            transform: Affine::IDENTITY,
            paragraphs: vec![Paragraph {
                runs: vec![TextRun {
                    text: String::from("Nuovo testo"),
                    style: TextStyle {
                        font_family: String::from("Helvetica"),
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
            Some("Casella di testo inserita — usa la barra Home per formattare"),
        ) {
            self.selected_node = Some(node_id);
            self.active_tab = RibbonTab::Home;
            self.begin_text_edit(page_id, node_id);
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
            self.set_selected_node(Some(node_id));
        }
    }

    fn insert_table_node(&mut self) {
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

        let col_widths = vec![120.0, 120.0, 120.0];
        let row_heights = vec![36.0, 36.0, 36.0];
        let x0 = 72.0;
        let y0 = 260.0;
        let borders = CellBorders::all(BorderStyle::default());

        let mut cells = Vec::with_capacity(row_heights.len());
        for (r, &rh) in row_heights.iter().enumerate() {
            let mut row = Vec::with_capacity(col_widths.len());
            for (c, &cw) in col_widths.iter().enumerate() {
                let text = if r == 0 {
                    format!("Intestazione {}", c + 1)
                } else {
                    format!("R{r}C{}", c + 1)
                };
                let fill = if r == 0 {
                    Some(Color::rgba(226, 232, 240, 255))
                } else {
                    None
                };
                let bold = r == 0;
                row.push(TableCell {
                    content: TextBlockNode {
                        id: NodeId(0),
                        origin: None,
                        extra_origins: Vec::new(),
                        dirty: true,
                        bounds: Rect::new(0.0, 0.0, cw, rh),
                        transform: Affine::IDENTITY,
                        paragraphs: vec![Paragraph {
                            runs: vec![TextRun {
                                text,
                                style: TextStyle {
                                    font_size: 11.0,
                                    bold,
                                    color: Color::BLACK,
                                    ..TextStyle::default()
                                },
                            }],
                            ..Paragraph::default()
                        }],
                        reflow_mode: ReflowMode::AutoWrap,
                    },
                    rowspan: 1,
                    colspan: 1,
                    borders: borders.clone(),
                    fill,
                    padding: CellPadding::default(),
                });
            }
            cells.push(row);
        }

        let node_id = doc.next_node_id();
        let node = SceneNode::Table(TableNode {
            id: node_id,
            origins: Vec::new(),
            dirty: true,
            bounds: Rect::new(x0, y0, x0 + 360.0, y0 + 108.0),
            col_widths,
            row_heights,
            cells,
        });

        if self.execute_command(
            Box::new(AddNodeCommand::new(page_id, node)),
            false,
            Some("Tabella 3×3 inserita"),
        ) {
            self.set_selected_node(Some(node_id));
            self.selected_table_cell = Some((0, 0));
            self.active_tab = RibbonTab::Table;
        }
    }

    fn insert_bezier_node(&mut self) {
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
        let smooth_blob = EditableSubpath {
            points: vec![
                AnchorPoint::smooth(
                    Point::new(160.0, 120.0),
                    Some(Point::new(115.0, 120.0)),
                    Some(Point::new(205.0, 120.0)),
                ),
                AnchorPoint::smooth(
                    Point::new(240.0, 180.0),
                    Some(Point::new(240.0, 145.0)),
                    Some(Point::new(240.0, 215.0)),
                ),
                AnchorPoint::smooth(
                    Point::new(160.0, 240.0),
                    Some(Point::new(205.0, 240.0)),
                    Some(Point::new(115.0, 240.0)),
                ),
                AnchorPoint::smooth(
                    Point::new(80.0, 180.0),
                    Some(Point::new(80.0, 215.0)),
                    Some(Point::new(80.0, 145.0)),
                ),
            ],
            closed: true,
        };
        let node = SceneNode::VectorPath(VectorPathNode {
            id: node_id,
            origin: None,
            dirty: true,
            subpaths: vec![smooth_blob],
            fill: Some(Paint::Solid(Color::rgba(234, 88, 12, 70))),
            stroke: Some(StrokeStyle {
                paint: Paint::Solid(Color::rgb(194, 65, 12)),
                width: 2.0,
                ..StrokeStyle::default()
            }),
            transform: Affine::IDENTITY,
            clip_path: None,
        });

        if self.execute_command(
            Box::new(AddNodeCommand::new(page_id, node)),
            false,
            Some("Curva Bézier inserita"),
        ) {
            self.set_selected_node(Some(node_id));
            self.bezier_edit_mode = true;
            self.selected_bezier_point = Some((0, 0));
            self.active_tab = RibbonTab::Vector;
        }
    }

    fn load_image_resource_from_dialog(
        &mut self,
        frame: &eframe::Frame,
    ) -> Option<(editpdf_model::ImageResourceId, bool)> {
        let path = rfd::FileDialog::new()
            .set_parent(frame)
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

    fn insert_image_dialog(&mut self, frame: &eframe::Frame) {
        let Some(page_index) = self.active_page_index() else {
            return;
        };
        self.ensure_scene_graph_extracted(page_index);

        let Some((image_id, is_png)) = self.load_image_resource_from_dialog(frame) else {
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

    fn replace_selected_image_dialog(&mut self, frame: &eframe::Frame) {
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

        let Some((new_image_id, is_png)) = self.load_image_resource_from_dialog(frame) else {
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
            self.clear_sub_selection();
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
        let Some((text, style, alignment, line_height)) = self
            .document
            .as_ref()
            .and_then(|d| d.page(page_id))
            .and_then(|p| p.node(node_id))
            .and_then(|n| match n {
                SceneNode::TextBlock(tb) => {
                    let first_para = tb.paragraphs.first();
                    let style = first_para
                        .and_then(|p| p.runs.first())
                        .map(|r| r.style.clone())
                        .unwrap_or_default();
                    let alignment = first_para.map_or(TextAlign::Left, |p| p.alignment);
                    let line_height = first_para.map_or(1.2_f32, |p| p.line_height.max(0.8));
                    Some((text_block_plain_text(tb), style, alignment, line_height))
                }
                _ => None,
            })
        else {
            return;
        };

        self.set_selected_node(Some(node_id));
        self.active_tab = RibbonTab::Home;
        self.drag_state = None;
        self.editing_text = Some(TextEditSession {
            page_id,
            node_id,
            table_cell: None,
            buffer: text.clone(),
            original_text: text,
            original_style: style.clone(),
            style,
            original_alignment: alignment,
            alignment,
            original_line_height: line_height,
            line_height,
            request_focus: true,
        });
        self.invalidate_live_overlay();
    }

    fn begin_table_cell_edit(&mut self, page_id: PageId, node_id: NodeId, row: usize, col: usize) {
        let Some((text, style, alignment, line_height)) = self
            .document
            .as_ref()
            .and_then(|d| d.page(page_id))
            .and_then(|p| p.node(node_id))
            .and_then(|n| match n {
                SceneNode::Table(tbl) => tbl.cells.get(row).and_then(|r| r.get(col)).map(|cell| {
                    let first_para = cell.content.paragraphs.first();
                    let style = first_para
                        .and_then(|p| p.runs.first())
                        .map(|r| r.style.clone())
                        .unwrap_or_default();
                    let alignment = first_para.map_or(TextAlign::Left, |p| p.alignment);
                    let line_height = first_para.map_or(1.2_f32, |p| p.line_height.max(0.8));
                    (
                        text_block_plain_text(&cell.content),
                        style,
                        alignment,
                        line_height,
                    )
                }),
                _ => None,
            })
        else {
            return;
        };

        self.set_selected_node(Some(node_id));
        self.selected_table_cell = Some((row, col));
        self.active_tab = RibbonTab::Home;
        self.drag_state = None;
        self.table_divider_drag = None;
        self.editing_text = Some(TextEditSession {
            page_id,
            node_id,
            table_cell: Some((row, col)),
            buffer: text.clone(),
            original_text: text,
            original_style: style.clone(),
            style,
            original_alignment: alignment,
            alignment,
            original_line_height: line_height,
            line_height,
            request_focus: true,
        });
        self.invalidate_live_overlay();
    }

    fn commit_text_edit(&mut self) {
        let Some(session) = self.editing_text.take() else {
            return;
        };
        let style_changed = session.style != session.original_style
            || session.alignment != session.original_alignment
            || (session.line_height - session.original_line_height).abs() > 1e-4;
        if session.buffer == session.original_text && !style_changed {
            return;
        }

        if let Some((row, col)) = session.table_cell {
            let Some(existing) = self
                .document
                .as_ref()
                .and_then(|d| d.page(session.page_id))
                .and_then(|p| p.node(session.node_id))
                .and_then(|n| match n {
                    SceneNode::Table(tbl) => tbl
                        .cells
                        .get(row)
                        .and_then(|r| r.get(col))
                        .map(|c| c.content.paragraphs.clone()),
                    _ => None,
                })
            else {
                return;
            };

            let new_paragraphs = rebuild_paragraphs_with_style(
                &existing,
                &session.buffer,
                &session.style,
                session.alignment,
                session.line_height,
            );
            self.execute_command(
                Box::new(EditTableCellCommand::new(
                    session.page_id,
                    session.node_id,
                    row,
                    col,
                    new_paragraphs,
                )),
                false,
                Some("Cella modificata"),
            );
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

        let new_paragraphs = rebuild_paragraphs_with_style(
            &existing,
            &session.buffer,
            &session.style,
            session.alignment,
            session.line_height,
        );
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

    fn bezier_insert_point(&mut self, page_id: PageId, node_id: NodeId) {
        let Some((sp_idx, insert_idx, new_pt)) = self
            .document
            .as_ref()
            .and_then(|d| d.page(page_id))
            .and_then(|p| p.node(node_id))
            .and_then(|n| match n {
                SceneNode::VectorPath(vp) => {
                    let (sp_idx, pt_idx) = self.selected_bezier_point.unwrap_or((0, 0));
                    let sp = vp.subpaths.get(sp_idx)?;
                    let len = sp.points.len();
                    if len < 2 {
                        return None;
                    }
                    let pt_idx = pt_idx.min(len - 1);
                    let (a_idx, b_idx, insert_idx) = if !sp.closed && pt_idx + 1 >= len {
                        (len - 2, len - 1, len - 1)
                    } else {
                        (pt_idx, (pt_idx + 1) % len, pt_idx + 1)
                    };
                    let a = sp.points[a_idx];
                    let b = sp.points[b_idx];
                    let mid = bezier_segment_midpoint(a, b);
                    let new_pt = if a.handle_out.is_some() || b.handle_in.is_some() {
                        AnchorPoint::smooth(mid, None, None)
                    } else {
                        AnchorPoint::corner(mid)
                    };
                    Some((sp_idx, insert_idx, new_pt))
                }
                _ => None,
            })
        else {
            return;
        };

        if self.execute_command(
            Box::new(InsertBezierPointCommand::new(
                page_id, node_id, sp_idx, insert_idx, new_pt,
            )),
            false,
            Some("Punto Bézier inserito"),
        ) {
            self.selected_bezier_point = Some((sp_idx, insert_idx));
        }
    }

    fn bezier_delete_point(&mut self, page_id: PageId, node_id: NodeId) {
        let Some((sp_idx, pt_idx)) = self.selected_bezier_point else {
            self.status_message = String::from("Seleziona prima un punto Bézier");
            return;
        };

        if self.execute_command(
            Box::new(DeleteBezierPointCommand::new(
                page_id, node_id, sp_idx, pt_idx,
            )),
            false,
            Some("Punto Bézier eliminato"),
        ) {
            let new_len = self
                .document
                .as_ref()
                .and_then(|d| d.page(page_id))
                .and_then(|p| p.node(node_id))
                .and_then(|n| match n {
                    SceneNode::VectorPath(vp) => vp.subpaths.get(sp_idx).map(|s| s.points.len()),
                    _ => None,
                })
                .unwrap_or(0);
            self.selected_bezier_point = if new_len == 0 {
                None
            } else {
                Some((sp_idx, pt_idx.min(new_len - 1)))
            };
        }
    }

    fn bezier_toggle_smooth(&mut self, page_id: PageId, node_id: NodeId) {
        let Some((sp_idx, pt_idx)) = self.selected_bezier_point else {
            self.status_message = String::from("Seleziona prima un punto Bézier");
            return;
        };
        let Some(mut pt) = self
            .document
            .as_ref()
            .and_then(|d| d.page(page_id))
            .and_then(|p| p.node(node_id))
            .and_then(|n| match n {
                SceneNode::VectorPath(vp) => vp.subpaths.get(sp_idx)?.points.get(pt_idx).copied(),
                _ => None,
            })
        else {
            return;
        };

        pt.smooth = !pt.smooth;
        if pt.smooth && pt.handle_in.is_none() && pt.handle_out.is_none() {
            pt.handle_in = Some(Point::new(pt.pos.x - 20.0, pt.pos.y));
            pt.handle_out = Some(Point::new(pt.pos.x + 20.0, pt.pos.y));
        }

        let msg = if pt.smooth {
            "Nodo impostato su Morbido (Smooth)"
        } else {
            "Nodo impostato su Angolo (Corner)"
        };
        self.execute_command(
            Box::new(EditBezierPointCommand::new(
                page_id, node_id, sp_idx, pt_idx, pt,
            )),
            false,
            Some(msg),
        );
    }

    fn cancel_text_edit(&mut self) {
        self.editing_text = None;
        self.status_message = String::from("Modifica testo annullata");
    }

    fn active_text_style_and_target(&self) -> Option<(PageId, NodeId, TextStyle, TextAlign, f32)> {
        if let Some(session) = self.editing_text.as_ref() {
            return Some((
                session.page_id,
                session.node_id,
                session.style.clone(),
                session.alignment,
                session.line_height,
            ));
        }

        let page_index = self.active_page_index()?;
        let page_id = self.document.as_ref()?.pages.get(page_index)?.id;
        let node_id = self.selected_node?;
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
        let line_height = first_para.map_or(1.2_f32, |p| p.line_height.max(0.8));
        Some((page_id, node_id, style, align, line_height))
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

        // Word-like formatting shortcuts (Ctrl+B / Ctrl+I / Ctrl+U) work both during
        // in-place text editing and when a text block is selected.
        let (bold_pressed, italic_pressed, underline_pressed) = ctx.input(|i| {
            let cmd = i.modifiers.ctrl || i.modifiers.command;
            (
                cmd && !i.modifiers.shift && i.key_pressed(egui::Key::B),
                cmd && !i.modifiers.shift && i.key_pressed(egui::Key::I),
                cmd && !i.modifiers.shift && i.key_pressed(egui::Key::U),
            )
        });
        if bold_pressed || italic_pressed || underline_pressed {
            if let Some(session) = self.editing_text.as_mut() {
                if bold_pressed {
                    session.style.bold = !session.style.bold;
                }
                if italic_pressed {
                    session.style.italic = !session.style.italic;
                }
                if underline_pressed {
                    session.style.underline = !session.style.underline;
                }
                return;
            } else if let Some((page_id, node_id, mut style, _align, _lh)) =
                self.active_text_style_and_target()
            {
                if bold_pressed {
                    style.bold = !style.bold;
                }
                if italic_pressed {
                    style.italic = !style.italic;
                }
                if underline_pressed {
                    style.underline = !style.underline;
                }
                self.execute_command(
                    Box::new(StyleTextCommand::new(page_id, node_id, style, None)),
                    false,
                    Some("Stile testo aggiornato"),
                );
                return;
            }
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

        let supersample = self.render_quality.supersample(self.last_pixels_per_point);
        worker.request_render(RenderRequest {
            page_id: page.id,
            page_index,
            zoom_bucket,
            scale: bucket_scale(zoom_bucket) * supersample,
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
            self.clear_sub_selection();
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
        self.clear_sub_selection();
        self.drag_state = None;
        self.text_resize_drag = None;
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

    fn render_recovery_modal(&mut self, ctx: &egui::Context) {
        let Some(info) = self.pending_recovery.clone() else {
            return;
        };

        let mut restore = false;
        let mut discard = false;

        egui::Window::new("Ripristino sessione")
            .collapsible(false)
            .resizable(false)
            .anchor(egui::Align2::CENTER_CENTER, egui::vec2(0.0, 0.0))
            .show(ctx, |ui| {
                ui.set_min_width(360.0);
                ui.colored_label(
                    egui::Color32::from_rgb(217, 119, 6),
                    "È stata trovata una sessione non salvata da un'esecuzione precedente.",
                );
                ui.add_space(6.0);
                if let Some(orig) = &info.original_path {
                    ui.label(format!("Documento originale: {}", display_file_name(orig)));
                } else {
                    ui.label("Documento originale: (senza nome)");
                }
                if info.saved_epoch_secs > 0 {
                    let now_secs = std::time::SystemTime::now()
                        .duration_since(std::time::UNIX_EPOCH)
                        .map(|d| d.as_secs())
                        .unwrap_or(0);
                    let age = now_secs.saturating_sub(info.saved_epoch_secs);
                    let age_label = if age < 60 {
                        format!("Salvato {age}s fa")
                    } else if age < 3600 {
                        format!("Salvato {} min fa", age / 60)
                    } else {
                        format!("Salvato {} ore fa", age / 3600)
                    };
                    ui.weak(age_label);
                }
                ui.label("Vuoi ripristinare lo snapshot automatico oppure eliminarlo?");
                ui.add_space(12.0);
                ui.horizontal(|ui| {
                    if ui.button("Ripristina documento").clicked() {
                        restore = true;
                    }
                    if ui.button("Ignora ed elimina").clicked() {
                        discard = true;
                    }
                });
            });

        if discard {
            self.autosave.clear_recovery();
            self.pending_recovery = None;
            self.status_message = String::from("Snapshot di ripristino eliminato");
        } else if restore {
            match std::fs::read(&info.recovery_pdf_path) {
                Ok(bytes) => {
                    let target_path = info
                        .original_path
                        .clone()
                        .unwrap_or_else(|| info.recovery_pdf_path.clone());
                    self.try_load_pdf(target_path, bytes, None, ctx);
                    if let Some(orig) = info.original_path {
                        self.selected_file = Some(orig);
                    }
                    self.autosave.clear_recovery();
                    self.pending_recovery = None;
                    self.dirty_since_autosave = false;
                    self.last_autosave = Instant::now();
                }
                Err(err) => {
                    tracing::error!(
                        path = %info.recovery_pdf_path.display(),
                        error = %err,
                        "Errore lettura snapshot di ripristino"
                    );
                    self.status_message = format!("Errore ripristino documento: {err}");
                    self.autosave.clear_recovery();
                    self.pending_recovery = None;
                }
            }
        }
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

    fn render_signature_warning_modal(&mut self, ctx: &egui::Context, frame: &eframe::Frame) {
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
                .set_parent(frame)
                .add_filter("PDF", &["pdf"])
                .save_file()
            {
                self.save_pdf(new_path, true, ctx);
            }
        }
    }

    fn render_top_ribbon(&mut self, ui: &mut egui::Ui, frame: &eframe::Frame) {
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
        let mut do_insert_table = false;
        let mut do_insert_bezier = false;
        let mut do_insert_image = false;
        let mut zoom_delta: Option<f32> = None;
        let mut zoom_exact: Option<f32> = None;
        type PendingTextStyleUpdate = (PageId, NodeId, TextStyle, Option<TextAlign>, Option<f32>);
        let mut do_toggle_inspector = false;
        let mut do_fit_width = false;
        let mut do_fit_page = false;
        let mut new_render_quality: Option<RenderQuality> = None;
        let mut pending_style: Option<PendingTextStyleUpdate> = None;
        let mut pending_ribbon_action: Option<InspectorAction> = None;
        let mut do_run_search = false;
        let mut do_nav_match: Option<usize> = None;
        let mut do_replace_one = false;
        let mut do_replace_all = false;

        let text_style_target = self.active_text_style_and_target();
        let active_page_id_and_node: Option<(PageId, NodeId)> =
            self.active_page_index().and_then(|idx| {
                let page_id = self.document.as_ref()?.pages.get(idx)?.id;
                let node_id = self.selected_node?;
                Some((page_id, node_id))
            });
        type SelectedTableInfo = (
            PageId,
            NodeId,
            usize,
            usize,
            Option<(usize, usize)>,
            Option<Color>,
            CellBorders,
        );
        type SelectedVectorInfo = (PageId, NodeId, Option<Paint>, Option<StrokeStyle>, bool);
        let selected_table_info: Option<SelectedTableInfo> =
            active_page_id_and_node.and_then(|(page_id, node_id)| {
                let node = self.document.as_ref()?.page(page_id)?.node(node_id)?;
                let SceneNode::Table(tbl) = node else {
                    return None;
                };
                let cell_coords = self.selected_table_cell.filter(|&(r, c)| {
                    r < tbl.cells.len() && tbl.cells.get(r).is_some_and(|row| c < row.len())
                });
                let (cell_fill, cell_borders) = cell_coords
                    .and_then(|(r, c)| tbl.cells.get(r)?.get(c))
                    .map(|cell| (cell.fill, cell.borders.clone()))
                    .unwrap_or_else(|| (None, CellBorders::all(BorderStyle::default())));
                Some((
                    page_id,
                    node_id,
                    tbl.row_count(),
                    tbl.col_count(),
                    cell_coords,
                    cell_fill,
                    cell_borders,
                ))
            });
        let selected_vector_info: Option<SelectedVectorInfo> =
            active_page_id_and_node.and_then(|(page_id, node_id)| {
                let node = self.document.as_ref()?.page(page_id)?.node(node_id)?;
                let SceneNode::VectorPath(vp) = node else {
                    return None;
                };
                let has_selected_pt = self.selected_bezier_point.is_some();
                Some((
                    page_id,
                    node_id,
                    vp.fill,
                    vp.stroke.clone(),
                    has_selected_pt,
                ))
            });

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
                        if let Some((page_id, node_id, style, align, line_height)) =
                            text_style_target.as_ref()
                        {
                            let mut next_style = style.clone();
                            let mut next_align: Option<TextAlign> = None;
                            let mut next_line_height: Option<f32> = None;
                            let mut style_changed = false;

                            egui::ComboBox::from_id_salt("ribbon_font_family")
                                .selected_text(&next_style.font_family)
                                .width(135.0)
                                .show_ui(ui, |ui| {
                                    if !FONT_FAMILIES
                                        .iter()
                                        .any(|f| f.eq_ignore_ascii_case(&next_style.font_family))
                                        && !next_style.font_family.is_empty()
                                    {
                                        let custom = next_style.font_family.clone();
                                        ui.selectable_value(
                                            &mut next_style.font_family,
                                            custom.clone(),
                                            format!("{custom} (originale)"),
                                        );
                                        ui.separator();
                                    }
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

                            egui::ComboBox::from_id_salt("ribbon_font_size_presets")
                                .selected_text("▾")
                                .width(34.0)
                                .show_ui(ui, |ui| {
                                    for preset in FONT_SIZE_PRESETS {
                                        if ui
                                            .selectable_value(
                                                &mut next_style.font_size,
                                                preset,
                                                format!("{preset:.0} pt"),
                                            )
                                            .clicked()
                                        {
                                            style_changed = true;
                                        }
                                    }
                                });

                            ui.separator();

                            if ui
                                .add(
                                    egui::Button::new(egui::RichText::new("B").strong())
                                        .selected(next_style.bold),
                                )
                                .on_hover_text("Grassetto (Ctrl+B)")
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
                                .on_hover_text("Corsivo (Ctrl+I)")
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
                                .on_hover_text("Sottolineato (Ctrl+U)")
                                .clicked()
                            {
                                next_style.underline = !next_style.underline;
                                style_changed = true;
                            }
                            if ui
                                .add(
                                    egui::Button::new(egui::RichText::new("S").strikethrough())
                                        .selected(next_style.strikethrough),
                                )
                                .on_hover_text("Barrato")
                                .clicked()
                            {
                                next_style.strikethrough = !next_style.strikethrough;
                                style_changed = true;
                            }

                            let mut rgba = egui::Color32::from_rgba_unmultiplied(
                                next_style.color.r,
                                next_style.color.g,
                                next_style.color.b,
                                next_style.color.a,
                            );
                            if ui
                                .color_edit_button_srgba(&mut rgba)
                                .on_hover_text("Colore testo")
                                .changed()
                            {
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

                            ui.separator();

                            let mut cur_lh = *line_height;
                            egui::ComboBox::from_id_salt("ribbon_line_height")
                                .selected_text(format!("↕ {cur_lh:.2}"))
                                .width(64.0)
                                .show_ui(ui, |ui| {
                                    for preset in LINE_HEIGHT_PRESETS {
                                        if ui
                                            .selectable_value(
                                                &mut cur_lh,
                                                preset,
                                                format!("Interlinea {preset:.2}×"),
                                            )
                                            .clicked()
                                        {
                                            next_line_height = Some(preset);
                                            style_changed = true;
                                        }
                                    }
                                });

                            let tracking_resp = ui
                                .add(
                                    egui::DragValue::new(&mut next_style.letter_spacing)
                                        .speed(0.1)
                                        .range(-2.0..=10.0)
                                        .prefix("AV ")
                                        .suffix(" pt"),
                                )
                                .on_hover_text("Spaziatura caratteri");
                            if tracking_resp.changed() {
                                style_changed = true;
                            }

                            if style_changed {
                                pending_style = Some((
                                    *page_id,
                                    *node_id,
                                    next_style,
                                    next_align,
                                    next_line_height,
                                ));
                            }
                        } else {
                            ui.weak("Seleziona o modifica un blocco di testo per formattare");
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
                            .add_enabled(has_file, egui::Button::new("+ Tabella"))
                            .clicked()
                        {
                            do_insert_table = true;
                        }
                        if ui
                            .add_enabled(has_file, egui::Button::new("+ Bézier"))
                            .clicked()
                        {
                            do_insert_bezier = true;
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
                        if let Some((
                            page_id,
                            node_id,
                            row_count,
                            col_count,
                            cell_coords,
                            cell_fill,
                            cell_borders,
                        )) = selected_table_info.as_ref()
                        {
                            let target_row = cell_coords.map_or(*row_count, |(r, _)| r + 1);
                            let delete_row =
                                cell_coords.map_or(row_count.saturating_sub(1), |(r, _)| r);
                            let target_col = cell_coords.map_or(*col_count, |(_, c)| c + 1);
                            let delete_col =
                                cell_coords.map_or(col_count.saturating_sub(1), |(_, c)| c);

                            if ui.button("+ Riga").clicked() {
                                pending_ribbon_action = Some(InspectorAction::TableInsertRow {
                                    page_id: *page_id,
                                    node_id: *node_id,
                                    row_index: target_row.min(*row_count),
                                    height: 36.0,
                                });
                            }
                            if ui
                                .add_enabled(*row_count > 1, egui::Button::new("- Riga"))
                                .clicked()
                            {
                                pending_ribbon_action = Some(InspectorAction::TableDeleteRow {
                                    page_id: *page_id,
                                    node_id: *node_id,
                                    row_index: delete_row.min(row_count.saturating_sub(1)),
                                });
                            }
                            if ui.button("+ Colonna").clicked() {
                                pending_ribbon_action = Some(InspectorAction::TableInsertCol {
                                    page_id: *page_id,
                                    node_id: *node_id,
                                    col_index: target_col.min(*col_count),
                                    width: 120.0,
                                });
                            }
                            if ui
                                .add_enabled(*col_count > 1, egui::Button::new("- Colonna"))
                                .clicked()
                            {
                                pending_ribbon_action = Some(InspectorAction::TableDeleteCol {
                                    page_id: *page_id,
                                    node_id: *node_id,
                                    col_index: delete_col.min(col_count.saturating_sub(1)),
                                });
                            }

                            ui.separator();

                            if let Some((row, col)) = *cell_coords {
                                ui.label(format!("Cella R{}C{}", row + 1, col + 1));
                                if ui.button("Modifica cella").clicked() {
                                    pending_ribbon_action =
                                        Some(InspectorAction::StartEditTableCell(
                                            *page_id, *node_id, row, col,
                                        ));
                                }
                                let mut has_fill = cell_fill.is_some();
                                let mut fill_color =
                                    cell_fill.unwrap_or(Color::rgba(241, 245, 249, 255));
                                let mut border_width = cell_borders
                                    .top
                                    .as_ref()
                                    .or(cell_borders.left.as_ref())
                                    .or(cell_borders.right.as_ref())
                                    .or(cell_borders.bottom.as_ref())
                                    .map_or(0.0, |b| b.width);
                                let border_color =
                                    cell_borders.top.as_ref().map_or(Color::BLACK, |b| b.color);
                                let mut style_changed = false;

                                if ui.checkbox(&mut has_fill, "Sfondo").changed() {
                                    style_changed = true;
                                }
                                if has_fill {
                                    let mut rgba = color_to_egui(fill_color);
                                    if ui.color_edit_button_srgba(&mut rgba).changed() {
                                        fill_color = egui_to_color(rgba);
                                        style_changed = true;
                                    }
                                }
                                ui.label("Bordo");
                                if ui
                                    .add(
                                        egui::DragValue::new(&mut border_width)
                                            .speed(0.2)
                                            .range(0.0..=10.0)
                                            .suffix(" pt"),
                                    )
                                    .changed()
                                {
                                    style_changed = true;
                                }
                                if style_changed {
                                    let new_borders = if border_width <= 0.05 {
                                        CellBorders::default()
                                    } else {
                                        CellBorders::all(BorderStyle {
                                            width: border_width,
                                            color: border_color,
                                        })
                                    };
                                    pending_ribbon_action = Some(InspectorAction::StyleTableCell {
                                        page_id: *page_id,
                                        node_id: *node_id,
                                        row,
                                        col,
                                        fill: has_fill.then_some(fill_color),
                                        borders: new_borders,
                                    });
                                }
                            } else {
                                ui.weak("Clicca una cella per modificarne stile");
                            }
                        } else {
                            ui.weak("Seleziona una tabella sul foglio");
                        }
                    }
                    RibbonTab::Vector => {
                        if let Some((page_id, node_id, fill, stroke, has_pt)) =
                            selected_vector_info.as_ref()
                        {
                            if ui
                                .add(
                                    egui::Button::new("Nodi Bézier")
                                        .selected(self.bezier_edit_mode),
                                )
                                .clicked()
                            {
                                pending_ribbon_action = Some(InspectorAction::ToggleBezierEdit);
                            }
                            if ui
                                .add_enabled(self.bezier_edit_mode, egui::Button::new("+ Punto"))
                                .clicked()
                            {
                                pending_ribbon_action = Some(InspectorAction::BezierInsertPoint {
                                    page_id: *page_id,
                                    node_id: *node_id,
                                });
                            }
                            if ui
                                .add_enabled(
                                    self.bezier_edit_mode && *has_pt,
                                    egui::Button::new("- Punto"),
                                )
                                .clicked()
                            {
                                pending_ribbon_action = Some(InspectorAction::BezierDeletePoint {
                                    page_id: *page_id,
                                    node_id: *node_id,
                                });
                            }
                            if ui
                                .add_enabled(
                                    self.bezier_edit_mode && *has_pt,
                                    egui::Button::new("Morbido"),
                                )
                                .clicked()
                            {
                                pending_ribbon_action = Some(InspectorAction::BezierToggleSmooth {
                                    page_id: *page_id,
                                    node_id: *node_id,
                                });
                            }

                            ui.separator();

                            let mut has_fill = fill.is_some();
                            let mut fill_color = match fill {
                                Some(Paint::Solid(c)) => *c,
                                None => Color::rgba(59, 130, 246, 85),
                            };
                            let mut has_stroke = stroke.is_some();
                            let mut stroke_style = stroke.clone().unwrap_or_default();
                            let Paint::Solid(mut stroke_color) = stroke_style.paint;
                            let mut style_changed = false;

                            if ui.checkbox(&mut has_fill, "Riempimento").changed() {
                                style_changed = true;
                            }
                            if has_fill {
                                let mut rgba = color_to_egui(fill_color);
                                if ui.color_edit_button_srgba(&mut rgba).changed() {
                                    fill_color = egui_to_color(rgba);
                                    style_changed = true;
                                }
                            }
                            ui.separator();
                            if ui.checkbox(&mut has_stroke, "Traccia").changed() {
                                style_changed = true;
                            }
                            if has_stroke {
                                let mut rgba = color_to_egui(stroke_color);
                                if ui.color_edit_button_srgba(&mut rgba).changed() {
                                    stroke_color = egui_to_color(rgba);
                                    stroke_style.paint = Paint::Solid(stroke_color);
                                    style_changed = true;
                                }
                                if ui
                                    .add(
                                        egui::DragValue::new(&mut stroke_style.width)
                                            .speed(0.2)
                                            .range(0.5..=24.0)
                                            .suffix(" pt"),
                                    )
                                    .changed()
                                {
                                    style_changed = true;
                                }
                            }
                            if style_changed {
                                pending_ribbon_action = Some(InspectorAction::StyleVector {
                                    page_id: *page_id,
                                    node_id: *node_id,
                                    fill: has_fill.then_some(Paint::Solid(fill_color)),
                                    stroke: has_stroke.then_some(stroke_style),
                                });
                            }
                        } else {
                            ui.weak("Seleziona una forma o curva Bézier");
                        }
                    }
                    RibbonTab::View => {
                        if ui.button("100%").clicked() {
                            zoom_exact = Some(100.0);
                        }
                        if ui
                            .add_enabled(has_file, egui::Button::new("Adatta larghezza"))
                            .on_hover_text("Adatta lo zoom alla larghezza della pagina")
                            .clicked()
                        {
                            do_fit_width = true;
                        }
                        if ui
                            .add_enabled(has_file, egui::Button::new("Adatta pagina"))
                            .on_hover_text("Mostra l'intera pagina nello schermo")
                            .clicked()
                        {
                            do_fit_page = true;
                        }

                        ui.separator();

                        ui.label("Qualità:");
                        let mut selected_quality = self.render_quality;
                        egui::ComboBox::from_id_salt("ribbon_render_quality")
                            .selected_text(selected_quality.label())
                            .width(110.0)
                            .show_ui(ui, |ui| {
                                for q in RenderQuality::ALL {
                                    if ui
                                        .selectable_value(&mut selected_quality, q, q.label())
                                        .clicked()
                                    {
                                        new_render_quality = Some(q);
                                    }
                                }
                            });

                        ui.separator();

                        if ui
                            .add_enabled(
                                has_file,
                                egui::Button::new("Evidenzia testi")
                                    .selected(self.highlight_text_blocks),
                            )
                            .on_hover_text(
                                "Mostra contorni discreti sui blocchi di testo cliccabili",
                            )
                            .clicked()
                        {
                            self.highlight_text_blocks = !self.highlight_text_blocks;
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
            self.open_pdf_dialog(&ctx, frame);
        }
        if do_save {
            self.save_pdf_dialog(false, &ctx, frame);
        }
        if do_save_as {
            self.save_pdf_dialog(true, &ctx, frame);
        }
        if do_merge {
            self.merge_pdf_dialog(frame);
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
        if do_insert_table {
            self.insert_table_node();
        }
        if do_insert_bezier {
            self.insert_bezier_node();
        }
        if do_insert_image {
            self.insert_image_dialog(frame);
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
        if let Some(quality) = new_render_quality
            && quality != self.render_quality
        {
            self.render_quality = quality;
            self.page_textures.clear();
            self.pending_pages.clear();
            self.request_active_page_render();
            self.status_message = format!("Qualità rendering: {}", quality.label());
        }
        if (do_fit_width || do_fit_page)
            && let Some(page_index) = self.active_page_index()
            && let Some(page) = self.document.as_ref().and_then(|d| d.pages.get(page_index))
        {
            let active_box = page.crop_box.unwrap_or(page.media_box);
            let (raw_w, raw_h) = (
                active_box.width().max(1.0) as f32,
                active_box.height().max(1.0) as f32,
            );
            let (pw, ph) = match page.rotation {
                editpdf_model::Rotation::Deg90 | editpdf_model::Rotation::Deg270 => (raw_h, raw_w),
                _ => (raw_w, raw_h),
            };
            let avail_w = (self.last_canvas_size.x - 48.0).max(120.0);
            let avail_h = (self.last_canvas_size.y - 48.0).max(120.0);
            let target_zoom = if do_fit_width {
                (avail_w / pw) * 100.0
            } else {
                (avail_w / pw).min(avail_h / ph) * 100.0
            };
            self.set_zoom(target_zoom);
        }
        if let Some((page_id, node_id, style, align, line_height)) = pending_style {
            if let Some(session) = self
                .editing_text
                .as_mut()
                .filter(|s| s.page_id == page_id && s.node_id == node_id)
            {
                session.style = style;
                if let Some(a) = align {
                    session.alignment = a;
                }
                if let Some(lh) = line_height {
                    session.line_height = lh;
                }
                self.status_message = String::from(
                    "Formattazione aggiornata (premi Conferma o Ctrl+Invio per applicare)",
                );
            } else {
                self.execute_command(
                    Box::new(
                        StyleTextCommand::new(page_id, node_id, style, align)
                            .with_line_height(line_height),
                    ),
                    false,
                    Some("Stile testo aggiornato"),
                );
            }
        }
        if let Some(act) = pending_ribbon_action {
            self.apply_inspector_action(act, frame);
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
                                                egui::Button::new("✕").small(),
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

    fn render_right_inspector(&mut self, ui: &mut egui::Ui, frame: &eframe::Frame) {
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

                    if let SceneNode::TextBlock(_) = node
                        && let Some(page) = active_page
                    {
                        ui.add_space(6.0);
                        ui.separator();
                        ui.strong("Azioni testo");
                        ui.add_space(4.0);
                        if ui.button("Modifica testo").clicked() {
                            action = Some(InspectorAction::StartEditText(page.id, node.id()));
                        }
                        if let Some(bounds) = node.bounds() {
                            if self.text_width_input_node != Some(node.id()) {
                                self.text_width_input = bounds.width().max(24.0);
                                self.text_width_input_node = Some(node.id());
                            }
                            ui.add_space(4.0);
                            ui.horizontal(|ui| {
                                ui.label("Larghezza");
                                let drag_resp = ui.add(
                                    egui::DragValue::new(&mut self.text_width_input)
                                        .speed(1.0)
                                        .range(24.0..=2000.0)
                                        .suffix(" pt"),
                                );
                                let enter_pressed = drag_resp.lost_focus()
                                    && ui.input(|i| i.key_pressed(egui::Key::Enter));
                                if ui.button("Applica").clicked() || enter_pressed {
                                    action = Some(InspectorAction::ResizeTextBoxWidth {
                                        page_id: page.id,
                                        node_id: node.id(),
                                        new_width: self.text_width_input.max(24.0),
                                    });
                                }
                            });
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

                    if let (SceneNode::Table(tbl), Some(page)) = (node, active_page) {
                        ui.add_space(6.0);
                        ui.separator();
                        ui.strong("Azioni tabella");
                        ui.add_space(4.0);

                        let row_count = tbl.row_count();
                        let col_count = tbl.col_count();
                        let cell_coords = self.selected_table_cell.filter(|&(r, c)| {
                            r < tbl.cells.len() && tbl.cells.get(r).is_some_and(|row| c < row.len())
                        });
                        let target_row = cell_coords.map_or(row_count, |(r, _)| r + 1);
                        let delete_row =
                            cell_coords.map_or(row_count.saturating_sub(1), |(r, _)| r);
                        let target_col = cell_coords.map_or(col_count, |(_, c)| c + 1);
                        let delete_col =
                            cell_coords.map_or(col_count.saturating_sub(1), |(_, c)| c);

                        ui.horizontal(|ui| {
                            if ui.button("+ Riga").clicked() {
                                action = Some(InspectorAction::TableInsertRow {
                                    page_id: page.id,
                                    node_id: node.id(),
                                    row_index: target_row.min(row_count),
                                    height: 36.0,
                                });
                            }
                            if ui
                                .add_enabled(row_count > 1, egui::Button::new("- Riga"))
                                .clicked()
                            {
                                action = Some(InspectorAction::TableDeleteRow {
                                    page_id: page.id,
                                    node_id: node.id(),
                                    row_index: delete_row.min(row_count.saturating_sub(1)),
                                });
                            }
                        });
                        ui.horizontal(|ui| {
                            if ui.button("+ Colonna").clicked() {
                                action = Some(InspectorAction::TableInsertCol {
                                    page_id: page.id,
                                    node_id: node.id(),
                                    col_index: target_col.min(col_count),
                                    width: 120.0,
                                });
                            }
                            if ui
                                .add_enabled(col_count > 1, egui::Button::new("- Colonna"))
                                .clicked()
                            {
                                action = Some(InspectorAction::TableDeleteCol {
                                    page_id: page.id,
                                    node_id: node.id(),
                                    col_index: delete_col.min(col_count.saturating_sub(1)),
                                });
                            }
                        });

                        if let Some((row, col)) = cell_coords
                            && let Some(cell) = tbl.cells.get(row).and_then(|r| r.get(col))
                        {
                            ui.add_space(4.0);
                            ui.label(format!("Cella selezionata: R{}C{}", row + 1, col + 1));
                            if ui.button("Modifica cella").clicked() {
                                action = Some(InspectorAction::StartEditTableCell(
                                    page.id,
                                    node.id(),
                                    row,
                                    col,
                                ));
                            }
                            let mut has_fill = cell.fill.is_some();
                            let mut fill_color =
                                cell.fill.unwrap_or(Color::rgba(241, 245, 249, 255));
                            let mut border_width = cell
                                .borders
                                .top
                                .as_ref()
                                .or(cell.borders.left.as_ref())
                                .or(cell.borders.right.as_ref())
                                .or(cell.borders.bottom.as_ref())
                                .map_or(0.0, |b| b.width);
                            let border_color =
                                cell.borders.top.as_ref().map_or(Color::BLACK, |b| b.color);
                            let mut style_changed = false;

                            ui.horizontal(|ui| {
                                if ui.checkbox(&mut has_fill, "Sfondo").changed() {
                                    style_changed = true;
                                }
                                if has_fill {
                                    let mut rgba = color_to_egui(fill_color);
                                    if ui.color_edit_button_srgba(&mut rgba).changed() {
                                        fill_color = egui_to_color(rgba);
                                        style_changed = true;
                                    }
                                }
                            });
                            ui.horizontal(|ui| {
                                ui.label("Spessore bordo");
                                if ui
                                    .add(
                                        egui::DragValue::new(&mut border_width)
                                            .speed(0.2)
                                            .range(0.0..=10.0)
                                            .suffix(" pt"),
                                    )
                                    .changed()
                                {
                                    style_changed = true;
                                }
                            });
                            if style_changed {
                                let new_borders = if border_width <= 0.05 {
                                    CellBorders::default()
                                } else {
                                    CellBorders::all(BorderStyle {
                                        width: border_width,
                                        color: border_color,
                                    })
                                };
                                action = Some(InspectorAction::StyleTableCell {
                                    page_id: page.id,
                                    node_id: node.id(),
                                    row,
                                    col,
                                    fill: has_fill.then_some(fill_color),
                                    borders: new_borders,
                                });
                            }
                        }
                    }

                    if let (SceneNode::VectorPath(vp), Some(page)) = (node, active_page) {
                        ui.add_space(6.0);
                        ui.separator();
                        ui.strong("Vettore & Bézier");
                        ui.add_space(4.0);

                        if ui
                            .add(
                                egui::Button::new("Modifica Nodi Bézier")
                                    .selected(self.bezier_edit_mode),
                            )
                            .clicked()
                        {
                            action = Some(InspectorAction::ToggleBezierEdit);
                        }

                        if self.bezier_edit_mode {
                            let has_pt = self.selected_bezier_point.is_some();
                            ui.horizontal(|ui| {
                                if ui.button("+ Punto").clicked() {
                                    action = Some(InspectorAction::BezierInsertPoint {
                                        page_id: page.id,
                                        node_id: node.id(),
                                    });
                                }
                                if ui
                                    .add_enabled(has_pt, egui::Button::new("- Punto"))
                                    .clicked()
                                {
                                    action = Some(InspectorAction::BezierDeletePoint {
                                        page_id: page.id,
                                        node_id: node.id(),
                                    });
                                }
                            });
                            if ui
                                .add_enabled(has_pt, egui::Button::new("Morbido / Angolo"))
                                .clicked()
                            {
                                action = Some(InspectorAction::BezierToggleSmooth {
                                    page_id: page.id,
                                    node_id: node.id(),
                                });
                            }
                        }

                        let mut has_fill = vp.fill.is_some();
                        let mut fill_color = match vp.fill {
                            Some(Paint::Solid(c)) => c,
                            None => Color::rgba(59, 130, 246, 85),
                        };
                        let mut has_stroke = vp.stroke.is_some();
                        let mut stroke_style = vp.stroke.clone().unwrap_or_default();
                        let Paint::Solid(mut stroke_color) = stroke_style.paint;
                        let mut style_changed = false;

                        ui.horizontal(|ui| {
                            if ui.checkbox(&mut has_fill, "Riempimento").changed() {
                                style_changed = true;
                            }
                            if has_fill {
                                let mut rgba = color_to_egui(fill_color);
                                if ui.color_edit_button_srgba(&mut rgba).changed() {
                                    fill_color = egui_to_color(rgba);
                                    style_changed = true;
                                }
                            }
                        });
                        ui.horizontal(|ui| {
                            if ui.checkbox(&mut has_stroke, "Traccia").changed() {
                                style_changed = true;
                            }
                            if has_stroke {
                                let mut rgba = color_to_egui(stroke_color);
                                if ui.color_edit_button_srgba(&mut rgba).changed() {
                                    stroke_color = egui_to_color(rgba);
                                    stroke_style.paint = Paint::Solid(stroke_color);
                                    style_changed = true;
                                }
                                if ui
                                    .add(
                                        egui::DragValue::new(&mut stroke_style.width)
                                            .speed(0.2)
                                            .range(0.5..=24.0)
                                            .suffix(" pt"),
                                    )
                                    .changed()
                                {
                                    style_changed = true;
                                }
                            }
                        });
                        if style_changed {
                            action = Some(InspectorAction::StyleVector {
                                page_id: page.id,
                                node_id: node.id(),
                                fill: has_fill.then_some(Paint::Solid(fill_color)),
                                stroke: has_stroke.then_some(stroke_style),
                            });
                        }
                    }

                    if let Some(page) = active_page
                        && let Some(z_idx) = page.node_index(node.id())
                    {
                        let len = page.nodes.len();
                        ui.add_space(6.0);
                        ui.separator();
                        ui.horizontal(|ui| {
                            ui.strong("Ordine Z:");
                            ui.monospace(format!("{}/{}", z_idx + 1, len));
                            if ui
                                .add_enabled(z_idx + 1 < len, egui::Button::new("↑").small())
                                .on_hover_text("Porta avanti")
                                .clicked()
                            {
                                action = Some(InspectorAction::ReorderNode {
                                    page_id: page.id,
                                    node_id: node.id(),
                                    new_index: z_idx + 1,
                                });
                            }
                            if ui
                                .add_enabled(z_idx > 0, egui::Button::new("↓").small())
                                .on_hover_text("Porta indietro")
                                .clicked()
                            {
                                action = Some(InspectorAction::ReorderNode {
                                    page_id: page.id,
                                    node_id: node.id(),
                                    new_index: z_idx - 1,
                                });
                            }
                            if ui
                                .add_enabled(z_idx + 1 < len, egui::Button::new("⤒").small())
                                .on_hover_text("In primo piano")
                                .clicked()
                            {
                                action = Some(InspectorAction::ReorderNode {
                                    page_id: page.id,
                                    node_id: node.id(),
                                    new_index: len - 1,
                                });
                            }
                            if ui
                                .add_enabled(z_idx > 0, egui::Button::new("⤓").small())
                                .on_hover_text("In secondo piano")
                                .clicked()
                            {
                                action = Some(InspectorAction::ReorderNode {
                                    page_id: page.id,
                                    node_id: node.id(),
                                    new_index: 0,
                                });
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
            self.apply_inspector_action(act, frame);
        }
    }

    fn apply_inspector_action(&mut self, act: InspectorAction, frame: &eframe::Frame) {
        match act {
            InspectorAction::SelectNode(node_id) => {
                self.set_selected_node(Some(node_id));
            }
            InspectorAction::StartEditText(page_id, node_id) => {
                self.begin_text_edit(page_id, node_id);
            }
            InspectorAction::ResizeTextBoxWidth {
                page_id,
                node_id,
                new_width,
            } => {
                let new_bounds = self
                    .document
                    .as_ref()
                    .and_then(|d| d.page(page_id))
                    .and_then(|p| p.node(node_id))
                    .and_then(|n| match n {
                        SceneNode::TextBlock(tb) => {
                            let cur = n.bounds()?;
                            let w = new_width.max(24.0);
                            let h = estimate_wrapped_text_height(tb, w).max(cur.height());
                            Some(Rect::new(cur.x0, cur.y0, cur.x0 + w, cur.y0 + h))
                        }
                        _ => None,
                    });
                if let Some(bounds) = new_bounds {
                    self.text_width_input = bounds.width();
                    self.text_width_input_node = Some(node_id);
                    self.execute_command(
                        Box::new(ResizeTextBlockCommand::new(page_id, node_id, bounds)),
                        false,
                        Some("Larghezza casella di testo aggiornata"),
                    );
                }
            }
            InspectorAction::StartEditTableCell(page_id, node_id, row, col) => {
                self.begin_table_cell_edit(page_id, node_id, row, col);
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
                self.replace_selected_image_dialog(frame);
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
            InspectorAction::ReorderNode {
                page_id,
                node_id,
                new_index,
            } => {
                self.execute_command(
                    Box::new(ReorderNodeZOrderCommand::new(page_id, node_id, new_index)),
                    false,
                    Some("Ordine Z aggiornato"),
                );
            }
            InspectorAction::TableInsertRow {
                page_id,
                node_id,
                row_index,
                height,
            } => {
                self.execute_command(
                    Box::new(InsertTableRowCommand::new(
                        page_id, node_id, row_index, height,
                    )),
                    false,
                    Some("Riga inserita"),
                );
            }
            InspectorAction::TableDeleteRow {
                page_id,
                node_id,
                row_index,
            } => {
                self.execute_command(
                    Box::new(DeleteTableRowCommand::new(page_id, node_id, row_index)),
                    false,
                    Some("Riga eliminata"),
                );
            }
            InspectorAction::TableInsertCol {
                page_id,
                node_id,
                col_index,
                width,
            } => {
                self.execute_command(
                    Box::new(InsertTableColumnCommand::new(
                        page_id, node_id, col_index, width,
                    )),
                    false,
                    Some("Colonna inserita"),
                );
            }
            InspectorAction::TableDeleteCol {
                page_id,
                node_id,
                col_index,
            } => {
                self.execute_command(
                    Box::new(DeleteTableColumnCommand::new(page_id, node_id, col_index)),
                    false,
                    Some("Colonna eliminata"),
                );
            }
            InspectorAction::StyleTableCell {
                page_id,
                node_id,
                row,
                col,
                fill,
                borders,
            } => {
                self.execute_command(
                    Box::new(StyleTableCellCommand::new(
                        page_id, node_id, row, col, fill, borders,
                    )),
                    false,
                    Some("Stile cella aggiornato"),
                );
            }
            InspectorAction::ToggleBezierEdit => {
                self.bezier_edit_mode = !self.bezier_edit_mode;
                self.bezier_drag_state = None;
                if self.bezier_edit_mode && self.selected_bezier_point.is_none() {
                    self.selected_bezier_point = Some((0, 0));
                }
                self.status_message = if self.bezier_edit_mode {
                    String::from("Modalità modifica nodi Bézier attiva")
                } else {
                    String::from("Modalità modifica nodi Bézier disattivata")
                };
            }
            InspectorAction::BezierInsertPoint { page_id, node_id } => {
                self.bezier_insert_point(page_id, node_id);
            }
            InspectorAction::BezierDeletePoint { page_id, node_id } => {
                self.bezier_delete_point(page_id, node_id);
            }
            InspectorAction::BezierToggleSmooth { page_id, node_id } => {
                self.bezier_toggle_smooth(page_id, node_id);
            }
            InspectorAction::StyleVector {
                page_id,
                node_id,
                fill,
                stroke,
            } => {
                self.execute_command(
                    Box::new(StyleVectorCommand::new(page_id, node_id, fill, stroke)),
                    false,
                    Some("Stile vettore aggiornato"),
                );
            }
        }
    }

    fn render_central_canvas(&mut self, ui: &mut egui::Ui, frame: &eframe::Frame) {
        let ctx = ui.ctx().clone();
        let mut pending_extract_page: Option<usize> = None;
        let mut new_selected_node: Option<Option<NodeId>> = None;
        let mut new_selected_table_cell: Option<Option<(usize, usize)>> = None;
        let mut new_selected_bezier_point: Option<Option<(usize, usize)>> = None;
        let mut pending_toggle_bezier = false;
        let mut pending_move: Option<(PageId, NodeId, f64, f64)> = None;
        let mut pending_text_resize: Option<(PageId, NodeId, Rect)> = None;
        let mut pending_col_resize: Option<(PageId, NodeId, usize, f64)> = None;
        let mut pending_row_resize: Option<(PageId, NodeId, usize, f64)> = None;
        let mut pending_bezier_edit: Option<(PageId, NodeId, usize, usize, AnchorPoint)> = None;
        let mut pending_start_edit: Option<(PageId, NodeId)> = None;
        let mut pending_start_table_edit: Option<(PageId, NodeId, usize, usize)> = None;
        let mut pending_editor_area: Option<(egui::Rect, f32)> = None;
        let mut pending_editor_canvas_rect: Option<egui::Rect> = None;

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
                                self.open_pdf_dialog(&ctx, frame);
                            }
                        });
                        ui.add_space(12.0);
                    });
                });
                return;
            }

            // Handle Ctrl + Scroll zoom when hovering over the central canvas.
            if ui.rect_contains_pointer(ui.max_rect()) {
                let zoom_action = ctx.input_mut(|i| {
                    let ctrl = i.modifiers.ctrl || i.modifiers.command;
                    let zoom_factor = i.zoom_delta();
                    if (zoom_factor - 1.0).abs() > f32::EPSILON {
                        i.smooth_scroll_delta = egui::Vec2::ZERO;
                        Some((true, zoom_factor))
                    } else if ctrl && i.smooth_scroll_delta.y.abs() > 0.0 {
                        let dy = i.smooth_scroll_delta.y;
                        i.smooth_scroll_delta = egui::Vec2::ZERO;
                        Some((false, dy * 0.25))
                    } else {
                        None
                    }
                });
                if let Some((is_factor, val)) = zoom_action {
                    if is_factor {
                        self.set_zoom(self.zoom_percent * val);
                    } else {
                        self.adjust_zoom(val);
                    }
                }
            }

            let Some(page_index) = self.active_page_index() else {
                ui.centered_and_justified(|ui| {
                    ui.weak("Documento vuoto (0 pagine).");
                });
                return;
            };

            self.last_pixels_per_point = ctx.pixels_per_point();
            self.request_active_page_render();
            self.ensure_scene_graph_extracted(page_index);

            let target_bucket = quantized_zoom_bucket(self.zoom_percent);
            let scale = self.zoom_percent / 100.0;

            let Some((page_id, media_box, page_rotation)) = self
                .document
                .as_ref()
                .and_then(|d| d.pages.get(page_index))
                .map(|p| {
                    let active = p.crop_box.unwrap_or(p.media_box);
                    (
                        p.id,
                        Rect::new(0.0, 0.0, active.width(), active.height()),
                        p.rotation,
                    )
                })
            else {
                return;
            };
            let active_tile_key = TileKey {
                page_id,
                zoom_bucket: target_bucket,
                tile_x: 0,
                tile_y: 0,
            };
            let show_live_overlay = self.drag_state.is_some()
                || self.text_resize_drag.is_some()
                || self.bezier_drag_state.is_some()
                || self.table_divider_drag.is_some()
                || self.pending_pages.contains(&active_tile_key);
            if show_live_overlay {
                self.update_live_overlay_if_needed(&ctx);
            }

            let Some(page) = self.document.as_ref().and_then(|d| d.pages.get(page_index)) else {
                return;
            };
            let page_is_pristine = page.state == PageState::Pristine;
            let (raw_w, raw_h) = (
                media_box.width().max(1.0) as f32,
                media_box.height().max(1.0) as f32,
            );
            let (page_w, page_h) = match page_rotation {
                editpdf_model::Rotation::Deg90 | editpdf_model::Rotation::Deg270 => (raw_h, raw_w),
                _ => (raw_w, raw_h),
            };
            let display_size = egui::vec2(page_w * scale, page_h * scale);

            let texture_id = self
                .find_best_page_texture(page_id, target_bucket)
                .map(egui::TextureHandle::id);
            let live_overlay_tex_id = show_live_overlay
                .then(|| {
                    self.live_overlay_texture
                        .as_ref()
                        .map(egui::TextureHandle::id)
                })
                .flatten();

            let viewport_size = ui.available_size();
            self.last_canvas_size = viewport_size;
            let canvas_rect = ui.available_rect_before_wrap();
            let pad_x = ((viewport_size.x - display_size.x) * 0.5).max(24.0);
            let pad_y = ((viewport_size.y - display_size.y) * 0.5).max(24.0);

            egui::ScrollArea::both()
                .auto_shrink([false, false])
                .show(ui, |ui| {
                    ui.spacing_mut().item_spacing = egui::Vec2::ZERO;
                    ui.set_min_size(egui::vec2(
                        display_size.x + 2.0 * pad_x,
                        display_size.y + 2.0 * pad_y,
                    ));
                    ui.add_space(pad_y);
                    ui.horizontal(|ui| {
                        ui.add_space(pad_x);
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

                        // Layer 2: Live overlay while hayro raster tile is still rendering.
                        if texture_id.is_none()
                            && let Some(overlay_id) = live_overlay_tex_id
                        {
                            painter.image(
                                overlay_id,
                                page_rect,
                                egui::Rect::from_min_max(
                                    egui::pos2(0.0, 0.0),
                                    egui::pos2(1.0, 1.0),
                                ),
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

                        // Optional subtle outline on all editable text blocks when "Evidenzia testi" is active.
                        if self.highlight_text_blocks && !self.inspector_mode {
                            for node in &page.nodes {
                                if let SceneNode::TextBlock(tb) = node
                                    && is_text_block_visible(tb)
                                    && self.selected_node != Some(tb.id)
                                    && let Some(bounds) = node.bounds()
                                {
                                    let r = page_rect_to_screen(bounds, media_box, page_rect);
                                    painter.rect_stroke(
                                        r,
                                        1.0,
                                        egui::Stroke::new(
                                            1.0,
                                            egui::Color32::from_rgba_unmultiplied(37, 99, 235, 80),
                                        ),
                                        egui::StrokeKind::Inside,
                                    );
                                }
                            }
                        }

                        // Selected TextBlockNode horizontal width resize handles (left & right edges).
                        if self.editing_text.is_none()
                            && let Some(selected_id) = self.selected_node
                            && let Some(node @ SceneNode::TextBlock(_)) = page.node(selected_id)
                            && let Some(bounds) = node.bounds()
                        {
                            let sr = page_rect_to_screen(bounds, media_box, page_rect);
                            let handle_h = sr.height().clamp(10.0, 18.0);
                            let handle_size = egui::vec2(6.0, handle_h);
                            let handle_stroke =
                                egui::Stroke::new(1.5, egui::Color32::from_rgb(37, 99, 235));
                            for hx in [sr.left(), sr.right()] {
                                let hr = egui::Rect::from_center_size(
                                    egui::pos2(hx, sr.center().y),
                                    handle_size,
                                );
                                painter.rect_filled(hr, 2.0, egui::Color32::WHITE);
                                painter.rect_stroke(
                                    hr,
                                    2.0,
                                    handle_stroke,
                                    egui::StrokeKind::Inside,
                                );
                            }
                            if let Some(hover_pos) = response.hover_pos()
                                && hit_test_text_box_resize_handle(
                                    bounds, hover_pos, media_box, page_rect,
                                )
                                .is_some()
                            {
                                ctx.set_cursor_icon(egui::CursorIcon::ResizeHorizontal);
                            }
                        }

                        // Hover outline & cursor icon affordance over editable nodes (geometry-aware).
                        if self.editing_text.is_none()
                            && !self.inspector_mode
                            && let Some(hover_pos) = response.hover_pos()
                            && page_rect.contains(hover_pos)
                            && !(self.selected_node.is_some_and(|sid| {
                                page.node(sid)
                                    .filter(|n| matches!(n, SceneNode::TextBlock(_)))
                                    .and_then(SceneNode::bounds)
                                    .is_some_and(|b| {
                                        hit_test_text_box_resize_handle(
                                            b, hover_pos, media_box, page_rect,
                                        )
                                        .is_some()
                                    })
                            }))
                            && let Some(hovered_id) = hit_test_page(
                                page,
                                screen_point_to_page(hover_pos, media_box, page_rect),
                            )
                            && let Some(hovered_node) = page.node(hovered_id)
                        {
                            if let Some(bounds) = hovered_node.bounds()
                                && self.selected_node != Some(hovered_node.id())
                            {
                                let hover_rect = page_rect_to_screen(bounds, media_box, page_rect);
                                painter.rect_stroke(
                                    hover_rect,
                                    0.0,
                                    egui::Stroke::new(
                                        1.2,
                                        egui::Color32::from_rgba_unmultiplied(37, 99, 235, 110),
                                    ),
                                    egui::StrokeKind::Inside,
                                );
                            }
                            let cursor = match hovered_node {
                                SceneNode::TextBlock(_) => egui::CursorIcon::Text,
                                _ => egui::CursorIcon::PointingHand,
                            };
                            ctx.set_cursor_icon(cursor);
                        }

                        // Selected TableNode interactive grid dividers & cell highlight.
                        if let Some(selected_id) = self.selected_node
                            && let Some(SceneNode::Table(tbl)) = page.node(selected_id)
                        {
                            let col_xs = table_col_x_offsets(tbl);
                            let row_ys = table_row_y_offsets(tbl);
                            let table_screen_rect =
                                page_rect_to_screen(tbl.bounds, media_box, page_rect);

                            if let Some((r, c)) = self.selected_table_cell
                                && r < tbl.row_count()
                                && c < tbl.col_count()
                            {
                                let cell_rect =
                                    Rect::new(col_xs[c], row_ys[r], col_xs[c + 1], row_ys[r + 1]);
                                let cell_screen =
                                    page_rect_to_screen(cell_rect, media_box, page_rect);
                                painter.rect_filled(
                                    cell_screen,
                                    0.0,
                                    egui::Color32::from_rgba_unmultiplied(147, 51, 234, 38),
                                );
                                painter.rect_stroke(
                                    cell_screen,
                                    0.0,
                                    egui::Stroke::new(2.0, egui::Color32::from_rgb(147, 51, 234)),
                                    egui::StrokeKind::Inside,
                                );
                            }

                            // Subtle divider lines and resize handles.
                            let div_color =
                                egui::Color32::from_rgba_unmultiplied(147, 51, 234, 150);
                            for &x_pt in col_xs.iter().skip(1) {
                                let sx = page_point_to_screen(
                                    Point::new(x_pt, tbl.bounds.y0),
                                    media_box,
                                    page_rect,
                                )
                                .x;
                                painter.line_segment(
                                    [
                                        egui::pos2(sx, table_screen_rect.top()),
                                        egui::pos2(sx, table_screen_rect.bottom()),
                                    ],
                                    egui::Stroke::new(1.2, div_color),
                                );
                                let handle_center = egui::pos2(sx, table_screen_rect.center().y);
                                painter.rect_filled(
                                    egui::Rect::from_center_size(
                                        handle_center,
                                        egui::vec2(5.0, 14.0),
                                    ),
                                    1.5,
                                    egui::Color32::from_rgb(147, 51, 234),
                                );
                            }
                            for &y_pt in row_ys.iter().skip(1) {
                                let sy = page_point_to_screen(
                                    Point::new(tbl.bounds.x0, y_pt),
                                    media_box,
                                    page_rect,
                                )
                                .y;
                                painter.line_segment(
                                    [
                                        egui::pos2(table_screen_rect.left(), sy),
                                        egui::pos2(table_screen_rect.right(), sy),
                                    ],
                                    egui::Stroke::new(1.2, div_color),
                                );
                                let handle_center = egui::pos2(table_screen_rect.center().x, sy);
                                painter.rect_filled(
                                    egui::Rect::from_center_size(
                                        handle_center,
                                        egui::vec2(14.0, 5.0),
                                    ),
                                    1.5,
                                    egui::Color32::from_rgb(147, 51, 234),
                                );
                            }
                        }

                        // Selected VectorPathNode Bézier control handles & tangent lines.
                        if self.bezier_edit_mode
                            && let Some(selected_id) = self.selected_node
                            && let Some(SceneNode::VectorPath(vp)) = page.node(selected_id)
                        {
                            let active_drag = self.bezier_drag_state.filter(|d| d.node_id == vp.id);
                            let line_stroke =
                                egui::Stroke::new(1.1, egui::Color32::from_rgb(100, 116, 139));
                            let anchor_color = egui::Color32::from_rgb(234, 88, 12);
                            let selected_anchor_color = egui::Color32::from_rgb(37, 99, 235);

                            for (sp_idx, sp) in vp.subpaths.iter().enumerate() {
                                for (pt_idx, pt) in sp.points.iter().enumerate() {
                                    let effective = active_drag
                                        .filter(|d| {
                                            d.subpath_index == sp_idx && d.point_index == pt_idx
                                        })
                                        .map_or(*pt, |drag| {
                                            let delta = compute_local_delta(
                                                drag.start_pointer,
                                                drag.current_pointer,
                                                media_box,
                                                page_rect,
                                                drag.node_transform,
                                            );
                                            compute_dragged_bezier_point(
                                                drag.origin_point,
                                                drag.kind,
                                                delta,
                                            )
                                        });

                                    let anchor_screen = page_point_to_screen(
                                        vp.transform * effective.pos,
                                        media_box,
                                        page_rect,
                                    );

                                    for h_local in [effective.handle_in, effective.handle_out]
                                        .into_iter()
                                        .flatten()
                                    {
                                        let h_screen = page_point_to_screen(
                                            vp.transform * h_local,
                                            media_box,
                                            page_rect,
                                        );
                                        painter
                                            .line_segment([anchor_screen, h_screen], line_stroke);
                                        painter.circle_filled(h_screen, 3.8, egui::Color32::WHITE);
                                        painter.circle_stroke(
                                            h_screen,
                                            3.8,
                                            egui::Stroke::new(1.4, anchor_color),
                                        );
                                    }

                                    let is_pt_selected =
                                        self.selected_bezier_point == Some((sp_idx, pt_idx));
                                    let fill = if is_pt_selected {
                                        selected_anchor_color
                                    } else {
                                        anchor_color
                                    };
                                    if effective.smooth {
                                        painter.circle_filled(anchor_screen, 5.2, fill);
                                        painter.circle_stroke(
                                            anchor_screen,
                                            5.2,
                                            egui::Stroke::new(1.2, egui::Color32::WHITE),
                                        );
                                    } else {
                                        let r = egui::Rect::from_center_size(
                                            anchor_screen,
                                            egui::vec2(9.0, 9.0),
                                        );
                                        painter.rect_filled(r, 0.0, fill);
                                        painter.rect_stroke(
                                            r,
                                            0.0,
                                            egui::Stroke::new(1.2, egui::Color32::WHITE),
                                            egui::StrokeKind::Outside,
                                        );
                                    }
                                }
                            }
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
                        {
                            if let Some((row, col)) = session.table_cell
                                && let Some(SceneNode::Table(tbl)) = page.node(session.node_id)
                                && row < tbl.row_count()
                                && col < tbl.col_count()
                            {
                                let col_xs = table_col_x_offsets(tbl);
                                let row_ys = table_row_y_offsets(tbl);
                                let cell_rect = Rect::new(
                                    col_xs[col],
                                    row_ys[row],
                                    col_xs[col + 1],
                                    row_ys[row + 1],
                                );
                                let screen_rect =
                                    page_rect_to_screen(cell_rect, media_box, page_rect);
                                let font_size = tbl
                                    .cells
                                    .get(row)
                                    .and_then(|r| r.get(col))
                                    .and_then(|c| c.content.paragraphs.first())
                                    .and_then(|p| p.runs.first())
                                    .map_or(11.0_f32, |r| r.style.font_size);
                                pending_editor_area = Some((screen_rect, font_size));
                            } else if let Some(node @ SceneNode::TextBlock(tb)) =
                                page.node(session.node_id)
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
                        }

                        // Double-click to edit text, table cell, or toggle Bézier edit mode.
                        if response.double_clicked()
                            && let Some(pointer_pos) = response.interact_pointer_pos()
                        {
                            if page_is_pristine {
                                pending_extract_page = Some(page_index);
                            }
                            let page_pt = screen_point_to_page(pointer_pos, media_box, page_rect);
                            let hit_node =
                                hit_test_page(page, page_pt).and_then(|id| page.node(id));
                            match hit_node {
                                Some(SceneNode::TextBlock(tb)) => {
                                    pending_start_edit = Some((page_id, tb.id));
                                }
                                Some(SceneNode::Table(tbl)) => {
                                    if let Some((r, c)) =
                                        hit_test_table_cell(tbl, pointer_pos, media_box, page_rect)
                                    {
                                        pending_start_table_edit = Some((page_id, tbl.id, r, c));
                                    }
                                }
                                Some(SceneNode::VectorPath(vp)) => {
                                    new_selected_node = Some(Some(vp.id));
                                    pending_toggle_bezier = true;
                                }
                                _ => {}
                            }
                        }

                        // Click to select (node, table cell, or Bézier anchor point).
                        if self.editing_text.is_none()
                            && response.clicked()
                            && let Some(pointer_pos) = response.interact_pointer_pos()
                        {
                            if page_is_pristine {
                                pending_extract_page = Some(page_index);
                            }

                            let mut handled = false;
                            if self.bezier_edit_mode
                                && let Some(selected_id) = self.selected_node
                                && let Some(SceneNode::VectorPath(vp)) = page.node(selected_id)
                                && let Some((sp_idx, pt_idx, _kind)) =
                                    hit_test_bezier_handle(vp, pointer_pos, media_box, page_rect)
                            {
                                new_selected_bezier_point = Some(Some((sp_idx, pt_idx)));
                                handled = true;
                            }

                            if !handled {
                                let page_pt =
                                    screen_point_to_page(pointer_pos, media_box, page_rect);
                                let hit = hit_test_page(page, page_pt).and_then(|id| page.node(id));
                                if let Some(node) = hit {
                                    new_selected_node = Some(Some(node.id()));
                                    if let SceneNode::Table(tbl) = node {
                                        new_selected_table_cell = Some(hit_test_table_cell(
                                            tbl,
                                            pointer_pos,
                                            media_box,
                                            page_rect,
                                        ));
                                    }
                                } else {
                                    new_selected_node = Some(None);
                                }
                            }
                        }

                        // Drag-started: prioritize Bézier handle -> text width handle -> table divider -> move node.
                        if self.editing_text.is_none()
                            && response.drag_started()
                            && let Some(start_pos) = ctx
                                .input(|i| i.pointer.press_origin())
                                .or_else(|| response.interact_pointer_pos())
                        {
                            if page_is_pristine {
                                pending_extract_page = Some(page_index);
                            }

                            let mut started_sub_drag = false;

                            if self.bezier_edit_mode
                                && let Some(selected_id) = self.selected_node
                                && let Some(SceneNode::VectorPath(vp)) = page.node(selected_id)
                                && let Some((sp_idx, pt_idx, kind)) =
                                    hit_test_bezier_handle(vp, start_pos, media_box, page_rect)
                                && let Some(origin_point) = vp
                                    .subpaths
                                    .get(sp_idx)
                                    .and_then(|s| s.points.get(pt_idx))
                                    .copied()
                            {
                                self.bezier_drag_state = Some(BezierDragState {
                                    page_id,
                                    node_id: vp.id,
                                    subpath_index: sp_idx,
                                    point_index: pt_idx,
                                    kind,
                                    start_pointer: start_pos,
                                    current_pointer: start_pos,
                                    origin_point,
                                    node_transform: vp.transform,
                                });
                                new_selected_bezier_point = Some(Some((sp_idx, pt_idx)));
                                started_sub_drag = true;
                            }

                            if !started_sub_drag
                                && let Some(selected_id) = self.selected_node
                                && let Some(node @ SceneNode::TextBlock(_)) = page.node(selected_id)
                                && let Some(origin_bounds) = node.bounds()
                                && let Some(edge) = hit_test_text_box_resize_handle(
                                    origin_bounds,
                                    start_pos,
                                    media_box,
                                    page_rect,
                                )
                            {
                                self.text_resize_drag = Some(TextBoxResizeDrag {
                                    page_id,
                                    node_id: selected_id,
                                    edge,
                                    start_pointer_x: start_pos.x,
                                    current_pointer_x: start_pos.x,
                                    origin_bounds,
                                });
                                started_sub_drag = true;
                            }

                            if !started_sub_drag
                                && let Some(selected_id) = self.selected_node
                                && let Some(SceneNode::Table(tbl)) = page.node(selected_id)
                                && let Some(div_drag) = hit_test_table_divider(
                                    page_id, tbl, start_pos, media_box, page_rect,
                                )
                            {
                                self.table_divider_drag = Some(div_drag);
                                started_sub_drag = true;
                            }

                            if !started_sub_drag {
                                let page_pt = screen_point_to_page(start_pos, media_box, page_rect);
                                let hit_node = hit_test_page(page, page_pt).and_then(|id| {
                                    let node = page.node(id)?;
                                    let bounds = node.bounds()?;
                                    Some((node.id(), bounds))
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
                        }

                        if response.dragged() {
                            if let Some(drag) = self.bezier_drag_state.as_mut() {
                                if let Some(pos) = response.interact_pointer_pos() {
                                    drag.current_pointer = pos;
                                }
                            } else if let Some(div_drag) = self.table_divider_drag.as_mut() {
                                if let Some(pos) = response.interact_pointer_pos() {
                                    match div_drag {
                                        TableDividerDrag::Column {
                                            current_pointer_x,
                                            node_id,
                                            ..
                                        } => {
                                            *current_pointer_x = pos.x;
                                            if let Some(SceneNode::Table(tbl)) = page.node(*node_id)
                                            {
                                                let tr = page_rect_to_screen(
                                                    tbl.bounds, media_box, page_rect,
                                                );
                                                painter.line_segment(
                                                    [
                                                        egui::pos2(pos.x, tr.top()),
                                                        egui::pos2(pos.x, tr.bottom()),
                                                    ],
                                                    egui::Stroke::new(
                                                        2.0,
                                                        egui::Color32::from_rgb(147, 51, 234),
                                                    ),
                                                );
                                            }
                                        }
                                        TableDividerDrag::Row {
                                            current_pointer_y,
                                            node_id,
                                            ..
                                        } => {
                                            *current_pointer_y = pos.y;
                                            if let Some(SceneNode::Table(tbl)) = page.node(*node_id)
                                            {
                                                let tr = page_rect_to_screen(
                                                    tbl.bounds, media_box, page_rect,
                                                );
                                                painter.line_segment(
                                                    [
                                                        egui::pos2(tr.left(), pos.y),
                                                        egui::pos2(tr.right(), pos.y),
                                                    ],
                                                    egui::Stroke::new(
                                                        2.0,
                                                        egui::Color32::from_rgb(147, 51, 234),
                                                    ),
                                                );
                                            }
                                        }
                                    }
                                }
                            } else if let Some(resize_drag) = self.text_resize_drag.as_mut() {
                                if let Some(pos) = response.interact_pointer_pos() {
                                    resize_drag.current_pointer_x = pos.x;
                                }
                                let pts_per_px = f64::from(100.0 / self.zoom_percent.max(1.0));
                                let dx_pt = f64::from(
                                    resize_drag.current_pointer_x - resize_drag.start_pointer_x,
                                ) * pts_per_px;
                                let orig = resize_drag.origin_bounds;
                                let (new_x0, new_x1) = match resize_drag.edge {
                                    TextResizeEdge::Right => {
                                        (orig.x0, (orig.x1 + dx_pt).max(orig.x0 + 24.0))
                                    }
                                    TextResizeEdge::Left => {
                                        ((orig.x0 + dx_pt).min(orig.x1 - 24.0), orig.x1)
                                    }
                                };
                                let preview_page = Rect::new(new_x0, orig.y0, new_x1, orig.y1);
                                let preview_rect =
                                    page_rect_to_screen(preview_page, media_box, page_rect);
                                painter.rect_filled(
                                    preview_rect,
                                    0.0,
                                    egui::Color32::from_rgba_unmultiplied(37, 99, 235, 28),
                                );
                                draw_dashed_rect(
                                    painter,
                                    preview_rect,
                                    egui::Stroke::new(2.0, egui::Color32::from_rgb(37, 99, 235)),
                                    6.0,
                                    4.0,
                                );
                                painter.text(
                                    egui::pos2(preview_rect.center().x, preview_rect.top() - 10.0),
                                    egui::Align2::CENTER_BOTTOM,
                                    format!("{:.0} pt", new_x1 - new_x0),
                                    egui::FontId::proportional(11.0),
                                    egui::Color32::from_rgb(37, 99, 235),
                                );
                                ctx.set_cursor_icon(egui::CursorIcon::ResizeHorizontal);
                            } else if let Some(drag) = self.drag_state.as_mut() {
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
                        }

                        if response.drag_stopped() {
                            if let Some(drag) = self.bezier_drag_state.take() {
                                let end_pos = response
                                    .interact_pointer_pos()
                                    .unwrap_or(drag.current_pointer);
                                if (end_pos - drag.start_pointer).length() > 0.5 {
                                    let local_delta = compute_local_delta(
                                        drag.start_pointer,
                                        end_pos,
                                        media_box,
                                        page_rect,
                                        drag.node_transform,
                                    );
                                    let updated = compute_dragged_bezier_point(
                                        drag.origin_point,
                                        drag.kind,
                                        local_delta,
                                    );
                                    pending_bezier_edit = Some((
                                        drag.page_id,
                                        drag.node_id,
                                        drag.subpath_index,
                                        drag.point_index,
                                        updated,
                                    ));
                                }
                            } else if let Some(div_drag) = self.table_divider_drag.take() {
                                let pts_per_px = f64::from(100.0 / self.zoom_percent.max(1.0));
                                match div_drag {
                                    TableDividerDrag::Column {
                                        page_id,
                                        node_id,
                                        col_index,
                                        start_pointer_x,
                                        current_pointer_x,
                                        start_width,
                                        ..
                                    } => {
                                        let end_x = response
                                            .interact_pointer_pos()
                                            .map_or(current_pointer_x, |p| p.x);
                                        let delta_pt =
                                            f64::from(end_x - start_pointer_x) * pts_per_px;
                                        if delta_pt.abs() > 0.5 {
                                            pending_col_resize = Some((
                                                page_id,
                                                node_id,
                                                col_index,
                                                (start_width + delta_pt).max(12.0),
                                            ));
                                        }
                                    }
                                    TableDividerDrag::Row {
                                        page_id,
                                        node_id,
                                        row_index,
                                        start_pointer_y,
                                        current_pointer_y,
                                        start_height,
                                        ..
                                    } => {
                                        let end_y = response
                                            .interact_pointer_pos()
                                            .map_or(current_pointer_y, |p| p.y);
                                        let delta_pt =
                                            f64::from(end_y - start_pointer_y) * pts_per_px;
                                        if delta_pt.abs() > 0.5 {
                                            pending_row_resize = Some((
                                                page_id,
                                                node_id,
                                                row_index,
                                                (start_height + delta_pt).max(12.0),
                                            ));
                                        }
                                    }
                                }
                            } else if let Some(resize_drag) = self.text_resize_drag.take() {
                                let end_x = response
                                    .interact_pointer_pos()
                                    .map_or(resize_drag.current_pointer_x, |p| p.x);
                                let pts_per_px = f64::from(100.0 / self.zoom_percent.max(1.0));
                                let dx_pt =
                                    f64::from(end_x - resize_drag.start_pointer_x) * pts_per_px;
                                if dx_pt.abs() > 0.5 {
                                    let orig = resize_drag.origin_bounds;
                                    let (new_x0, new_x1) = match resize_drag.edge {
                                        TextResizeEdge::Right => {
                                            (orig.x0, (orig.x1 + dx_pt).max(orig.x0 + 24.0))
                                        }
                                        TextResizeEdge::Left => {
                                            ((orig.x0 + dx_pt).min(orig.x1 - 24.0), orig.x1)
                                        }
                                    };
                                    let new_w = (new_x1 - new_x0).max(24.0);
                                    let new_h = page
                                        .node(resize_drag.node_id)
                                        .and_then(|n| match n {
                                            SceneNode::TextBlock(tb) => {
                                                Some(estimate_wrapped_text_height(tb, new_w))
                                            }
                                            _ => None,
                                        })
                                        .unwrap_or(orig.height())
                                        .max(orig.height().min(16.0));
                                    let new_bounds = Rect::new(
                                        new_x0,
                                        orig.y0,
                                        new_x1,
                                        orig.y0 + new_h.max(orig.height()),
                                    );
                                    pending_text_resize = Some((
                                        resize_drag.page_id,
                                        resize_drag.node_id,
                                        new_bounds,
                                    ));
                                }
                            } else if let Some(drag) = self.drag_state.take() {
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
                        }

                        if pending_editor_area.is_some() {
                            pending_editor_canvas_rect = Some(canvas_rect);
                        }
                        ui.add_space(pad_x);
                    });
                    ui.add_space(pad_y);
                });
        });

        if let Some(idx) = pending_extract_page {
            self.ensure_scene_graph_extracted(idx);
        }
        if let Some(hit) = new_selected_node {
            self.set_selected_node(hit);
        }
        if let Some(cell) = new_selected_table_cell {
            self.selected_table_cell = cell;
        }
        if let Some(pt) = new_selected_bezier_point {
            self.selected_bezier_point = pt;
        }
        if pending_toggle_bezier {
            self.bezier_edit_mode = !self.bezier_edit_mode;
            self.bezier_drag_state = None;
            if self.bezier_edit_mode && self.selected_bezier_point.is_none() {
                self.selected_bezier_point = Some((0, 0));
            }
            self.status_message = if self.bezier_edit_mode {
                String::from("Modalità modifica nodi Bézier attiva")
            } else {
                String::from("Modalità modifica nodi Bézier disattivata")
            };
        }
        if let Some((page_id, node_id, dx, dy)) = pending_move {
            self.execute_command(
                Box::new(MoveNodeCommand::new(page_id, node_id, dx, dy)),
                false,
                Some("Oggetto spostato"),
            );
        }
        if let Some((page_id, node_id, new_bounds)) = pending_text_resize {
            self.text_width_input = new_bounds.width();
            self.text_width_input_node = Some(node_id);
            self.execute_command(
                Box::new(ResizeTextBlockCommand::new(page_id, node_id, new_bounds)),
                false,
                Some("Larghezza casella di testo aggiornata"),
            );
        }
        if let Some((page_id, node_id, col_index, new_width)) = pending_col_resize {
            self.execute_command(
                Box::new(ResizeTableColumnCommand::new(
                    page_id, node_id, col_index, new_width,
                )),
                false,
                Some("Colonna ridimensionata"),
            );
        }
        if let Some((page_id, node_id, row_index, new_height)) = pending_row_resize {
            self.execute_command(
                Box::new(ResizeTableRowCommand::new(
                    page_id, node_id, row_index, new_height,
                )),
                false,
                Some("Riga ridimensionata"),
            );
        }
        if let Some((page_id, node_id, sp_idx, pt_idx, new_pt)) = pending_bezier_edit {
            self.execute_command(
                Box::new(EditBezierPointCommand::new(
                    page_id, node_id, sp_idx, pt_idx, new_pt,
                )),
                false,
                Some("Punto Bézier aggiornato"),
            );
        }
        if let Some((page_id, node_id)) = pending_start_edit {
            self.begin_text_edit(page_id, node_id);
        }
        if let Some((page_id, node_id, row, col)) = pending_start_table_edit {
            self.begin_table_cell_edit(page_id, node_id, row, col);
        }

        // Render floating in-place text editor over the active TextBlockNode.
        if let Some((screen_rect, _orig_font_size)) = pending_editor_area {
            let scale = self.zoom_percent / 100.0;
            let mut commit_edit = false;
            let mut cancel_edit = false;

            if let Some(session) = self.editing_text.as_mut() {
                let skipped_first_frame = session.request_focus;
                let live_font_size = session.style.font_size.max(6.0);
                let live_text_color = egui::Color32::from_rgba_unmultiplied(
                    session.style.color.r,
                    session.style.color.g,
                    session.style.color.b,
                    session.style.color.a.max(200),
                );
                let font_id = if session
                    .style
                    .font_family
                    .to_ascii_lowercase()
                    .contains("courier")
                    || session
                        .style
                        .font_family
                        .to_ascii_lowercase()
                        .contains("mono")
                    || session
                        .style
                        .font_family
                        .to_ascii_lowercase()
                        .contains("consolas")
                {
                    egui::FontId::monospace((live_font_size * scale).clamp(10.0, 72.0))
                } else {
                    egui::FontId::proportional((live_font_size * scale).clamp(10.0, 72.0))
                };

                let area_resp = egui::Area::new(egui::Id::unique("inplace_text_editor"))
                    .order(egui::Order::Foreground)
                    .fixed_pos(screen_rect.min)
                    .show(&ctx, |ui| {
                        egui::Frame::new()
                            .fill(egui::Color32::from_rgba_unmultiplied(248, 250, 252, 225))
                            .stroke(egui::Stroke::new(2.0, egui::Color32::from_rgb(37, 99, 235)))
                            .inner_margin(egui::Margin::same(4))
                            .show(ui, |ui| {
                                let text_resp = ui.add(
                                    egui::TextEdit::multiline(&mut session.buffer)
                                        .desired_width(screen_rect.width().max(160.0))
                                        .font(font_id)
                                        .text_color(live_text_color),
                                );
                                if session.request_focus {
                                    text_resp.request_focus();
                                    session.request_focus = false;
                                }

                                ui.add_space(3.0);
                                ui.horizontal(|ui| {
                                    let mut tags = Vec::new();
                                    if session.style.bold {
                                        tags.push("B");
                                    }
                                    if session.style.italic {
                                        tags.push("I");
                                    }
                                    if session.style.underline {
                                        tags.push("U");
                                    }
                                    if session.style.strikethrough {
                                        tags.push("S");
                                    }
                                    let style_summary = if tags.is_empty() {
                                        format!(
                                            "{} {:.0}pt",
                                            session.style.font_family, session.style.font_size
                                        )
                                    } else {
                                        format!(
                                            "{} {:.0}pt [{}]",
                                            session.style.font_family,
                                            session.style.font_size,
                                            tags.join("/")
                                        )
                                    };
                                    ui.weak(style_summary);
                                    ui.separator();
                                    if ui
                                        .button("Conferma")
                                        .on_hover_text("Applica modifiche (Ctrl+Invio)")
                                        .clicked()
                                    {
                                        commit_edit = true;
                                    }
                                    if ui
                                        .button("Annulla")
                                        .on_hover_text("Annulla (Esc)")
                                        .clicked()
                                    {
                                        cancel_edit = true;
                                    }
                                });
                            });
                    });

                if !commit_edit && !cancel_edit {
                    let (escape_pressed, ctrl_enter_pressed) = ctx.input(|i| {
                        let cmd = i.modifiers.ctrl || i.modifiers.command;
                        (
                            i.key_pressed(egui::Key::Escape),
                            cmd && i.key_pressed(egui::Key::Enter),
                        )
                    });
                    if escape_pressed {
                        cancel_edit = true;
                    } else if ctrl_enter_pressed {
                        commit_edit = true;
                    } else if !skipped_first_frame {
                        // Only commit on outside-click when the click lands inside the canvas,
                        // so clicking formatting controls in the top ribbon or right inspector
                        // keeps the editing session open.
                        let clicked_outside_in_canvas = ctx.input(|i| {
                            i.pointer.primary_clicked()
                                && i.pointer.interact_pos().is_some_and(|pos| {
                                    !area_resp.response.rect.contains(pos)
                                        && pending_editor_canvas_rect
                                            .is_none_or(|c| c.contains(pos))
                                })
                        });
                        if clicked_outside_in_canvas {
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
    fn ui(&mut self, ui: &mut egui::Ui, frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        self.poll_render_worker(&ctx);
        self.handle_keyboard_shortcuts(&ctx);

        if self.dirty_since_autosave
            && self.last_autosave.elapsed().as_secs() >= 45
            && let Some(doc) = self.document.as_ref()
        {
            match self
                .autosave
                .save_snapshot(doc, self.selected_file.as_deref())
            {
                Ok(()) => {
                    tracing::debug!("Snapshot di auto-save salvato");
                }
                Err(err) => {
                    tracing::warn!(error = %err, "Auto-save fallito");
                }
            }
            self.last_autosave = Instant::now();
        }

        self.render_top_ribbon(ui, frame);
        self.render_bottom_status_bar(ui);
        self.render_left_thumbnails(ui);
        self.render_right_inspector(ui, frame);
        self.render_central_canvas(ui, frame);
        self.render_recovery_modal(&ctx);
        self.render_password_modal(&ctx);
        self.render_signature_warning_modal(&ctx, frame);
    }

    fn on_exit(&mut self) {
        if self.save_succeeded_cleanly || !self.dirty_since_autosave {
            self.autosave.clear_recovery();
        }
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

fn page_point_to_screen(pt: Point, media_box: Rect, screen_page_rect: egui::Rect) -> egui::Pos2 {
    let page_w = media_box.width().max(1.0) as f32;
    let page_h = media_box.height().max(1.0) as f32;
    let scale_x = screen_page_rect.width() / page_w;
    let scale_y = screen_page_rect.height() / page_h;
    egui::pos2(
        screen_page_rect.left() + (pt.x - media_box.x0) as f32 * scale_x,
        screen_page_rect.top() + (pt.y - media_box.y0) as f32 * scale_y,
    )
}

fn screen_point_to_page(pos: egui::Pos2, media_box: Rect, screen_page_rect: egui::Rect) -> Point {
    let page_w = media_box.width().max(1.0);
    let page_h = media_box.height().max(1.0);
    let nx = f64::from((pos.x - screen_page_rect.left()) / screen_page_rect.width().max(1.0));
    let ny = f64::from((pos.y - screen_page_rect.top()) / screen_page_rect.height().max(1.0));
    Point::new(media_box.x0 + nx * page_w, media_box.y0 + ny * page_h)
}

fn color_to_egui(c: Color) -> egui::Color32 {
    egui::Color32::from_rgba_unmultiplied(c.r, c.g, c.b, c.a)
}

fn egui_to_color(c: egui::Color32) -> Color {
    Color::rgba(c.r(), c.g(), c.b(), c.a())
}

fn table_col_x_offsets(table: &TableNode) -> Vec<f64> {
    let mut xs = Vec::with_capacity(table.col_widths.len() + 1);
    let mut acc = table.bounds.x0;
    xs.push(acc);
    for &w in &table.col_widths {
        acc += w;
        xs.push(acc);
    }
    xs
}

fn table_row_y_offsets(table: &TableNode) -> Vec<f64> {
    let mut ys = Vec::with_capacity(table.row_heights.len() + 1);
    let mut acc = table.bounds.y0;
    ys.push(acc);
    for &h in &table.row_heights {
        acc += h;
        ys.push(acc);
    }
    ys
}

fn hit_test_table_cell(
    table: &TableNode,
    pointer_pos: egui::Pos2,
    media_box: Rect,
    page_rect: egui::Rect,
) -> Option<(usize, usize)> {
    let col_xs = table_col_x_offsets(table);
    let row_ys = table_row_y_offsets(table);
    let pt = screen_point_to_page(pointer_pos, media_box, page_rect);

    let col = (0..table.col_widths.len()).find(|&c| pt.x >= col_xs[c] && pt.x <= col_xs[c + 1])?;
    let row = (0..table.row_heights.len()).find(|&r| pt.y >= row_ys[r] && pt.y <= row_ys[r + 1])?;
    Some((row, col))
}

fn hit_test_table_divider(
    page_id: PageId,
    table: &TableNode,
    pointer_pos: egui::Pos2,
    media_box: Rect,
    page_rect: egui::Rect,
) -> Option<TableDividerDrag> {
    const TOL_PX: f32 = 5.5;
    let tr = page_rect_to_screen(table.bounds, media_box, page_rect);
    let col_xs = table_col_x_offsets(table);
    let row_ys = table_row_y_offsets(table);

    if pointer_pos.y >= tr.top() - TOL_PX && pointer_pos.y <= tr.bottom() + TOL_PX {
        for (div_idx, &x_pt) in col_xs.iter().enumerate().skip(1) {
            let sx =
                page_point_to_screen(Point::new(x_pt, table.bounds.y0), media_box, page_rect).x;
            if (pointer_pos.x - sx).abs() <= TOL_PX {
                let col_index = div_idx - 1;
                return Some(TableDividerDrag::Column {
                    page_id,
                    node_id: table.id,
                    col_index,
                    start_pointer_x: pointer_pos.x,
                    current_pointer_x: pointer_pos.x,
                    start_width: table.col_widths[col_index],
                });
            }
        }
    }

    if pointer_pos.x >= tr.left() - TOL_PX && pointer_pos.x <= tr.right() + TOL_PX {
        for (div_idx, &y_pt) in row_ys.iter().enumerate().skip(1) {
            let sy =
                page_point_to_screen(Point::new(table.bounds.x0, y_pt), media_box, page_rect).y;
            if (pointer_pos.y - sy).abs() <= TOL_PX {
                let row_index = div_idx - 1;
                return Some(TableDividerDrag::Row {
                    page_id,
                    node_id: table.id,
                    row_index,
                    start_pointer_y: pointer_pos.y,
                    current_pointer_y: pointer_pos.y,
                    start_height: table.row_heights[row_index],
                });
            }
        }
    }

    None
}

fn compute_local_delta(
    start_pos: egui::Pos2,
    end_pos: egui::Pos2,
    media_box: Rect,
    page_rect: egui::Rect,
    transform: Affine,
) -> kurbo::Vec2 {
    let p0 = screen_point_to_page(start_pos, media_box, page_rect);
    let p1 = screen_point_to_page(end_pos, media_box, page_rect);
    if transform.determinant().abs() > 1e-9 {
        let inv = transform.inverse();
        (inv * p1) - (inv * p0)
    } else {
        p1 - p0
    }
}

fn compute_dragged_bezier_point(
    origin: AnchorPoint,
    kind: BezierHandleKind,
    local_delta: kurbo::Vec2,
) -> AnchorPoint {
    let mut pt = origin;
    match kind {
        BezierHandleKind::Anchor => {
            pt.pos += local_delta;
            if let Some(h_in) = &mut pt.handle_in {
                *h_in += local_delta;
            }
            if let Some(h_out) = &mut pt.handle_out {
                *h_out += local_delta;
            }
        }
        BezierHandleKind::HandleIn => {
            let new_in = origin.handle_in.unwrap_or(origin.pos) + local_delta;
            pt.handle_in = Some(new_in);
            if pt.smooth && pt.handle_out.is_some() {
                pt.handle_out = Some(pt.pos - (new_in - pt.pos));
            }
        }
        BezierHandleKind::HandleOut => {
            let new_out = origin.handle_out.unwrap_or(origin.pos) + local_delta;
            pt.handle_out = Some(new_out);
            if pt.smooth && pt.handle_in.is_some() {
                pt.handle_in = Some(pt.pos - (new_out - pt.pos));
            }
        }
    }
    pt
}

fn hit_test_bezier_handle(
    vp: &VectorPathNode,
    pointer_pos: egui::Pos2,
    media_box: Rect,
    page_rect: egui::Rect,
) -> Option<(usize, usize, BezierHandleKind)> {
    const HIT_RADIUS_PX: f32 = 8.0;

    // Prefer control handles first so overlapping handles remain easy to grab.
    for (sp_idx, sp) in vp.subpaths.iter().enumerate() {
        for (pt_idx, pt) in sp.points.iter().enumerate() {
            if let Some(h_in) = pt.handle_in {
                let s = page_point_to_screen(vp.transform * h_in, media_box, page_rect);
                if (pointer_pos - s).length() <= HIT_RADIUS_PX {
                    return Some((sp_idx, pt_idx, BezierHandleKind::HandleIn));
                }
            }
            if let Some(h_out) = pt.handle_out {
                let s = page_point_to_screen(vp.transform * h_out, media_box, page_rect);
                if (pointer_pos - s).length() <= HIT_RADIUS_PX {
                    return Some((sp_idx, pt_idx, BezierHandleKind::HandleOut));
                }
            }
        }
    }

    for (sp_idx, sp) in vp.subpaths.iter().enumerate() {
        for (pt_idx, pt) in sp.points.iter().enumerate() {
            let s = page_point_to_screen(vp.transform * pt.pos, media_box, page_rect);
            if (pointer_pos - s).length() <= HIT_RADIUS_PX {
                return Some((sp_idx, pt_idx, BezierHandleKind::Anchor));
            }
        }
    }

    None
}

fn bezier_segment_midpoint(a: AnchorPoint, b: AnchorPoint) -> Point {
    match (a.handle_out, b.handle_in) {
        (None, None) => Point::new((a.pos.x + b.pos.x) * 0.5, (a.pos.y + b.pos.y) * 0.5),
        (out_h, in_h) => {
            let c1 = out_h.unwrap_or(a.pos);
            let c2 = in_h.unwrap_or(b.pos);
            // Cubic Bézier evaluated at t = 0.5: (p0 + 3*c1 + 3*c2 + p3) / 8
            Point::new(
                (a.pos.x + 3.0 * c1.x + 3.0 * c2.x + b.pos.x) * 0.125,
                (a.pos.y + 3.0 * c1.y + 3.0 * c2.y + b.pos.y) * 0.125,
            )
        }
    }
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

fn rebuild_paragraphs_with_style(
    existing: &[Paragraph],
    buffer: &str,
    style: &TextStyle,
    alignment: TextAlign,
    line_height: f32,
) -> Vec<Paragraph> {
    buffer
        .split('\n')
        .enumerate()
        .map(|(idx, line)| {
            let template = existing.get(idx).or_else(|| existing.last());
            Paragraph {
                runs: vec![TextRun {
                    text: line.to_owned(),
                    style: style.clone(),
                }],
                alignment,
                line_height: line_height.max(0.8),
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

fn hit_test_text_box_resize_handle(
    bounds: Rect,
    pointer_pos: egui::Pos2,
    media_box: Rect,
    screen_page_rect: egui::Rect,
) -> Option<TextResizeEdge> {
    let sr = page_rect_to_screen(bounds, media_box, screen_page_rect);
    let edge_tol = 8.5_f32;
    let y_pad = 6.0_f32;
    if pointer_pos.y < sr.top() - y_pad || pointer_pos.y > sr.bottom() + y_pad {
        return None;
    }
    let dist_right = (pointer_pos.x - sr.right()).abs();
    let dist_left = (pointer_pos.x - sr.left()).abs();
    if dist_right <= edge_tol && dist_right <= dist_left {
        Some(TextResizeEdge::Right)
    } else if dist_left <= edge_tol {
        Some(TextResizeEdge::Left)
    } else {
        None
    }
}

/// Estimates the vertical height (in PDF points) required to render `tb` wrapped to `max_width`.
fn estimate_wrapped_text_height(tb: &TextBlockNode, max_width: f64) -> f64 {
    let limit = max_width.max(12.0);
    let mut total_h = 0.0_f64;

    for para in &tb.paragraphs {
        total_h += f64::from(para.space_before.max(0.0));
        let line_mult = f64::from(para.line_height.max(1.0));
        let default_fs = para
            .runs
            .first()
            .map_or(12.0_f64, |r| f64::from(r.style.font_size.max(4.0)));

        let full_text: String = para.runs.iter().map(|r| r.text.as_str()).collect();
        let max_fs = para
            .runs
            .iter()
            .map(|r| f64::from(r.style.font_size.max(4.0)))
            .fold(default_fs, f64::max);
        let avg_char_w = max_fs * 0.54;
        let line_step = max_fs * line_mult;

        for logical_line in full_text.split('\n') {
            if logical_line.is_empty() {
                total_h += line_step;
                continue;
            }
            let mut cur_w = 0.0_f64;
            let mut line_count = 1usize;
            for word in logical_line.split_whitespace() {
                let word_w = (word.chars().count() as f64) * avg_char_w;
                let space_w = if cur_w > 0.0 { avg_char_w * 0.55 } else { 0.0 };
                if cur_w > 0.0 && cur_w + space_w + word_w > limit {
                    line_count += 1;
                    cur_w = word_w;
                } else {
                    cur_w += space_w + word_w;
                }
            }
            total_h += (line_count as f64) * line_step;
        }
        total_h += f64::from(para.space_after.max(0.0));
    }

    total_h.max(16.0)
}
