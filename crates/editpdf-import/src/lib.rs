//! PDF parser, `SceneGraphBuilderDevice`, layout/table detector, and OCR extension traits.

pub mod clustering;
pub mod device;
pub mod error;
mod font_meta;
pub mod ocr;
pub mod piece_info;
pub mod tables;

pub use clustering::cluster_page_nodes;
pub use device::SceneGraphBuilderDevice;
pub use error::ImportError;
pub use ocr::{OcrProvider, OcrResult};
pub use piece_info::read_page_piece_info;
pub use tables::detect_tables;

use std::sync::Arc;

use editpdf_model::{
    Document, DocumentMetadata, NodeId, Page, PageId, PageState, Rotation, SceneNode, SecurityState,
};
use hayro_interpret::{
    Context, InterpreterCache, InterpreterSettings, RectExt, TransformExt, interpret_page,
};
use hayro_syntax::page::Rotation as HayroRotation;
use hayro_syntax::{LoadPdfError, Pdf};
use kurbo::Rect;

/// Options controlling how a PDF document is imported into an EditPDF [`Document`].
#[derive(Debug, Clone)]
pub struct ImportOptions {
    /// Optional password for opening encrypted PDF files.
    pub password: Option<String>,
    /// Whether to read EditPDF `PieceInfo` metadata to preserve structured tables and paragraphs.
    pub read_piece_info: bool,
}

impl Default for ImportOptions {
    fn default() -> Self {
        Self {
            password: None,
            read_piece_info: true,
        }
    }
}

/// Parses raw PDF bytes into an editable [`Document`] with metadata, security flags,
/// and page geometry (leaving pages in [`PageState::Pristine`] until their scene graph
/// is extracted via [`extract_page_scene_graph`]).
pub fn load_document(bytes: Vec<u8>, options: &ImportOptions) -> Result<Document, ImportError> {
    tracing::debug!(
        byte_len = bytes.len(),
        has_password = options.password.is_some(),
        read_piece_info = options.read_piece_info,
        "loading PDF document"
    );

    let source_bytes = Arc::new(bytes);
    let pdf = open_hayro_pdf(source_bytes.clone(), options.password.as_deref())?;

    let mut doc = Document::new(source_bytes.clone());
    doc.metadata = extract_metadata(pdf.metadata());
    doc.security = inspect_security(&source_bytes, options.password.as_deref());

    for (idx, hayro_page) in pdf.pages().iter().enumerate() {
        let media_box = hayro_page.media_box().to_kurbo();
        let crop_box = hayro_page.crop_box().to_kurbo();

        let mut page = Page::new_from_source(PageId(idx as u64 + 1), idx, media_box);
        if crop_box != media_box {
            page.crop_box = Some(crop_box);
        }
        page.rotation = convert_rotation(hayro_page.rotation());
        doc.pages.push(page);
    }

    Ok(doc)
}

