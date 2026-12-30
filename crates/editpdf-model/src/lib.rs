//! Core in-memory document model, scene graph, provenance tracking, and undo/redo commands
//! for EditPDF.

pub mod command;
pub mod document;
pub mod error;
pub mod hit_test;
pub mod page;
pub mod scene;
pub mod table;
pub mod vector;

pub use hit_test::{hit_test_nodes, hit_test_page, is_text_block_visible, is_vector_path_visible};

pub use command::{
    AddNodeCommand, CropImageCommand, DeleteBezierPointCommand, DeleteNodeCommand,
    DeletePageCommand, DeleteTableColumnCommand, DeleteTableRowCommand, EditBezierPointCommand,
    EditCommand, EditTableCellCommand, EditTextCommand, InsertBezierPointCommand,
    InsertPageCommand, InsertTableColumnCommand, InsertTableRowCommand, MoveNodeCommand,
    ReorderNodeZOrderCommand, ReorderPageCommand, ReplaceImageCommand, ReplaceTextBatchCommand,
    ResizeNodeCommand, ResizeTableColumnCommand, ResizeTableRowCommand, ResizeTextBlockCommand,
    RotatePageCommand, StyleTableCellCommand, StyleTextCommand, StyleVectorCommand, UndoRedoStack,
};
pub use document::{
    Document, DocumentMetadata, FontResource, FontResourceId, ImageResource, ImageResourceId,
    ResourceStore, SecurityState,
};
pub use error::ModelError;
pub use page::{Page, PageId, PageState, Rotation, StreamOrigin};
pub use scene::{
    Color, GroupNode, ImageNode, NodeId, Paragraph, ReflowMode, SceneNode, TextAlign,
    TextBlockNode, TextRun, TextStyle,
};
pub use table::{BorderStyle, CellBorders, CellPadding, TableCell, TableNode};
pub use vector::{
    AnchorPoint, EditableSubpath, LineCap, LineJoin, Paint, StrokeStyle, VectorPathNode,
};

#[cfg(test)]
mod tests {
    use kurbo::{Affine, PathEl, Point, Rect};

    use super::*;

    fn sample_text_node(id: u64, origin_op: usize) -> SceneNode {
        SceneNode::TextBlock(TextBlockNode {
            id: NodeId(id),
            origin: Some(StreamOrigin {
                content_stream_index: 0,
                op_range: origin_op..(origin_op + 3),
                xobject_path: Vec::new(),
            }),
            extra_origins: Vec::new(),
            dirty: false,
            bounds: Rect::new(10.0, 20.0, 200.0, 60.0),
            transform: Affine::IDENTITY,
            paragraphs: vec![Paragraph {
                runs: vec![TextRun {
                    text: String::from("Hello EditPDF"),
                    style: TextStyle::default(),
                }],
                ..Paragraph::default()
            }],
            reflow_mode: ReflowMode::AutoWrap,
        })
    }

    fn sample_document() -> Document {
        let mut doc = Document::new_empty();
        let mut page = Page::new_from_source(PageId(1), 0, Rect::new(0.0, 0.0, 595.0, 842.0));
        page.state = PageState::Loaded;
        page.nodes.push(sample_text_node(10, 0));
        page.nodes.push(sample_text_node(20, 10));
        page.nodes.push(sample_text_node(30, 20));
        doc.pages.push(page);
        doc
    }

    #[test]
    fn move_node_command_apply_and_revert() {
        let mut doc = sample_document();

        doc.execute_command(Box::new(MoveNodeCommand::new(
            PageId(1),
            NodeId(20),
            15.0,
            -25.0,
        )))
        .expect("move should succeed");

        let page = doc.page(PageId(1)).expect("page exists");
        assert_eq!(page.state, PageState::Dirty);
        let node = page.node(NodeId(20)).expect("node exists");
        assert!(node.is_dirty());
        if let SceneNode::TextBlock(tb) = node {
            let coeffs = tb.transform.as_coeffs();
            assert!((coeffs[4] - 15.0).abs() < 1e-9);
            assert!((coeffs[5] - (-25.0)).abs() < 1e-9);
        } else {
            panic!("expected TextBlock");
        }

        doc.undo().expect("undo should succeed");

        let page = doc.page(PageId(1)).expect("page exists");
        assert_eq!(page.state, PageState::Loaded);
        let node = page.node(NodeId(20)).expect("node exists");
        assert!(!node.is_dirty());
        if let SceneNode::TextBlock(tb) = node {
            let coeffs = tb.transform.as_coeffs();
            assert!(coeffs[4].abs() < 1e-9);
            assert!(coeffs[5].abs() < 1e-9);
        } else {
            panic!("expected TextBlock");
        }
    }

