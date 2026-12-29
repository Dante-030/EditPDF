use thiserror::Error;

use crate::page::PageId;
use crate::scene::NodeId;

/// Errors produced by operations on the in-memory document model.
#[derive(Debug, Error)]
pub enum ModelError {
    /// The referenced page does not exist in the document.
    #[error("page not found: {0:?}")]
    PageNotFound(PageId),

    /// The referenced scene node does not exist on the given page.
    #[error("node {node_id:?} not found on page {page_id:?}")]
    NodeNotFound { page_id: PageId, node_id: NodeId },

    /// An index was out of bounds for a collection.
    #[error("index {index} out of bounds for length {len}")]
    InvalidIndex { index: usize, len: usize },

    /// An edit command failed to apply or revert.
    #[error("command failed: {0}")]
    CommandFailed(String),

    /// Attempted to undo when the undo stack is empty.
    #[error("nothing to undo")]
    NothingToUndo,

    /// Attempted to redo when the redo stack is empty.
    #[error("nothing to redo")]
    NothingToRedo,
}
