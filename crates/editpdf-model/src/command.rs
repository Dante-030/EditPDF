use std::fmt;

use crate::document::Document;
use crate::error::ModelError;
use crate::page::{PageId, PageState};
use crate::scene::{NodeId, SceneNode};

/// An atomic, reversible edit operation on a [`Document`].
pub trait EditCommand: Send + Sync {
    /// Applies the command to `doc`.
    fn apply(&mut self, doc: &mut Document) -> Result<(), ModelError>;

    /// Reverts the effects of [`Self::apply`] on `doc`.
    fn revert(&mut self, doc: &mut Document) -> Result<(), ModelError>;

    /// Short human-readable label for undo/redo menus (e.g. `"Move node"`).
    fn description(&self) -> &str;
}

/// Linear undo/redo history stack storing boxed [`EditCommand`]s.
pub struct UndoRedoStack {
    undo_stack: Vec<Box<dyn EditCommand>>,
    redo_stack: Vec<Box<dyn EditCommand>>,
    max_depth: Option<usize>,
}

impl Default for UndoRedoStack {
    fn default() -> Self {
        Self::new()
    }
}

impl fmt::Debug for UndoRedoStack {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let undo_descriptions: Vec<&str> = self
            .undo_stack
            .iter()
            .map(|cmd| cmd.description())
            .collect();
        let redo_descriptions: Vec<&str> = self
            .redo_stack
            .iter()
            .map(|cmd| cmd.description())
            .collect();

        f.debug_struct("UndoRedoStack")
            .field("undo_stack", &undo_descriptions)
            .field("redo_stack", &redo_descriptions)
            .field("max_depth", &self.max_depth)
            .finish()
    }
}

impl UndoRedoStack {
    /// Creates an unbounded undo/redo stack.
    #[must_use]
    pub fn new() -> Self {
        Self {
            undo_stack: Vec::new(),
            redo_stack: Vec::new(),
            max_depth: None,
        }
    }

    /// Creates an undo/redo stack bounded to at most `max_depth` undo entries.
    #[must_use]
    pub fn with_max_depth(max_depth: usize) -> Self {
        Self {
            undo_stack: Vec::new(),
            redo_stack: Vec::new(),
            max_depth: Some(max_depth),
        }
    }

    /// Returns `true` if there is at least one command to undo.
    #[must_use]
    pub fn can_undo(&self) -> bool {
        !self.undo_stack.is_empty()
    }

    /// Returns `true` if there is at least one command to redo.
    #[must_use]
    pub fn can_redo(&self) -> bool {
        !self.redo_stack.is_empty()
    }

    /// Returns the number of commands currently on the undo stack.
    #[must_use]
    pub fn undo_len(&self) -> usize {
        self.undo_stack.len()
    }

    /// Returns the number of commands currently on the redo stack.
    #[must_use]
    pub fn redo_len(&self) -> usize {
        self.redo_stack.len()
    }

    /// Records a newly applied command, clearing any invalidated redo history.
    pub fn record(&mut self, cmd: Box<dyn EditCommand>) {
        self.redo_stack.clear();
        self.push_undo(cmd);
    }

    /// Pops the most recent command from the undo stack.
    pub fn pop_undo(&mut self) -> Option<Box<dyn EditCommand>> {
        self.undo_stack.pop()
    }

    /// Pushes a command onto the undo stack, enforcing `max_depth` if configured.
    pub fn push_undo(&mut self, cmd: Box<dyn EditCommand>) {
        if let Some(max) = self.max_depth {
            if max == 0 {
                self.undo_stack.clear();
                return;
            }
            if self.undo_stack.len() >= max {
                let overflow = self.undo_stack.len() + 1 - max;
                self.undo_stack.drain(0..overflow);
            }
        }
        self.undo_stack.push(cmd);
    }

    /// Pops the most recently undone command from the redo stack.
    pub fn pop_redo(&mut self) -> Option<Box<dyn EditCommand>> {
        self.redo_stack.pop()
    }

    /// Pushes a reverted command onto the redo stack.
    pub fn push_redo(&mut self, cmd: Box<dyn EditCommand>) {
        self.redo_stack.push(cmd);
    }

    /// Clears both the undo and redo stacks.
    pub fn clear(&mut self) {
        self.undo_stack.clear();
        self.redo_stack.clear();
    }
}

/// Translates a [`SceneNode`] by `(dx, dy)` in page coordinates.
#[derive(Clone, Debug)]
pub struct MoveNodeCommand {
    pub page_id: PageId,
    pub node_id: NodeId,
    pub dx: f64,
    pub dy: f64,
    previous_node_dirty: Option<bool>,
    previous_page_state: Option<PageState>,
}

