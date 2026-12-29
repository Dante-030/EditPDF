//! End-to-end visual round-trip integration tests for `editpdf-export`.
//!
//! Exercises pristine byte/pixel identity, surgical content-stream patching on dirty pages,
//! `PieceInfo` structured table/text round-tripping, and page reorder/rotation exports using
//! minimal valid in-memory PDFs.

use std::sync::Arc;

use editpdf_export::{PdfExporter, SaveOptions};
use editpdf_import::{
    ImportOptions, extract_page_scene_graph, load_document, read_page_piece_info,
};
use editpdf_model::{
    AddNodeCommand, AnchorPoint, BorderStyle, CellBorders, CellPadding, Color,
    EditBezierPointCommand, EditTableCellCommand, EditTextCommand, EditableSubpath,
    InsertTableRowCommand, MoveNodeCommand, NodeId, Paint, Paragraph, ReflowMode,
    ReorderPageCommand, ResizeTableColumnCommand, RotatePageCommand, SceneNode, StyleTextCommand,
    TableCell, TableNode, TextAlign, TextBlockNode, TextRun, TextStyle, VectorPathNode,
};
use editpdf_render::{compare_tiles, render_page_rgba};
use kurbo::{Affine, Point, Rect};

/// Builds a minimal, spec-compliant in-memory PDF with one or more pages.
///
/// Each entry in `pages` is `(width_pt, height_pt, content_stream_bytes)`.
fn build_minimal_pdf(pages: &[(u32, u32, &[u8])]) -> Vec<u8> {
    assert!(!pages.is_empty(), "PDF must contain at least one page");

    // Object numbering:
    //   1: Catalog
    //   2: Pages
    //   3: Shared Helvetica Type1 font
    //   For each page i (0-based):
    //     4 + 2*i: Page dictionary
    //     5 + 2*i: Page content stream
    let mut kids = Vec::with_capacity(pages.len());
    for i in 0..pages.len() {
        let page_obj = 4 + i * 2;
        kids.push(format!("{page_obj} 0 R"));
    }

    let mut objects: Vec<String> = Vec::with_capacity(3 + pages.len() * 2);
    objects.push("<< /Type /Catalog /Pages 2 0 R >>".to_owned());
    objects.push(format!(
        "<< /Type /Pages /Kids [{}] /Count {} >>",
        kids.join(" "),
        pages.len()
    ));
    objects.push("<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>".to_owned());

    for (i, &(w, h, stream)) in pages.iter().enumerate() {
        let content_obj = 5 + i * 2;
        objects.push(format!(
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 {w} {h}] \
             /Resources << /Font << /F1 3 0 R >> >> /Contents {content_obj} 0 R >>"
        ));
        let stream_str = std::str::from_utf8(stream).expect("valid ASCII content stream");
        objects.push(format!(
            "<< /Length {} >>\nstream\n{stream_str}\nendstream",
            stream.len()
        ));
    }

    let mut out = Vec::new();
    out.extend_from_slice(b"%PDF-1.4\n");

    let mut offsets = Vec::with_capacity(objects.len());
    for (idx, body) in objects.iter().enumerate() {
        offsets.push(out.len());
        let obj_num = idx + 1;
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
            "trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref_offset}\n%%EOF\n",
            objects.len() + 1
        )
        .as_bytes(),
    );

    out
}

fn make_text_block(id: u64, bounds: Rect, text: &str) -> TextBlockNode {
    TextBlockNode {
        id: NodeId(id),
        origin: None,
        dirty: true,
        bounds,
        transform: Affine::IDENTITY,
        paragraphs: vec![Paragraph {
            runs: vec![TextRun {
                text: text.to_owned(),
                style: TextStyle::default(),
            }],
            ..Paragraph::default()
        }],
        reflow_mode: ReflowMode::AutoWrap,
    }
}

fn make_table_cell(id: u64, bounds: Rect, text: &str) -> TableCell {
    TableCell {
        content: make_text_block(id, bounds, text),
        rowspan: 1,
        colspan: 1,
        borders: CellBorders::all(BorderStyle::default()),
        fill: None,
        padding: CellPadding::default(),
    }
}

