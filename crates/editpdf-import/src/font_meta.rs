//! PDF content-stream font metadata and exact operator-origin extraction.
//!
//! Uses `lopdf` to walk a page's content stream (and nested Form XObjects) to resolve:
//! - Exact `lopdf` drawing-operator indices and `xobject_path` for every text-showing operator
//! - True PDF font family name, bold flag, and italic flag from `/Resources /Font` and
//!   `/FontDescriptor` (including Type 0 CID descendant fonts)

use std::collections::HashSet;

use editpdf_model::{SceneNode, StreamOrigin};
use kurbo::{Affine, Point, Rect};
use lopdf::content::Content as LopdfContent;
use lopdf::{Dictionary, Document as LopdfDocument, Object, ObjectId};

/// Extracted font style and content-stream provenance for a single PDF text-showing operator.
#[derive(Clone, Debug)]
pub(crate) struct PdfTextOpInfo {
    pub origin: StreamOrigin,
    pub page_pos: Point,
    pub font_family: String,
    pub bold: bool,
    pub italic: bool,
}

/// Content-stream provenance and page-space bounding box for an image or vector-path operator.
#[derive(Clone, Debug)]
pub(crate) struct PdfGeomOpInfo {
    pub origin: StreamOrigin,
    pub bounds: Rect,
}

#[derive(Default, Debug)]
struct PdfPageOps {
    text_ops: Vec<PdfTextOpInfo>,
    image_ops: Vec<PdfGeomOpInfo>,
    vector_ops: Vec<PdfGeomOpInfo>,
}

#[derive(Clone, Debug)]
struct ResolvedFontStyle {
    font_family: String,
    bold: bool,
    italic: bool,
}

impl Default for ResolvedFontStyle {
    fn default() -> Self {
        Self {
            font_family: String::from("Helvetica"),
            bold: false,
            italic: false,
        }
    }
}

#[derive(Clone, Debug)]
struct GState {
    ctm: Affine,
    font_style: ResolvedFontStyle,
    font_size: f64,
    leading: f64,
}

impl Default for GState {
    fn default() -> Self {
        Self {
            ctm: Affine::IDENTITY,
            font_style: ResolvedFontStyle::default(),
            font_size: 12.0,
            leading: 0.0,
        }
    }
}

/// Enriches raw `SceneNode`s (`TextBlock`, `Image`, `VectorPath`) extracted by
/// `SceneGraphBuilderDevice` with their real PDF font metadata (`font_family`, `bold`, `italic`)
/// and exact `lopdf` `StreamOrigin` (including Form XObject paths).
pub(crate) fn enrich_text_nodes_from_pdf(
    source_bytes: &[u8],
    password: Option<&str>,
    source_page_index: usize,
    active_box: Rect,
    nodes: &mut [SceneNode],
) {
    let Some(page_ops) = extract_page_ops(source_bytes, password, source_page_index, active_box)
    else {
        return;
    };

    enrich_text_blocks(&page_ops.text_ops, nodes);
    enrich_image_nodes(&page_ops.image_ops, nodes);
    enrich_vector_nodes(&page_ops.vector_ops, nodes);
}