impl MoveNodeCommand {
    /// Creates a new [`MoveNodeCommand`] translating `node_id` on `page_id` by `(dx, dy)`.
    #[must_use]
    pub fn new(page_id: PageId, node_id: NodeId, dx: f64, dy: f64) -> Self {
        Self {
            page_id,
            node_id,
            dx,
            dy,
            previous_node_dirty: None,
            previous_page_state: None,
        }
    }
}

impl EditCommand for MoveNodeCommand {
    fn apply(&mut self, doc: &mut Document) -> Result<(), ModelError> {
        let page = doc
            .page_mut(self.page_id)
            .ok_or(ModelError::PageNotFound(self.page_id))?;
        let prev_page_state = page.state;

        let node = page
            .node_mut(self.node_id)
            .ok_or(ModelError::NodeNotFound {
                page_id: self.page_id,
                node_id: self.node_id,
            })?;
        let prev_dirty = node.is_dirty();

        node.translate(self.dx, self.dy);
        node.set_dirty(true);
        page.mark_dirty();

        self.previous_node_dirty = Some(prev_dirty);
        self.previous_page_state = Some(prev_page_state);
        Ok(())
    }

    fn revert(&mut self, doc: &mut Document) -> Result<(), ModelError> {
        let page = doc
            .page_mut(self.page_id)
            .ok_or(ModelError::PageNotFound(self.page_id))?;
        let node = page
            .node_mut(self.node_id)
            .ok_or(ModelError::NodeNotFound {
                page_id: self.page_id,
                node_id: self.node_id,
            })?;

        node.translate(-self.dx, -self.dy);
        if let Some(prev_dirty) = self.previous_node_dirty.take() {
            node.set_dirty(prev_dirty);
        }
        if let Some(prev_state) = self.previous_page_state.take() {
            page.state = prev_state;
        }
        Ok(())
    }

    fn description(&self) -> &str {
        "Move node"
    }
}

/// Deletes a top-level [`SceneNode`] from a page and records its [`crate::StreamOrigin`]s
/// for surgical suppression during export.
#[derive(Clone, Debug)]
pub struct DeleteNodeCommand {
    pub page_id: PageId,
    pub node_id: NodeId,
    removed_node: Option<SceneNode>,
    removed_index: Option<usize>,
    added_origins_count: usize,
    previous_page_state: Option<PageState>,
}

impl DeleteNodeCommand {
    /// Creates a new [`DeleteNodeCommand`] removing `node_id` from `page_id`.
    #[must_use]
    pub fn new(page_id: PageId, node_id: NodeId) -> Self {
        Self {
            page_id,
            node_id,
            removed_node: None,
            removed_index: None,
            added_origins_count: 0,
            previous_page_state: None,
        }
    }
}

impl EditCommand for DeleteNodeCommand {
    fn apply(&mut self, doc: &mut Document) -> Result<(), ModelError> {
        let page = doc
            .page_mut(self.page_id)
            .ok_or(ModelError::PageNotFound(self.page_id))?;
        let idx = page
            .node_index(self.node_id)
            .ok_or(ModelError::NodeNotFound {
                page_id: self.page_id,
                node_id: self.node_id,
            })?;

        let prev_state = page.state;
        let node = page.nodes.remove(idx);
        let origins = node.collect_origins();
        let origins_count = origins.len();

        page.removed_origins.extend(origins);
        page.mark_dirty();

        self.removed_node = Some(node);
        self.removed_index = Some(idx);
        self.added_origins_count = origins_count;
        self.previous_page_state = Some(prev_state);
        Ok(())
    }

    fn revert(&mut self, doc: &mut Document) -> Result<(), ModelError> {
        let page = doc
            .page_mut(self.page_id)
            .ok_or(ModelError::PageNotFound(self.page_id))?;

        let node = self.removed_node.take().ok_or_else(|| {
            ModelError::CommandFailed("DeleteNodeCommand cannot be reverted before apply".to_owned())
        })?;
        let idx = self.removed_index.take().ok_or_else(|| {
            ModelError::CommandFailed("DeleteNodeCommand is missing its original index".to_owned())
        })?;

        if idx > page.nodes.len() {
            let len = page.nodes.len();
            self.removed_node = Some(node);
            self.removed_index = Some(idx);
            return Err(ModelError::InvalidIndex { index: idx, len });
        }

        page.nodes.insert(idx, node);
        let new_len = page
            .removed_origins
            .len()
            .saturating_sub(self.added_origins_count);
        page.removed_origins.truncate(new_len);
        self.added_origins_count = 0;

        if let Some(prev_state) = self.previous_page_state.take() {
            page.state = prev_state;
        }
        Ok(())
    }

    fn description(&self) -> &str {
        "Delete node"
    }
}