    #[test]
    fn delete_node_command_restores_z_order_and_removed_origins() {
        let mut doc = sample_document();

        doc.execute_command(Box::new(DeleteNodeCommand::new(PageId(1), NodeId(20))))
            .expect("delete should succeed");

        {
            let page = doc.page(PageId(1)).expect("page exists");
            assert_eq!(page.state, PageState::Dirty);
            let ids: Vec<NodeId> = page.nodes.iter().map(SceneNode::id).collect();
            assert_eq!(ids, vec![NodeId(10), NodeId(30)]);
            assert_eq!(page.removed_origins.len(), 1);
            assert_eq!(page.removed_origins[0].op_range, 10..13);
        }

        doc.undo().expect("undo delete should succeed");

        {
            let page = doc.page(PageId(1)).expect("page exists");
            assert_eq!(page.state, PageState::Loaded);
            let ids: Vec<NodeId> = page.nodes.iter().map(SceneNode::id).collect();
            assert_eq!(ids, vec![NodeId(10), NodeId(20), NodeId(30)]);
            assert!(page.removed_origins.is_empty());
        }

        doc.redo().expect("redo delete should succeed");

        {
            let page = doc.page(PageId(1)).expect("page exists");
            assert_eq!(page.state, PageState::Dirty);
            let ids: Vec<NodeId> = page.nodes.iter().map(SceneNode::id).collect();
            assert_eq!(ids, vec![NodeId(10), NodeId(30)]);
            assert_eq!(page.removed_origins.len(), 1);
        }
    }

    #[test]
    fn undo_redo_stack_invalidates_redo_on_new_command() {
        let mut doc = sample_document();

        doc.execute_command(Box::new(MoveNodeCommand::new(
            PageId(1),
            NodeId(10),
            5.0,
            0.0,
        )))
        .expect("first move");
        doc.execute_command(Box::new(MoveNodeCommand::new(
            PageId(1),
            NodeId(10),
            5.0,
            0.0,
        )))
        .expect("second move");

        assert_eq!(doc.history.undo_len(), 2);
        assert!(!doc.can_redo());

        doc.undo().expect("undo second move");
        assert_eq!(doc.history.undo_len(), 1);
        assert_eq!(doc.history.redo_len(), 1);
        assert!(doc.can_redo());

        // Executing a new command must clear the redo stack.
        doc.execute_command(Box::new(MoveNodeCommand::new(
            PageId(1),
            NodeId(30),
            0.0,
            10.0,
        )))
        .expect("third move");

        assert_eq!(doc.history.undo_len(), 2);
        assert_eq!(doc.history.redo_len(), 0);
        assert!(!doc.can_redo());
        assert!(matches!(doc.redo(), Err(ModelError::NothingToRedo)));
    }

    #[test]
    fn editable_subpath_to_bez_path_lines_and_curves() {
        // Closed polygon with straight edges.
        let triangle = EditableSubpath {
            points: vec![
                AnchorPoint::corner(Point::new(0.0, 0.0)),
                AnchorPoint::corner(Point::new(10.0, 0.0)),
                AnchorPoint::corner(Point::new(5.0, 10.0)),
            ],
            closed: true,
        };
        let tri_path = triangle.to_bez_path();
        assert_eq!(
            tri_path.elements(),
            &[
                PathEl::MoveTo(Point::new(0.0, 0.0)),
                PathEl::LineTo(Point::new(10.0, 0.0)),
                PathEl::LineTo(Point::new(5.0, 10.0)),
                PathEl::ClosePath,
            ]
        );

        // Open cubic Bézier segment.
        let curve = EditableSubpath {
            points: vec![
                AnchorPoint::smooth(Point::new(0.0, 0.0), None, Some(Point::new(0.0, 10.0))),
                AnchorPoint::smooth(Point::new(20.0, 0.0), Some(Point::new(20.0, 10.0)), None),
            ],
            closed: false,
        };
        let curve_path = curve.to_bez_path();
        assert_eq!(
            curve_path.elements(),
            &[
                PathEl::MoveTo(Point::new(0.0, 0.0)),
                PathEl::CurveTo(
                    Point::new(0.0, 10.0),
                    Point::new(20.0, 10.0),
                    Point::new(20.0, 0.0),
                ),
            ]
        );
    }

    fn sample_multi_page_document() -> Document {
        let mut doc = Document::new_empty();
        for i in 0..3 {
            let page =
                Page::new_from_source(PageId((i + 1) as u64), i, Rect::new(0.0, 0.0, 595.0, 842.0));
            doc.pages.push(page);
        }
        doc
    }