fn enrich_text_blocks(ops: &[PdfTextOpInfo], nodes: &mut [SceneNode]) {
    if ops.is_empty() {
        return;
    }

    let mut used = vec![false; ops.len()];

    for node in nodes.iter_mut() {
        let SceneNode::TextBlock(tb) = node else {
            continue;
        };

        let bounds = tb.transform.transform_rect_bbox(tb.bounds);
        let approx_fs = tb
            .paragraphs
            .first()
            .and_then(|p| p.runs.first())
            .map_or(12.0_f64, |r| f64::from(r.style.font_size).max(4.0));
        // Baseline-left estimate for top-down glyph bounds covering [-200..800] em units.
        let est_baseline = Point::new(bounds.x0, bounds.y0 + approx_fs * 0.8);
        let tol_x = (bounds.width().max(approx_fs) * 0.5).max(approx_fs * 1.5);
        let tol_y = (approx_fs * 1.25).max(10.0);

        let mut best_idx: Option<usize> = None;
        let mut best_dist = f64::INFINITY;

        for (idx, op) in ops.iter().enumerate() {
            if used[idx] {
                continue;
            }
            let dx = op.page_pos.x - est_baseline.x;
            let dy = op.page_pos.y - est_baseline.y;
            let in_box = op.page_pos.x >= bounds.x0 - approx_fs * 0.75
                && op.page_pos.x <= bounds.x1 + approx_fs * 0.75
                && op.page_pos.y >= bounds.y0 - approx_fs * 0.5
                && op.page_pos.y <= bounds.y1 + approx_fs * 0.75;
            if !in_box && (dx.abs() > tol_x || dy.abs() > tol_y) {
                continue;
            }
            let dist = dx * dx + dy * dy * 4.0;
            if dist < best_dist {
                best_dist = dist;
                best_idx = Some(idx);
            }
        }

        // Fall back to any matching op (even if already used, e.g. split TJ glyph runs).
        if best_idx.is_none() {
            for (idx, op) in ops.iter().enumerate() {
                let in_box = op.page_pos.x >= bounds.x0 - approx_fs * 0.75
                    && op.page_pos.x <= bounds.x1 + approx_fs * 0.75
                    && op.page_pos.y >= bounds.y0 - approx_fs * 0.5
                    && op.page_pos.y <= bounds.y1 + approx_fs * 0.75;
                if !in_box {
                    continue;
                }
                let dx = op.page_pos.x - est_baseline.x;
                let dy = op.page_pos.y - est_baseline.y;
                let dist = dx * dx + dy * dy * 4.0;
                if dist < best_dist {
                    best_dist = dist;
                    best_idx = Some(idx);
                }
            }
        }

        if let Some(idx) = best_idx {
            used[idx] = true;
            let matched = &ops[idx];
            tb.origin = Some(matched.origin.clone());
            for para in &mut tb.paragraphs {
                for run in &mut para.runs {
                    run.style.font_family = matched.font_family.clone();
                    run.style.bold = matched.bold;
                    run.style.italic = matched.italic;
                }
            }
        }
    }
}

fn rect_match_score(a: Rect, b: Rect, max_corner_tol: f64) -> Option<f64> {
    let dx0 = (a.x0 - b.x0).abs();
    let dy0 = (a.y0 - b.y0).abs();
    let dx1 = (a.x1 - b.x1).abs();
    let dy1 = (a.y1 - b.y1).abs();
    if dx0 <= max_corner_tol
        && dy0 <= max_corner_tol
        && dx1 <= max_corner_tol
        && dy1 <= max_corner_tol
    {
        Some(dx0 * dx0 + dy0 * dy0 + dx1 * dx1 + dy1 * dy1)
    } else {
        None
    }
}

fn match_geom_op(
    bounds: Rect,
    ops: &[PdfGeomOpInfo],
    used: &mut [bool],
    max_corner_tol: f64,
) -> Option<StreamOrigin> {
    let mut best_idx: Option<usize> = None;
    let mut best_score = f64::INFINITY;

    for (idx, op) in ops.iter().enumerate() {
        if used[idx] {
            continue;
        }
        if let Some(score) = rect_match_score(bounds, op.bounds, max_corner_tol)
            && score < best_score
        {
            best_score = score;
            best_idx = Some(idx);
        }
    }

    if let Some(idx) = best_idx {
        used[idx] = true;
        return Some(ops[idx].origin.clone());
    }

    // Tight fallback to already-used ops (e.g. if a single PDF op produced multiple nodes).
    let tight_tol = (max_corner_tol * 0.25).min(1.5);
    let mut fallback_idx: Option<usize> = None;
    let mut fallback_score = f64::INFINITY;
    for (idx, op) in ops.iter().enumerate() {
        if let Some(score) = rect_match_score(bounds, op.bounds, tight_tol)
            && score < fallback_score
        {
            fallback_score = score;
            fallback_idx = Some(idx);
        }
    }

    fallback_idx.map(|idx| ops[idx].origin.clone())
}

