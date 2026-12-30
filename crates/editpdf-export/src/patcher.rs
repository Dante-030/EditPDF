use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::sync::Arc;

use editpdf_model::{
    Color, Document, ImageResourceId, LineCap, LineJoin, Page, PageState, Paint, ReflowMode,
    ResourceStore, SceneNode, StreamOrigin, TableNode, TextAlign, TextBlockNode, TextRun,
    TextStyle, VectorPathNode,
};
use editpdf_text::{FallbackResolver, build_pdf_font_subset};
use kurbo::{Affine, BezPath, PathEl, Point, Rect};
use lopdf::content::{Content as LopdfContent, Operation};
use lopdf::{Dictionary, Document as LopdfDocument, Object, ObjectId, Stream, dictionary};
use pdf_writer::types::{LineCapStyle, LineJoinStyle};
use pdf_writer::{Content as PdfWriterContent, Name, Str};

use crate::error::ExportError;
use crate::piece_info::{page_has_piece_info_nodes, write_page_piece_info};

/// Standard Type 1 font resource names registered on demand on dirty pages.
const DEFAULT_FONT_NAME: &str = "F_EditPdf_Helv";
const BOLD_FONT_NAME: &str = "F_EditPdf_HelvB";
const ITALIC_FONT_NAME: &str = "F_EditPdf_HelvI";
const BOLD_ITALIC_FONT_NAME: &str = "F_EditPdf_HelvBI";

/// Mapping from embedded non-WinAnsi Unicode characters to `(pdf_font_resource_name, cid)`.
type CidFontMap = HashMap<char, (String, u16)>;

/// Standard PDF Base-14 font families supported natively without external font files.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum StandardFontFamily {
    Helvetica,
    Times,
    Courier,
}

impl StandardFontFamily {
    fn from_family_name(name: &str) -> Self {
        let lower = name.trim().to_ascii_lowercase();
        if lower.contains("times")
            || lower.contains("georgia")
            || lower.contains("cambria")
            || lower.contains("garamond")
            || lower == "serif"
            || lower.contains("liberation serif")
            || lower.contains("palatino")
        {
            Self::Times
        } else if lower.contains("courier")
            || lower.contains("consolas")
            || lower.contains("mono")
            || lower.contains("menlo")
            || lower.contains("fira code")
            || lower.contains("jetbrains")
        {
            Self::Courier
        } else {
            Self::Helvetica
        }
    }
}

/// Standard PDF Type 1 Base-14 font family + style variant.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
struct StandardFontVariant {
    family: StandardFontFamily,
    bold: bool,
    italic: bool,
}

impl StandardFontVariant {
    fn from_style(style: &TextStyle) -> Self {
        Self {
            family: StandardFontFamily::from_family_name(&style.font_family),
            bold: style.bold,
            italic: style.italic,
        }
    }

    const fn resource_name(self) -> &'static str {
        match (self.family, self.bold, self.italic) {
            (StandardFontFamily::Helvetica, false, false) => DEFAULT_FONT_NAME,
            (StandardFontFamily::Helvetica, true, false) => BOLD_FONT_NAME,
            (StandardFontFamily::Helvetica, false, true) => ITALIC_FONT_NAME,
            (StandardFontFamily::Helvetica, true, true) => BOLD_ITALIC_FONT_NAME,
            (StandardFontFamily::Times, false, false) => "F_EditPdf_Times",
            (StandardFontFamily::Times, true, false) => "F_EditPdf_TimesB",
            (StandardFontFamily::Times, false, true) => "F_EditPdf_TimesI",
            (StandardFontFamily::Times, true, true) => "F_EditPdf_TimesBI",
            (StandardFontFamily::Courier, false, false) => "F_EditPdf_Cour",
            (StandardFontFamily::Courier, true, false) => "F_EditPdf_CourB",
            (StandardFontFamily::Courier, false, true) => "F_EditPdf_CourI",
            (StandardFontFamily::Courier, true, true) => "F_EditPdf_CourBI",
        }
    }

    const fn base_font(self) -> &'static str {
        match (self.family, self.bold, self.italic) {
            (StandardFontFamily::Helvetica, false, false) => "Helvetica",
            (StandardFontFamily::Helvetica, true, false) => "Helvetica-Bold",
            (StandardFontFamily::Helvetica, false, true) => "Helvetica-Oblique",
            (StandardFontFamily::Helvetica, true, true) => "Helvetica-BoldOblique",
            (StandardFontFamily::Times, false, false) => "Times-Roman",
            (StandardFontFamily::Times, true, false) => "Times-Bold",
            (StandardFontFamily::Times, false, true) => "Times-Italic",
            (StandardFontFamily::Times, true, true) => "Times-BoldItalic",
            (StandardFontFamily::Courier, false, false) => "Courier",
            (StandardFontFamily::Courier, true, false) => "Courier-Bold",
            (StandardFontFamily::Courier, false, true) => "Courier-Oblique",
            (StandardFontFamily::Courier, true, true) => "Courier-BoldOblique",
        }
    }
}

/// Configuration options controlling how an edited [`Document`] is written back to PDF.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SaveOptions {
    /// Embed lightweight EditPDF `PieceInfo` metadata so edited tables and paragraphs reopen
    /// with their exact logical structure intact.
    pub embed_piece_info: bool,
    /// Write to a temporary file and atomically rename into the destination path.
    pub atomic_write: bool,
    /// Allow saving even when `doc.security.has_digital_signatures` is `true`
    /// (which invalidates cryptographic signatures).
    pub allow_invalidate_signatures: bool,
}

impl Default for SaveOptions {
    fn default() -> Self {
        Self {
            embed_piece_info: true,
            atomic_write: true,
            allow_invalidate_signatures: false,
        }
    }
}

/// Content-stream surgical patcher that strips modified/deleted [`StreamOrigin`] operator ranges
/// while preserving `q`/`Q` graphics-state balance on dirty pages.
#[derive(Debug, Default, Clone)]
pub struct SurgicalPatcher;

impl SurgicalPatcher {
    /// Creates a new [`SurgicalPatcher`].
    #[must_use]
    pub fn new() -> Self {
        Self
    }

    /// Produces a serialized dirty-node content stream fragment for `page`.
    ///
    /// When raw original stream bytes and page resources are available, prefer
    /// [`Self::patch_content_stream`].
    pub fn patch_page_origins(
        &self,
        page: &Page,
        origins_to_remove: &[StreamOrigin],
    ) -> Result<Vec<u8>, ExportError> {
        let empty_resources = ResourceStore::new();
        let empty_images = HashMap::new();
        self.patch_content_stream(
            &[],
            page,
            &empty_resources,
            origins_to_remove,
            &empty_images,
            DEFAULT_FONT_NAME,
        )
    }