/// Interprets a single page of an already-loaded [`Document`] and populates its
/// scene graph (`doc.pages[page_index].nodes`) and deduplicated image resources.
///
/// If the page is in [`PageState::Pristine`], its state transitions to [`PageState::Loaded`].
pub fn extract_page_scene_graph(
    doc: &mut Document,
    page_index: usize,
    password: Option<&str>,
) -> Result<(), ImportError> {
    if page_index >= doc.pages.len() {
        return Err(ImportError::PageOutOfRange(page_index));
    }

    let Some(source_page_index) = doc.pages[page_index].source_page_index else {
        // Newly created blank page with no source PDF stream.
        return Ok(());
    };

    let pdf = open_hayro_pdf(doc.source_bytes.clone(), password)?;
    let hayro_page = pdf
        .pages()
        .get(source_page_index)
        .ok_or(ImportError::PageOutOfRange(source_page_index))?;

    let (w, h) = hayro_page.render_dimensions();
    let target = Rect::new(0.0, 0.0, f64::from(w), f64::from(h));
    let initial = hayro_page.initial_transform(true).to_kurbo();

    let next_image_id = doc
        .resources
        .images
        .keys()
        .map(|id| id.0)
        .max()
        .unwrap_or(0)
        + 1;

    let cache = InterpreterCache::new();
    let mut context = Context::new(
        initial,
        target,
        &cache,
        hayro_page.xref(),
        InterpreterSettings::default(),
    );
    let mut device = SceneGraphBuilderDevice::with_id_offsets(page_index, 1, next_image_id);

    interpret_page(hayro_page, &mut context, &mut device);

    let (mut nodes, images) = device.finish_with_resources();
    for image in images {
        doc.resources.insert_image(image);
    }

    let active_box = doc.pages[page_index]
        .crop_box
        .unwrap_or(doc.pages[page_index].media_box);
    font_meta::enrich_text_nodes_from_pdf(
        &doc.source_bytes,
        password,
        source_page_index,
        active_box,
        &mut nodes,
    );

    cluster_page_nodes(&mut nodes);
    detect_tables(&mut nodes);

    if let Some(mut saved_nodes) =
        read_page_piece_info(&doc.source_bytes, password, source_page_index)
        && !saved_nodes.is_empty()
    {
        let saved_bounds: Vec<Rect> = saved_nodes.iter().filter_map(SceneNode::bounds).collect();

        // Transfer exact PDF StreamOrigins from extracted nodes covered by PieceInfo nodes so
        // subsequent edits/moves/deletes on reopened documents surgically suppress the stream.
        for saved in &mut saved_nodes {
            let Some(sb) = saved.bounds() else {
                continue;
            };
            match saved {
                SceneNode::TextBlock(saved_tb) => {
                    for extracted in &nodes {
                        if let SceneNode::TextBlock(_) = extracted
                            && extracted.bounds().is_some_and(|eb| rects_overlap(eb, sb))
                        {
                            for origin in extracted.collect_origins() {
                                if saved_tb.origin.is_none() {
                                    saved_tb.origin = Some(origin);
                                } else if saved_tb.origin.as_ref() != Some(&origin)
                                    && !saved_tb.extra_origins.contains(&origin)
                                {
                                    saved_tb.extra_origins.push(origin);
                                }
                            }
                        }
                    }
                }
                SceneNode::Table(saved_tbl) => {
                    for extracted in &nodes {
                        if matches!(
                            extracted,
                            SceneNode::Table(_)
                                | SceneNode::TextBlock(_)
                                | SceneNode::VectorPath(_)
                        ) && extracted.bounds().is_some_and(|eb| rects_overlap(eb, sb))
                        {
                            for origin in extracted.collect_origins() {
                                if !saved_tbl.origins.contains(&origin) {
                                    saved_tbl.origins.push(origin);
                                }
                            }
                        }
                    }
                }
                _ => {}
            }
        }

        // Only replace extracted nodes that actually overlap a saved PieceInfo node; preserve
        // all untouched TextBlocks and Tables on the rest of the page!
        nodes.retain(|node| match node {
            SceneNode::Image(_) | SceneNode::Group(_) => true,
            SceneNode::VectorPath(_) | SceneNode::Table(_) | SceneNode::TextBlock(_) => node
                .bounds()
                .is_none_or(|rect| !saved_bounds.iter().any(|sb| rects_overlap(rect, *sb))),
        });

        let id_offset = nodes.iter().map(|n| n.id().0).max().unwrap_or(0);
        if id_offset > 0 {
            offset_node_ids(&mut saved_nodes, id_offset);
        }

        nodes.extend(saved_nodes);
    }

    let page = &mut doc.pages[page_index];
    page.nodes = nodes;
    if page.state == PageState::Pristine {
        page.state = PageState::Loaded;
    }

    Ok(())
}

fn rects_overlap(a: Rect, b: Rect) -> bool {
    const TOL: f64 = 1.0;
    a.x0 <= b.x1 + TOL && a.x1 >= b.x0 - TOL && a.y0 <= b.y1 + TOL && a.y1 >= b.y0 - TOL
}

fn offset_node_ids(nodes: &mut [SceneNode], offset: u64) {
    for node in nodes {
        match node {
            SceneNode::TextBlock(tb) => tb.id = NodeId(tb.id.0 + offset),
            SceneNode::Table(table) => {
                table.id = NodeId(table.id.0 + offset);
                for row in &mut table.cells {
                    for cell in row {
                        cell.content.id = NodeId(cell.content.id.0 + offset);
                    }
                }
            }
            SceneNode::Image(img) => img.id = NodeId(img.id.0 + offset),
            SceneNode::VectorPath(vp) => vp.id = NodeId(vp.id.0 + offset),
            SceneNode::Group(g) => {
                g.id = NodeId(g.id.0 + offset);
                offset_node_ids(&mut g.children, offset);
            }
        }
    }
}