fn enrich_image_nodes(ops: &[PdfGeomOpInfo], nodes: &mut [SceneNode]) {
    let mut used = vec![false; ops.len()];
    for node in nodes.iter_mut() {
        let Some(bounds) = node.bounds() else {
            continue;
        };
        let SceneNode::Image(img) = node else {
            continue;
        };
        img.origin = match_geom_op(bounds, ops, &mut used, 12.0);
    }
}

fn enrich_vector_nodes(ops: &[PdfGeomOpInfo], nodes: &mut [SceneNode]) {
    let mut used = vec![false; ops.len()];
    for node in nodes.iter_mut() {
        let Some(bounds) = node.bounds() else {
            continue;
        };
        let SceneNode::VectorPath(vp) = node else {
            continue;
        };
        vp.origin = match_geom_op(bounds, ops, &mut used, 6.0);
    }
}

fn extract_page_ops(
    source_bytes: &[u8],
    password: Option<&str>,
    source_page_index: usize,
    active_box: Rect,
) -> Option<PdfPageOps> {
    let lopdf_doc = match password {
        Some(pw) => LopdfDocument::load_mem_with_options(
            source_bytes,
            lopdf::LoadOptions::with_password(pw),
        ),
        None => LopdfDocument::load_mem(source_bytes),
    };
    let Ok(doc) = lopdf_doc else {
        return None;
    };

    let page_id = doc.page_iter().nth(source_page_index)?;

    let raw_stream = doc.get_page_content(page_id);
    if raw_stream.is_empty() {
        return None;
    }

    let page_resources = resolve_page_resources(&doc, page_id);
    let mut out = PdfPageOps::default();
    let mut visited_xobjects = HashSet::new();

    walk_stream(
        &doc,
        &raw_stream,
        page_resources.as_ref(),
        active_box,
        GState::default(),
        &[],
        &mut visited_xobjects,
        &mut out,
    );

    Some(out)
}