    #[test]
    fn reorder_page_command_apply_undo_redo_and_bounds() {
        let mut doc = sample_multi_page_document();

        assert!(matches!(
            doc.execute_command(Box::new(ReorderPageCommand::new(0, 5))),
            Err(ModelError::InvalidIndex { index: 5, len: 3 })
        ));

        doc.execute_command(Box::new(ReorderPageCommand::new(0, 2)))
            .expect("reorder should succeed");
        let ids = |d: &Document| d.pages.iter().map(|p| p.id).collect::<Vec<_>>();
        assert_eq!(ids(&doc), vec![PageId(2), PageId(3), PageId(1)]);

        doc.undo().expect("undo reorder");
        assert_eq!(ids(&doc), vec![PageId(1), PageId(2), PageId(3)]);

        doc.redo().expect("redo reorder");
        assert_eq!(ids(&doc), vec![PageId(2), PageId(3), PageId(1)]);
    }

    #[test]
    fn rotate_page_command_apply_undo_redo() {
        let mut doc = sample_multi_page_document();
        assert_eq!(doc.page(PageId(2)).unwrap().state, PageState::Pristine);
        assert_eq!(doc.page(PageId(2)).unwrap().rotation, Rotation::Deg0);

        doc.execute_command(Box::new(RotatePageCommand::new(PageId(2), -1)))
            .expect("rotate CCW should succeed");
        assert_eq!(doc.page(PageId(2)).unwrap().rotation, Rotation::Deg270);
        assert_eq!(doc.page(PageId(2)).unwrap().state, PageState::Dirty);

        doc.undo().expect("undo rotate");
        assert_eq!(doc.page(PageId(2)).unwrap().rotation, Rotation::Deg0);
        assert_eq!(doc.page(PageId(2)).unwrap().state, PageState::Pristine);

        doc.redo().expect("redo rotate");
        assert_eq!(doc.page(PageId(2)).unwrap().rotation, Rotation::Deg270);
        assert_eq!(doc.page(PageId(2)).unwrap().state, PageState::Dirty);
    }

    #[test]
    fn insert_and_delete_page_commands_apply_undo_redo() {
        let mut doc = sample_multi_page_document();
        let blank = Page::new_blank(PageId(99), Rect::new(0.0, 0.0, 612.0, 792.0));

        doc.execute_command(Box::new(InsertPageCommand::new(1, blank)))
            .expect("insert page");
        let ids = |d: &Document| d.pages.iter().map(|p| p.id).collect::<Vec<_>>();
        assert_eq!(ids(&doc), vec![PageId(1), PageId(99), PageId(2), PageId(3)]);

        doc.undo().expect("undo insert");
        assert_eq!(ids(&doc), vec![PageId(1), PageId(2), PageId(3)]);

        doc.redo().expect("redo insert");
        assert_eq!(ids(&doc), vec![PageId(1), PageId(99), PageId(2), PageId(3)]);

        doc.execute_command(Box::new(DeletePageCommand::new(1)))
            .expect("delete page");
        assert_eq!(ids(&doc), vec![PageId(1), PageId(2), PageId(3)]);

        doc.undo().expect("undo delete");
        assert_eq!(ids(&doc), vec![PageId(1), PageId(99), PageId(2), PageId(3)]);

        doc.redo().expect("redo delete");
        assert_eq!(ids(&doc), vec![PageId(1), PageId(2), PageId(3)]);
    }

    #[test]
    fn add_node_command_apply_undo_redo() {
        let mut doc = sample_document();
        let new_node = sample_text_node(40, 30);

        doc.execute_command(Box::new(AddNodeCommand::new(PageId(1), new_node)))
            .expect("add node");
        {
            let page = doc.page(PageId(1)).unwrap();
            assert_eq!(page.state, PageState::Dirty);
            let added = page.node(NodeId(40)).expect("added node present");
            assert!(added.is_dirty());
        }

        doc.undo().expect("undo add node");
        {
            let page = doc.page(PageId(1)).unwrap();
            assert_eq!(page.state, PageState::Loaded);
            assert!(page.node(NodeId(40)).is_none());
        }

        doc.redo().expect("redo add node");
        {
            let page = doc.page(PageId(1)).unwrap();
            assert_eq!(page.state, PageState::Dirty);
            assert!(page.node(NodeId(40)).is_some());
        }
    }