#[test]
fn pristine_roundtrip_is_byte_and_pixel_identical() {
    let stream = b"0.1 0.2 0.5 rg 20 150 160 25 re f BT /F1 12 Tf 24 110 Td (Pristine) Tj ET";
    let pdf_bytes = build_minimal_pdf(&[(200, 200, stream)]);

    let doc = load_document(pdf_bytes.clone(), &ImportOptions::default())
        .expect("load_document succeeds");

    let exported = PdfExporter
        .export_to_bytes(&doc, &SaveOptions::default())
        .expect("export_to_bytes succeeds");

    assert_eq!(
        exported, pdf_bytes,
        "pristine document export must be byte-for-byte identical"
    );

    let orig = render_page_rgba(Arc::new(pdf_bytes), None, 0, 1.0).expect("original page renders");
    let after = render_page_rgba(Arc::new(exported), None, 0, 1.0).expect("exported page renders");

    let diff = compare_tiles(&orig, &after, None).expect("compare_tiles should succeed");
    assert!(
        (diff.ssim - 1.0).abs() < f64::EPSILON,
        "expected SSIM == 1.0, got {}",
        diff.ssim
    );
    assert_eq!(
        diff.differing_pixels, 0,
        "expected 0 differing pixels on pristine roundtrip"
    );
}

#[test]
fn dirty_page_surgical_patch_preserves_untouched_region() {
    // Draw a dark blue header bar in the top half of a 200x200 page
    // (PDF y=150..180 corresponds to top-down y=20..50).
    let stream = b"0.1 0.2 0.6 rg 20 150 160 30 re f";
    let pdf_bytes = build_minimal_pdf(&[(200, 200, stream)]);

    let mut doc = load_document(pdf_bytes.clone(), &ImportOptions::default())
        .expect("load_document succeeds");
    extract_page_scene_graph(&mut doc, 0, None).expect("extract_page_scene_graph succeeds");

    let page_id = doc.pages[0].id;
    let red_rect = SceneNode::VectorPath(VectorPathNode {
        id: NodeId(9001),
        origin: None,
        dirty: true,
        subpaths: vec![EditableSubpath {
            points: vec![
                AnchorPoint::corner(Point::new(120.0, 120.0)),
                AnchorPoint::corner(Point::new(180.0, 120.0)),
                AnchorPoint::corner(Point::new(180.0, 180.0)),
                AnchorPoint::corner(Point::new(120.0, 180.0)),
            ],
            closed: true,
        }],
        fill: Some(Paint::Solid(Color::rgb(255, 0, 0))),
        stroke: None,
        transform: Affine::IDENTITY,
        clip_path: None,
    });

    doc.execute_command(Box::new(AddNodeCommand::new(page_id, red_rect)))
        .expect("AddNodeCommand succeeds");

    let exported = PdfExporter
        .export_to_bytes(&doc, &SaveOptions::default())
        .expect("export_to_bytes succeeds");

    let orig = render_page_rgba(Arc::new(pdf_bytes), None, 0, 1.0).expect("original page renders");
    let after = render_page_rgba(Arc::new(exported), None, 0, 1.0).expect("exported page renders");

    let top_diff = compare_tiles(&orig, &after, Some((0, 0, orig.width, orig.height / 2)))
        .expect("compare_tiles should succeed");
    assert!(
        top_diff.ssim >= 0.999,
        "expected untouched top region SSIM >= 0.999, got {}",
        top_diff.ssim
    );
    assert_eq!(
        top_diff.differing_pixels, 0,
        "expected untouched top region to have 0 differing pixels"
    );

    let edited_diff = compare_tiles(&orig, &after, Some((110, 110, 80, 80)))
        .expect("compare_tiles should succeed");
    assert!(
        edited_diff.differing_pixels > 0,
        "expected bottom-right edited region to contain differing pixels"
    );
}