#[allow(clippy::too_many_arguments)]
fn walk_stream(
    doc: &LopdfDocument,
    raw_stream: &[u8],
    resources: Option<&Dictionary>,
    active_box: Rect,
    initial_state: GState,
    xobject_path: &[u32],
    visited_xobjects: &mut HashSet<ObjectId>,
    out: &mut PdfPageOps,
) {
    let Ok(decoded) = LopdfContent::decode(raw_stream) else {
        return;
    };

    let mut stack: Vec<GState> = Vec::new();
    let mut state = initial_state;
    let mut in_text = false;
    let mut tm = Affine::IDENTITY;
    let mut tlm = Affine::IDENTITY;
    let mut draw_op_index: usize = 0;
    let mut path_bbox: Option<Rect> = None;

    for op in &decoded.operations {
        match op.operator.as_str() {
            "q" => stack.push(state.clone()),
            "Q" => {
                if let Some(prev) = stack.pop() {
                    state = prev;
                }
            }
            "cm" => {
                if let Some(m) = parse_matrix(&op.operands) {
                    state.ctm *= m;
                }
            }
            "BT" => {
                in_text = true;
                tm = Affine::IDENTITY;
                tlm = Affine::IDENTITY;
            }
            "ET" => {
                in_text = false;
            }
            "Tf" => {
                if op.operands.len() >= 2 {
                    if let Ok(name) = op.operands[0].as_name() {
                        state.font_style = resolve_font_style(doc, resources, name);
                    }
                    if let Some(size) = as_f64(&op.operands[1]) {
                        state.font_size = size;
                    }
                }
            }
            "TL" => {
                if let Some(leading) = op.operands.first().and_then(as_f64) {
                    state.leading = leading;
                }
            }
            "Td" => {
                if op.operands.len() >= 2
                    && let (Some(tx), Some(ty)) = (as_f64(&op.operands[0]), as_f64(&op.operands[1]))
                {
                    tlm *= Affine::translate((tx, ty));
                    tm = tlm;
                }
            }
            "TD" => {
                if op.operands.len() >= 2
                    && let (Some(tx), Some(ty)) = (as_f64(&op.operands[0]), as_f64(&op.operands[1]))
                {
                    state.leading = -ty;
                    tlm *= Affine::translate((tx, ty));
                    tm = tlm;
                }
            }
            "Tm" => {
                if let Some(m) = parse_matrix(&op.operands) {
                    tm = m;
                    tlm = m;
                }
            }
            "T*" => {
                tlm *= Affine::translate((0.0, -state.leading));
                tm = tlm;
            }
            "m" | "l" => {
                if op.operands.len() >= 2
                    && let (Some(x), Some(y)) = (as_f64(&op.operands[0]), as_f64(&op.operands[1]))
                {
                    extend_path_bbox(&mut path_bbox, state.ctm * Point::new(x, y), active_box);
                }
            }
            "c" => {
                if op.operands.len() >= 6 {
                    for pair in [(0, 1), (2, 3), (4, 5)] {
                        if let (Some(x), Some(y)) =
                            (as_f64(&op.operands[pair.0]), as_f64(&op.operands[pair.1]))
                        {
                            extend_path_bbox(
                                &mut path_bbox,
                                state.ctm * Point::new(x, y),
                                active_box,
                            );
                        }
                    }
                }
            }
            "v" | "y" => {
                if op.operands.len() >= 4 {
                    for pair in [(0, 1), (2, 3)] {
                        if let (Some(x), Some(y)) =
                            (as_f64(&op.operands[pair.0]), as_f64(&op.operands[pair.1]))
                        {
                            extend_path_bbox(
                                &mut path_bbox,
                                state.ctm * Point::new(x, y),
                                active_box,
                            );
                        }
                    }
                }
            }
            "re" => {
                if op.operands.len() >= 4
                    && let (Some(x), Some(y), Some(w), Some(h)) = (
                        as_f64(&op.operands[0]),
                        as_f64(&op.operands[1]),
                        as_f64(&op.operands[2]),
                        as_f64(&op.operands[3]),
                    )
                {
                    for pt in [
                        Point::new(x, y),
                        Point::new(x + w, y),
                        Point::new(x, y + h),
                        Point::new(x + w, y + h),
                    ] {
                        extend_path_bbox(&mut path_bbox, state.ctm * pt, active_box);
                    }
                }
            }
            "n" => {
                path_bbox = None;
            }
            "'" | "\"" => {
                let op_idx = draw_op_index;
                draw_op_index += 1;
                if in_text {
                    tlm *= Affine::translate((0.0, -state.leading));
                    tm = tlm;
                    record_text_op(
                        &state,
                        tm,
                        active_box,
                        op_idx,
                        xobject_path,
                        &mut out.text_ops,
                    );
                }
            }
            "Tj" | "TJ" => {
                let op_idx = draw_op_index;
                draw_op_index += 1;
                if in_text {
                    record_text_op(
                        &state,
                        tm,
                        active_box,
                        op_idx,
                        xobject_path,
                        &mut out.text_ops,
                    );
                }
            }
            "Do" => {
                let op_idx = draw_op_index;
                draw_op_index += 1;
                if let Some(name) = op.operands.first().and_then(|o| o.as_name().ok()) {
                    if let Some((xobj_id, form_stream)) = resolve_form_xobject(doc, resources, name)
                    {
                        if visited_xobjects.insert(xobj_id) {
                            let form_matrix = form_stream
                                .dict
                                .get(b"Matrix")
                                .ok()
                                .and_then(|o| o.as_array().ok())
                                .and_then(|arr| parse_matrix(arr))
                                .unwrap_or(Affine::IDENTITY);
                            let mut child_state = state.clone();
                            child_state.ctm *= form_matrix;

                            let form_res = resolve_dict_entry(doc, &form_stream.dict, b"Resources");
                            let child_res = form_res.as_ref().or(resources);
                            let mut child_path = xobject_path.to_vec();
                            child_path.push(xobj_id.0);

                            if let Ok(form_bytes) = form_stream.decompressed_content() {
                                walk_stream(
                                    doc,
                                    &form_bytes,
                                    child_res,
                                    active_box,
                                    child_state,
                                    &child_path,
                                    visited_xobjects,
                                    out,
                                );
                            }
                            visited_xobjects.remove(&xobj_id);
                        }
                    } else {
                        // Image XObject (maps PDF unit square [0, 1] x [0, 1] through CTM).
                        let mut img_bbox: Option<Rect> = None;
                        for pt in [
                            Point::new(0.0, 0.0),
                            Point::new(1.0, 0.0),
                            Point::new(0.0, 1.0),
                            Point::new(1.0, 1.0),
                        ] {
                            extend_path_bbox(&mut img_bbox, state.ctm * pt, active_box);
                        }
                        if let Some(bounds) = img_bbox {
                            out.image_ops.push(PdfGeomOpInfo {
                                origin: StreamOrigin {
                                    content_stream_index: 0,
                                    op_range: op_idx..(op_idx + 1),
                                    xobject_path: xobject_path.to_vec(),
                                },
                                bounds,
                            });
                        }
                    }
                }
            }
            op_name if is_path_painting_operator(op_name) => {
                let op_idx = draw_op_index;
                draw_op_index += 1;
                if let Some(bounds) = path_bbox.take() {
                    out.vector_ops.push(PdfGeomOpInfo {
                        origin: StreamOrigin {
                            content_stream_index: 0,
                            op_range: op_idx..(op_idx + 1),
                            xobject_path: xobject_path.to_vec(),
                        },
                        bounds,
                    });
                }
            }
            _ => {}
        }
    }
}