    #[test]
    fn resize_node_command_apply_undo_redo_and_validation() {
        let mut doc = sample_document();

        assert!(matches!(
            doc.execute_command(Box::new(ResizeNodeCommand::new(
                PageId(1),
                NodeId(10),
                0.0,
                1.0
            ))),
            Err(ModelError::CommandFailed(_))
        ));
        assert!(matches!(
            doc.execute_command(Box::new(ResizeNodeCommand::new(
                PageId(1),
                NodeId(10),
                f64::NAN,
                1.0
            ))),
            Err(ModelError::CommandFailed(_))
        ));

        let orig_bounds = doc
            .find_node(PageId(1), NodeId(10))
            .unwrap()
            .bounds()
            .unwrap();

        doc.execute_command(Box::new(ResizeNodeCommand::new(
            PageId(1),
            NodeId(10),
            2.0,
            0.5,
        )))
        .expect("resize should succeed");

        let resized_bounds = doc
            .find_node(PageId(1), NodeId(10))
            .unwrap()
            .bounds()
            .unwrap();
        assert!((resized_bounds.x0 - orig_bounds.x0).abs() < 1e-9);
        assert!((resized_bounds.y0 - orig_bounds.y0).abs() < 1e-9);
        assert!((resized_bounds.width() - orig_bounds.width() * 2.0).abs() < 1e-9);
        assert!((resized_bounds.height() - orig_bounds.height() * 0.5).abs() < 1e-9);
        assert!(doc.find_node(PageId(1), NodeId(10)).unwrap().is_dirty());
        assert_eq!(doc.page(PageId(1)).unwrap().state, PageState::Dirty);

        doc.undo().expect("undo resize");
        let reverted_bounds = doc
            .find_node(PageId(1), NodeId(10))
            .unwrap()
            .bounds()
            .unwrap();
        assert!((reverted_bounds.x0 - orig_bounds.x0).abs() < 1e-9);
        assert!((reverted_bounds.y0 - orig_bounds.y0).abs() < 1e-9);
        assert!((reverted_bounds.width() - orig_bounds.width()).abs() < 1e-9);
        assert!((reverted_bounds.height() - orig_bounds.height()).abs() < 1e-9);
        assert!(!doc.find_node(PageId(1), NodeId(10)).unwrap().is_dirty());
        assert_eq!(doc.page(PageId(1)).unwrap().state, PageState::Loaded);

        doc.redo().expect("redo resize");
        let redone_bounds = doc
            .find_node(PageId(1), NodeId(10))
            .unwrap()
            .bounds()
            .unwrap();
        assert!((redone_bounds.width() - orig_bounds.width() * 2.0).abs() < 1e-9);
    }

    #[test]
    fn replace_and_crop_image_commands_apply_undo_redo() {
        let mut doc = sample_document();
        let img_node = SceneNode::Image(ImageNode {
            id: NodeId(50),
            origin: None,
            dirty: false,
            image_ref: ImageResourceId(1),
            transform: Affine::scale_non_uniform(100.0, 80.0),
            clip_path: None,
            opacity: 1.0,
        });
        doc.page_mut(PageId(1)).unwrap().nodes.push(img_node);

        doc.execute_command(Box::new(ReplaceImageCommand::new(
            PageId(1),
            NodeId(50),
            ImageResourceId(2),
        )))
        .expect("replace image");
        if let SceneNode::Image(img) = doc.find_node(PageId(1), NodeId(50)).unwrap() {
            assert_eq!(img.image_ref, ImageResourceId(2));
            assert!(img.dirty);
        } else {
            panic!("expected ImageNode");
        }

        doc.undo().expect("undo replace image");
        if let SceneNode::Image(img) = doc.find_node(PageId(1), NodeId(50)).unwrap() {
            assert_eq!(img.image_ref, ImageResourceId(1));
            assert!(!img.dirty);
        } else {
            panic!("expected ImageNode");
        }
        assert_eq!(doc.page(PageId(1)).unwrap().state, PageState::Loaded);

        doc.redo().expect("redo replace image");
        if let SceneNode::Image(img) = doc.find_node(PageId(1), NodeId(50)).unwrap() {
            assert_eq!(img.image_ref, ImageResourceId(2));
        } else {
            panic!("expected ImageNode");
        }

        let mut clip = kurbo::BezPath::new();
        clip.move_to(Point::new(10.0, 10.0));
        clip.line_to(Point::new(50.0, 10.0));
        clip.line_to(Point::new(50.0, 50.0));
        clip.close_path();

        doc.execute_command(Box::new(CropImageCommand::new(
            PageId(1),
            NodeId(50),
            Some(clip.clone()),
        )))
        .expect("crop image");
        if let SceneNode::Image(img) = doc.find_node(PageId(1), NodeId(50)).unwrap() {
            assert_eq!(
                img.clip_path.as_ref().map(|p| p.elements()),
                Some(clip.elements())
            );
        } else {
            panic!("expected ImageNode");
        }

        doc.undo().expect("undo crop image");
        if let SceneNode::Image(img) = doc.find_node(PageId(1), NodeId(50)).unwrap() {
            assert!(img.clip_path.is_none());
        } else {
            panic!("expected ImageNode");
        }

        doc.redo().expect("redo crop image");
        if let SceneNode::Image(img) = doc.find_node(PageId(1), NodeId(50)).unwrap() {
            assert_eq!(
                img.clip_path.as_ref().map(|p| p.elements()),
                Some(clip.elements())
            );
        } else {
            panic!("expected ImageNode");
        }
    }
}