#[test]
fn piece_info_roundtrip_preserves_table_and_text_structure() {
    let pdf_bytes = build_minimal_pdf(&[(400, 400, b"")]);
    let mut doc =
        load_document(pdf_bytes, &ImportOptions::default()).expect("load_document succeeds");
    let page_id = doc.pages[0].id;

    let table = SceneNode::Table(TableNode {
        id: NodeId(500),
        origins: Vec::new(),
        dirty: true,
        bounds: Rect::new(20.0, 20.0, 220.0, 100.0),
        col_widths: vec![100.0, 100.0],
        row_heights: vec![40.0, 40.0],
        cells: vec![
            vec![
                make_table_cell(501, Rect::new(20.0, 20.0, 120.0, 60.0), "A1"),
                make_table_cell(502, Rect::new(120.0, 20.0, 220.0, 60.0), "B1"),
            ],
            vec![
                make_table_cell(503, Rect::new(20.0, 60.0, 120.0, 100.0), "A2"),
                make_table_cell(504, Rect::new(120.0, 60.0, 220.0, 100.0), "B2"),
            ],
        ],
    });

    let note = SceneNode::TextBlock(make_text_block(
        600,
        Rect::new(20.0, 140.0, 260.0, 180.0),
        "EditPDF Note",
    ));

    doc.execute_command(Box::new(AddNodeCommand::new(page_id, table)))
        .expect("add table succeeds");
    doc.execute_command(Box::new(AddNodeCommand::new(page_id, note)))
        .expect("add text note succeeds");

    let exported = PdfExporter
        .export_to_bytes(
            &doc,
            &SaveOptions {
                embed_piece_info: true,
                atomic_write: false,
                allow_invalidate_signatures: false,
            },
        )
        .expect("export_to_bytes succeeds");

    let nodes = read_page_piece_info(&exported, None, 0)
        .expect("PieceInfo should be present on exported page");

    let found_table = nodes.iter().find_map(|n| match n {
        SceneNode::Table(t) => Some(t),
        _ => None,
    });
    let table_node = found_table.expect("expected SceneNode::Table in PieceInfo");
    assert_eq!(table_node.row_count(), 2);
    assert_eq!(table_node.col_count(), 2);

    let cell_text = |r: usize, c: usize| -> String {
        table_node.cells[r][c]
            .content
            .paragraphs
            .iter()
            .flat_map(|p| &p.runs)
            .map(|run| run.text.as_str())
            .collect()
    };
    assert_eq!(cell_text(0, 0), "A1");
    assert_eq!(cell_text(1, 1), "B2");

    let has_note = nodes.iter().any(|n| match n {
        SceneNode::TextBlock(tb) => {
            let text: String = tb
                .paragraphs
                .iter()
                .flat_map(|p| &p.runs)
                .map(|run| run.text.as_str())
                .collect();
            text == "EditPDF Note"
        }
        _ => false,
    });
    assert!(
        has_note,
        "expected SceneNode::TextBlock with 'EditPDF Note' in PieceInfo"
    );
}

#[test]
fn page_reorder_and_rotate_roundtrip_renders_cleanly() {
    let page0_stream = b"0.2 0.4 0.8 rg 10 10 50 50 re f";
    let page1_stream = b"0.8 0.3 0.2 rg 10 10 80 40 re f";
    let pdf_bytes = build_minimal_pdf(&[(200, 300, page0_stream), (400, 250, page1_stream)]);

    let mut doc =
        load_document(pdf_bytes, &ImportOptions::default()).expect("load_document succeeds");
    assert_eq!(doc.pages.len(), 2);

    let first_page_id = doc.pages[0].id;

    doc.execute_command(Box::new(ReorderPageCommand::new(0, 1)))
        .expect("ReorderPageCommand succeeds");
    doc.execute_command(Box::new(RotatePageCommand::new(first_page_id, 1)))
        .expect("RotatePageCommand succeeds");

    let exported = PdfExporter
        .export_to_bytes(&doc, &SaveOptions::default())
        .expect("export_to_bytes succeeds");

    let reimported = load_document(exported.clone(), &ImportOptions::default())
        .expect("re-importing exported PDF succeeds");
    assert_eq!(reimported.pages.len(), 2);

    let exported_arc = Arc::new(exported);
    let rendered_p0 = render_page_rgba(exported_arc.clone(), None, 0, 1.0).expect("page 0 renders");
    let rendered_p1 = render_page_rgba(exported_arc, None, 1, 1.0).expect("page 1 renders");

    // Page 0 is the former page 1 (400 x 250, unrotated).
    assert_eq!(rendered_p0.width, 400);
    assert_eq!(rendered_p0.height, 250);

    // Page 1 is the former page 0 (200 x 300) rotated +90 deg -> 300 x 200.
    assert_eq!(rendered_p1.width, 300);
    assert_eq!(rendered_p1.height, 200);
}