fn open_hayro_pdf(source_bytes: Arc<Vec<u8>>, password: Option<&str>) -> Result<Pdf, ImportError> {
    Pdf::new_with_password(source_bytes, password.unwrap_or("")).map_err(|err| match err {
        LoadPdfError::Decryption(_) => {
            if password.is_none() {
                ImportError::PasswordRequired
            } else {
                ImportError::InvalidPassword
            }
        }
        LoadPdfError::Invalid => {
            ImportError::InvalidPdf("failed to parse PDF structure".to_owned())
        }
    })
}

fn convert_rotation(rotation: HayroRotation) -> Rotation {
    match rotation {
        HayroRotation::None => Rotation::Deg0,
        HayroRotation::Horizontal => Rotation::Deg90,
        HayroRotation::Flipped => Rotation::Deg180,
        HayroRotation::FlippedHorizontal => Rotation::Deg270,
    }
}

fn extract_metadata(meta: &hayro_syntax::metadata::Metadata) -> DocumentMetadata {
    DocumentMetadata {
        title: meta.title.as_deref().map(decode_pdf_text_string),
        author: meta.author.as_deref().map(decode_pdf_text_string),
        subject: meta.subject.as_deref().map(decode_pdf_text_string),
        keywords: meta.keywords.as_deref().map(decode_pdf_text_string),
        creator: meta.creator.as_deref().map(decode_pdf_text_string),
        producer: meta.producer.as_deref().map(decode_pdf_text_string),
    }
}

fn decode_pdf_text_string(bytes: &[u8]) -> String {
    if let Some(rest) = bytes.strip_prefix(&[0xFE, 0xFF]) {
        let units: Vec<u16> = rest
            .as_chunks::<2>()
            .0
            .iter()
            .map(|c| u16::from_be_bytes(*c))
            .collect();
        String::from_utf16_lossy(&units)
    } else if let Some(rest) = bytes.strip_prefix(&[0xFF, 0xFE]) {
        let units: Vec<u16> = rest
            .as_chunks::<2>()
            .0
            .iter()
            .map(|c| u16::from_le_bytes(*c))
            .collect();
        String::from_utf16_lossy(&units)
    } else {
        String::from_utf8_lossy(bytes).into_owned()
    }
}

fn inspect_security(source_bytes: &[u8], password: Option<&str>) -> SecurityState {
    let lopdf_result = match password {
        Some(pw) => lopdf::Document::load_mem_with_options(
            source_bytes,
            lopdf::LoadOptions::with_password(pw),
        ),
        None => lopdf::Document::load_mem(source_bytes),
    };

    match lopdf_result {
        Ok(lopdf_doc) => SecurityState {
            is_encrypted: password.is_some() || lopdf_doc.is_encrypted(),
            has_digital_signatures: detect_digital_signatures(&lopdf_doc),
        },
        Err(err) => {
            tracing::warn!(
                error = %err,
                "lopdf could not inspect PDF for security/signatures; defaulting has_digital_signatures to false"
            );
            SecurityState {
                is_encrypted: password.is_some(),
                has_digital_signatures: false,
            }
        }
    }
}

fn detect_digital_signatures(doc: &lopdf::Document) -> bool {
    for obj in doc.objects.values() {
        let dict = match obj {
            lopdf::Object::Dictionary(d) => d,
            lopdf::Object::Stream(s) => &s.dict,
            _ => continue,
        };

        if let Ok(type_name) = dict.get(b"Type").and_then(lopdf::Object::as_name)
            && type_name == b"Sig"
        {
            return true;
        }

        if dict.has(b"ByteRange") {
            return true;
        }

        if let Ok(sig_flags) = dict.get(b"SigFlags").and_then(lopdf::Object::as_i64)
            && sig_flags > 0
        {
            return true;
        }
    }

    false
}

#[cfg(test)]
mod tests {
    use editpdf_model::{PageState, SceneNode};

    use super::*;