fn extend_path_bbox(bbox: &mut Option<Rect>, pdf_pt: Point, active_box: Rect) {
    let page_pt = Point::new(pdf_pt.x - active_box.x0, active_box.y1 - pdf_pt.y);
    if !page_pt.x.is_finite() || !page_pt.y.is_finite() {
        return;
    }
    let pt_rect = Rect::new(page_pt.x, page_pt.y, page_pt.x, page_pt.y);
    *bbox = Some(match *bbox {
        Some(acc) => acc.union(pt_rect),
        None => pt_rect,
    });
}

fn record_text_op(
    state: &GState,
    tm: Affine,
    active_box: Rect,
    op_idx: usize,
    xobject_path: &[u32],
    out: &mut Vec<PdfTextOpInfo>,
) {
    let full = state.ctm * tm;
    let pdf_pt = full * Point::ZERO;

    let page_x = pdf_pt.x - active_box.x0;
    let page_y = active_box.y1 - pdf_pt.y;

    out.push(PdfTextOpInfo {
        origin: StreamOrigin {
            content_stream_index: 0,
            op_range: op_idx..(op_idx + 1),
            xobject_path: xobject_path.to_vec(),
        },
        page_pos: Point::new(page_x, page_y),
        font_family: state.font_style.font_family.clone(),
        bold: state.font_style.bold,
        italic: state.font_style.italic,
    });
}

fn is_path_painting_operator(op: &str) -> bool {
    matches!(op, "S" | "s" | "f" | "F" | "f*" | "B" | "B*" | "b" | "b*")
}

fn as_f64(obj: &Object) -> Option<f64> {
    match obj {
        Object::Real(v) => Some(f64::from(*v)),
        Object::Integer(v) => Some(*v as f64),
        _ => None,
    }
}

fn parse_matrix(operands: &[Object]) -> Option<Affine> {
    if operands.len() < 6 {
        return None;
    }
    Some(Affine::new([
        as_f64(&operands[0])?,
        as_f64(&operands[1])?,
        as_f64(&operands[2])?,
        as_f64(&operands[3])?,
        as_f64(&operands[4])?,
        as_f64(&operands[5])?,
    ]))
}

