use std::collections::HashMap;
use std::sync::Arc;

use serde::{Deserialize, Serialize};

use crate::command::{EditCommand, UndoRedoStack};
use crate::error::ModelError;
use crate::page::{Page, PageId};
use crate::scene::{NodeId, SceneNode};

/// Document-level PDF metadata (Info dictionary / XMP fields).
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub struct DocumentMetadata {
    pub title: Option<String>,
    pub author: Option<String>,
    pub subject: Option<String>,
    pub keywords: Option<String>,
    pub creator: Option<String>,
    pub producer: Option<String>,
}

/// Security and signature flags detected when opening a PDF.
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub struct SecurityState {
    pub is_encrypted: bool,
    pub has_digital_signatures: bool,
}

/// Unique identifier for a font stored in [`ResourceStore`].
#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash, Ord, PartialOrd, Serialize, Deserialize)]
pub struct FontResourceId(pub u64);

/// Unique identifier for an image stored in [`ResourceStore`].
#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash, Ord, PartialOrd, Serialize, Deserialize)]
pub struct ImageResourceId(pub u64);

/// Embedded or system font binary data shared across text runs.
#[derive(Clone, Debug)]
pub struct FontResource {
    pub id: FontResourceId,
    pub name: String,
    pub data: Arc<Vec<u8>>,
    pub is_embedded: bool,
}

/// Deduplicated raster image data preserved without lossy recompression.
#[derive(Clone, Debug)]
pub struct ImageResource {
    pub id: ImageResourceId,
    pub data: Arc<Vec<u8>>,
    pub width: u32,
    pub height: u32,
    pub mime_type: String,
}

/// Deduplicated store of fonts and images referenced by scene nodes.
#[derive(Clone, Debug, Default)]
pub struct ResourceStore {
    pub fonts: HashMap<FontResourceId, FontResource>,
    pub images: HashMap<ImageResourceId, ImageResource>,
}

impl ResourceStore {
    /// Creates an empty [`ResourceStore`].
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Inserts or replaces a [`FontResource`].
    pub fn insert_font(&mut self, font: FontResource) -> Option<FontResource> {
        self.fonts.insert(font.id, font)
    }

    /// Looks up a [`FontResource`] by ID.
    #[must_use]
    pub fn font(&self, id: FontResourceId) -> Option<&FontResource> {
        self.fonts.get(&id)
    }

    /// Inserts or replaces an [`ImageResource`].
    pub fn insert_image(&mut self, image: ImageResource) -> Option<ImageResource> {
        self.images.insert(image.id, image)
    }

    /// Looks up an [`ImageResource`] by ID.
    #[must_use]
    pub fn image(&self, id: ImageResourceId) -> Option<&ImageResource> {
        self.images.get(&id)
    }
}

/// Root in-memory representation of an open PDF document.
#[derive(Debug)]
pub struct Document {
    /// Original immutable PDF bytes retained for pristine page copying and surgical patching.
    pub source_bytes: Arc<Vec<u8>>,
    pub metadata: DocumentMetadata,
    pub security: SecurityState,
    pub pages: Vec<Page>,
    pub resources: ResourceStore,
    pub history: UndoRedoStack,
}

impl Document {
    /// Creates a new document backed by the given original PDF bytes.
    #[must_use]
    pub fn new(source_bytes: Arc<Vec<u8>>) -> Self {
        Self {
            source_bytes,
            metadata: DocumentMetadata::default(),
            security: SecurityState::default(),
            pages: Vec::new(),
            resources: ResourceStore::new(),
            history: UndoRedoStack::new(),
        }
    }

    /// Creates a brand-new empty document with no source PDF bytes.
    #[must_use]
    pub fn new_empty() -> Self {
        Self::new(Arc::new(Vec::new()))
    }

    /// Looks up a page by [`PageId`].
    #[must_use]
    pub fn page(&self, id: PageId) -> Option<&Page> {
        self.pages.iter().find(|p| p.id == id)
    }

    /// Looks up a mutable page by [`PageId`].
    pub fn page_mut(&mut self, id: PageId) -> Option<&mut Page> {
        self.pages.iter_mut().find(|p| p.id == id)
    }

    /// Finds a node by `(page_id, node_id)`.
    #[must_use]
    pub fn find_node(&self, page_id: PageId, node_id: NodeId) -> Option<&SceneNode> {
        self.page(page_id).and_then(|p| p.node(node_id))
    }

    /// Finds a mutable node by `(page_id, node_id)`.
    pub fn find_node_mut(&mut self, page_id: PageId, node_id: NodeId) -> Option<&mut SceneNode> {
        self.page_mut(page_id).and_then(|p| p.node_mut(node_id))
    }

    /// Applies an [`EditCommand`] and records it on the undo stack if it succeeds.
    pub fn execute_command(&mut self, mut cmd: Box<dyn EditCommand>) -> Result<(), ModelError> {
        cmd.apply(self)?;
        self.history.record(cmd);
        Ok(())
    }

    /// Reverts the most recently applied command and moves it to the redo stack.
    pub fn undo(&mut self) -> Result<(), ModelError> {
        let mut cmd = self.history.pop_undo().ok_or(ModelError::NothingToUndo)?;
        if let Err(err) = cmd.revert(self) {
            self.history.push_undo(cmd);
            return Err(err);
        }
        self.history.push_redo(cmd);
        Ok(())
    }

    /// Re-applies the most recently undone command and moves it back to the undo stack.
    pub fn redo(&mut self) -> Result<(), ModelError> {
        let mut cmd = self.history.pop_redo().ok_or(ModelError::NothingToRedo)?;
        if let Err(err) = cmd.apply(self) {
            self.history.push_redo(cmd);
            return Err(err);
        }
        self.history.push_undo(cmd);
        Ok(())
    }

    /// Returns `true` if there is at least one command available to undo.
    #[must_use]
    pub fn can_undo(&self) -> bool {
        self.history.can_undo()
    }

    /// Returns `true` if there is at least one command available to redo.
    #[must_use]
    pub fn can_redo(&self) -> bool {
        self.history.can_redo()
    }

    /// Allocates a fresh [`PageId`] greater than any existing page ID in this document.
    #[must_use]
    pub fn next_page_id(&self) -> PageId {
        let max_id = self.pages.iter().map(|p| p.id.0).max().unwrap_or(0);
        PageId(max_id + 1)
    }

    /// Allocates a fresh [`NodeId`] greater than any existing node ID across all pages.
    #[must_use]
    pub fn next_node_id(&self) -> NodeId {
        fn max_in_node(node: &SceneNode) -> u64 {
            let mut max_id = node.id().0;
            if let SceneNode::Group(group) = node {
                for child in &group.children {
                    max_id = max_id.max(max_in_node(child));
                }
            }
            if let SceneNode::Table(table) = node {
                for row in &table.cells {
                    for cell in row {
                        max_id = max_id.max(cell.content.id.0);
                    }
                }
            }
            max_id
        }

        let max_id = self
            .pages
            .iter()
            .flat_map(|p| p.nodes.iter())
            .map(max_in_node)
            .max()
            .unwrap_or(0);
        NodeId(max_id + 1)
    }

    /// Allocates a fresh [`ImageResourceId`] greater than any existing image resource ID.
    #[must_use]
    pub fn next_image_id(&self) -> ImageResourceId {
        let max_id = self
            .resources
            .images
            .keys()
            .map(|id| id.0)
            .max()
            .unwrap_or(0);
        ImageResourceId(max_id + 1)
    }
}