    /// Builds a minimal, spec-compliant in-memory PDF with one page containing
    /// a filled rectangle and a text run ("Hello EditPDF") using Helvetica.
    fn build_minimal_test_pdf() -> Vec<u8> {
        let stream = b"0 0 0 rg 10 20 100 50 re f BT /F1 12 Tf 72 700 Td (Hello EditPDF) Tj ET";
        let objects: Vec<String> = vec![
            "<< /Type /Catalog /Pages 2 0 R >>".to_owned(),
            "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_owned(),
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Resources << /Font << /F1 4 0 R >> >> /Contents 5 0 R >>".to_owned(),
            "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>".to_owned(),
            format!(
                "<< /Length {} >>\nstream\n{}\nendstream",
                stream.len(),
                std::str::from_utf8(stream).expect("valid utf-8")
            ),
            "<< /Title (EditPDF Test) /Author (Tester) >>".to_owned(),
        ];

        let mut out = Vec::new();
        out.extend_from_slice(b"%PDF-1.4\n");

        let mut offsets = Vec::with_capacity(objects.len());
        for (i, body) in objects.iter().enumerate() {
            offsets.push(out.len());
            let obj_num = i + 1;
            out.extend_from_slice(format!("{obj_num} 0 obj\n{body}\nendobj\n").as_bytes());
        }

        let xref_offset = out.len();
        out.extend_from_slice(format!("xref\n0 {}\n", objects.len() + 1).as_bytes());
        out.extend_from_slice(b"0000000000 65535 f \n");
        for offset in offsets {
            out.extend_from_slice(format!("{offset:010} 00000 n \n").as_bytes());
        }

        out.extend_from_slice(
            format!(
                "trailer\n<< /Size {} /Root 1 0 R /Info 6 0 R >>\nstartxref\n{xref_offset}\n%%EOF\n",
                objects.len() + 1
            )
            .as_bytes(),
        );

        out
    }

    #[test]
    fn load_document_and_extract_scene_graph() {
        let pdf_bytes = build_minimal_test_pdf();
        let mut doc =
            load_document(pdf_bytes, &ImportOptions::default()).expect("load_document succeeds");

        assert_eq!(doc.pages.len(), 1);
        assert_eq!(doc.pages[0].state, PageState::Pristine);
        assert_eq!(doc.metadata.title.as_deref(), Some("EditPDF Test"));
        assert_eq!(doc.metadata.author.as_deref(), Some("Tester"));
        assert!(!doc.security.is_encrypted);
        assert!(!doc.security.has_digital_signatures);

        extract_page_scene_graph(&mut doc, 0, None).expect("extract_page_scene_graph succeeds");

        let page = &doc.pages[0];
        assert_eq!(page.state, PageState::Loaded);

        let text_blocks: Vec<_> = page
            .nodes
            .iter()
            .filter_map(|n| match n {
                SceneNode::TextBlock(tb) => Some(tb),
                _ => None,
            })
            .collect();
        let vector_paths: Vec<_> = page
            .nodes
            .iter()
            .filter_map(|n| match n {
                SceneNode::VectorPath(vp) => Some(vp),
                _ => None,
            })
            .collect();

        assert!(
            !text_blocks.is_empty(),
            "expected at least one TextBlock node"
        );
        assert!(
            !vector_paths.is_empty(),
            "expected at least one VectorPath node"
        );

        let extracted_text: String = text_blocks
            .iter()
            .flat_map(|tb| &tb.paragraphs)
            .flat_map(|p| &p.runs)
            .map(|r| r.text.as_str())
            .collect();
        assert!(
            extracted_text.contains("Hello EditPDF"),
            "expected extracted text to contain 'Hello EditPDF', got '{extracted_text}'"
        );
    }

    #[test]
    fn extract_page_out_of_range_returns_error() {
        let pdf_bytes = build_minimal_test_pdf();
        let mut doc =
            load_document(pdf_bytes, &ImportOptions::default()).expect("load_document succeeds");

        let err = extract_page_scene_graph(&mut doc, 5, None).unwrap_err();
        assert!(matches!(err, ImportError::PageOutOfRange(5)));
    }

    #[test]
    fn load_invalid_pdf_returns_error() {
        let err = load_document(b"not a pdf".to_vec(), &ImportOptions::default()).unwrap_err();
        assert!(matches!(err, ImportError::InvalidPdf(_)));
    }
}