fn resolve_page_resources(doc: &LopdfDocument, page_id: ObjectId) -> Option<Dictionary> {
    let mut current = Some(page_id);
    for _ in 0..32 {
        let id = current?;
        let dict = doc.get_dictionary(id).ok()?;
        if let Some(res) = resolve_dict_entry(doc, dict, b"Resources") {
            return Some(res);
        }
        current = dict.get(b"Parent").and_then(Object::as_reference).ok();
    }
    None
}

fn resolve_dict_entry(doc: &LopdfDocument, parent: &Dictionary, key: &[u8]) -> Option<Dictionary> {
    match parent.get(key).ok()? {
        Object::Dictionary(d) => Some(d.clone()),
        Object::Reference(id) => doc.get_dictionary(*id).ok().cloned(),
        _ => None,
    }
}

fn resolve_form_xobject<'a>(
    doc: &'a LopdfDocument,
    resources: Option<&Dictionary>,
    name: &[u8],
) -> Option<(ObjectId, &'a lopdf::Stream)> {
    let xobj_dict = resolve_dict_entry(doc, resources?, b"XObject")?;
    let xobj_id = xobj_dict.get(name).and_then(Object::as_reference).ok()?;
    let stream = doc.get_object(xobj_id).ok()?.as_stream().ok()?;
    let subtype = stream.dict.get(b"Subtype").and_then(Object::as_name).ok()?;
    if subtype == b"Form" {
        Some((xobj_id, stream))
    } else {
        None
    }
}

fn resolve_font_style(
    doc: &LopdfDocument,
    resources: Option<&Dictionary>,
    font_name: &[u8],
) -> ResolvedFontStyle {
    let Some(res) = resources else {
        return ResolvedFontStyle::default();
    };
    let Some(fonts) = resolve_dict_entry(doc, res, b"Font") else {
        return ResolvedFontStyle::default();
    };
    let Some(font_dict) = resolve_dict_entry(doc, &fonts, font_name) else {
        return ResolvedFontStyle::default();
    };

    let base_font = font_dict
        .get(b"BaseFont")
        .and_then(Object::as_name)
        .ok()
        .map(|b| String::from_utf8_lossy(b).into_owned())
        .unwrap_or_default();

    // Check /FontDescriptor on the font itself or on its first /DescendantFonts entry (Type0).
    let descriptor = resolve_dict_entry(doc, &font_dict, b"FontDescriptor").or_else(|| {
        let descendants = match font_dict.get(b"DescendantFonts").ok()? {
            Object::Array(arr) => arr.clone(),
            Object::Reference(id) => doc.get_object(*id).ok()?.as_array().ok()?.clone(),
            _ => return None,
        };
        let first_desc = match descendants.first()? {
            Object::Dictionary(d) => d.clone(),
            Object::Reference(id) => doc.get_dictionary(*id).ok()?.clone(),
            _ => return None,
        };
        resolve_dict_entry(doc, &first_desc, b"FontDescriptor")
    });

    let (mut family, mut bold, mut italic) = parse_base_font_name(&base_font);

    if let Some(desc) = descriptor {
        if let Some(weight) = desc.get(b"FontWeight").ok().and_then(as_f64)
            && weight >= 600.0
        {
            bold = true;
        }
        if let Some(angle) = desc.get(b"ItalicAngle").ok().and_then(as_f64)
            && angle.abs() > 0.5
        {
            italic = true;
        }
        if let Ok(flags) = desc.get(b"Flags").and_then(Object::as_i64) {
            // PDF Spec Table 123: bit 7 (0x40) = Italic, bit 19 (0x40000) = ForceBold.
            if (flags & 0x40) != 0 {
                italic = true;
            }
            if (flags & 0x40000) != 0 {
                bold = true;
            }
            if family.is_empty() {
                if (flags & 0x01) != 0 {
                    family = String::from("Courier New");
                } else if (flags & 0x02) != 0 {
                    family = String::from("Times New Roman");
                }
            }
        }
    }

    if family.is_empty() {
        family = String::from("Helvetica");
    }

    ResolvedFontStyle {
        font_family: family,
        bold,
        italic,
    }
}