#[test]
fn ctm_flipped_pdf_added_text_renders_right_side_up() {
    // Emulate Chrome/Word/Skia/Canva PDFs that leave a top-level Y-flipping/scaling CTM
    // (and even a stray unmatched `Q`) in the page content stream outside `q ... Q`.
    let flipped_stream = b"Q 1 0 0 -1 0 200 cm 0.5 0 0 0.5 0 0 cm";
    let flipped_pdf = build_minimal_pdf(&[(200, 200, flipped_stream)]);
    let clean_pdf = build_minimal_pdf(&[(200, 200, b"")]);

    let make_text_node = |id: NodeId| {
        SceneNode::TextBlock(TextBlockNode {
            id,
            origin: None,
            dirty: true,
            bounds: Rect::new(30.0, 60.0, 180.0, 120.0),
            transform: Affine::IDENTITY,
            paragraphs: vec![Paragraph {
                runs: vec![TextRun {
                    text: String::from("TTTTT"),
                    style: TextStyle {
                        font_size: 36.0,
                        color: Color::BLACK,
                        ..TextStyle::default()
                    },
                }],
                ..Paragraph::default()
            }],
            reflow_mode: ReflowMode::AutoWrap,
        })
    };

    let mut flipped_doc =
        load_document(flipped_pdf, &ImportOptions::default()).expect("load flipped PDF");
    let flipped_page_id = flipped_doc.pages[0].id;
    let flipped_node_id = flipped_doc.next_node_id();
    flipped_doc
        .execute_command(Box::new(AddNodeCommand::new(
            flipped_page_id,
            make_text_node(flipped_node_id),
        )))
        .expect("add text to flipped PDF");

    let mut clean_doc =
        load_document(clean_pdf, &ImportOptions::default()).expect("load clean reference PDF");
    let clean_page_id = clean_doc.pages[0].id;
    let clean_node_id = clean_doc.next_node_id();
    clean_doc
        .execute_command(Box::new(AddNodeCommand::new(
            clean_page_id,
            make_text_node(clean_node_id),
        )))
        .expect("add text to clean PDF");

    let flipped_exported = PdfExporter
        .export_to_bytes(&flipped_doc, &SaveOptions::default())
        .expect("export flipped PDF");
    let clean_exported = PdfExporter
        .export_to_bytes(&clean_doc, &SaveOptions::default())
        .expect("export clean PDF");

    let flipped_img =
        render_page_rgba(Arc::new(flipped_exported), None, 0, 1.0).expect("render flipped PDF");
    let clean_img =
        render_page_rgba(Arc::new(clean_exported), None, 0, 1.0).expect("render clean PDF");

    let diff = compare_tiles(&clean_img, &flipped_img, None).expect("compare_tiles succeeds");
    assert!(
        diff.ssim >= 0.999,
        "text in Y-flipped CTM PDF must match upright reference (SSIM got {})",
        diff.ssim
    );
    assert_eq!(
        diff.differing_pixels, 0,
        "expected 0 differing pixels between CTM-isolated and reference text"
    );
}

