use std::ops::Range;
use std::sync::Arc;

use kurbo::Rect;
use serde::{Deserialize, Serialize};

use crate::scene::{NodeId, SceneNode};

/// Unique identifier for a page within a [`crate::Document`].
#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash, Ord, PartialOrd, Serialize, Deserialize)]
pub struct PageId(pub u64);

/// Clockwise page rotation in 90-degree increments.
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq, Hash, Serialize, Deserialize)]
pub enum Rotation {
    #[default]
    Deg0,
    Deg90,
    Deg180,
    Deg270,
}

impl Rotation {
    /// Returns the rotation angle in degrees (`0`, `90`, `180`, or `270`).
    #[must_use]
    pub const fn degrees(self) -> u16 {
        match self {
            Self::Deg0 => 0,
            Self::Deg90 => 90,
            Self::Deg180 => 180,
            Self::Deg270 => 270,
        }
    }
}

/// Lifecycle state of a page for surgical export optimization.
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq, Hash, Serialize, Deserialize)]
pub enum PageState {
    /// Unmodified page eligible for byte-for-byte copy from the original PDF.
    #[default]
    Pristine,
    /// Scene graph has been extracted, but no user edits have occurred yet.
    Loaded,
    /// At least one modification has occurred; requires surgical content stream patching.
    Dirty,
}

/// Provenance of a [`SceneNode`] inside the original PDF content stream.
#[derive(Clone, Debug, Eq, PartialEq, Hash, Serialize, Deserialize)]
pub struct StreamOrigin {
    /// Zero-based index into the page's content stream array.
    pub content_stream_index: usize,
    /// Operator index range (`start..end`) in the parsed content stream.
    pub op_range: Range<usize>,
    /// Nested Form XObject object numbers leading to this stream (empty if top-level).
    pub xobject_path: Vec<u32>,
}

/// A single page in a [`crate::Document`].
#[derive(Clone, Debug)]
pub struct Page {
    pub id: PageId,
    /// Zero-based index in the source PDF, or `None` for newly created blank pages.
    pub source_page_index: Option<usize>,
    /// Optional source PDF bytes when this page was merged from an external PDF document.
    pub source_bytes_override: Option<Arc<Vec<u8>>>,
    pub media_box: Rect,
    pub crop_box: Option<Rect>,
    pub rotation: Rotation,
    pub state: PageState,
    /// Scene nodes ordered by z-index (bottom-to-top paint order).
    pub nodes: Vec<SceneNode>,
    /// Content stream origins of deleted nodes to suppress during surgical export.
    pub removed_origins: Vec<StreamOrigin>,
    /// Original page-space bounds of modified, styled, moved, or deleted PDF-backed text blocks
    /// whose original text-showing operators should be surgically suppressed from the content
    /// stream (and Form XObjects) without painting over the original background.
    pub suppressed_text_rects: Vec<Rect>,
    /// Explicit opaque redaction rectangles (unused by standard text edits so original page
    /// backgrounds are preserved intact).
    pub redacted_rects: Vec<Rect>,
}

impl Page {
    /// Creates a new blank page with no source PDF backing.
    #[must_use]
    pub fn new_blank(id: PageId, media_box: Rect) -> Self {
        Self {
            id,
            source_page_index: None,
            source_bytes_override: None,
            media_box,
            crop_box: None,
            rotation: Rotation::Deg0,
            state: PageState::Dirty,
            nodes: Vec::new(),
            removed_origins: Vec::new(),
            suppressed_text_rects: Vec::new(),
            redacted_rects: Vec::new(),
        }
    }

    /// Creates a pristine page backed by a page in the source PDF.
    #[must_use]
    pub fn new_from_source(id: PageId, source_page_index: usize, media_box: Rect) -> Self {
        Self {
            id,
            source_page_index: Some(source_page_index),
            source_bytes_override: None,
            media_box,
            crop_box: None,
            rotation: Rotation::Deg0,
            state: PageState::Pristine,
            nodes: Vec::new(),
            removed_origins: Vec::new(),
            suppressed_text_rects: Vec::new(),
            redacted_rects: Vec::new(),
        }
    }

    /// Marks this page as modified so export performs surgical patching.
    pub fn mark_dirty(&mut self) {
        self.state = PageState::Dirty;
    }

    /// Returns the index of a top-level node matching `node_id`, if present.
    #[must_use]
    pub fn node_index(&self, node_id: NodeId) -> Option<usize> {
        self.nodes.iter().position(|n| n.id() == node_id)
    }

    /// Finds a node by [`NodeId`], searching recursively into [`crate::GroupNode`] children.
    #[must_use]
    pub fn node(&self, node_id: NodeId) -> Option<&SceneNode> {
        self.nodes.iter().find_map(|n| n.find_node(node_id))
    }

    /// Finds a mutable node by [`NodeId`], searching recursively into [`crate::GroupNode`] children.
    pub fn node_mut(&mut self, node_id: NodeId) -> Option<&mut SceneNode> {
        self.nodes.iter_mut().find_map(|n| n.find_node_mut(node_id))
    }

    /// Removes a top-level node by [`NodeId`], records its [`StreamOrigin`]s in
    /// `removed_origins`, marks the page dirty, and returns the removed node.
    pub fn remove_node(&mut self, node_id: NodeId) -> Option<SceneNode> {
        let idx = self.node_index(node_id)?;
        let node = self.nodes.remove(idx);
        self.removed_origins.extend(node.collect_origins());
        self.mark_dirty();
        Some(node)
    }
}