/// Parses a PDF `/BaseFont` PostScript name (e.g. `ABCDEF+Arial-BoldItalicMT`,
/// `TimesNewRomanPS-BoldMT`, `Helvetica-Oblique`) into `(family_name, bold, italic)`.
pub(crate) fn parse_base_font_name(raw: &str) -> (String, bool, bool) {
    // Strip 6-uppercase-letter subset prefix `ABCDEF+`.
    let stripped = match raw.find('+') {
        Some(6) if raw[..6].bytes().all(|b| b.is_ascii_uppercase()) => &raw[7..],
        _ => raw,
    };

    let lower = stripped.to_ascii_lowercase();
    let bold = lower.contains("bold")
        || lower.contains("heavy")
        || lower.contains("black")
        || lower.contains("demi")
        || lower.contains("semibold")
        || lower.contains("extrabold")
        || lower.ends_with("-bd")
        || lower.ends_with(",bd");
    let italic = lower.contains("italic")
        || lower.contains("oblique")
        || lower.contains("slant")
        || lower.ends_with("-it")
        || lower.ends_with("boldit");

    // Extract base stem before `-` or `,`.
    let stem = stripped.split(['-', ',']).next().unwrap_or(stripped).trim();
    let stem_lower = stem.to_ascii_lowercase();

    let family = if stem_lower.starts_with("helvetica") || stem_lower == "helv" {
        String::from("Helvetica")
    } else if stem_lower.starts_with("arial") {
        String::from("Arial")
    } else if stem_lower.starts_with("times") {
        String::from("Times New Roman")
    } else if stem_lower.starts_with("courier") {
        String::from("Courier New")
    } else if stem_lower.starts_with("calibri") {
        String::from("Calibri")
    } else if stem_lower.starts_with("cambria") {
        String::from("Cambria")
    } else if stem_lower.starts_with("georgia") {
        String::from("Georgia")
    } else if stem_lower.starts_with("verdana") {
        String::from("Verdana")
    } else if stem_lower.starts_with("tahoma") {
        String::from("Tahoma")
    } else if stem_lower.starts_with("trebuchet") {
        String::from("Trebuchet MS")
    } else if stem_lower.starts_with("segoeui") || stem_lower.starts_with("segoe") {
        String::from("Segoe UI")
    } else if stem_lower.starts_with("consolas") {
        String::from("Consolas")
    } else if stem_lower.starts_with("garamond") {
        String::from("Garamond")
    } else if stem_lower.starts_with("liberationsans") {
        String::from("Helvetica")
    } else if stem_lower.starts_with("liberationserif") {
        String::from("Times New Roman")
    } else if stem_lower.starts_with("liberationmono") {
        String::from("Courier New")
    } else if stem.is_empty() {
        String::from("Helvetica")
    } else {
        // Strip trailing PostScript suffixes like `PSMT` / `MT`.
        let cleaned = stem
            .strip_suffix("PSMT")
            .or_else(|| stem.strip_suffix("MT"))
            .unwrap_or(stem);
        cleaned.to_string()
    };

    (family, bold, italic)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_common_pdf_base_font_names() {
        assert_eq!(
            parse_base_font_name("ABCDEF+TimesNewRomanPS-BoldItalicMT"),
            (String::from("Times New Roman"), true, true)
        );
        assert_eq!(
            parse_base_font_name("Helvetica-Bold"),
            (String::from("Helvetica"), true, false)
        );
        assert_eq!(
            parse_base_font_name("Courier-Oblique"),
            (String::from("Courier New"), false, true)
        );
        assert_eq!(
            parse_base_font_name("XYZABC+Calibri"),
            (String::from("Calibri"), false, false)
        );
    }
}