#[test]
fn full_user_editing_workflow_roundtrip() {
    // Realistic page with existing text inside a top-level Y-flipped CTM.
    let stream = b"q 0.9 0.9 0.9 rg 20 20 260 260 re f Q BT /F1 16 Tf 30 240 Td (Origine) Tj ET";
    let pdf_bytes = build_minimal_pdf(&[(300, 300, stream)]);

    let mut doc =
        load_document(pdf_bytes, &ImportOptions::default()).expect("load_document succeeds");
    extract_page_scene_graph(&mut doc, 0, None).expect("extract_page_scene_graph succeeds");
    let page_id = doc.pages[0].id;

    // 1. Edit existing text if extracted, style it, and move it.
    if let Some(existing_tb_id) = doc.pages[0].nodes.iter().find_map(|n| match n {
        SceneNode::TextBlock(tb) => Some(tb.id),
        _ => None,
    }) {
        doc.execute_command(Box::new(EditTextCommand::new(
            page_id,
            existing_tb_id,
            vec![Paragraph {
                runs: vec![TextRun {
                    text: String::from("Modificato"),
                    style: TextStyle {
                        font_size: 16.0,
                        bold: true,
                        color: Color::rgb(20, 40, 160),
                        ..TextStyle::default()
                    },
                }],
                ..Paragraph::default()
            }],
        )))
        .expect("EditTextCommand succeeds");

        doc.execute_command(Box::new(StyleTextCommand::new(
            page_id,
            existing_tb_id,
            TextStyle {
                font_size: 18.0,
                bold: true,
                italic: true,
                underline: true,
                color: Color::rgb(180, 20, 20),
                ..TextStyle::default()
            },
            Some(TextAlign::Center),
        )))
        .expect("StyleTextCommand succeeds");

        doc.execute_command(Box::new(MoveNodeCommand::new(
            page_id,
            existing_tb_id,
            10.0,
            12.0,
        )))
        .expect("MoveNodeCommand succeeds");
    }

    // 2. Insert a 2x2 table, edit a cell, insert a row, and resize a column.
    let table_id = doc.next_node_id();
    let borders = CellBorders::all(BorderStyle::default());
    let cell = |txt: &str| TableCell {
        content: TextBlockNode {
            id: NodeId(0),
            origin: None,
            dirty: false,
            bounds: Rect::ZERO,
            transform: Affine::IDENTITY,
            paragraphs: vec![Paragraph {
                runs: vec![TextRun {
                    text: String::from(txt),
                    style: TextStyle::default(),
                }],
                ..Paragraph::default()
            }],
            reflow_mode: ReflowMode::AutoWrap,
        },
        rowspan: 1,
        colspan: 1,
        borders: borders.clone(),
        fill: None,
        padding: CellPadding::default(),
    };
    doc.execute_command(Box::new(AddNodeCommand::new(
        page_id,
        SceneNode::Table(TableNode {
            id: table_id,
            origins: Vec::new(),
            dirty: true,
            bounds: Rect::new(20.0, 110.0, 220.0, 170.0),
            col_widths: vec![100.0, 100.0],
            row_heights: vec![30.0, 30.0],
            cells: vec![vec![cell("A1"), cell("B1")], vec![cell("A2"), cell("B2")]],
        }),
    )))
    .expect("Add table succeeds");

    doc.execute_command(Box::new(EditTableCellCommand::new(
        page_id,
        table_id,
        0,
        1,
        vec![Paragraph {
            runs: vec![TextRun {
                text: String::from("Nuova"),
                style: TextStyle::default(),
            }],
            ..Paragraph::default()
        }],
    )))
    .expect("EditTableCellCommand succeeds");

    doc.execute_command(Box::new(InsertTableRowCommand::new(
        page_id, table_id, 2, 24.0,
    )))
    .expect("InsertTableRowCommand succeeds");

    doc.execute_command(Box::new(ResizeTableColumnCommand::new(
        page_id, table_id, 0, 120.0,
    )))
    .expect("ResizeTableColumnCommand succeeds");

    // 3. Add a cubic Bézier curve and edit one anchor point.
    let bez_id = doc.next_node_id();
    doc.execute_command(Box::new(AddNodeCommand::new(
        page_id,
        SceneNode::VectorPath(VectorPathNode {
            id: bez_id,
            origin: None,
            dirty: true,
            subpaths: vec![EditableSubpath {
                points: vec![
                    AnchorPoint::smooth(
                        Point::new(30.0, 230.0),
                        None,
                        Some(Point::new(80.0, 200.0)),
                    ),
                    AnchorPoint::smooth(
                        Point::new(180.0, 230.0),
                        Some(Point::new(130.0, 260.0)),
                        None,
                    ),
                ],
                closed: false,
            }],
            fill: None,
            stroke: None,
            transform: Affine::IDENTITY,
            clip_path: None,
        }),
    )))
    .expect("Add Bezier succeeds");

    doc.execute_command(Box::new(EditBezierPointCommand::new(
        page_id,
        bez_id,
        0,
        1,
        AnchorPoint::smooth(
            Point::new(210.0, 235.0),
            Some(Point::new(150.0, 265.0)),
            None,
        ),
    )))
    .expect("EditBezierPointCommand succeeds");

    // 4. Undo & Redo round-trip check.
    doc.undo().expect("undo succeeds");
    doc.redo().expect("redo succeeds");

    // 5. Export and verify rendering via hayro succeeds cleanly.
    let exported = PdfExporter
        .export_to_bytes(&doc, &SaveOptions::default())
        .expect("export succeeds");
    assert!(!exported.is_empty());

    let rendered = render_page_rgba(Arc::new(exported), None, 0, 1.0)
        .expect("exported workflow PDF renders cleanly");
    assert_eq!(rendered.width, 300);
    assert_eq!(rendered.height, 300);
}