    /// Surgically patches `raw_stream` for `page`:
    /// - Decodes `raw_stream` via `lopdf::content::Content::decode` (empty stream yields no ops).
    /// - Tracks `q`/`Q` graphics-state depth and sequential drawing-operator indices.
    /// - Suppresses drawing operators whose index falls within any `origin.op_range` in
    ///   `origins_to_remove` while preserving untouched operators and balancing `q`/`Q`.
    /// - Appends `pdf-writer` content operators for every dirty node in `page.nodes`.
    pub fn patch_content_stream(
        &self,
        raw_stream: &[u8],
        page: &Page,
        resources: &ResourceStore,
        origins_to_remove: &[StreamOrigin],
        image_names: &HashMap<ImageResourceId, String>,
        font_name: &str,
    ) -> Result<Vec<u8>, ExportError> {
        let empty_cids = CidFontMap::new();
        self.patch_content_stream_with_cids(
            raw_stream,
            page,
            resources,
            origins_to_remove,
            image_names,
            font_name,
            &empty_cids,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn patch_content_stream_with_cids(
        &self,
        raw_stream: &[u8],
        page: &Page,
        _resources: &ResourceStore,
        origins_to_remove: &[StreamOrigin],
        image_names: &HashMap<ImageResourceId, String>,
        font_name: &str,
        cid_fonts: &CidFontMap,
    ) -> Result<Vec<u8>, ExportError> {
        let active_box = page.crop_box.unwrap_or(page.media_box);
        let (mut kept_ops, _modified) = filter_stream_operations(
            raw_stream,
            origins_to_remove,
            &[],
            &page.suppressed_text_rects,
            active_box,
            Affine::IDENTITY,
        )?;

        // Isolate the original content stream inside `q ... Q` so any top-level CTM
        // (such as Y-flipping or scaling transforms emitted by Chrome/Word/Skia/Canva),
        // clip paths, or color state cannot leak into appended dirty nodes.
        if !kept_ops.is_empty() {
            kept_ops.insert(0, Operation::new("q", Vec::new()));
            kept_ops.push(Operation::new("Q", Vec::new()));
        }

        let mut out = if kept_ops.is_empty() {
            Vec::new()
        } else {
            LopdfContent {
                operations: kept_ops,
            }
            .encode()
            .map_err(|err| {
                ExportError::PatchFailed(format!("failed to encode patched stream: {err}"))
            })?
        };

        let mut appended = PdfWriterContent::new();
        for node in &page.nodes {
            serialize_dirty_node(
                &mut appended,
                node,
                Affine::IDENTITY,
                active_box,
                image_names,
                font_name,
                cid_fonts,
            );
        }

        let appended_bytes = appended.finish().into_vec();
        if !appended_bytes.is_empty() {
            if !out.is_empty() && !out.ends_with(b"\n") {
                out.push(b'\n');
            }
            out.extend_from_slice(&appended_bytes);
        }

        Ok(out)
    }
}

fn is_drawing_operator(op: &str) -> bool {
    matches!(
        op,
        "Tj" | "TJ" | "'" | "\"" | "Do" | "S" | "s" | "f" | "F" | "f*" | "B" | "B*" | "b" | "b*"
    )
}

fn is_path_painting_operator(op: &str) -> bool {
    matches!(op, "S" | "s" | "f" | "F" | "f*" | "B" | "B*" | "b" | "b*")
}

fn is_text_showing_operator(op: &str) -> bool {
    matches!(op, "Tj" | "TJ" | "'" | "\"")
}

fn is_op_suppressed(
    draw_op_index: usize,
    origins_to_remove: &[StreamOrigin],
    xobject_path: &[u32],
) -> bool {
    origins_to_remove.iter().any(|origin| {
        origin.xobject_path.as_slice() == xobject_path && origin.op_range.contains(&draw_op_index)
    })
}

#[derive(Clone)]
struct FilterGState {
    ctm: Affine,
    font_size: f64,
    leading: f64,
}

fn as_f64_obj(obj: &Object) -> Option<f64> {
    match obj {
        Object::Real(v) => Some(f64::from(*v)),
        Object::Integer(v) => Some(*v as f64),
        _ => None,
    }
}

fn parse_matrix_operands(operands: &[Object]) -> Option<Affine> {
    if operands.len() < 6 {
        return None;
    }
    Some(Affine::new([
        as_f64_obj(&operands[0])?,
        as_f64_obj(&operands[1])?,
        as_f64_obj(&operands[2])?,
        as_f64_obj(&operands[3])?,
        as_f64_obj(&operands[4])?,
        as_f64_obj(&operands[5])?,
    ]))
}

fn point_in_suppressed_text_rects(
    page_pos: Point,
    eff_font_size: f64,
    suppressed_rects: &[Rect],
) -> bool {
    if suppressed_rects.is_empty() {
        return false;
    }
    let tol_x = (eff_font_size * 0.45).max(3.0);
    let tol_y = (eff_font_size * 0.55).max(4.0);
    suppressed_rects.iter().any(|rect| {
        rect.width() > 0.0
            && rect.height() > 0.0
            && page_pos.x >= rect.x0 - tol_x
            && page_pos.x <= rect.x1 + tol_x
            && page_pos.y >= rect.y0 - tol_y
            && page_pos.y <= rect.y1 + tol_y
    })
}

/// Filters `raw_stream`, suppressing operators matched by `origins_to_remove` (for `xobject_path`)
/// or text-showing operators whose page-space baseline origin lies inside `suppressed_text_rects`.
///
/// Preserves `q`/`Q` balance, preserves all non-text background graphics untouched, and converts
/// suppressed `'` / `"` operators into `T*` so subsequent text lines stay properly aligned.
fn filter_stream_operations(
    raw_stream: &[u8],
    origins_to_remove: &[StreamOrigin],
    xobject_path: &[u32],
    suppressed_text_rects: &[Rect],
    active_box: Rect,
    initial_ctm: Affine,
) -> Result<(Vec<Operation>, bool), ExportError> {
    let mut kept_ops = Vec::new();
    let mut modified = false;
    let mut q_depth: usize = 0;

    if !raw_stream.iter().all(u8::is_ascii_whitespace) {
        let decoded = LopdfContent::decode(raw_stream).map_err(|err| {
            ExportError::PatchFailed(format!("failed to decode content stream: {err}"))
        })?;

        let mut gstack: Vec<FilterGState> = Vec::new();
        let mut gstate = FilterGState {
            ctm: initial_ctm,
            font_size: 12.0,
            leading: 0.0,
        };
        let mut in_text = false;
        let mut tm = Affine::IDENTITY;
        let mut tlm = Affine::IDENTITY;
        let mut draw_op_index: usize = 0;

        for op in decoded.operations {
            match op.operator.as_str() {
                "q" => {
                    q_depth = q_depth.saturating_add(1);
                    gstack.push(gstate.clone());
                    kept_ops.push(op);
                }
                "Q" => {
                    if q_depth > 0 {
                        q_depth -= 1;
                        if let Some(prev) = gstack.pop() {
                            gstate = prev;
                        }
                        kept_ops.push(op);
                    }
                }
                "cm" => {
                    if let Some(m) = parse_matrix_operands(&op.operands) {
                        gstate.ctm *= m;
                    }
                    kept_ops.push(op);
                }
                "BT" => {
                    in_text = true;
                    tm = Affine::IDENTITY;
                    tlm = Affine::IDENTITY;
                    kept_ops.push(op);
                }
                "ET" => {
                    in_text = false;
                    kept_ops.push(op);
                }
                "Tf" => {
                    if op.operands.len() >= 2
                        && let Some(sz) = as_f64_obj(&op.operands[1])
                    {
                        gstate.font_size = sz;
                    }
                    kept_ops.push(op);
                }
                "TL" => {
                    if let Some(ld) = op.operands.first().and_then(as_f64_obj) {
                        gstate.leading = ld;
                    }
                    kept_ops.push(op);
                }
                "Td" => {
                    if op.operands.len() >= 2
                        && let (Some(tx), Some(ty)) =
                            (as_f64_obj(&op.operands[0]), as_f64_obj(&op.operands[1]))
                    {
                        tlm *= Affine::translate((tx, ty));
                        tm = tlm;
                    }
                    kept_ops.push(op);
                }
                "TD" => {
                    if op.operands.len() >= 2
                        && let (Some(tx), Some(ty)) =
                            (as_f64_obj(&op.operands[0]), as_f64_obj(&op.operands[1]))
                    {
                        gstate.leading = -ty;
                        tlm *= Affine::translate((tx, ty));
                        tm = tlm;
                    }
                    kept_ops.push(op);
                }
                "Tm" => {
                    if let Some(m) = parse_matrix_operands(&op.operands) {
                        tm = m;
                        tlm = m;
                    }
                    kept_ops.push(op);
                }
                "T*" => {
                    tlm *= Affine::translate((0.0, -gstate.leading));
                    tm = tlm;
                    kept_ops.push(op);
                }
                operator if is_drawing_operator(operator) => {
                    let is_newline_text = matches!(operator, "'" | "\"");
                    if is_newline_text && in_text {
                        tlm *= Affine::translate((0.0, -gstate.leading));
                        tm = tlm;
                    }

                    let mut suppressed =
                        is_op_suppressed(draw_op_index, origins_to_remove, xobject_path);
                    if !suppressed
                        && in_text
                        && is_text_showing_operator(operator)
                        && !suppressed_text_rects.is_empty()
                    {
                        let full = gstate.ctm * tm;
                        let pdf_pt = full * Point::ZERO;
                        let top_pt = full * Point::new(0.0, gstate.font_size.abs().max(1.0));
                        let eff_fs = (top_pt - pdf_pt).hypot().max(4.0);
                        let page_pos =
                            Point::new(pdf_pt.x - active_box.x0, active_box.y1 - pdf_pt.y);
                        if point_in_suppressed_text_rects(page_pos, eff_fs, suppressed_text_rects) {
                            suppressed = true;
                        }
                    }

                    draw_op_index += 1;
                    if suppressed {
                        modified = true;
                        if is_path_painting_operator(operator) {
                            kept_ops.push(Operation::new("n", Vec::new()));
                        } else if is_newline_text {
                            // Preserve line advance for subsequent text in the same BT..ET block.
                            kept_ops.push(Operation::new("T*", Vec::new()));
                        }
                    } else {
                        kept_ops.push(op);
                    }
                }
                _ => kept_ops.push(op),
            }
        }
    }

    for _ in 0..q_depth {
        kept_ops.push(Operation::new("Q", Vec::new()));
    }

    Ok((kept_ops, modified))
}

/// Surgically patches any Form XObjects (including nested Form XObjects) referenced by
/// `page_obj_id`, cloning before mutating so other pages sharing the same XObject are unaffected.
fn patch_page_form_xobjects(
    doc: &mut LopdfDocument,
    page_obj_id: ObjectId,
    raw_page_stream: &[u8],
    origins_to_remove: &[StreamOrigin],
    suppressed_text_rects: &[Rect],
    active_box: Rect,
) -> Result<(), ExportError> {
    let has_xobj_origins = origins_to_remove.iter().any(|o| !o.xobject_path.is_empty());
    if !has_xobj_origins && suppressed_text_rects.is_empty() {
        return Ok(());
    }

    let page_resources = match doc.get_page_resources(page_obj_id) {
        Ok((Some(res), _)) => res.clone(),
        _ => return Ok(()),
    };

    let mut active_stack = HashSet::new();
    let replacements = patch_nested_form_xobjects(
        doc,
        raw_page_stream,
        &page_resources,
        origins_to_remove,
        suppressed_text_rects,
        active_box,
        Affine::IDENTITY,
        &[],
        &mut active_stack,
    )?;

    for (name, new_id) in replacements {
        doc.add_xobject(page_obj_id, name, new_id).map_err(|err| {
            ExportError::PatchFailed(format!("failed to update patched Form XObject: {err}"))
        })?;
    }

    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn patch_nested_form_xobjects(
    doc: &mut LopdfDocument,
    raw_stream: &[u8],
    resources: &Dictionary,
    origins_to_remove: &[StreamOrigin],
    suppressed_text_rects: &[Rect],
    active_box: Rect,
    parent_ctm: Affine,
    parent_xobj_path: &[u32],
    active_stack: &mut HashSet<ObjectId>,
) -> Result<Vec<(Vec<u8>, ObjectId)>, ExportError> {
    let invocations = collect_do_invocations(raw_stream, parent_ctm);
    if invocations.is_empty() {
        return Ok(Vec::new());
    }

    let xobj_dict = match resources.get(b"XObject") {
        Ok(Object::Dictionary(d)) => d.clone(),
        Ok(Object::Reference(id)) => match doc.get_dictionary(*id) {
            Ok(d) => d.clone(),
            Err(_) => return Ok(Vec::new()),
        },
        _ => return Ok(Vec::new()),
    };

    let mut replacements: Vec<(Vec<u8>, ObjectId)> = Vec::new();
    let mut visited = HashSet::new();

    for (name, ctm) in invocations {
        let Ok(xobj_id) = xobj_dict.get(&name).and_then(Object::as_reference) else {
            continue;
        };
        if !visited.insert(xobj_id) || !active_stack.insert(xobj_id) {
            continue;
        }

        let stream_clone = match doc.get_object(xobj_id).and_then(Object::as_stream) {
            Ok(s) => s.clone(),
            Err(_) => {
                active_stack.remove(&xobj_id);
                continue;
            }
        };

        let is_form = stream_clone
            .dict
            .get(b"Subtype")
            .and_then(Object::as_name)
            .is_ok_and(|s| s == b"Form");
        if !is_form {
            active_stack.remove(&xobj_id);
            continue;
        }

        let form_matrix = stream_clone
            .dict
            .get(b"Matrix")
            .ok()
            .and_then(|o| o.as_array().ok())
            .and_then(|arr| parse_matrix_operands(arr))
            .unwrap_or(Affine::IDENTITY);
        let form_bytes = match stream_clone.decompressed_content() {
            Ok(b) => b,
            Err(_) => {
                active_stack.remove(&xobj_id);
                continue;
            }
        };

        let mut xobj_path = parent_xobj_path.to_vec();
        xobj_path.push(xobj_id.0);
        let combined_ctm = ctm * form_matrix;

        let form_resources = match stream_clone.dict.get(b"Resources") {
            Ok(Object::Dictionary(d)) => Some(d.clone()),
            Ok(Object::Reference(id)) => doc.get_dictionary(*id).ok().cloned(),
            _ => None,
        };
        let child_resources = form_resources.as_ref().unwrap_or(resources);
        let child_replacements = patch_nested_form_xobjects(
            doc,
            &form_bytes,
            child_resources,
            origins_to_remove,
            suppressed_text_rects,
            active_box,
            combined_ctm,
            &xobj_path,
            active_stack,
        )?;

        let (kept_ops, modified) = filter_stream_operations(
            &form_bytes,
            origins_to_remove,
            &xobj_path,
            suppressed_text_rects,
            active_box,
            combined_ctm,
        )?;

        active_stack.remove(&xobj_id);

        if !modified && child_replacements.is_empty() {
            continue;
        }

        let encoded = if modified {
            LopdfContent {
                operations: kept_ops,
            }
            .encode()
            .map_err(|err| {
                ExportError::PatchFailed(format!("failed to encode patched Form XObject: {err}"))
            })?
        } else {
            form_bytes
        };

        let mut new_dict = stream_clone.dict.clone();
        new_dict.remove(b"Filter");
        new_dict.remove(b"DecodeParms");
        new_dict.remove(b"Length");

        if !child_replacements.is_empty() {
            let mut updated_res = child_resources.clone();
            let mut updated_xobjs = match updated_res.get(b"XObject") {
                Ok(Object::Dictionary(d)) => d.clone(),
                Ok(Object::Reference(id)) => {
                    doc.get_dictionary(*id).ok().cloned().unwrap_or_default()
                }
                _ => Dictionary::new(),
            };
            for (child_name, child_new_id) in child_replacements {
                updated_xobjs.set(child_name, Object::Reference(child_new_id));
            }
            updated_res.set("XObject", Object::Dictionary(updated_xobjs));
            new_dict.set("Resources", Object::Dictionary(updated_res));
        }

        let new_id = doc.add_object(Stream::new(new_dict, encoded));
        replacements.push((name, new_id));
    }

    Ok(replacements)
}

fn collect_do_invocations(raw_stream: &[u8], initial_ctm: Affine) -> Vec<(Vec<u8>, Affine)> {
    let Ok(decoded) = LopdfContent::decode(raw_stream) else {
        return Vec::new();
    };
    let mut stack = Vec::new();
    let mut ctm = initial_ctm;
    let mut out = Vec::new();
    for op in &decoded.operations {
        match op.operator.as_str() {
            "q" => stack.push(ctm),
            "Q" => {
                if let Some(prev) = stack.pop() {
                    ctm = prev;
                }
            }
            "cm" => {
                if let Some(m) = parse_matrix_operands(&op.operands) {
                    ctm *= m;
                }
            }
            "Do" => {
                if let Some(name) = op.operands.first().and_then(|o| o.as_name().ok()) {
                    out.push((name.to_vec(), ctm));
                }
            }
            _ => {}
        }
    }
    out
}

fn collect_dirty_node_origins(
    nodes: &[SceneNode],
    parent_dirty: bool,
    out: &mut Vec<StreamOrigin>,
) {
    for node in nodes {
        let is_dirty = parent_dirty || node.is_dirty();
        match node {
            SceneNode::Group(group) => {
                if is_dirty && let Some(orig) = &group.origin {
                    out.push(orig.clone());
                }
                collect_dirty_node_origins(&group.children, is_dirty, out);
            }
            other if is_dirty => {
                out.extend(other.collect_origins());
            }
            _ => {}
        }
    }
}

fn to_pdf_point(pt: Point, media_box: Rect) -> (f32, f32) {
    ((media_box.x0 + pt.x) as f32, (media_box.y1 - pt.y) as f32)
}

fn color_to_rgb_f32(color: Color) -> (f32, f32, f32) {
    (
        f32::from(color.r) / 255.0,
        f32::from(color.g) / 255.0,
        f32::from(color.b) / 255.0,
    )
}

fn ext_gstate_name(fill_alpha: u8, stroke_alpha: u8) -> String {
    format!("GS_EditPdf_f{fill_alpha}_s{stroke_alpha}")
}

fn collect_dirty_ext_gstates(page: &Page) -> HashSet<(u8, u8)> {
    let mut states = HashSet::new();
    collect_dirty_ext_gstates_from_nodes(&page.nodes, false, &mut states);
    states
}

fn collect_dirty_ext_gstates_from_nodes(
    nodes: &[SceneNode],
    parent_dirty: bool,
    states: &mut HashSet<(u8, u8)>,
) {
    for node in nodes {
        let is_dirty = parent_dirty || node.is_dirty();
        match node {
            SceneNode::VectorPath(v) if is_dirty => {
                let fa = match v.fill {
                    Some(Paint::Solid(c)) => c.a,
                    None => 255,
                };
                let sa = match &v.stroke {
                    Some(s) => {
                        let Paint::Solid(c) = s.paint;
                        c.a
                    }
                    None => 255,
                };
                if fa < 255 || sa < 255 {
                    states.insert((fa, sa));
                }
            }
            SceneNode::Table(table) if is_dirty => {
                for row in &table.cells {
                    for cell in row {
                        if let Some(c) = cell.fill
                            && c.a < 255
                        {
                            states.insert((c.a, 255));
                        }
                    }
                }
            }
            SceneNode::Image(img) if is_dirty => {
                if img.opacity < 1.0 {
                    let a = (img.opacity.clamp(0.0, 1.0) * 255.0).round() as u8;
                    if a < 255 {
                        states.insert((a, a));
                    }
                }
            }
            SceneNode::Group(group) => {
                collect_dirty_ext_gstates_from_nodes(&group.children, is_dirty, states);
            }
            _ => {}
        }
    }
}

fn emit_bez_path(
    content: &mut PdfWriterContent,
    path: &BezPath,
    transform: Affine,
    media_box: Rect,
) {
    let mut current = Point::ZERO;
    let mut subpath_start = Point::ZERO;

    for el in path.elements() {
        match *el {
            PathEl::MoveTo(p) => {
                let tp = transform * p;
                let (x, y) = to_pdf_point(tp, media_box);
                content.move_to(x, y);
                current = tp;
                subpath_start = tp;
            }
            PathEl::LineTo(p) => {
                let tp = transform * p;
                let (x, y) = to_pdf_point(tp, media_box);
                content.line_to(x, y);
                current = tp;
            }
            PathEl::QuadTo(p1, p2) => {
                let tp1 = transform * p1;
                let tp2 = transform * p2;
                let c1 = Point::new(
                    current.x + (2.0 / 3.0) * (tp1.x - current.x),
                    current.y + (2.0 / 3.0) * (tp1.y - current.y),
                );
                let c2 = Point::new(
                    tp2.x + (2.0 / 3.0) * (tp1.x - tp2.x),
                    tp2.y + (2.0 / 3.0) * (tp1.y - tp2.y),
                );
                let (x1, y1) = to_pdf_point(c1, media_box);
                let (x2, y2) = to_pdf_point(c2, media_box);
                let (x3, y3) = to_pdf_point(tp2, media_box);
                content.cubic_to(x1, y1, x2, y2, x3, y3);
                current = tp2;
            }
            PathEl::CurveTo(p1, p2, p3) => {
                let (x1, y1) = to_pdf_point(transform * p1, media_box);
                let (x2, y2) = to_pdf_point(transform * p2, media_box);
                let tp3 = transform * p3;
                let (x3, y3) = to_pdf_point(tp3, media_box);
                content.cubic_to(x1, y1, x2, y2, x3, y3);
                current = tp3;
            }
            PathEl::ClosePath => {
                content.close_path();
                current = subpath_start;
            }
        }
    }
}

fn serialize_dirty_node(
    content: &mut PdfWriterContent,
    node: &SceneNode,
    parent_transform: Affine,
    media_box: Rect,
    image_names: &HashMap<ImageResourceId, String>,
    font_name: &str,
    cid_fonts: &CidFontMap,
) {
    match node {
        SceneNode::VectorPath(v) => {
            if v.dirty {
                serialize_vector_path(content, v, parent_transform, media_box);
            }
        }
        SceneNode::TextBlock(tb) => {
            if tb.dirty {
                serialize_text_block(
                    content,
                    tb,
                    parent_transform,
                    media_box,
                    font_name,
                    cid_fonts,
                );
            }
        }
        SceneNode::Image(img) => {
            if img.dirty {
                serialize_image_node(content, img, parent_transform, media_box, image_names);
            }
        }
        SceneNode::Table(table) => {
            if table.dirty {
                serialize_table_node(content, table, media_box, font_name, cid_fonts);
            }
        }
        SceneNode::Group(group) => {
            let combined = parent_transform * group.transform;
            if group.dirty {
                content.save_state();
                if let Some(clip) = &group.clip_path {
                    emit_bez_path(content, clip, combined, media_box);
                    content.clip_nonzero();
                    content.end_path();
                }
                for child in &group.children {
                    serialize_node_force(
                        content,
                        child,
                        combined,
                        media_box,
                        image_names,
                        font_name,
                        cid_fonts,
                    );
                }
                content.restore_state();
            } else {
                for child in &group.children {
                    serialize_dirty_node(
                        content,
                        child,
                        combined,
                        media_box,
                        image_names,
                        font_name,
                        cid_fonts,
                    );
                }
            }
        }
    }
}

fn serialize_node_force(
    content: &mut PdfWriterContent,
    node: &SceneNode,
    parent_transform: Affine,
    media_box: Rect,
    image_names: &HashMap<ImageResourceId, String>,
    font_name: &str,
    cid_fonts: &CidFontMap,
) {
    match node {
        SceneNode::VectorPath(v) => serialize_vector_path(content, v, parent_transform, media_box),
        SceneNode::TextBlock(tb) => {
            serialize_text_block(
                content,
                tb,
                parent_transform,
                media_box,
                font_name,
                cid_fonts,
            );
        }
        SceneNode::Image(img) => {
            serialize_image_node(content, img, parent_transform, media_box, image_names);
        }
        SceneNode::Table(table) => {
            serialize_table_node(content, table, media_box, font_name, cid_fonts);
        }
        SceneNode::Group(group) => {
            let combined = parent_transform * group.transform;
            content.save_state();
            if let Some(clip) = &group.clip_path {
                emit_bez_path(content, clip, combined, media_box);
                content.clip_nonzero();
                content.end_path();
            }
            for child in &group.children {
                serialize_node_force(
                    content,
                    child,
                    combined,
                    media_box,
                    image_names,
                    font_name,
                    cid_fonts,
                );
            }
            content.restore_state();
        }
    }
}

fn serialize_vector_path(
    content: &mut PdfWriterContent,
    node: &VectorPathNode,
    parent_transform: Affine,
    media_box: Rect,
) {
    let combined = parent_transform * node.transform;
    let bez = node.to_bez_path();
    if bez.elements().is_empty() {
        return;
    }

    content.save_state();

    if let Some(clip) = &node.clip_path {
        emit_bez_path(content, clip, combined, media_box);
        content.clip_nonzero();
        content.end_path();
    }

    let fill_alpha = match node.fill {
        Some(Paint::Solid(color)) => color.a,
        None => 255,
    };
    let stroke_alpha = match &node.stroke {
        Some(stroke) => {
            let Paint::Solid(color) = stroke.paint;
            color.a
        }
        None => 255,
    };
    if fill_alpha < 255 || stroke_alpha < 255 {
        let gs_name = ext_gstate_name(fill_alpha, stroke_alpha);
        content.set_parameters(Name(gs_name.as_bytes()));
    }

    if let Some(Paint::Solid(color)) = node.fill {
        let (r, g, b) = color_to_rgb_f32(color);
        content.set_fill_rgb(r, g, b);
    }

    if let Some(stroke) = &node.stroke {
        let Paint::Solid(color) = stroke.paint;
        let (r, g, b) = color_to_rgb_f32(color);
        content.set_stroke_rgb(r, g, b);
        content.set_line_width(stroke.width.max(0.0) as f32);
        content.set_line_cap(match stroke.line_cap {
            LineCap::Butt => LineCapStyle::ButtCap,
            LineCap::Round => LineCapStyle::RoundCap,
            LineCap::Square => LineCapStyle::ProjectingSquareCap,
        });
        content.set_line_join(match stroke.line_join {
            LineJoin::Miter => LineJoinStyle::MiterJoin,
            LineJoin::Round => LineJoinStyle::RoundJoin,
            LineJoin::Bevel => LineJoinStyle::BevelJoin,
        });
        if stroke.miter_limit.is_finite() && stroke.miter_limit > 0.0 {
            content.set_miter_limit(stroke.miter_limit as f32);
        }
        if !stroke.dash_pattern.is_empty() {
            content.set_dash_pattern(
                stroke.dash_pattern.iter().map(|&d| d.max(0.0) as f32),
                stroke.dash_offset.max(0.0) as f32,
            );
        }
    }

    emit_bez_path(content, &bez, combined, media_box);

    match (&node.fill, &node.stroke) {
        (Some(_), Some(_)) => {
            content.fill_nonzero_and_stroke();
        }
        (Some(_), None) => {
            content.fill_nonzero();
        }
        (None, Some(_)) => {
            content.stroke();
        }
        (None, None) => {
            content.end_path();
        }
    }

    content.restore_state();
}

struct StyledSpan {
    text: String,
    style: TextStyle,
}

struct WrappedLine {
    spans: Vec<StyledSpan>,
    width: f32,
    max_font_size: f32,
    hard_break: bool,
}

fn serialize_text_block(
    content: &mut PdfWriterContent,
    node: &TextBlockNode,
    parent_transform: Affine,
    media_box: Rect,
    default_font_name: &str,
    cid_fonts: &CidFontMap,
) {
    let combined = parent_transform * node.transform;
    let bbox = combined.transform_rect_bbox(node.bounds);
    let box_width = bbox.width() as f32;
    let max_width = if node.reflow_mode == ReflowMode::AutoWrap && box_width > 0.0 {
        Some(box_width)
    } else {
        None
    };

    content.save_state();

    let mut y_cursor = bbox.y0;
    for paragraph in &node.paragraphs {
        y_cursor += f64::from(paragraph.space_before.max(0.0));

        let wrapped = wrap_paragraph_runs(&paragraph.runs, max_width);
        let line_height_mult = paragraph.line_height.max(1.0);

        for line in &wrapped {
            let line_font_size = line.max_font_size.max(1.0);
            let line_step = f64::from(line_font_size * line_height_mult);
            let baseline_y = y_cursor + f64::from(line_font_size);

            let (x_start, word_spacing) = match paragraph.alignment {
                TextAlign::Left => (bbox.x0, 0.0_f32),
                TextAlign::Center => (
                    bbox.x0 + f64::from(((box_width - line.width) * 0.5).max(0.0)),
                    0.0_f32,
                ),
                TextAlign::Right => (
                    bbox.x0 + f64::from((box_width - line.width).max(0.0)),
                    0.0_f32,
                ),
                TextAlign::Justify => {
                    if !line.hard_break && box_width > line.width {
                        let space_count: usize = line
                            .spans
                            .iter()
                            .map(|s| s.text.chars().filter(|&c| c == ' ').count())
                            .sum();
                        if space_count > 0 {
                            (bbox.x0, (box_width - line.width) / (space_count as f32))
                        } else {
                            (bbox.x0, 0.0_f32)
                        }
                    } else {
                        (bbox.x0, 0.0_f32)
                    }
                }
            };

            let mut x_cursor = x_start;
            for span in &line.spans {
                if span.text.is_empty() {
                    continue;
                }
                let span_font_size = span.style.font_size.max(1.0);
                let (r, g, b) = color_to_rgb_f32(span.style.color);
                content.set_fill_rgb(r, g, b);

                let span_start_x = x_cursor;
                let variant = StandardFontVariant::from_style(&span.style);
                let font_res_name = if variant.family == StandardFontFamily::Helvetica
                    && !variant.bold
                    && !variant.italic
                    && default_font_name != DEFAULT_FONT_NAME
                {
                    default_font_name
                } else {
                    variant.resource_name()
                };

                emit_styled_span_text(
                    content,
                    &span.text,
                    &span.style,
                    font_res_name,
                    span_font_size,
                    word_spacing,
                    &mut x_cursor,
                    baseline_y,
                    media_box,
                    cid_fonts,
                );

                if span.style.underline && x_cursor > span_start_x {
                    let underline_y = baseline_y + f64::from(span_font_size) * 0.12;
                    let (ux0, uy) = to_pdf_point(Point::new(span_start_x, underline_y), media_box);
                    let (ux1, _) = to_pdf_point(Point::new(x_cursor, underline_y), media_box);
                    content.set_stroke_rgb(r, g, b);
                    content.set_line_width((span_font_size * 0.06).max(0.5));
                    content.move_to(ux0, uy);
                    content.line_to(ux1, uy);
                    content.stroke();
                }

                if span.style.strikethrough && x_cursor > span_start_x {
                    let strike_y = baseline_y - f64::from(span_font_size) * 0.30;
                    let (sx0, sy) = to_pdf_point(Point::new(span_start_x, strike_y), media_box);
                    let (sx1, _) = to_pdf_point(Point::new(x_cursor, strike_y), media_box);
                    content.set_stroke_rgb(r, g, b);
                    content.set_line_width((span_font_size * 0.06).max(0.5));
                    content.move_to(sx0, sy);
                    content.line_to(sx1, sy);
                    content.stroke();
                }
            }

            y_cursor += line_step;
        }

        y_cursor += f64::from(paragraph.space_after.max(0.0));
    }

    content.restore_state();
}

#[allow(clippy::too_many_arguments)]
fn emit_styled_span_text(
    content: &mut PdfWriterContent,
    text: &str,
    style: &TextStyle,
    helv_font_name: &str,
    font_size: f32,
    word_spacing: f32,
    x_cursor: &mut f64,
    baseline_y: f64,
    media_box: Rect,
    cid_fonts: &CidFontMap,
) {
    // Partition into contiguous WinAnsi segments and CID-font segments.
    enum Chunk {
        WinAnsi(String),
        Cid {
            font_name: String,
            cids: Vec<u16>,
            text: String,
        },
    }

    let mut chunks: Vec<Chunk> = Vec::new();
    for ch in text.chars() {
        if !is_winansi_char(ch)
            && let Some((cid_font_name, cid)) = cid_fonts.get(&ch)
        {
            match chunks.last_mut() {
                Some(Chunk::Cid {
                    font_name,
                    cids,
                    text: buf,
                }) if font_name == cid_font_name => {
                    cids.push(*cid);
                    buf.push(ch);
                }
                _ => {
                    let mut buf = String::new();
                    buf.push(ch);
                    chunks.push(Chunk::Cid {
                        font_name: cid_font_name.clone(),
                        cids: vec![*cid],
                        text: buf,
                    });
                }
            }
            continue;
        }

        match chunks.last_mut() {
            Some(Chunk::WinAnsi(buf)) => buf.push(ch),
            _ => {
                let mut buf = String::new();
                buf.push(ch);
                chunks.push(Chunk::WinAnsi(buf));
            }
        }
    }

    for chunk in chunks {
        match chunk {
            Chunk::WinAnsi(seg) => {
                let encoded = encode_winansi(&seg);
                let (pdf_x, pdf_y) = to_pdf_point(Point::new(*x_cursor, baseline_y), media_box);
                content.begin_text();
                content.set_font(Name(helv_font_name.as_bytes()), font_size);
                if style.letter_spacing.abs() > 1e-4 {
                    content.set_char_spacing(style.letter_spacing);
                }
                if word_spacing.abs() > 1e-4 {
                    content.set_word_spacing(word_spacing);
                }
                content.next_line(pdf_x, pdf_y);
                content.show(Str(&encoded));
                if word_spacing.abs() > 1e-4 {
                    content.set_word_spacing(0.0);
                }
                if style.letter_spacing.abs() > 1e-4 {
                    content.set_char_spacing(0.0);
                }
                content.end_text();

                let space_count = seg.chars().filter(|&c| c == ' ').count() as f32;
                let width = measure_text_width(&seg, style) + word_spacing * space_count;
                *x_cursor += f64::from(width);
            }
            Chunk::Cid {
                font_name,
                cids,
                text: seg,
            } => {
                let mut bytes = Vec::with_capacity(cids.len() * 2);
                for cid in cids {
                    bytes.extend_from_slice(&cid.to_be_bytes());
                }
                let (pdf_x, pdf_y) = to_pdf_point(Point::new(*x_cursor, baseline_y), media_box);
                content.begin_text();
                content.set_font(Name(font_name.as_bytes()), font_size);
                if style.letter_spacing.abs() > 1e-4 {
                    content.set_char_spacing(style.letter_spacing);
                }
                content.next_line(pdf_x, pdf_y);
                content.show(Str(&bytes));
                if style.letter_spacing.abs() > 1e-4 {
                    content.set_char_spacing(0.0);
                }
                content.end_text();

                let width = measure_text_width(&seg, style);
                *x_cursor += f64::from(width);
            }
        }
    }
}

fn wrap_paragraph_runs(runs: &[TextRun], max_width: Option<f32>) -> Vec<WrappedLine> {
    let default_size = runs
        .first()
        .map_or(12.0_f32, |r| r.style.font_size.max(1.0));
    if runs.is_empty() {
        return vec![WrappedLine {
            spans: Vec::new(),
            width: 0.0,
            max_font_size: default_size,
            hard_break: true,
        }];
    }

    // First split into logical lines on explicit '\n'.
    let mut logical_lines: Vec<Vec<StyledSpan>> = vec![Vec::new()];
    for run in runs {
        let mut first = true;
        for part in run.text.split('\n') {
            if !first {
                logical_lines.push(Vec::new());
            }
            first = false;
            if !part.is_empty() {
                push_merged_span(
                    logical_lines.last_mut().expect("non-empty"),
                    part,
                    &run.style,
                );
            }
        }
    }

    let mut out = Vec::new();
    for logical_spans in logical_lines {
        if logical_spans.is_empty() {
            out.push(WrappedLine {
                spans: Vec::new(),
                width: 0.0,
                max_font_size: default_size,
                hard_break: true,
            });
            continue;
        }

        let Some(limit) = max_width else {
            let width = logical_spans
                .iter()
                .map(|s| measure_text_width(&s.text, &s.style))
                .sum();
            let max_font_size = logical_spans
                .iter()
                .map(|s| s.style.font_size.max(1.0))
                .fold(default_size, f32::max);
            out.push(WrappedLine {
                spans: logical_spans,
                width,
                max_font_size,
                hard_break: true,
            });
            continue;
        };

        let mut cur_spans: Vec<StyledSpan> = Vec::new();
        let mut cur_width = 0.0_f32;
        let mut cur_max_size = default_size;

        for span in &logical_spans {
            for token in tokenize_words(&span.text) {
                let tok_width = measure_text_width(token, &span.style);
                let is_space = token.chars().all(|c| c == ' ' || c == '\t');

                if !cur_spans.is_empty() && !is_space && cur_width + tok_width > limit {
                    trim_trailing_spaces(&mut cur_spans, &mut cur_width);
                    out.push(WrappedLine {
                        spans: cur_spans,
                        width: cur_width,
                        max_font_size: cur_max_size,
                        hard_break: false,
                    });
                    cur_spans = Vec::new();
                    cur_width = 0.0;
                    cur_max_size = span.style.font_size.max(1.0);
                }

                // Skip leading spaces on a wrapped continuation line.
                if cur_spans.is_empty() && is_space && !out.is_empty() {
                    continue;
                }

                push_merged_span(&mut cur_spans, token, &span.style);
                cur_width += tok_width;
                cur_max_size = cur_max_size.max(span.style.font_size.max(1.0));
            }
        }

        out.push(WrappedLine {
            spans: cur_spans,
            width: cur_width,
            max_font_size: cur_max_size,
            hard_break: true,
        });
    }

    out
}

fn push_merged_span(spans: &mut Vec<StyledSpan>, text: &str, style: &TextStyle) {
    if let Some(last) = spans.last_mut()
        && last.style == *style
    {
        last.text.push_str(text);
        return;
    }
    spans.push(StyledSpan {
        text: text.to_string(),
        style: style.clone(),
    });
}

fn trim_trailing_spaces(spans: &mut Vec<StyledSpan>, width: &mut f32) {
    while let Some(last) = spans.last_mut() {
        let trimmed_len = last.text.trim_end_matches([' ', '\t']).len();
        if trimmed_len < last.text.len() {
            let removed = &last.text[trimmed_len..];
            *width = (*width - measure_text_width(removed, &last.style)).max(0.0);
            last.text.truncate(trimmed_len);
        }
        if last.text.is_empty() {
            spans.pop();
        } else {
            break;
        }
    }
}

fn tokenize_words(text: &str) -> Vec<&str> {
    let mut tokens = Vec::new();
    let mut start = 0;
    let mut prev_ws: Option<bool> = None;

    for (idx, ch) in text.char_indices() {
        let is_ws = ch == ' ' || ch == '\t';
        if let Some(was_ws) = prev_ws
            && was_ws != is_ws
        {
            tokens.push(&text[start..idx]);
            start = idx;
        }
        prev_ws = Some(is_ws);
    }
    if start < text.len() {
        tokens.push(&text[start..]);
    }
    tokens
}

/// Approximate advance width in points for `text` rendered with `style`.
fn measure_text_width(text: &str, style: &TextStyle) -> f32 {
    let size = style.font_size.max(1.0);
    let family = StandardFontFamily::from_family_name(&style.font_family);
    let bold_scale = if style.bold { 1.05 } else { 1.0 };
    let mut width = 0.0_f32;
    for ch in text.chars() {
        let adv = match family {
            StandardFontFamily::Courier => 0.600,
            StandardFontFamily::Times => char_advance_em(ch) * 0.94,
            StandardFontFamily::Helvetica => char_advance_em(ch),
        };
        width += adv * bold_scale * size + style.letter_spacing;
    }
    width.max(0.0)
}

fn char_advance_em(ch: char) -> f32 {
    match ch {
        ' ' | '\t' => 0.278,
        '!' | '\'' | ',' | '.' | ':' | ';' | 'i' | 'l' | '|' | 'I' => 0.278,
        '(' | ')' | '[' | ']' | 'f' | 'j' | 'r' | 't' => 0.333,
        '"' | '-' | '/' | '\\' => 0.355,
        's' | 'z' | 'c' | 'k' | 'v' | 'x' | 'y' | 'J' => 0.500,
        'm' | 'w' => 0.778,
        'a'..='z' | '0'..='9' | '?' | '$' => 0.556,
        'M' | 'W' => 0.833,
        'A'..='Z' => 0.667,
        _ if ch.is_ascii() => 0.556,
        _ => 0.600,
    }
}

fn serialize_image_node(
    content: &mut PdfWriterContent,
    node: &editpdf_model::ImageNode,
    parent_transform: Affine,
    media_box: Rect,
    image_names: &HashMap<ImageResourceId, String>,
) {
    let Some(img_name) = image_names.get(&node.image_ref) else {
        return;
    };

    let combined = parent_transform * node.transform;
    let [a, b, c, d, e, f] = combined.as_coeffs();

    // Map PDF unit image square [0, 1] x [0, 1] (origin bottom-left) to PDF page user space.
    let pdf_matrix = [
        a as f32,
        (-b) as f32,
        (-c) as f32,
        d as f32,
        (media_box.x0 + e + c) as f32,
        (media_box.y1 - f - d) as f32,
    ];

    content.save_state();

    if let Some(clip) = &node.clip_path {
        emit_bez_path(content, clip, combined, media_box);
        content.clip_nonzero();
        content.end_path();
    }

    if node.opacity < 1.0 {
        let a = (node.opacity.clamp(0.0, 1.0) * 255.0).round() as u8;
        if a < 255 {
            let gs_name = ext_gstate_name(a, a);
            content.set_parameters(Name(gs_name.as_bytes()));
        }
    }

    content.transform(pdf_matrix);
    content.x_object(Name(img_name.as_bytes()));
    content.restore_state();
}

fn emit_border_line(
    content: &mut PdfWriterContent,
    border: &editpdf_model::BorderStyle,
    p0: Point,
    p1: Point,
    media_box: Rect,
) {
    let width = border.width.max(0.0) as f32;
    if width <= 0.0 {
        return;
    }
    let (r, g, b) = color_to_rgb_f32(border.color);
    let (x0, y0) = to_pdf_point(p0, media_box);
    let (x1, y1) = to_pdf_point(p1, media_box);
    content.set_stroke_rgb(r, g, b);
    content.set_line_width(width);
    content.move_to(x0, y0);
    content.line_to(x1, y1);
    content.stroke();
}

fn serialize_table_node(
    content: &mut PdfWriterContent,
    table: &TableNode,
    media_box: Rect,
    font_name: &str,
    cid_fonts: &CidFontMap,
) {
    content.save_state();

    let mut y = table.bounds.y0;
    for (row_idx, row) in table.cells.iter().enumerate() {
        let row_h = table.row_heights.get(row_idx).copied().unwrap_or(20.0);
        let mut x = table.bounds.x0;
        for (col_idx, cell) in row.iter().enumerate() {
            let col_w = table.col_widths.get(col_idx).copied().unwrap_or(60.0);
            let cell_rect = Rect::new(x, y, x + col_w, y + row_h);
            let (rx, ry) = to_pdf_point(Point::new(cell_rect.x0, cell_rect.y1), media_box);
            let rw = cell_rect.width().max(0.0) as f32;
            let rh = cell_rect.height().max(0.0) as f32;

            if let Some(fill) = cell.fill {
                let (r, g, b) = color_to_rgb_f32(fill);
                if fill.a < 255 {
                    content.save_state();
                    let gs_name = ext_gstate_name(fill.a, 255);
                    content.set_parameters(Name(gs_name.as_bytes()));
                    content.set_fill_rgb(r, g, b);
                    content.rect(rx, ry, rw, rh);
                    content.fill_nonzero();
                    content.restore_state();
                } else {
                    content.set_fill_rgb(r, g, b);
                    content.rect(rx, ry, rw, rh);
                    content.fill_nonzero();
                }
            }

            if let Some(border) = &cell.borders.top {
                emit_border_line(
                    content,
                    border,
                    Point::new(cell_rect.x0, cell_rect.y0),
                    Point::new(cell_rect.x1, cell_rect.y0),
                    media_box,
                );
            }
            if let Some(border) = &cell.borders.right {
                emit_border_line(
                    content,
                    border,
                    Point::new(cell_rect.x1, cell_rect.y0),
                    Point::new(cell_rect.x1, cell_rect.y1),
                    media_box,
                );
            }
            if let Some(border) = &cell.borders.bottom {
                emit_border_line(
                    content,
                    border,
                    Point::new(cell_rect.x0, cell_rect.y1),
                    Point::new(cell_rect.x1, cell_rect.y1),
                    media_box,
                );
            }
            if let Some(border) = &cell.borders.left {
                emit_border_line(
                    content,
                    border,
                    Point::new(cell_rect.x0, cell_rect.y0),
                    Point::new(cell_rect.x0, cell_rect.y1),
                    media_box,
                );
            }

            // Clip cell text to cell bounds and position cleanly with cell padding.
            content.save_state();
            if rw > 0.0 && rh > 0.0 {
                content.rect(rx, ry, rw, rh);
                content.clip_nonzero();
                content.end_path();
            }
            let mut positioned = cell.content.clone();
            let inner_x0 = cell_rect.x0 + cell.padding.left;
            let inner_y0 = cell_rect.y0 + cell.padding.top;
            let inner_x1 = (cell_rect.x1 - cell.padding.right).max(inner_x0);
            let inner_y1 = (cell_rect.y1 - cell.padding.bottom).max(inner_y0);
            positioned.bounds = Rect::new(inner_x0, inner_y0, inner_x1, inner_y1);
            positioned.transform = Affine::IDENTITY;
            serialize_text_block(
                content,
                &positioned,
                Affine::IDENTITY,
                media_box,
                font_name,
                cid_fonts,
            );
            content.restore_state();

            x += col_w;
        }
        y += row_h;
    }

    content.restore_state();
}

/// Returns `true` if `ch` can be encoded directly in WinAnsi (Windows-1252) without fallback.
fn is_winansi_char(ch: char) -> bool {
    matches!(
        ch,
        '\u{0020}'..='\u{007E}'
            | '\u{00A0}'..='\u{00FF}'
            | '\u{20AC}'
            | '\u{2018}'
            | '\u{2019}'
            | '\u{201C}'
            | '\u{201D}'
            | '\u{2022}'
            | '\u{2013}'
            | '\u{2014}'
            | '\u{2122}'
            | '\t'
            | '\n'
            | '\r'
    )
}

/// Converts a UTF-8 string into WinAnsi (Windows-1252) bytes for standard Type 1 fonts,
/// substituting unsupported code points with `'?'`.
fn encode_winansi(text: &str) -> Vec<u8> {
    let mut bytes = Vec::with_capacity(text.len());
    for ch in text.chars() {
        let b = match ch {
            '\u{0020}'..='\u{007E}' | '\u{00A0}'..='\u{00FF}' => ch as u8,
            '\u{20AC}' => 0x80,
            '\u{2018}' => 0x91,
            '\u{2019}' => 0x92,
            '\u{201C}' => 0x93,
            '\u{201D}' => 0x94,
            '\u{2022}' => 0x95,
            '\u{2013}' => 0x96,
            '\u{2014}' => 0x97,
            '\u{2122}' => 0x99,
            '\t' => b' ',
            _ => b'?',
        };
        bytes.push(b);
    }
    bytes
}

/// High-level PDF exporter combining byte-for-byte copying of [`PageState::Pristine`] pages
/// with surgical content-stream patching of [`PageState::Dirty`] pages.
#[derive(Debug, Default, Clone)]
pub struct PdfExporter;

impl PdfExporter {
    /// Creates a new [`PdfExporter`].
    #[must_use]
    pub fn new() -> Self {
        Self
    }

    /// Exports `doc` into an in-memory PDF byte vector according to `options`.
    pub fn export_to_bytes(
        &self,
        doc: &Document,
        options: &SaveOptions,
    ) -> Result<Vec<u8>, ExportError> {
        if doc.security.has_digital_signatures && !options.allow_invalidate_signatures {
            return Err(ExportError::SignatureInvalidationBlocked);
        }

        let all_pages_locally_pristine = !doc.source_bytes.is_empty()
            && doc.pages.iter().enumerate().all(|(i, p)| {
                p.state == PageState::Pristine
                    && p.source_page_index == Some(i)
                    && p.source_bytes_override.is_none()
                    && p.removed_origins.is_empty()
                    && p.suppressed_text_rects.is_empty()
                    && p.redacted_rects.is_empty()
            });

        let mut target_doc = if !doc.source_bytes.is_empty() {
            LopdfDocument::load_mem(&doc.source_bytes).map_err(|err| {
                ExportError::PatchFailed(format!("failed to parse source PDF: {err}"))
            })?
        } else {
            create_empty_lopdf_document()
        };

        let orig_page_ids: Vec<ObjectId> = target_doc.page_iter().collect();

        // Pristine byte-for-byte fast path when structure, order, rotations, and content are unchanged.
        if all_pages_locally_pristine && orig_page_ids.len() == doc.pages.len() {
            let rotations_unchanged =
                doc.pages
                    .iter()
                    .zip(orig_page_ids.iter())
                    .all(|(page, &obj_id)| {
                        let src_rot = page_rotation_degrees(&target_doc, obj_id);
                        src_rot == page.rotation.degrees()
                    });
            if rotations_unchanged {
                return Ok(doc.source_bytes.as_ref().clone());
            }
        }

        let pages_root_id = target_doc
            .catalog()
            .and_then(|c| c.get(b"Pages"))
            .and_then(Object::as_reference)
            .map_err(|err| {
                ExportError::PatchFailed(format!("source PDF is missing /Pages root: {err}"))
            })?;

        let mut external_cache: HashMap<usize, CachedExternalDoc> = HashMap::new();
        let mut used_orig_ids: HashSet<ObjectId> = HashSet::new();
        let mut new_kids: Vec<Object> = Vec::with_capacity(doc.pages.len());
        let mut page_obj_ids: Vec<ObjectId> = Vec::with_capacity(doc.pages.len());

        for page in &doc.pages {
            let page_obj_id = if let Some(ext_bytes) = &page.source_bytes_override {
                let src_idx = page.source_page_index.ok_or_else(|| {
                    ExportError::PatchFailed(
                        "merged external page is missing source_page_index".into(),
                    )
                })?;
                let cache_key = Arc::as_ptr(ext_bytes) as usize;
                let cached = match external_cache.entry(cache_key) {
                    std::collections::hash_map::Entry::Occupied(entry) => entry.into_mut(),
                    std::collections::hash_map::Entry::Vacant(entry) => {
                        let ext_doc = LopdfDocument::load_mem(ext_bytes).map_err(|err| {
                            ExportError::PatchFailed(format!(
                                "failed to parse external PDF for merge: {err}"
                            ))
                        })?;
                        let ext_page_ids = ext_doc.page_iter().collect();
                        entry.insert(CachedExternalDoc {
                            doc: ext_doc,
                            page_ids: ext_page_ids,
                            remapped: HashMap::new(),
                        })
                    }
                };
                let ext_page_id = *cached.page_ids.get(src_idx).ok_or_else(|| {
                    ExportError::PatchFailed(format!(
                        "external PDF page index {src_idx} out of bounds (len {})",
                        cached.page_ids.len()
                    ))
                })?;

                clone_external_page(
                    &cached.doc,
                    ext_page_id,
                    &mut target_doc,
                    pages_root_id,
                    &mut cached.remapped,
                )?
            } else if let Some(src_idx) = page.source_page_index {
                let orig_id = *orig_page_ids.get(src_idx).ok_or_else(|| {
                    ExportError::PatchFailed(format!(
                        "source page index {src_idx} out of bounds (len {})",
                        orig_page_ids.len()
                    ))
                })?;

                if used_orig_ids.insert(orig_id) {
                    materialize_inherited_page_attrs(&mut target_doc, orig_id);
                    if let Ok(dict) = target_doc.get_dictionary_mut(orig_id) {
                        dict.set("Parent", Object::Reference(pages_root_id));
                    }
                    orig_id
                } else {
                    let snapshot = target_doc.clone();
                    let mut remapped = HashMap::new();
                    clone_external_page(
                        &snapshot,
                        orig_id,
                        &mut target_doc,
                        pages_root_id,
                        &mut remapped,
                    )?
                }
            } else {
                let mb = page.media_box;
                let page_dict = dictionary! {
                    "Type" => "Page",
                    "Parent" => pages_root_id,
                    "MediaBox" => vec![
                        Object::Real(mb.x0 as f32),
                        Object::Real(mb.y0 as f32),
                        Object::Real(mb.x1 as f32),
                        Object::Real(mb.y1 as f32),
                    ],
                    "Resources" => Dictionary::new(),
                };
                target_doc.add_object(page_dict)
            };

            // Apply page rotation.
            if let Ok(page_dict) = target_doc.get_dictionary_mut(page_obj_id) {
                let deg = page.rotation.degrees();
                if deg == 0 {
                    page_dict.remove(b"Rotate");
                } else {
                    page_dict.set("Rotate", Object::Integer(i64::from(deg)));
                }
            }

            new_kids.push(Object::Reference(page_obj_id));
            page_obj_ids.push(page_obj_id);
        }

        // Surgically patch dirty pages.
        let patcher = SurgicalPatcher::new();
        let mut shared_std_fonts: HashMap<StandardFontVariant, ObjectId> = HashMap::new();
        let mut shared_ext_gstates: HashMap<(u8, u8), ObjectId> = HashMap::new();

        for (page, &page_obj_id) in doc.pages.iter().zip(page_obj_ids.iter()) {
            let needs_patch = page.state == PageState::Dirty
                || !page.removed_origins.is_empty()
                || !page.suppressed_text_rects.is_empty()
                || !page.redacted_rects.is_empty()
                || page.nodes.iter().any(SceneNode::is_dirty);

            if !needs_patch {
                if options.embed_piece_info && page_has_piece_info_nodes(page) {
                    write_page_piece_info(&mut target_doc, page_obj_id, page)?;
                }
                continue;
            }

            let mut dirty_image_ids = Vec::new();
            let mut std_font_variants = HashSet::new();
            let mut non_winansi_requests: Vec<NonWinAnsiRequest> = Vec::new();
            let mut seen_non_winansi = HashSet::new();
            collect_dirty_requirements(
                &page.nodes,
                false,
                &mut dirty_image_ids,
                &mut std_font_variants,
                &mut non_winansi_requests,
                &mut seen_non_winansi,
            );

            let mut image_names: HashMap<ImageResourceId, String> = HashMap::new();
            for img_id in dirty_image_ids {
                if image_names.contains_key(&img_id) {
                    continue;
                }
                let img_res = doc.resources.image(img_id).ok_or_else(|| {
                    ExportError::PatchFailed(format!(
                        "missing ImageResource for {img_id:?} on page {:?}",
                        page.id
                    ))
                })?;
                let xobj_id = embed_image_xobject(&mut target_doc, img_res)?;
                let name = format!("Im_EditPdf_{}", img_id.0);
                target_doc
                    .add_xobject(page_obj_id, name.as_bytes(), xobj_id)
                    .map_err(|err| {
                        ExportError::PatchFailed(format!(
                            "failed to register image XObject '{name}': {err}"
                        ))
                    })?;
                image_names.insert(img_id, name);
            }

            for variant in std_font_variants {
                let font_id = *shared_std_fonts.entry(variant).or_insert_with(|| {
                    let font_dict = dictionary! {
                        "Type" => "Font",
                        "Subtype" => "Type1",
                        "BaseFont" => variant.base_font(),
                        "Encoding" => "WinAnsiEncoding",
                    };
                    target_doc.add_object(font_dict)
                });
                add_font_to_page(
                    &mut target_doc,
                    page_obj_id,
                    variant.resource_name(),
                    font_id,
                )?;
            }

            let cid_fonts = if non_winansi_requests.is_empty() {
                CidFontMap::new()
            } else {
                embed_fallback_cid_fonts(&mut target_doc, page_obj_id, &non_winansi_requests)?
            };

            let mut ext_gstates: Vec<(u8, u8)> =
                collect_dirty_ext_gstates(page).into_iter().collect();
            ext_gstates.sort_unstable();
            for (fa, sa) in ext_gstates {
                let gs_id = *shared_ext_gstates.entry((fa, sa)).or_insert_with(|| {
                    let gs_dict = dictionary! {
                        "Type" => "ExtGState",
                        "ca" => Object::Real(f32::from(fa) / 255.0),
                        "CA" => Object::Real(f32::from(sa) / 255.0),
                    };
                    target_doc.add_object(gs_dict)
                });
                let gs_name = ext_gstate_name(fa, sa);
                add_ext_gstate_to_page(&mut target_doc, page_obj_id, &gs_name, gs_id)?;
            }

            let mut all_origins_to_remove = page.removed_origins.clone();
            collect_dirty_node_origins(&page.nodes, false, &mut all_origins_to_remove);

            let raw_stream = target_doc.get_page_content(page_obj_id);
            let active_box = page.crop_box.unwrap_or(page.media_box);
            patch_page_form_xobjects(
                &mut target_doc,
                page_obj_id,
                &raw_stream,
                &all_origins_to_remove,
                &page.suppressed_text_rects,
                active_box,
            )?;

            let patched_bytes = patcher.patch_content_stream_with_cids(
                &raw_stream,
                page,
                &doc.resources,
                &all_origins_to_remove,
                &image_names,
                DEFAULT_FONT_NAME,
                &cid_fonts,
            )?;

            let stream_id = target_doc.add_object(Stream::new(Dictionary::new(), patched_bytes));
            let page_dict = target_doc.get_dictionary_mut(page_obj_id).map_err(|err| {
                ExportError::PatchFailed(format!("failed to update page /Contents: {err}"))
            })?;
            page_dict.set("Contents", Object::Reference(stream_id));

            if options.embed_piece_info {
                write_page_piece_info(&mut target_doc, page_obj_id, page)?;
            }
        }

        // Update /Pages root dictionary with the new page list and count.
        let pages_dict = target_doc
            .get_dictionary_mut(pages_root_id)
            .map_err(|err| {
                ExportError::PatchFailed(format!("failed to update /Pages dictionary: {err}"))
            })?;
        pages_dict.set("Kids", Object::Array(new_kids));
        pages_dict.set("Count", Object::Integer(doc.pages.len() as i64));

        let mut out = Vec::new();
        target_doc.save_to(&mut out)?;
        Ok(out)
    }

    /// Exports `doc` to `path` on disk, performing an atomic write-and-rename when
    /// [`SaveOptions::atomic_write`] is `true`.
    pub fn export_to_path(
        &self,
        doc: &Document,
        path: &Path,
        options: &SaveOptions,
    ) -> Result<(), ExportError> {
        let bytes = self.export_to_bytes(doc, options)?;
        if options.atomic_write {
            let temp_path = path.with_extension("pdf.tmp");
            std::fs::write(&temp_path, &bytes)?;
            std::fs::rename(&temp_path, path)?;
        } else {
            std::fs::write(path, &bytes)?;
        }
        Ok(())
    }
}

struct CachedExternalDoc {
    doc: LopdfDocument,
    page_ids: Vec<ObjectId>,
    remapped: HashMap<ObjectId, ObjectId>,
}

fn create_empty_lopdf_document() -> LopdfDocument {
    let mut doc = LopdfDocument::with_version("1.7");
    let pages_id = doc.new_object_id();
    let pages_dict = dictionary! {
        "Type" => "Pages",
        "Kids" => Vec::<Object>::new(),
        "Count" => 0,
    };
    doc.objects.insert(pages_id, Object::Dictionary(pages_dict));
    let catalog_id = doc.add_object(dictionary! {
        "Type" => "Catalog",
        "Pages" => pages_id,
    });
    doc.trailer.set("Root", catalog_id);
    doc
}

fn page_rotation_degrees(doc: &LopdfDocument, page_id: ObjectId) -> u16 {
    let mut current = Some(page_id);
    let mut visited = 0;
    while let Some(id) = current {
        if visited > 32 {
            break;
        }
        visited += 1;
        let Ok(dict) = doc.get_dictionary(id) else {
            break;
        };
        if let Ok(rot) = dict.get(b"Rotate").and_then(Object::as_i64) {
            return rot.rem_euclid(360) as u16;
        }
        current = dict.get(b"Parent").and_then(Object::as_reference).ok();
    }
    0
}

fn materialize_inherited_page_attrs(doc: &mut LopdfDocument, page_id: ObjectId) {
    let mut inherited_media_box: Option<Object> = None;
    let mut inherited_resources: Option<Object> = None;

    {
        let Ok(page_dict) = doc.get_dictionary(page_id) else {
            return;
        };
        let needs_media_box = !page_dict.has(b"MediaBox");
        let needs_resources = !page_dict.has(b"Resources");
        if !needs_media_box && !needs_resources {
            return;
        }

        let mut parent = page_dict.get(b"Parent").and_then(Object::as_reference).ok();
        let mut depth = 0;
        while let Some(pid) = parent {
            if depth > 32 {
                break;
            }
            depth += 1;
            let Ok(pdict) = doc.get_dictionary(pid) else {
                break;
            };
            if needs_media_box
                && inherited_media_box.is_none()
                && let Ok(mb) = pdict.get(b"MediaBox")
            {
                inherited_media_box = Some(mb.clone());
            }
            if needs_resources
                && inherited_resources.is_none()
                && let Ok(res) = pdict.get(b"Resources")
            {
                inherited_resources = Some(res.clone());
            }
            parent = pdict.get(b"Parent").and_then(Object::as_reference).ok();
        }
    }

    if let Ok(page_dict) = doc.get_dictionary_mut(page_id) {
        if let Some(mb) = inherited_media_box {
            page_dict.set("MediaBox", mb);
        }
        if let Some(res) = inherited_resources {
            page_dict.set("Resources", res);
        }
    }
}

fn clone_external_page(
    src_doc: &LopdfDocument,
    src_page_id: ObjectId,
    dst_doc: &mut LopdfDocument,
    dst_pages_root_id: ObjectId,
    remapped: &mut HashMap<ObjectId, ObjectId>,
) -> Result<ObjectId, ExportError> {
    let src_page_dict = src_doc.get_dictionary(src_page_id).map_err(|err| {
        ExportError::PatchFailed(format!("external page {src_page_id:?} not found: {err}"))
    })?;

    // Collect inherited /MediaBox and /Resources from external ancestors before detaching /Parent.
    let mut inherited_media_box: Option<Object> = None;
    let mut inherited_resources: Option<Object> = None;
    if !src_page_dict.has(b"MediaBox") || !src_page_dict.has(b"Resources") {
        let mut parent = src_page_dict
            .get(b"Parent")
            .and_then(Object::as_reference)
            .ok();
        let mut depth = 0;
        while let Some(pid) = parent {
            if depth > 32 {
                break;
            }
            depth += 1;
            let Ok(pdict) = src_doc.get_dictionary(pid) else {
                break;
            };
            if !src_page_dict.has(b"MediaBox")
                && inherited_media_box.is_none()
                && let Ok(mb) = pdict.get(b"MediaBox")
            {
                inherited_media_box = Some(mb.clone());
            }
            if !src_page_dict.has(b"Resources")
                && inherited_resources.is_none()
                && let Ok(res) = pdict.get(b"Resources")
            {
                inherited_resources = Some(res.clone());
            }
            parent = pdict.get(b"Parent").and_then(Object::as_reference).ok();
        }
    }

    let new_page_id = dst_doc.new_object_id();
    // Reserve new_page_id so self/cyclic references resolve to it.
    remapped.insert(src_page_id, new_page_id);

    let mut cloned_dict = Dictionary::new();
    for (key, value) in src_page_dict {
        if key == b"Parent" {
            continue;
        }
        let cloned_val =
            clone_object_recursive(src_doc, value, dst_doc, dst_pages_root_id, remapped);
        cloned_dict.set(key.clone(), cloned_val);
    }

    if let Some(mb) = inherited_media_box {
        let cloned_mb = clone_object_recursive(src_doc, &mb, dst_doc, dst_pages_root_id, remapped);
        cloned_dict.set("MediaBox", cloned_mb);
    }
    if let Some(res) = inherited_resources {
        let cloned_res =
            clone_object_recursive(src_doc, &res, dst_doc, dst_pages_root_id, remapped);
        cloned_dict.set("Resources", cloned_res);
    }

    cloned_dict.set("Parent", Object::Reference(dst_pages_root_id));
    dst_doc
        .objects
        .insert(new_page_id, Object::Dictionary(cloned_dict));

    Ok(new_page_id)
}

fn clone_object_recursive(
    src_doc: &LopdfDocument,
    obj: &Object,
    dst_doc: &mut LopdfDocument,
    dst_pages_root_id: ObjectId,
    remapped: &mut HashMap<ObjectId, ObjectId>,
) -> Object {
    match obj {
        Object::Reference(src_id) => {
            if let Some(&dst_id) = remapped.get(src_id) {
                return Object::Reference(dst_id);
            }
            let Some(referenced) = src_doc.objects.get(src_id) else {
                return Object::Null;
            };
            // Never pull in the external document's /Pages tree.
            if let Ok(dict) = referenced.as_dict()
                && dict.has_type(b"Pages")
            {
                return Object::Reference(dst_pages_root_id);
            }

            let dst_id = dst_doc.new_object_id();
            remapped.insert(*src_id, dst_id);
            let cloned =
                clone_object_recursive(src_doc, referenced, dst_doc, dst_pages_root_id, remapped);
            dst_doc.objects.insert(dst_id, cloned);
            Object::Reference(dst_id)
        }
        Object::Array(items) => Object::Array(
            items
                .iter()
                .map(|item| {
                    clone_object_recursive(src_doc, item, dst_doc, dst_pages_root_id, remapped)
                })
                .collect(),
        ),
        Object::Dictionary(dict) => {
            let mut new_dict = Dictionary::new();
            for (k, v) in dict {
                if k == b"Parent" {
                    continue;
                }
                let cloned_v =
                    clone_object_recursive(src_doc, v, dst_doc, dst_pages_root_id, remapped);
                new_dict.set(k.clone(), cloned_v);
            }
            Object::Dictionary(new_dict)
        }
        Object::Stream(stream) => {
            let mut new_dict = Dictionary::new();
            for (k, v) in &stream.dict {
                let cloned_v =
                    clone_object_recursive(src_doc, v, dst_doc, dst_pages_root_id, remapped);
                new_dict.set(k.clone(), cloned_v);
            }
            let mut new_stream = Stream::new(new_dict, stream.content.clone());
            new_stream.allows_compression = stream.allows_compression;
            Object::Stream(new_stream)
        }
        other => other.clone(),
    }
}

struct NonWinAnsiRequest {
    ch: char,
    preferred_family: Option<String>,
    weight: u16,
    italic: bool,
}

fn collect_text_block_requirements(
    tb: &TextBlockNode,
    std_variants: &mut HashSet<StandardFontVariant>,
    non_winansi: &mut Vec<NonWinAnsiRequest>,
    seen_non_winansi: &mut HashSet<char>,
) {
    for paragraph in &tb.paragraphs {
        for run in &paragraph.runs {
            std_variants.insert(StandardFontVariant::from_style(&run.style));
            for ch in run.text.chars() {
                if !is_winansi_char(ch) && seen_non_winansi.insert(ch) {
                    non_winansi.push(NonWinAnsiRequest {
                        ch,
                        preferred_family: Some(run.style.font_family.clone()),
                        weight: if run.style.bold { 700 } else { 400 },
                        italic: run.style.italic,
                    });
                }
            }
        }
    }
}

fn collect_dirty_requirements(
    nodes: &[SceneNode],
    parent_dirty: bool,
    image_ids: &mut Vec<ImageResourceId>,
    std_variants: &mut HashSet<StandardFontVariant>,
    non_winansi: &mut Vec<NonWinAnsiRequest>,
    seen_non_winansi: &mut HashSet<char>,
) {
    for node in nodes {
        let is_dirty = parent_dirty || node.is_dirty();
        match node {
            SceneNode::Image(img) if is_dirty => image_ids.push(img.image_ref),
            SceneNode::TextBlock(tb) if is_dirty => {
                collect_text_block_requirements(tb, std_variants, non_winansi, seen_non_winansi);
            }
            SceneNode::Table(table) if is_dirty => {
                for row in &table.cells {
                    for cell in row {
                        collect_text_block_requirements(
                            &cell.content,
                            std_variants,
                            non_winansi,
                            seen_non_winansi,
                        );
                    }
                }
            }
            SceneNode::Group(group) => {
                collect_dirty_requirements(
                    &group.children,
                    is_dirty,
                    image_ids,
                    std_variants,
                    non_winansi,
                    seen_non_winansi,
                );
            }
            _ => {}
        }
    }
}

/// Attempts to resolve and embed compact subsetted Type0 CIDFonts (`Identity-H`) for
/// non-WinAnsi characters on `page_obj_id`. Any character that cannot be resolved in a
/// headless environment is silently omitted so serialization gracefully falls back to WinAnsi.
fn embed_fallback_cid_fonts(
    doc: &mut LopdfDocument,
    page_obj_id: ObjectId,
    requests: &[NonWinAnsiRequest],
) -> Result<CidFontMap, ExportError> {
    type FontGlyphGroup = (Arc<Vec<u8>>, Vec<(char, u16)>);
    let mut resolver = FallbackResolver::new();
    let mut grouped: HashMap<(String, u32), FontGlyphGroup> = HashMap::new();

    for req in requests {
        if let Ok(resolved) = resolver.resolve_char_with_data(
            req.ch,
            req.preferred_family.as_deref(),
            req.weight,
            req.italic,
        ) {
            let entry = grouped
                .entry((resolved.family, resolved.face_index))
                .or_insert_with(|| (resolved.font_data, Vec::new()));
            entry.1.push((req.ch, resolved.glyph_id));
        }
    }

    let mut cid_map = CidFontMap::new();
    for (idx, ((family, face_index), (font_data, char_glyphs))) in grouped.into_iter().enumerate() {
        let Ok(subset) = build_pdf_font_subset(&font_data, face_index, &char_glyphs, &family)
        else {
            continue;
        };

        let font_file_dict = dictionary! {
            "Length1" => subset.subset_bytes.len() as i64,
        };
        let font_file_id = doc.add_object(Stream::new(font_file_dict, subset.subset_bytes));

        let descriptor_dict = dictionary! {
            "Type" => "FontDescriptor",
            "FontName" => Object::Name(subset.base_font_name.as_bytes().to_vec()),
            "Flags" => 32,
            "FontBBox" => vec![(-500).into(), (-200).into(), 1000.into(), 900.into()],
            "ItalicAngle" => 0,
            "Ascent" => 800,
            "Descent" => -200,
            "CapHeight" => 700,
            "StemV" => 80,
            "FontFile2" => font_file_id,
        };
        let descriptor_id = doc.add_object(descriptor_dict);

        let cid_font_dict = dictionary! {
            "Type" => "Font",
            "Subtype" => "CIDFontType2",
            "BaseFont" => Object::Name(subset.base_font_name.as_bytes().to_vec()),
            "CIDSystemInfo" => dictionary! {
                "Registry" => Object::string_literal("Adobe"),
                "Ordering" => Object::string_literal("Identity"),
                "Supplement" => 0,
            },
            "FontDescriptor" => descriptor_id,
            "DW" => 600,
            "CIDToGIDMap" => "Identity",
        };
        let cid_font_id = doc.add_object(cid_font_dict);

        let to_unicode_id = doc.add_object(Stream::new(Dictionary::new(), subset.to_unicode_cmap));

        let type0_dict = dictionary! {
            "Type" => "Font",
            "Subtype" => "Type0",
            "BaseFont" => Object::Name(subset.base_font_name.as_bytes().to_vec()),
            "Encoding" => "Identity-H",
            "DescendantFonts" => vec![Object::Reference(cid_font_id)],
            "ToUnicode" => to_unicode_id,
        };
        let type0_id = doc.add_object(type0_dict);

        let res_name = format!("F_EditPdf_CID_{idx}");
        add_font_to_page(doc, page_obj_id, &res_name, type0_id)?;

        for (ch, cid) in subset.char_to_cid {
            cid_map.insert(ch, (res_name.clone(), cid));
        }
    }

    Ok(cid_map)
}

fn embed_image_xobject(
    doc: &mut LopdfDocument,
    img: &editpdf_model::ImageResource,
) -> Result<ObjectId, ExportError> {
    let is_jpeg = img.mime_type == "image/jpeg"
        || (img.data.len() >= 2 && img.data[0] == 0xFF && img.data[1] == 0xD8);

    if is_jpeg {
        let dict = dictionary! {
            "Type" => "XObject",
            "Subtype" => "Image",
            "Width" => i64::from(img.width),
            "Height" => i64::from(img.height),
            "ColorSpace" => "DeviceRGB",
            "BitsPerComponent" => 8,
            "Filter" => "DCTDecode",
        };
        let stream = Stream::new(dict, img.data.as_ref().clone()).with_compression(false);
        return Ok(doc.add_object(stream));
    }

    if img.mime_type == "image/jp2" {
        let dict = dictionary! {
            "Type" => "XObject",
            "Subtype" => "Image",
            "Width" => i64::from(img.width),
            "Height" => i64::from(img.height),
            "ColorSpace" => "DeviceRGB",
            "BitsPerComponent" => 8,
            "Filter" => "JPXDecode",
        };
        let stream = Stream::new(dict, img.data.as_ref().clone()).with_compression(false);
        return Ok(doc.add_object(stream));
    }

    if img.mime_type == "image/x-raw-rgb" {
        let dict = dictionary! {
            "Type" => "XObject",
            "Subtype" => "Image",
            "Width" => i64::from(img.width),
            "Height" => i64::from(img.height),
            "ColorSpace" => "DeviceRGB",
            "BitsPerComponent" => 8,
        };
        let stream = Stream::new(dict, img.data.as_ref().clone());
        return Ok(doc.add_object(stream));
    }

    if img.mime_type == "image/x-raw-rgba" {
        let pixel_count = (img.width as usize).saturating_mul(img.height as usize);
        let expected_len = pixel_count.saturating_mul(4);
        if img.data.len() < expected_len {
            return Err(ExportError::PatchFailed(format!(
                "raw RGBA image buffer too short: expected {expected_len}, got {}",
                img.data.len()
            )));
        }

        let mut rgb = Vec::with_capacity(pixel_count * 3);
        let mut alpha = Vec::with_capacity(pixel_count);
        for chunk in img.data[..expected_len].as_chunks::<4>().0 {
            rgb.push(chunk[0]);
            rgb.push(chunk[1]);
            rgb.push(chunk[2]);
            alpha.push(chunk[3]);
        }

        let smask_dict = dictionary! {
            "Type" => "XObject",
            "Subtype" => "Image",
            "Width" => i64::from(img.width),
            "Height" => i64::from(img.height),
            "ColorSpace" => "DeviceGray",
            "BitsPerComponent" => 8,
        };
        let smask_id = doc.add_object(Stream::new(smask_dict, alpha));

        let dict = dictionary! {
            "Type" => "XObject",
            "Subtype" => "Image",
            "Width" => i64::from(img.width),
            "Height" => i64::from(img.height),
            "ColorSpace" => "DeviceRGB",
            "BitsPerComponent" => 8,
            "SMask" => smask_id,
        };
        return Ok(doc.add_object(Stream::new(dict, rgb)));
    }

    Err(ExportError::UnsupportedFeature(format!(
        "unsupported image MIME type '{}' for PDF embedding; provide JPEG, JP2, or raw RGB/RGBA",
        img.mime_type
    )))
}

fn add_font_to_page(
    doc: &mut LopdfDocument,
    page_id: ObjectId,
    font_name: &str,
    font_obj_id: ObjectId,
) -> Result<(), ExportError> {
    let font_dict_ref: Option<ObjectId> = {
        let resources = doc
            .get_or_create_resources(page_id)
            .and_then(Object::as_dict_mut)
            .map_err(|err| {
                ExportError::PatchFailed(format!("failed to access page /Resources: {err}"))
            })?;

        if !resources.has(b"Font") {
            resources.set("Font", Dictionary::new());
        }

        match resources.get(b"Font") {
            Ok(Object::Reference(id)) => Some(*id),
            _ => None,
        }
    };

    if let Some(mut font_dict_id) = font_dict_ref {
        while let Ok(Object::Reference(next_id)) = doc.get_object(font_dict_id) {
            font_dict_id = *next_id;
        }
        let font_dict = doc.get_dictionary_mut(font_dict_id).map_err(|err| {
            ExportError::PatchFailed(format!("failed to resolve /Font dictionary: {err}"))
        })?;
        font_dict.set(font_name.as_bytes(), Object::Reference(font_obj_id));
    } else {
        let resources = doc
            .get_or_create_resources(page_id)
            .and_then(Object::as_dict_mut)
            .map_err(|err| {
                ExportError::PatchFailed(format!("failed to access page /Resources: {err}"))
            })?;
        let font_dict = resources
            .get_mut(b"Font")
            .and_then(Object::as_dict_mut)
            .map_err(|err| {
                ExportError::PatchFailed(format!("failed to access /Font dictionary: {err}"))
            })?;
        font_dict.set(font_name.as_bytes(), Object::Reference(font_obj_id));
    }

    Ok(())
}

fn add_ext_gstate_to_page(
    doc: &mut LopdfDocument,
    page_id: ObjectId,
    gs_name: &str,
    gs_obj_id: ObjectId,
) -> Result<(), ExportError> {
    let gs_dict_ref: Option<ObjectId> = {
        let resources = doc
            .get_or_create_resources(page_id)
            .and_then(Object::as_dict_mut)
            .map_err(|err| {
                ExportError::PatchFailed(format!("failed to access page /Resources: {err}"))
            })?;

        if !resources.has(b"ExtGState") {
            resources.set("ExtGState", Dictionary::new());
        }

        match resources.get(b"ExtGState") {
            Ok(Object::Reference(id)) => Some(*id),
            _ => None,
        }
    };

    if let Some(mut gs_dict_id) = gs_dict_ref {
        while let Ok(Object::Reference(next_id)) = doc.get_object(gs_dict_id) {
            gs_dict_id = *next_id;
        }
        let gs_dict = doc.get_dictionary_mut(gs_dict_id).map_err(|err| {
            ExportError::PatchFailed(format!("failed to resolve /ExtGState dictionary: {err}"))
        })?;
        gs_dict.set(gs_name.as_bytes(), Object::Reference(gs_obj_id));
    } else {
        let resources = doc
            .get_or_create_resources(page_id)
            .and_then(Object::as_dict_mut)
            .map_err(|err| {
                ExportError::PatchFailed(format!("failed to access page /Resources: {err}"))
            })?;
        let gs_dict = resources
            .get_mut(b"ExtGState")
            .and_then(Object::as_dict_mut)
            .map_err(|err| {
                ExportError::PatchFailed(format!("failed to access /ExtGState dictionary: {err}"))
            })?;
        gs_dict.set(gs_name.as_bytes(), Object::Reference(gs_obj_id));
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use editpdf_model::{
        AddNodeCommand, AnchorPoint, DeleteNodeCommand, DeletePageCommand, EditTextCommand,
        EditableSubpath, InsertPageCommand, NodeId, PageId, Paragraph, ReflowMode,
        ReorderPageCommand, RotatePageCommand, StrokeStyle, TextRun, TextStyle,
    };

    use super::*;

    fn build_sample_pdf_bytes(page_count: usize, with_annots: bool) -> Vec<u8> {
        let mut pdf = LopdfDocument::with_version("1.7");
        let pages_id = pdf.new_object_id();
        let font_id = pdf.add_object(dictionary! {
            "Type" => "Font",
            "Subtype" => "Type1",
            "BaseFont" => "Helvetica",
        });

        let mut kids = Vec::new();
        for i in 0..page_count {
            let stream_text = format!("q\nBT /F1 12 Tf 72 720 Td (Page {}) Tj ET\nQ\n", i + 1);
            let content_id =
                pdf.add_object(Stream::new(Dictionary::new(), stream_text.into_bytes()));
            let resources = dictionary! {
                "Font" => dictionary! {
                    "F1" => font_id,
                },
            };
            let mut page_dict = dictionary! {
                "Type" => "Page",
                "Parent" => pages_id,
                "MediaBox" => vec![0.into(), 0.into(), 595.into(), 842.into()],
                "Resources" => resources,
                "Contents" => content_id,
            };
            if with_annots {
                let annot_id = pdf.add_object(dictionary! {
                    "Type" => "Annot",
                    "Subtype" => "Text",
                    "Rect" => vec![10.into(), 10.into(), 30.into(), 30.into()],
                    "Contents" => Object::string_literal("Keep me"),
                });
                page_dict.set("Annots", Object::Array(vec![Object::Reference(annot_id)]));
            }
            let page_id = pdf.add_object(page_dict);
            kids.push(Object::Reference(page_id));
        }

        let pages_dict = dictionary! {
            "Type" => "Pages",
            "Kids" => kids,
            "Count" => page_count as i64,
        };
        pdf.objects.insert(pages_id, Object::Dictionary(pages_dict));
        let catalog_id = pdf.add_object(dictionary! {
            "Type" => "Catalog",
            "Pages" => pages_id,
        });
        pdf.trailer.set("Root", catalog_id);

        let mut out = Vec::new();
        pdf.save_to(&mut out).expect("save sample PDF");
        out
    }

    fn model_from_sample_pdf(bytes: Vec<u8>, page_count: usize) -> Document {
        let mut doc = Document::new(Arc::new(bytes));
        for i in 0..page_count {
            let page =
                Page::new_from_source(PageId((i + 1) as u64), i, Rect::new(0.0, 0.0, 595.0, 842.0));
            doc.pages.push(page);
        }
        doc
    }

    #[test]
    fn signature_invalidation_is_blocked_unless_explicitly_allowed() {
        let mut doc = Document::new_empty();
        doc.security.has_digital_signatures = true;

        let exporter = PdfExporter;
        let default_opts = SaveOptions::default();
        assert!(default_opts.embed_piece_info);
        assert!(default_opts.atomic_write);
        assert!(!default_opts.allow_invalidate_signatures);

        let err = exporter
            .export_to_bytes(&doc, &default_opts)
            .expect_err("signed document must block export by default");
        assert!(matches!(err, ExportError::SignatureInvalidationBlocked));

        let allow_opts = SaveOptions {
            allow_invalidate_signatures: true,
            ..SaveOptions::default()
        };
        let bytes = exporter
            .export_to_bytes(&doc, &allow_opts)
            .expect("empty document exports cleanly once signature invalidation is allowed");
        let reloaded = LopdfDocument::load_mem(&bytes).expect("valid PDF");
        assert_eq!(reloaded.get_pages().len(), 0);
    }

    #[test]
    fn pristine_round_trip_returns_identical_bytes() {
        let orig_bytes = build_sample_pdf_bytes(2, false);
        let doc = model_from_sample_pdf(orig_bytes.clone(), 2);

        let exporter = PdfExporter::new();
        let exported = exporter
            .export_to_bytes(&doc, &SaveOptions::default())
            .expect("pristine export should succeed");

        assert_eq!(exported, orig_bytes);
    }

    #[test]
    fn reorder_rotate_insert_and_delete_produce_valid_pdf() {
        let orig_bytes = build_sample_pdf_bytes(3, false);
        let mut doc = model_from_sample_pdf(orig_bytes, 3);

        // Reorder page 0 -> index 2: [P2, P3, P1]
        doc.execute_command(Box::new(ReorderPageCommand::new(0, 2)))
            .expect("reorder");
        // Rotate P2 by 90 deg
        doc.execute_command(Box::new(RotatePageCommand::new(PageId(2), 1)))
            .expect("rotate");
        // Insert blank page at index 1: [P2, Blank, P3, P1]
        let blank = Page::new_blank(doc.next_page_id(), Rect::new(0.0, 0.0, 612.0, 792.0));
        doc.execute_command(Box::new(InsertPageCommand::new(1, blank)))
            .expect("insert blank");
        // Delete P3 (index 2): [P2, Blank, P1]
        doc.execute_command(Box::new(DeletePageCommand::new(2)))
            .expect("delete page");

        let exported = PdfExporter::new()
            .export_to_bytes(&doc, &SaveOptions::default())
            .expect("hybrid export should succeed");

        let reloaded = LopdfDocument::load_mem(&exported).expect("reloaded PDF must be valid");
        let page_ids: Vec<ObjectId> = reloaded.page_iter().collect();
        assert_eq!(page_ids.len(), 3);
        assert_eq!(page_rotation_degrees(&reloaded, page_ids[0]), 90);
        assert_eq!(page_rotation_degrees(&reloaded, page_ids[1]), 0);
        assert_eq!(page_rotation_degrees(&reloaded, page_ids[2]), 0);
    }

    #[test]
    fn dirty_page_patches_stream_and_preserves_annots() {
        let orig_bytes = build_sample_pdf_bytes(1, true);
        let mut doc = model_from_sample_pdf(orig_bytes, 1);

        // Seed a node with StreamOrigin pointing to the original `Tj` (draw op 0) and delete it.
        let existing_node = SceneNode::TextBlock(TextBlockNode {
            id: NodeId(1),
            origin: Some(StreamOrigin {
                content_stream_index: 0,
                op_range: 0..1,
                xobject_path: Vec::new(),
            }),
            extra_origins: Vec::new(),
            dirty: false,
            bounds: Rect::new(72.0, 100.0, 200.0, 120.0),
            transform: Affine::IDENTITY,
            paragraphs: vec![Paragraph {
                runs: vec![TextRun {
                    text: String::from("Page 1"),
                    style: TextStyle::default(),
                }],
                ..Paragraph::default()
            }],
            reflow_mode: ReflowMode::AutoWrap,
        });
        doc.page_mut(PageId(1)).unwrap().nodes.push(existing_node);
        doc.execute_command(Box::new(DeleteNodeCommand::new(PageId(1), NodeId(1))))
            .expect("delete original text node");

        // Add a new VectorPathNode.
        let rect_node = SceneNode::VectorPath(VectorPathNode {
            id: doc.next_node_id(),
            origin: None,
            dirty: true,
            subpaths: vec![EditableSubpath {
                points: vec![
                    AnchorPoint::corner(Point::new(50.0, 50.0)),
                    AnchorPoint::corner(Point::new(150.0, 50.0)),
                    AnchorPoint::corner(Point::new(150.0, 120.0)),
                    AnchorPoint::corner(Point::new(50.0, 120.0)),
                ],
                closed: true,
            }],
            fill: Some(Paint::Solid(Color::rgb(255, 0, 0))),
            stroke: Some(StrokeStyle::default()),
            transform: Affine::IDENTITY,
            clip_path: None,
        });
        doc.execute_command(Box::new(AddNodeCommand::new(PageId(1), rect_node)))
            .expect("add vector path");

        // Add a new TextBlockNode.
        let text_node = SceneNode::TextBlock(TextBlockNode {
            id: doc.next_node_id(),
            origin: None,
            extra_origins: Vec::new(),
            dirty: true,
            bounds: Rect::new(80.0, 200.0, 300.0, 240.0),
            transform: Affine::IDENTITY,
            paragraphs: vec![Paragraph {
                runs: vec![TextRun {
                    text: String::from("Edited Hello"),
                    style: TextStyle::default(),
                }],
                ..Paragraph::default()
            }],
            reflow_mode: ReflowMode::AutoWrap,
        });
        doc.execute_command(Box::new(AddNodeCommand::new(PageId(1), text_node)))
            .expect("add text block");

        let exported = PdfExporter::new()
            .export_to_bytes(&doc, &SaveOptions::default())
            .expect("dirty page export should succeed");

        let reloaded = LopdfDocument::load_mem(&exported).expect("reloaded PDF must be valid");
        let page_ids: Vec<ObjectId> = reloaded.page_iter().collect();
        assert_eq!(page_ids.len(), 1);

        // Verify /Annots were preserved.
        let annots = reloaded
            .get_page_annotations(page_ids[0])
            .expect("annotations should exist");
        assert_eq!(annots.len(), 1);

        // Verify original `Page 1` Tj was suppressed and new `Edited Hello` + path ops are present.
        let content_bytes = reloaded.get_page_content(page_ids[0]);
        let content_str = String::from_utf8_lossy(&content_bytes);
        assert!(
            !content_str.contains("(Page 1)"),
            "suppressed original text should be removed, got:\n{content_str}"
        );
        assert!(
            content_str.contains("Edited Hello"),
            "new text should be present, got:\n{content_str}"
        );
        assert!(
            content_str.contains("B"),
            "filled+stroked vector path operator should be present, got:\n{content_str}"
        );
    }

    #[test]
    fn styled_multiline_text_export_registers_helvetica_variants_and_underlines() {
        let mut doc = Document::new_empty();
        let page = Page::new_blank(PageId(1), Rect::new(0.0, 0.0, 595.0, 842.0));
        doc.pages.push(page);

        let styled_node = SceneNode::TextBlock(TextBlockNode {
            id: NodeId(1),
            origin: None,
            extra_origins: Vec::new(),
            dirty: true,
            bounds: Rect::new(72.0, 100.0, 260.0, 260.0),
            transform: Affine::IDENTITY,
            paragraphs: vec![
                Paragraph {
                    runs: vec![
                        TextRun {
                            text: String::from("Bold heading "),
                            style: TextStyle {
                                bold: true,
                                font_size: 14.0,
                                ..TextStyle::default()
                            },
                        },
                        TextRun {
                            text: String::from(
                                "and italic underlined text that wraps cleanly across lines",
                            ),
                            style: TextStyle {
                                italic: true,
                                underline: true,
                                font_size: 12.0,
                                ..TextStyle::default()
                            },
                        },
                    ],
                    alignment: TextAlign::Right,
                    ..Paragraph::default()
                },
                Paragraph {
                    runs: vec![TextRun {
                        text: String::from("BoldItalic summary"),
                        style: TextStyle {
                            bold: true,
                            italic: true,
                            font_size: 11.0,
                            ..TextStyle::default()
                        },
                    }],
                    alignment: TextAlign::Center,
                    ..Paragraph::default()
                },
            ],
            reflow_mode: ReflowMode::AutoWrap,
        });

        doc.execute_command(Box::new(AddNodeCommand::new(PageId(1), styled_node)))
            .expect("add styled text block");

        let exported = PdfExporter::new()
            .export_to_bytes(&doc, &SaveOptions::default())
            .expect("styled text export should succeed");

        let reloaded = LopdfDocument::load_mem(&exported).expect("exported PDF must reload");
        let page_ids: Vec<ObjectId> = reloaded.page_iter().collect();
        assert_eq!(page_ids.len(), 1);

        let (resources_opt, _) = reloaded
            .get_page_resources(page_ids[0])
            .expect("page resources");
        let resources = resources_opt.expect("page must have /Resources");
        let font_dict = match resources.get(b"Font").expect("page must have /Font") {
            Object::Reference(id) => reloaded
                .get_dictionary(*id)
                .expect("referenced /Font dictionary must exist"),
            Object::Dictionary(d) => d,
            other => panic!("unexpected /Font object: {other:?}"),
        };

        assert!(font_dict.has(BOLD_FONT_NAME.as_bytes()));
        assert!(font_dict.has(ITALIC_FONT_NAME.as_bytes()));
        assert!(font_dict.has(BOLD_ITALIC_FONT_NAME.as_bytes()));

        let content_bytes = reloaded.get_page_content(page_ids[0]);
        let content_str = String::from_utf8_lossy(&content_bytes);
        assert!(content_str.contains("/F_EditPdf_HelvB"));
        assert!(content_str.contains("/F_EditPdf_HelvI"));
        assert!(content_str.contains("/F_EditPdf_HelvBI"));
        // Underline stroke emits move_to (`m`), line_to (`l`), and stroke (`S`).
        assert!(
            content_str.lines().any(|line| line.trim() == "S"),
            "underline stroke operator 'S' should be present, got:\n{content_str}"
        );
    }

    #[test]
    fn piece_info_written_when_enabled_and_omitted_when_disabled() {
        use editpdf_model::{BorderStyle, CellBorders, CellPadding, TableCell};

        let mut doc = Document::new_empty();
        let page = Page::new_blank(PageId(1), Rect::new(0.0, 0.0, 595.0, 842.0));
        doc.pages.push(page);

        let text_node = SceneNode::TextBlock(TextBlockNode {
            id: NodeId(1),
            origin: None,
            extra_origins: Vec::new(),
            dirty: true,
            bounds: Rect::new(50.0, 60.0, 250.0, 100.0),
            transform: Affine::IDENTITY,
            paragraphs: vec![
                Paragraph {
                    runs: vec![TextRun {
                        text: String::from("Line One"),
                        style: TextStyle {
                            font_size: 14.0,
                            bold: true,
                            italic: false,
                            underline: true,
                            color: Color::rgb(10, 20, 30),
                            ..TextStyle::default()
                        },
                    }],
                    ..Paragraph::default()
                },
                Paragraph {
                    runs: vec![TextRun {
                        text: String::from("Line Two"),
                        style: TextStyle::default(),
                    }],
                    ..Paragraph::default()
                },
            ],
            reflow_mode: ReflowMode::AutoWrap,
        });
        doc.execute_command(Box::new(AddNodeCommand::new(PageId(1), text_node)))
            .expect("add text block");

        let cell_tb = TextBlockNode {
            id: NodeId(100),
            origin: None,
            extra_origins: Vec::new(),
            dirty: true,
            bounds: Rect::ZERO,
            transform: Affine::IDENTITY,
            paragraphs: vec![Paragraph {
                runs: vec![TextRun {
                    text: String::from("Cell A1"),
                    style: TextStyle::default(),
                }],
                ..Paragraph::default()
            }],
            reflow_mode: ReflowMode::AutoWrap,
        };
        let table_node = SceneNode::Table(TableNode {
            id: NodeId(2),
            origins: Vec::new(),
            dirty: true,
            bounds: Rect::new(50.0, 140.0, 170.0, 180.0),
            col_widths: vec![120.0],
            row_heights: vec![40.0],
            cells: vec![vec![TableCell {
                content: cell_tb,
                rowspan: 1,
                colspan: 1,
                borders: CellBorders::all(BorderStyle {
                    width: 1.5,
                    color: Color::BLACK,
                }),
                fill: Some(Color::rgb(240, 240, 240)),
                padding: CellPadding::default(),
            }]],
        });
        doc.execute_command(Box::new(AddNodeCommand::new(PageId(1), table_node)))
            .expect("add table node");

        let exporter = PdfExporter::new();

        // Enabled: /PieceInfo -> /EditPDF -> /Private -> /Version 1, /Nodes [TextBlock, Table]
        let bytes_enabled = exporter
            .export_to_bytes(
                &doc,
                &SaveOptions {
                    embed_piece_info: true,
                    ..SaveOptions::default()
                },
            )
            .expect("export with piece_info enabled");
        let reloaded = LopdfDocument::load_mem(&bytes_enabled).expect("reload PDF");
        let page_id = reloaded.page_iter().next().expect("page 0");
        let page_dict = reloaded.get_dictionary(page_id).expect("page dict");
        let piece_info = page_dict
            .get(b"PieceInfo")
            .and_then(Object::as_dict)
            .expect("/PieceInfo must exist");
        let editpdf = piece_info
            .get(b"EditPDF")
            .and_then(Object::as_dict)
            .expect("/EditPDF must exist");
        assert!(editpdf.has(b"LastModified"));
        let private = editpdf
            .get(b"Private")
            .and_then(Object::as_dict)
            .expect("/Private must exist");
        assert_eq!(
            private.get(b"Version").and_then(Object::as_i64).ok(),
            Some(1)
        );
        let nodes = private
            .get(b"Nodes")
            .and_then(Object::as_array)
            .expect("/Nodes must be an array");
        assert_eq!(nodes.len(), 2);

        // Disabled: /PieceInfo must be omitted.
        let bytes_disabled = exporter
            .export_to_bytes(
                &doc,
                &SaveOptions {
                    embed_piece_info: false,
                    ..SaveOptions::default()
                },
            )
            .expect("export with piece_info disabled");
        let reloaded_disabled =
            LopdfDocument::load_mem(&bytes_disabled).expect("reload PDF without piece_info");
        let page_id_disabled = reloaded_disabled.page_iter().next().expect("page 0");
        let page_dict_disabled = reloaded_disabled
            .get_dictionary(page_id_disabled)
            .expect("page dict");
        assert!(!page_dict_disabled.has(b"PieceInfo"));
    }

    #[test]
    fn dirty_table_and_cubic_bezier_export_produce_valid_reloadable_pdf() {
        use editpdf_model::{BorderStyle, CellBorders, CellPadding, TableCell};

        let mut doc = Document::new_empty();
        let page = Page::new_blank(PageId(1), Rect::new(0.0, 0.0, 595.0, 842.0));
        doc.pages.push(page);

        let multiline_cell = TableCell {
            content: TextBlockNode {
                id: NodeId(200),
                origin: None,
                extra_origins: Vec::new(),
                dirty: true,
                bounds: Rect::ZERO,
                transform: Affine::IDENTITY,
                paragraphs: vec![
                    Paragraph {
                        runs: vec![TextRun {
                            text: String::from("Header"),
                            style: TextStyle {
                                bold: true,
                                font_size: 11.0,
                                ..TextStyle::default()
                            },
                        }],
                        ..Paragraph::default()
                    },
                    Paragraph {
                        runs: vec![TextRun {
                            text: String::from("Subline"),
                            style: TextStyle::default(),
                        }],
                        ..Paragraph::default()
                    },
                ],
                reflow_mode: ReflowMode::AutoWrap,
            },
            rowspan: 1,
            colspan: 1,
            borders: CellBorders {
                top: Some(BorderStyle {
                    width: 1.0,
                    color: Color::rgb(0, 0, 0),
                }),
                right: Some(BorderStyle {
                    width: 0.75,
                    color: Color::rgb(64, 64, 64),
                }),
                bottom: Some(BorderStyle {
                    width: 1.5,
                    color: Color::rgb(0, 0, 128),
                }),
                left: Some(BorderStyle {
                    width: 0.75,
                    color: Color::rgb(64, 64, 64),
                }),
            },
            fill: Some(Color::rgb(230, 240, 255)),
            padding: CellPadding::uniform(4.0),
        };

        let table = SceneNode::Table(TableNode {
            id: NodeId(10),
            origins: Vec::new(),
            dirty: true,
            bounds: Rect::new(60.0, 80.0, 220.0, 140.0),
            col_widths: vec![160.0],
            row_heights: vec![60.0],
            cells: vec![vec![multiline_cell]],
        });
        doc.execute_command(Box::new(AddNodeCommand::new(PageId(1), table)))
            .expect("add table");

        let bezier = SceneNode::VectorPath(VectorPathNode {
            id: NodeId(11),
            origin: None,
            dirty: true,
            subpaths: vec![EditableSubpath {
                points: vec![
                    AnchorPoint::smooth(
                        Point::new(100.0, 250.0),
                        None,
                        Some(Point::new(140.0, 200.0)),
                    ),
                    AnchorPoint::smooth(
                        Point::new(260.0, 250.0),
                        Some(Point::new(220.0, 300.0)),
                        None,
                    ),
                ],
                closed: false,
            }],
            fill: Some(Paint::Solid(Color::rgb(255, 220, 180))),
            stroke: Some(StrokeStyle {
                paint: Paint::Solid(Color::rgb(20, 80, 160)),
                width: 2.0,
                line_cap: LineCap::Round,
                line_join: LineJoin::Round,
                miter_limit: 4.0,
                dash_pattern: vec![6.0, 3.0],
                dash_offset: 1.0,
            }),
            transform: Affine::IDENTITY,
            clip_path: None,
        });
        doc.execute_command(Box::new(AddNodeCommand::new(PageId(1), bezier)))
            .expect("add cubic bezier");

        let exported = PdfExporter::new()
            .export_to_bytes(&doc, &SaveOptions::default())
            .expect("export table + bezier");

        let reloaded = LopdfDocument::load_mem(&exported).expect("reloaded PDF must be valid");
        let page_id = reloaded.page_iter().next().expect("page 0");
        let content_bytes = reloaded.get_page_content(page_id);
        let content_str = String::from_utf8_lossy(&content_bytes);

        assert!(content_str.contains("Header"));
        assert!(content_str.contains("Subline"));
        // Cubic Bézier operator `c`, dash pattern `d`, and fill+stroke `B`.
        assert!(
            content_str.contains(" c\n") || content_str.contains(" c "),
            "cubic bezier operator 'c' should be present, got:\n{content_str}"
        );
        assert!(
            content_str.contains("] 1 d"),
            "dash pattern operator 'd' should be present, got:\n{content_str}"
        );
        assert!(
            content_str.lines().any(|line| line.trim() == "B"),
            "fill+stroke operator 'B' should be present, got:\n{content_str}"
        );
    }

    #[test]
    fn text_edit_surgically_removes_old_text_without_white_cover_and_restores_on_undo() {
        let orig_bytes = build_sample_pdf_bytes(1, false);
        let mut doc = model_from_sample_pdf(orig_bytes, 1);

        let pdf_backed_text = SceneNode::TextBlock(TextBlockNode {
            id: NodeId(1),
            origin: Some(StreamOrigin {
                content_stream_index: 0,
                op_range: 0..1,
                xobject_path: Vec::new(),
            }),
            extra_origins: Vec::new(),
            dirty: false,
            bounds: Rect::new(72.0, 100.0, 200.0, 120.0),
            transform: Affine::IDENTITY,
            paragraphs: vec![Paragraph {
                runs: vec![TextRun {
                    text: String::from("Page 1"),
                    style: TextStyle::default(),
                }],
                ..Paragraph::default()
            }],
            reflow_mode: ReflowMode::AutoWrap,
        });
        doc.page_mut(PageId(1))
            .expect("page 1 exists")
            .nodes
            .push(pdf_backed_text);

        doc.execute_command(Box::new(EditTextCommand::new(
            PageId(1),
            NodeId(1),
            vec![Paragraph {
                runs: vec![TextRun {
                    text: String::from("Updated Text"),
                    style: TextStyle::default(),
                }],
                ..Paragraph::default()
            }],
        )))
        .expect("edit text should succeed");

        assert!(
            doc.page(PageId(1))
                .expect("page 1 exists")
                .redacted_rects
                .is_empty(),
            "normal text edit must not emit opaque white redaction rects"
        );
        assert_eq!(
            doc.page(PageId(1))
                .expect("page 1 exists")
                .suppressed_text_rects
                .len(),
            1
        );

        let exported = PdfExporter::new()
            .export_to_bytes(&doc, &SaveOptions::default())
            .expect("export after text edit should succeed");

        let reloaded = LopdfDocument::load_mem(&exported).expect("reloaded PDF must be valid");
        let page_id = reloaded.page_iter().next().expect("page 0");
        let content_bytes = reloaded.get_page_content(page_id);
        let content_str = String::from_utf8_lossy(&content_bytes);

        assert!(
            !content_str.contains("1 1 1 rg"),
            "no white fill cover rectangle should be emitted, got:\n{content_str}"
        );
        assert!(
            !content_str.contains("(Page 1)"),
            "original text operator should be surgically suppressed, got:\n{content_str}"
        );
        assert!(
            content_str.contains("Updated Text"),
            "updated text should be present, got:\n{content_str}"
        );

        doc.undo().expect("undo should succeed");
        assert!(
            doc.page(PageId(1))
                .expect("page 1 exists")
                .suppressed_text_rects
                .is_empty()
        );
    }

    #[test]
    fn translucent_vector_fill_registers_ext_gstate_and_emits_gs_operator() {
        let mut doc = Document::new_empty();
        let page = Page::new_blank(PageId(1), Rect::new(0.0, 0.0, 595.0, 842.0));
        doc.pages.push(page);

        let highlight_node = SceneNode::VectorPath(VectorPathNode {
            id: NodeId(1),
            origin: None,
            dirty: true,
            subpaths: vec![EditableSubpath {
                points: vec![
                    AnchorPoint::corner(Point::new(72.0, 100.0)),
                    AnchorPoint::corner(Point::new(220.0, 100.0)),
                    AnchorPoint::corner(Point::new(220.0, 124.0)),
                    AnchorPoint::corner(Point::new(72.0, 124.0)),
                ],
                closed: true,
            }],
            fill: Some(Paint::Solid(Color::rgba(233, 87, 11, 70))),
            stroke: None,
            transform: Affine::IDENTITY,
            clip_path: None,
        });
        doc.execute_command(Box::new(AddNodeCommand::new(PageId(1), highlight_node)))
            .expect("add translucent vector path");

        let exported = PdfExporter::new()
            .export_to_bytes(&doc, &SaveOptions::default())
            .expect("export with translucent fill should succeed");

        let reloaded = LopdfDocument::load_mem(&exported).expect("reloaded PDF must be valid");
        let page_id = reloaded.page_iter().next().expect("page 0");

        let (resources_opt, _) = reloaded
            .get_page_resources(page_id)
            .expect("page resources");
        let resources = resources_opt.expect("page must have /Resources");
        let ext_gstate_dict = match resources
            .get(b"ExtGState")
            .expect("page must have /ExtGState")
        {
            Object::Reference(id) => reloaded
                .get_dictionary(*id)
                .expect("referenced /ExtGState dictionary must exist"),
            Object::Dictionary(d) => d,
            other => panic!("unexpected /ExtGState object: {other:?}"),
        };

        let expected_name = ext_gstate_name(70, 255);
        let gs_entry = match ext_gstate_dict
            .get(expected_name.as_bytes())
            .expect("registered ExtGState entry must exist")
        {
            Object::Reference(id) => reloaded
                .get_dictionary(*id)
                .expect("referenced ExtGState object must exist"),
            Object::Dictionary(d) => d,
            other => panic!("unexpected ExtGState entry: {other:?}"),
        };

        let ca = match gs_entry.get(b"ca").expect("/ca must be present") {
            Object::Real(v) => *v,
            Object::Integer(v) => *v as f32,
            other => panic!("unexpected /ca value: {other:?}"),
        };
        assert!(ca < 1.0, "expected /ca < 1.0, got {ca}");
        assert!(
            (ca - (70.0_f32 / 255.0)).abs() < 1e-4,
            "expected /ca ~= 70/255, got {ca}"
        );

        let content_bytes = reloaded.get_page_content(page_id);
        let content_str = String::from_utf8_lossy(&content_bytes);
        assert!(
            content_str.contains(&format!("/{expected_name} gs")),
            "expected '/{expected_name} gs' in content stream, got:\n{content_str}"
        );

        let decoded = LopdfContent::decode(&content_bytes).expect("content stream must decode");
        assert!(
            decoded.operations.iter().any(|op| op.operator == "gs"),
            "decoded content stream must contain 'gs' operator"
        );
    }
}
