use std::fmt;

use kurbo::{Affine, BezPath, Rect};

use crate::document::{Document, ImageResourceId};
use crate::error::ModelError;
use crate::page::{Page, PageId, PageState, Rotation};
use crate::scene::{
    Color, NodeId, Paragraph, ReflowMode, SceneNode, TextAlign, TextBlockNode, TextStyle,
};
use crate::table::{CellBorders, CellPadding, TableCell};
use crate::vector::{AnchorPoint, Paint, StrokeStyle};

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
    added_redacted_rect: bool,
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
            added_redacted_rect: false,
        }
    }
}

impl EditCommand for MoveNodeCommand {
    fn apply(&mut self, doc: &mut Document) -> Result<(), ModelError> {
        let page = doc
            .page_mut(self.page_id)
            .ok_or(ModelError::PageNotFound(self.page_id))?;
        let prev_page_state = page.state;

        let (prev_dirty, orig_rect) = {
            let node = page
                .node_mut(self.node_id)
                .ok_or(ModelError::NodeNotFound {
                    page_id: self.page_id,
                    node_id: self.node_id,
                })?;
            let prev_dirty = node.is_dirty();
            let orig_text_rect = if !prev_dirty
                && matches!(node, SceneNode::TextBlock(_) | SceneNode::Table(_))
                && node.origin().is_some()
            {
                node.bounds()
            } else {
                None
            };
            node.translate(self.dx, self.dy);
            node.set_dirty(true);
            (prev_dirty, orig_text_rect)
        };

        if let Some(rect) = orig_rect {
            page.suppressed_text_rects.push(rect);
            self.added_redacted_rect = true;
        } else {
            self.added_redacted_rect = false;
        }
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
        if self.added_redacted_rect {
            page.suppressed_text_rects.pop();
            self.added_redacted_rect = false;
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
    added_redacted_rect: bool,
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
            added_redacted_rect: false,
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
        let orig_rect = if matches!(&node, SceneNode::TextBlock(_) | SceneNode::Table(_))
            && node.origin().is_some()
        {
            node.bounds()
        } else {
            None
        };

        page.removed_origins.extend(origins);
        if let Some(rect) = orig_rect {
            page.suppressed_text_rects.push(rect);
            self.added_redacted_rect = true;
        } else {
            self.added_redacted_rect = false;
        }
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
            ModelError::CommandFailed(
                "DeleteNodeCommand cannot be reverted before apply".to_owned(),
            )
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

        if self.added_redacted_rect {
            page.suppressed_text_rects.pop();
            self.added_redacted_rect = false;
        }

        if let Some(prev_state) = self.previous_page_state.take() {
            page.state = prev_state;
        }
        Ok(())
    }

    fn description(&self) -> &str {
        "Delete node"
    }
}

/// Reorders a page from `from_index` to `to_index` in [`Document::pages`].
#[derive(Clone, Debug)]
pub struct ReorderPageCommand {
    pub from_index: usize,
    pub to_index: usize,
}

impl ReorderPageCommand {
    /// Creates a new [`ReorderPageCommand`] moving the page at `from_index` to `to_index`.
    #[must_use]
    pub fn new(from_index: usize, to_index: usize) -> Self {
        Self {
            from_index,
            to_index,
        }
    }
}

impl EditCommand for ReorderPageCommand {
    fn apply(&mut self, doc: &mut Document) -> Result<(), ModelError> {
        let len = doc.pages.len();
        if self.from_index >= len {
            return Err(ModelError::InvalidIndex {
                index: self.from_index,
                len,
            });
        }
        if self.to_index >= len {
            return Err(ModelError::InvalidIndex {
                index: self.to_index,
                len,
            });
        }
        let page = doc.pages.remove(self.from_index);
        doc.pages.insert(self.to_index, page);
        Ok(())
    }

    fn revert(&mut self, doc: &mut Document) -> Result<(), ModelError> {
        let len = doc.pages.len();
        if self.to_index >= len {
            return Err(ModelError::InvalidIndex {
                index: self.to_index,
                len,
            });
        }
        if self.from_index >= len {
            return Err(ModelError::InvalidIndex {
                index: self.from_index,
                len,
            });
        }
        let page = doc.pages.remove(self.to_index);
        doc.pages.insert(self.from_index, page);
        Ok(())
    }

    fn description(&self) -> &str {
        "Reorder page"
    }
}

/// Rotates a page by `delta_quarter_turns` clockwise 90-degree increments.
#[derive(Clone, Debug)]
pub struct RotatePageCommand {
    pub page_id: PageId,
    pub delta_quarter_turns: i8,
    previous_rotation: Option<Rotation>,
    previous_page_state: Option<PageState>,
}

impl RotatePageCommand {
    /// Creates a new [`RotatePageCommand`] rotating `page_id` by `delta_quarter_turns`
    /// clockwise 90-degree turns (negative values rotate counter-clockwise).
    #[must_use]
    pub fn new(page_id: PageId, delta_quarter_turns: i8) -> Self {
        Self {
            page_id,
            delta_quarter_turns,
            previous_rotation: None,
            previous_page_state: None,
        }
    }

    fn rotate_by(rotation: Rotation, delta_quarter_turns: i8) -> Rotation {
        let current: i16 = match rotation {
            Rotation::Deg0 => 0,
            Rotation::Deg90 => 1,
            Rotation::Deg180 => 2,
            Rotation::Deg270 => 3,
        };
        match (current + i16::from(delta_quarter_turns)).rem_euclid(4) {
            0 => Rotation::Deg0,
            1 => Rotation::Deg90,
            2 => Rotation::Deg180,
            _ => Rotation::Deg270,
        }
    }
}

impl EditCommand for RotatePageCommand {
    fn apply(&mut self, doc: &mut Document) -> Result<(), ModelError> {
        let page = doc
            .page_mut(self.page_id)
            .ok_or(ModelError::PageNotFound(self.page_id))?;
        let prev_rotation = page.rotation;
        let prev_state = page.state;

        page.rotation = Self::rotate_by(prev_rotation, self.delta_quarter_turns);
        page.mark_dirty();

        self.previous_rotation = Some(prev_rotation);
        self.previous_page_state = Some(prev_state);
        Ok(())
    }

    fn revert(&mut self, doc: &mut Document) -> Result<(), ModelError> {
        let page = doc
            .page_mut(self.page_id)
            .ok_or(ModelError::PageNotFound(self.page_id))?;
        if let Some(prev_rotation) = self.previous_rotation.take() {
            page.rotation = prev_rotation;
        }
        if let Some(prev_state) = self.previous_page_state.take() {
            page.state = prev_state;
        }
        Ok(())
    }

    fn description(&self) -> &str {
        "Rotate page"
    }
}

/// Inserts a [`Page`] at `index` in [`Document::pages`].
#[derive(Clone, Debug)]
pub struct InsertPageCommand {
    pub index: usize,
    page: Option<Page>,
}

impl InsertPageCommand {
    /// Creates a new [`InsertPageCommand`] inserting `page` at `index`.
    #[must_use]
    pub fn new(index: usize, page: Page) -> Self {
        Self {
            index,
            page: Some(page),
        }
    }
}

impl EditCommand for InsertPageCommand {
    fn apply(&mut self, doc: &mut Document) -> Result<(), ModelError> {
        let len = doc.pages.len();
        if self.index > len {
            return Err(ModelError::InvalidIndex {
                index: self.index,
                len,
            });
        }
        let page = self.page.take().ok_or_else(|| {
            ModelError::CommandFailed("InsertPageCommand has already been applied".to_owned())
        })?;
        doc.pages.insert(self.index, page);
        Ok(())
    }

    fn revert(&mut self, doc: &mut Document) -> Result<(), ModelError> {
        let len = doc.pages.len();
        if self.index >= len {
            return Err(ModelError::InvalidIndex {
                index: self.index,
                len,
            });
        }
        let page = doc.pages.remove(self.index);
        self.page = Some(page);
        Ok(())
    }

    fn description(&self) -> &str {
        "Insert page"
    }
}

/// Deletes the [`Page`] at `index` from [`Document::pages`].
#[derive(Clone, Debug)]
pub struct DeletePageCommand {
    pub index: usize,
    removed_page: Option<Page>,
}

impl DeletePageCommand {
    /// Creates a new [`DeletePageCommand`] removing the page at `index`.
    #[must_use]
    pub fn new(index: usize) -> Self {
        Self {
            index,
            removed_page: None,
        }
    }
}

impl EditCommand for DeletePageCommand {
    fn apply(&mut self, doc: &mut Document) -> Result<(), ModelError> {
        let len = doc.pages.len();
        if self.index >= len {
            return Err(ModelError::InvalidIndex {
                index: self.index,
                len,
            });
        }
        let page = doc.pages.remove(self.index);
        self.removed_page = Some(page);
        Ok(())
    }

    fn revert(&mut self, doc: &mut Document) -> Result<(), ModelError> {
        let len = doc.pages.len();
        if self.index > len {
            return Err(ModelError::InvalidIndex {
                index: self.index,
                len,
            });
        }
        let page = self.removed_page.take().ok_or_else(|| {
            ModelError::CommandFailed(
                "DeletePageCommand cannot be reverted before apply".to_owned(),
            )
        })?;
        doc.pages.insert(self.index, page);
        Ok(())
    }

    fn description(&self) -> &str {
        "Delete page"
    }
}

/// Appends a new top-level [`SceneNode`] onto a page.
#[derive(Clone, Debug)]
pub struct AddNodeCommand {
    pub page_id: PageId,
    node: Option<SceneNode>,
    added_node_id: NodeId,
    previous_page_state: Option<PageState>,
}

impl AddNodeCommand {
    /// Creates a new [`AddNodeCommand`] adding `node` to `page_id`.
    #[must_use]
    pub fn new(page_id: PageId, node: SceneNode) -> Self {
        let added_node_id = node.id();
        Self {
            page_id,
            node: Some(node),
            added_node_id,
            previous_page_state: None,
        }
    }
}

impl EditCommand for AddNodeCommand {
    fn apply(&mut self, doc: &mut Document) -> Result<(), ModelError> {
        let page = doc
            .page_mut(self.page_id)
            .ok_or(ModelError::PageNotFound(self.page_id))?;
        let mut node = self.node.take().ok_or_else(|| {
            ModelError::CommandFailed("AddNodeCommand has already been applied".to_owned())
        })?;

        let prev_state = page.state;
        node.set_dirty(true);
        page.nodes.push(node);
        page.mark_dirty();

        self.previous_page_state = Some(prev_state);
        Ok(())
    }

    fn revert(&mut self, doc: &mut Document) -> Result<(), ModelError> {
        let page = doc
            .page_mut(self.page_id)
            .ok_or(ModelError::PageNotFound(self.page_id))?;
        let idx = page
            .node_index(self.added_node_id)
            .ok_or(ModelError::NodeNotFound {
                page_id: self.page_id,
                node_id: self.added_node_id,
            })?;

        let node = page.nodes.remove(idx);
        self.node = Some(node);
        if let Some(prev_state) = self.previous_page_state.take() {
            page.state = prev_state;
        }
        Ok(())
    }

    fn description(&self) -> &str {
        "Add node"
    }
}

/// Scales a [`SceneNode`] around the top-left corner of its current bounds.
#[derive(Clone, Debug)]
pub struct ResizeNodeCommand {
    pub page_id: PageId,
    pub node_id: NodeId,
    pub scale_x: f64,
    pub scale_y: f64,
    previous_transform: Option<Affine>,
    previous_table_bounds: Option<Rect>,
    previous_reflow_mode: Option<ReflowMode>,
    previous_node_dirty: Option<bool>,
    previous_page_state: Option<PageState>,
    added_redacted_rect: bool,
}

impl ResizeNodeCommand {
    /// Creates a new [`ResizeNodeCommand`] scaling `node_id` on `page_id` by
    /// `(scale_x, scale_y)` around its current bounds top-left corner.
    #[must_use]
    pub fn new(page_id: PageId, node_id: NodeId, scale_x: f64, scale_y: f64) -> Self {
        Self {
            page_id,
            node_id,
            scale_x,
            scale_y,
            previous_transform: None,
            previous_table_bounds: None,
            previous_reflow_mode: None,
            previous_node_dirty: None,
            previous_page_state: None,
            added_redacted_rect: false,
        }
    }
}

impl EditCommand for ResizeNodeCommand {
    fn apply(&mut self, doc: &mut Document) -> Result<(), ModelError> {
        if !self.scale_x.is_finite()
            || self.scale_x == 0.0
            || !self.scale_y.is_finite()
            || self.scale_y == 0.0
        {
            return Err(ModelError::CommandFailed(
                "ResizeNodeCommand requires finite non-zero scale factors".to_owned(),
            ));
        }

        let page = doc
            .page_mut(self.page_id)
            .ok_or(ModelError::PageNotFound(self.page_id))?;
        let prev_page_state = page.state;

        let (prev_dirty, orig_rect) = {
            let node = page
                .node_mut(self.node_id)
                .ok_or(ModelError::NodeNotFound {
                    page_id: self.page_id,
                    node_id: self.node_id,
                })?;
            let prev_dirty = node.is_dirty();
            let orig_text_rect = if !prev_dirty
                && matches!(node, SceneNode::TextBlock(_) | SceneNode::Table(_))
                && node.origin().is_some()
            {
                node.bounds()
            } else {
                None
            };
            let (ax, ay) = node.bounds().map_or((0.0, 0.0), |b| (b.x0, b.y0));
            let scale_around = Affine::translate((ax, ay))
                * Affine::scale_non_uniform(self.scale_x, self.scale_y)
                * Affine::translate((-ax, -ay));

            match node {
                SceneNode::TextBlock(n) => {
                    self.previous_transform = Some(n.transform);
                    self.previous_table_bounds = None;
                    self.previous_reflow_mode = Some(n.reflow_mode);
                    n.transform = scale_around * n.transform;
                    n.reflow_mode = ReflowMode::AutoWrap;
                }
                SceneNode::Image(n) => {
                    self.previous_transform = Some(n.transform);
                    self.previous_table_bounds = None;
                    self.previous_reflow_mode = None;
                    n.transform = scale_around * n.transform;
                }
                SceneNode::VectorPath(n) => {
                    self.previous_transform = Some(n.transform);
                    self.previous_table_bounds = None;
                    self.previous_reflow_mode = None;
                    n.transform = scale_around * n.transform;
                }
                SceneNode::Group(n) => {
                    self.previous_transform = Some(n.transform);
                    self.previous_table_bounds = None;
                    self.previous_reflow_mode = None;
                    n.transform = scale_around * n.transform;
                }
                SceneNode::Table(n) => {
                    self.previous_transform = None;
                    self.previous_table_bounds = Some(n.bounds);
                    self.previous_reflow_mode = None;
                    let new_x1 = ax + (n.bounds.x1 - ax) * self.scale_x;
                    let new_y1 = ay + (n.bounds.y1 - ay) * self.scale_y;
                    n.bounds = Rect::new(
                        ax.min(new_x1),
                        ay.min(new_y1),
                        ax.max(new_x1),
                        ay.max(new_y1),
                    );
                }
            }

            node.set_dirty(true);
            (prev_dirty, orig_text_rect)
        };

        if let Some(rect) = orig_rect {
            page.suppressed_text_rects.push(rect);
            self.added_redacted_rect = true;
        } else {
            self.added_redacted_rect = false;
        }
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

        match node {
            SceneNode::TextBlock(n) => {
                if let Some(prev) = self.previous_transform.take() {
                    n.transform = prev;
                }
                if let Some(prev_reflow) = self.previous_reflow_mode.take() {
                    n.reflow_mode = prev_reflow;
                }
            }
            SceneNode::Image(n) => {
                if let Some(prev) = self.previous_transform.take() {
                    n.transform = prev;
                }
            }
            SceneNode::VectorPath(n) => {
                if let Some(prev) = self.previous_transform.take() {
                    n.transform = prev;
                }
            }
            SceneNode::Group(n) => {
                if let Some(prev) = self.previous_transform.take() {
                    n.transform = prev;
                }
            }
            SceneNode::Table(n) => {
                if let Some(prev) = self.previous_table_bounds.take() {
                    n.bounds = prev;
                }
            }
        }

        if let Some(prev_dirty) = self.previous_node_dirty.take() {
            node.set_dirty(prev_dirty);
        }
        if self.added_redacted_rect {
            page.suppressed_text_rects.pop();
            self.added_redacted_rect = false;
        }
        if let Some(prev_state) = self.previous_page_state.take() {
            page.state = prev_state;
        }
        Ok(())
    }

    fn description(&self) -> &str {
        "Resize node"
    }
}

/// Resizes a [`TextBlockNode`]'s page-space layout box (`bounds`) and enables
/// [`ReflowMode::AutoWrap`] so pre-existing or newly added text reflows to the new width
/// without stretching font metrics.
#[derive(Clone, Debug)]
pub struct ResizeTextBlockCommand {
    pub page_id: PageId,
    pub node_id: NodeId,
    pub new_bounds: Rect,
    previous_bounds: Option<Rect>,
    previous_transform: Option<Affine>,
    previous_reflow_mode: Option<ReflowMode>,
    previous_node_dirty: Option<bool>,
    previous_page_state: Option<PageState>,
    added_redacted_rect: bool,
}

impl ResizeTextBlockCommand {
    /// Creates a new [`ResizeTextBlockCommand`] setting `node_id`'s page-space bounds to `new_bounds`.
    #[must_use]
    pub fn new(page_id: PageId, node_id: NodeId, new_bounds: Rect) -> Self {
        Self {
            page_id,
            node_id,
            new_bounds,
            previous_bounds: None,
            previous_transform: None,
            previous_reflow_mode: None,
            previous_node_dirty: None,
            previous_page_state: None,
            added_redacted_rect: false,
        }
    }
}

impl EditCommand for ResizeTextBlockCommand {
    fn apply(&mut self, doc: &mut Document) -> Result<(), ModelError> {
        let nb = self.new_bounds;
        if !nb.x0.is_finite()
            || !nb.y0.is_finite()
            || !nb.x1.is_finite()
            || !nb.y1.is_finite()
            || nb.width() <= 0.0
            || nb.height() <= 0.0
        {
            return Err(ModelError::CommandFailed(
                "ResizeTextBlockCommand requires finite positive bounds".to_owned(),
            ));
        }

        let page = doc
            .page_mut(self.page_id)
            .ok_or(ModelError::PageNotFound(self.page_id))?;
        let prev_page_state = page.state;

        let (prev_dirty, orig_rect) = {
            let node = page
                .node_mut(self.node_id)
                .ok_or(ModelError::NodeNotFound {
                    page_id: self.page_id,
                    node_id: self.node_id,
                })?;
            let SceneNode::TextBlock(tb) = node else {
                return Err(ModelError::CommandFailed(
                    "ResizeTextBlockCommand requires a TextBlockNode".to_owned(),
                ));
            };

            let prev_dirty = tb.dirty;
            let has_origin = tb.origin.is_some() || !tb.extra_origins.is_empty();
            let orig_text_rect = if !prev_dirty && has_origin {
                Some(tb.transform.transform_rect_bbox(tb.bounds))
            } else {
                None
            };

            self.previous_bounds = Some(tb.bounds);
            self.previous_transform = Some(tb.transform);
            self.previous_reflow_mode = Some(tb.reflow_mode);

            tb.bounds = nb;
            tb.transform = Affine::IDENTITY;
            tb.reflow_mode = ReflowMode::AutoWrap;
            tb.dirty = true;
            (prev_dirty, orig_text_rect)
        };

        if let Some(rect) = orig_rect {
            page.suppressed_text_rects.push(rect);
            self.added_redacted_rect = true;
        } else {
            self.added_redacted_rect = false;
        }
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
        let SceneNode::TextBlock(tb) = node else {
            return Err(ModelError::CommandFailed(
                "ResizeTextBlockCommand requires a TextBlockNode".to_owned(),
            ));
        };

        if let Some(prev_bounds) = self.previous_bounds.take() {
            tb.bounds = prev_bounds;
        }
        if let Some(prev_transform) = self.previous_transform.take() {
            tb.transform = prev_transform;
        }
        if let Some(prev_reflow) = self.previous_reflow_mode.take() {
            tb.reflow_mode = prev_reflow;
        }
        if let Some(prev_dirty) = self.previous_node_dirty.take() {
            tb.dirty = prev_dirty;
        }
        if self.added_redacted_rect {
            page.suppressed_text_rects.pop();
            self.added_redacted_rect = false;
        }
        if let Some(prev_state) = self.previous_page_state.take() {
            page.state = prev_state;
        }
        Ok(())
    }

    fn description(&self) -> &str {
        "Resize text box"
    }
}

/// Replaces the [`ImageResourceId`] referenced by an [`crate::ImageNode`].
#[derive(Clone, Debug)]
pub struct ReplaceImageCommand {
    pub page_id: PageId,
    pub node_id: NodeId,
    pub new_image_ref: ImageResourceId,
    previous_image_ref: Option<ImageResourceId>,
    previous_node_dirty: Option<bool>,
    previous_page_state: Option<PageState>,
}

impl ReplaceImageCommand {
    /// Creates a new [`ReplaceImageCommand`] swapping `node_id`'s image resource to `new_image_ref`.
    #[must_use]
    pub fn new(page_id: PageId, node_id: NodeId, new_image_ref: ImageResourceId) -> Self {
        Self {
            page_id,
            node_id,
            new_image_ref,
            previous_image_ref: None,
            previous_node_dirty: None,
            previous_page_state: None,
        }
    }
}

impl EditCommand for ReplaceImageCommand {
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
        let SceneNode::Image(img) = node else {
            return Err(ModelError::CommandFailed(format!(
                "node {:?} is not an ImageNode",
                self.node_id
            )));
        };

        let prev_ref = img.image_ref;
        let prev_dirty = img.dirty;

        img.image_ref = self.new_image_ref;
        img.dirty = true;
        page.mark_dirty();

        self.previous_image_ref = Some(prev_ref);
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
        let SceneNode::Image(img) = node else {
            return Err(ModelError::CommandFailed(format!(
                "node {:?} is not an ImageNode",
                self.node_id
            )));
        };

        if let Some(prev_ref) = self.previous_image_ref.take() {
            img.image_ref = prev_ref;
        }
        if let Some(prev_dirty) = self.previous_node_dirty.take() {
            img.dirty = prev_dirty;
        }
        if let Some(prev_state) = self.previous_page_state.take() {
            page.state = prev_state;
        }
        Ok(())
    }

    fn description(&self) -> &str {
        "Replace image"
    }
}

/// Replaces the clipping path on an [`crate::ImageNode`].
#[derive(Clone, Debug)]
pub struct CropImageCommand {
    pub page_id: PageId,
    pub node_id: NodeId,
    pub new_clip_path: Option<BezPath>,
    previous_clip_path: Option<Option<BezPath>>,
    previous_node_dirty: Option<bool>,
    previous_page_state: Option<PageState>,
}

impl CropImageCommand {
    /// Creates a new [`CropImageCommand`] updating `node_id`'s clip path to `new_clip_path`.
    #[must_use]
    pub fn new(page_id: PageId, node_id: NodeId, new_clip_path: Option<BezPath>) -> Self {
        Self {
            page_id,
            node_id,
            new_clip_path,
            previous_clip_path: None,
            previous_node_dirty: None,
            previous_page_state: None,
        }
    }
}

impl EditCommand for CropImageCommand {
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
        let SceneNode::Image(img) = node else {
            return Err(ModelError::CommandFailed(format!(
                "node {:?} is not an ImageNode",
                self.node_id
            )));
        };

        let prev_clip = img.clip_path.clone();
        let prev_dirty = img.dirty;

        img.clip_path = self.new_clip_path.clone();
        img.dirty = true;
        page.mark_dirty();

        self.previous_clip_path = Some(prev_clip);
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
        let SceneNode::Image(img) = node else {
            return Err(ModelError::CommandFailed(format!(
                "node {:?} is not an ImageNode",
                self.node_id
            )));
        };

        if let Some(prev_clip) = self.previous_clip_path.take() {
            img.clip_path = prev_clip;
        }
        if let Some(prev_dirty) = self.previous_node_dirty.take() {
            img.dirty = prev_dirty;
        }
        if let Some(prev_state) = self.previous_page_state.take() {
            page.state = prev_state;
        }
        Ok(())
    }

    fn description(&self) -> &str {
        "Crop image"
    }
}

/// Replaces the paragraphs of a [`crate::TextBlockNode`].
#[derive(Clone, Debug)]
pub struct EditTextCommand {
    pub page_id: PageId,
    pub node_id: NodeId,
    pub new_paragraphs: Vec<Paragraph>,
    previous_paragraphs: Option<Vec<Paragraph>>,
    previous_node_dirty: Option<bool>,
    previous_page_state: Option<PageState>,
    added_redacted_rect: bool,
}

impl EditTextCommand {
    /// Creates a new [`EditTextCommand`] replacing all paragraphs of `node_id` on `page_id`.
    #[must_use]
    pub fn new(page_id: PageId, node_id: NodeId, new_paragraphs: Vec<Paragraph>) -> Self {
        Self {
            page_id,
            node_id,
            new_paragraphs,
            previous_paragraphs: None,
            previous_node_dirty: None,
            previous_page_state: None,
            added_redacted_rect: false,
        }
    }
}

impl EditCommand for EditTextCommand {
    fn apply(&mut self, doc: &mut Document) -> Result<(), ModelError> {
        let page = doc
            .page_mut(self.page_id)
            .ok_or(ModelError::PageNotFound(self.page_id))?;
        let prev_page_state = page.state;

        let (prev_paragraphs, prev_dirty, orig_rect) = {
            let node = page
                .node_mut(self.node_id)
                .ok_or(ModelError::NodeNotFound {
                    page_id: self.page_id,
                    node_id: self.node_id,
                })?;
            let SceneNode::TextBlock(tb) = node else {
                return Err(ModelError::CommandFailed(format!(
                    "node {:?} is not a TextBlockNode",
                    self.node_id
                )));
            };

            let prev_paragraphs = tb.paragraphs.clone();
            let prev_dirty = tb.dirty;
            let orig_rect = if !prev_dirty && tb.origin.is_some() {
                Some(tb.transform.transform_rect_bbox(tb.bounds))
            } else {
                None
            };

            tb.paragraphs = self.new_paragraphs.clone();
            tb.dirty = true;
            (prev_paragraphs, prev_dirty, orig_rect)
        };

        if let Some(rect) = orig_rect {
            page.suppressed_text_rects.push(rect);
            self.added_redacted_rect = true;
        } else {
            self.added_redacted_rect = false;
        }
        page.mark_dirty();

        self.previous_paragraphs = Some(prev_paragraphs);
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
        let SceneNode::TextBlock(tb) = node else {
            return Err(ModelError::CommandFailed(format!(
                "node {:?} is not a TextBlockNode",
                self.node_id
            )));
        };

        if let Some(prev_paragraphs) = self.previous_paragraphs.take() {
            tb.paragraphs = prev_paragraphs;
        }
        if let Some(prev_dirty) = self.previous_node_dirty.take() {
            tb.dirty = prev_dirty;
        }
        if self.added_redacted_rect {
            page.suppressed_text_rects.pop();
            self.added_redacted_rect = false;
        }
        if let Some(prev_state) = self.previous_page_state.take() {
            page.state = prev_state;
        }
        Ok(())
    }

    fn description(&self) -> &str {
        "Edit text"
    }
}

/// Applies a [`TextStyle`] (and optional [`TextAlign`] / line height) across every run of a [`crate::TextBlockNode`].
#[derive(Clone, Debug)]
pub struct StyleTextCommand {
    pub page_id: PageId,
    pub node_id: NodeId,
    pub new_style: TextStyle,
    pub new_alignment: Option<TextAlign>,
    pub new_line_height: Option<f32>,
    previous_paragraphs: Option<Vec<Paragraph>>,
    previous_node_dirty: Option<bool>,
    previous_page_state: Option<PageState>,
    added_suppressed_rect: bool,
}

impl StyleTextCommand {
    /// Creates a new [`StyleTextCommand`] updating runs (and optional alignment) of `node_id`.
    #[must_use]
    pub fn new(
        page_id: PageId,
        node_id: NodeId,
        new_style: TextStyle,
        new_alignment: Option<TextAlign>,
    ) -> Self {
        Self {
            page_id,
            node_id,
            new_style,
            new_alignment,
            new_line_height: None,
            previous_paragraphs: None,
            previous_node_dirty: None,
            previous_page_state: None,
            added_suppressed_rect: false,
        }
    }

    /// Sets an optional paragraph line-height multiplier to apply alongside the text style.
    #[must_use]
    pub fn with_line_height(mut self, line_height: Option<f32>) -> Self {
        self.new_line_height = line_height;
        self
    }
}

impl EditCommand for StyleTextCommand {
    fn apply(&mut self, doc: &mut Document) -> Result<(), ModelError> {
        let page = doc
            .page_mut(self.page_id)
            .ok_or(ModelError::PageNotFound(self.page_id))?;
        let prev_page_state = page.state;

        let (prev_paragraphs, prev_dirty, orig_rect) = {
            let node = page
                .node_mut(self.node_id)
                .ok_or(ModelError::NodeNotFound {
                    page_id: self.page_id,
                    node_id: self.node_id,
                })?;
            let SceneNode::TextBlock(tb) = node else {
                return Err(ModelError::CommandFailed(format!(
                    "node {:?} is not a TextBlockNode",
                    self.node_id
                )));
            };

            let prev_paragraphs = tb.paragraphs.clone();
            let prev_dirty = tb.dirty;
            let orig_rect = if !prev_dirty && tb.origin.is_some() {
                Some(tb.transform.transform_rect_bbox(tb.bounds))
            } else {
                None
            };

            for paragraph in &mut tb.paragraphs {
                if let Some(align) = self.new_alignment {
                    paragraph.alignment = align;
                }
                if let Some(lh) = self.new_line_height {
                    paragraph.line_height = lh;
                }
                for run in &mut paragraph.runs {
                    run.style = self.new_style.clone();
                }
            }
            tb.dirty = true;
            (prev_paragraphs, prev_dirty, orig_rect)
        };

        if let Some(rect) = orig_rect {
            page.suppressed_text_rects.push(rect);
            self.added_suppressed_rect = true;
        } else {
            self.added_suppressed_rect = false;
        }
        page.mark_dirty();

        self.previous_paragraphs = Some(prev_paragraphs);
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
        let SceneNode::TextBlock(tb) = node else {
            return Err(ModelError::CommandFailed(format!(
                "node {:?} is not a TextBlockNode",
                self.node_id
            )));
        };

        if let Some(prev_paragraphs) = self.previous_paragraphs.take() {
            tb.paragraphs = prev_paragraphs;
        }
        if let Some(prev_dirty) = self.previous_node_dirty.take() {
            tb.dirty = prev_dirty;
        }
        if self.added_suppressed_rect {
            page.suppressed_text_rects.pop();
            self.added_suppressed_rect = false;
        }
        if let Some(prev_state) = self.previous_page_state.take() {
            page.state = prev_state;
        }
        Ok(())
    }

    fn description(&self) -> &str {
        "Style text"
    }
}

#[derive(Clone, Debug)]
struct SavedTextState {
    page_id: PageId,
    node_id: NodeId,
    paragraphs: Vec<Paragraph>,
    node_dirty: bool,
    page_state: PageState,
    added_suppressed_rect: bool,
}

/// Atomically replaces text paragraphs across one or more pages/nodes (e.g. "Replace All").
#[derive(Clone, Debug)]
pub struct ReplaceTextBatchCommand {
    pub replacements: Vec<(PageId, NodeId, Vec<Paragraph>)>,
    previous_states: Vec<SavedTextState>,
}

impl ReplaceTextBatchCommand {
    /// Creates a new [`ReplaceTextBatchCommand`] applying all `(page_id, node_id, new_paragraphs)`
    /// entries as a single undoable step.
    #[must_use]
    pub fn new(replacements: Vec<(PageId, NodeId, Vec<Paragraph>)>) -> Self {
        Self {
            replacements,
            previous_states: Vec::new(),
        }
    }
}

impl EditCommand for ReplaceTextBatchCommand {
    fn apply(&mut self, doc: &mut Document) -> Result<(), ModelError> {
        let mut saved = Vec::with_capacity(self.replacements.len());

        for (page_id, node_id, new_paragraphs) in &self.replacements {
            let page = doc
                .page_mut(*page_id)
                .ok_or(ModelError::PageNotFound(*page_id))?;
            let prev_page_state = page.state;

            let (prev_paragraphs, prev_dirty, orig_rect) = {
                let node = page.node_mut(*node_id).ok_or(ModelError::NodeNotFound {
                    page_id: *page_id,
                    node_id: *node_id,
                })?;
                let SceneNode::TextBlock(tb) = node else {
                    return Err(ModelError::CommandFailed(format!(
                        "node {node_id:?} is not a TextBlockNode"
                    )));
                };

                let prev_paragraphs = tb.paragraphs.clone();
                let prev_dirty = tb.dirty;
                let orig_rect = if !prev_dirty && tb.origin.is_some() {
                    Some(tb.transform.transform_rect_bbox(tb.bounds))
                } else {
                    None
                };

                tb.paragraphs = new_paragraphs.clone();
                tb.dirty = true;
                (prev_paragraphs, prev_dirty, orig_rect)
            };

            let added_suppressed_rect = if let Some(rect) = orig_rect {
                page.suppressed_text_rects.push(rect);
                true
            } else {
                false
            };

            saved.push(SavedTextState {
                page_id: *page_id,
                node_id: *node_id,
                paragraphs: prev_paragraphs,
                node_dirty: prev_dirty,
                page_state: prev_page_state,
                added_suppressed_rect,
            });

            page.mark_dirty();
        }

        self.previous_states = saved;
        Ok(())
    }

    fn revert(&mut self, doc: &mut Document) -> Result<(), ModelError> {
        let saved = std::mem::take(&mut self.previous_states);
        for state in saved.into_iter().rev() {
            let page = doc
                .page_mut(state.page_id)
                .ok_or(ModelError::PageNotFound(state.page_id))?;
            let node = page
                .node_mut(state.node_id)
                .ok_or(ModelError::NodeNotFound {
                    page_id: state.page_id,
                    node_id: state.node_id,
                })?;
            let SceneNode::TextBlock(tb) = node else {
                return Err(ModelError::CommandFailed(format!(
                    "node {:?} is not a TextBlockNode",
                    state.node_id
                )));
            };

            tb.paragraphs = state.paragraphs;
            tb.dirty = state.node_dirty;
            if state.added_suppressed_rect {
                page.suppressed_text_rects.pop();
            }
            page.state = state.page_state;
        }
        Ok(())
    }

    fn description(&self) -> &str {
        "Replace text"
    }
}

const MIN_TABLE_EXTENT: f64 = 12.0;

fn blank_table_cell(width: f64, height: f64, borders: CellBorders) -> TableCell {
    TableCell {
        content: TextBlockNode {
            id: NodeId(0),
            origin: None,
            extra_origins: Vec::new(),
            dirty: true,
            bounds: Rect::new(0.0, 0.0, width, height),
            transform: Affine::IDENTITY,
            paragraphs: vec![Paragraph::default()],
            reflow_mode: ReflowMode::AutoWrap,
        },
        rowspan: 1,
        colspan: 1,
        borders,
        fill: None,
        padding: CellPadding::default(),
    }
}

/// Replaces the paragraphs inside a single cell of a [`crate::TableNode`].
#[derive(Clone, Debug)]
pub struct EditTableCellCommand {
    pub page_id: PageId,
    pub node_id: NodeId,
    pub row: usize,
    pub col: usize,
    pub new_paragraphs: Vec<Paragraph>,
    previous_paragraphs: Option<Vec<Paragraph>>,
    previous_node_dirty: Option<bool>,
    previous_page_state: Option<PageState>,
}

impl EditTableCellCommand {
    #[must_use]
    pub fn new(
        page_id: PageId,
        node_id: NodeId,
        row: usize,
        col: usize,
        new_paragraphs: Vec<Paragraph>,
    ) -> Self {
        Self {
            page_id,
            node_id,
            row,
            col,
            new_paragraphs,
            previous_paragraphs: None,
            previous_node_dirty: None,
            previous_page_state: None,
        }
    }
}

impl EditCommand for EditTableCellCommand {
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
        let SceneNode::Table(table) = node else {
            return Err(ModelError::CommandFailed(format!(
                "node {:?} is not a TableNode",
                self.node_id
            )));
        };
        let rows_len = table.cells.len();
        let row = table
            .cells
            .get_mut(self.row)
            .ok_or(ModelError::InvalidIndex {
                index: self.row,
                len: rows_len,
            })?;
        let row_len = row.len();
        let cell = row.get_mut(self.col).ok_or(ModelError::InvalidIndex {
            index: self.col,
            len: row_len,
        })?;
        let prev_paragraphs = cell.content.paragraphs.clone();
        let prev_dirty = table.dirty;

        cell.content.paragraphs = self.new_paragraphs.clone();
        cell.content.dirty = true;
        table.dirty = true;
        page.mark_dirty();

        self.previous_paragraphs = Some(prev_paragraphs);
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
        let SceneNode::Table(table) = node else {
            return Err(ModelError::CommandFailed(format!(
                "node {:?} is not a TableNode",
                self.node_id
            )));
        };
        if let Some(prev_paragraphs) = self.previous_paragraphs.take()
            && let Some(row) = table.cells.get_mut(self.row)
            && let Some(cell) = row.get_mut(self.col)
        {
            cell.content.paragraphs = prev_paragraphs;
        }
        if let Some(prev_dirty) = self.previous_node_dirty.take() {
            table.dirty = prev_dirty;
        }
        if let Some(prev_state) = self.previous_page_state.take() {
            page.state = prev_state;
        }
        Ok(())
    }

    fn description(&self) -> &str {
        "Edit table cell"
    }
}

/// Resizes a single column of a [`crate::TableNode`] (clamped to `>= 12.0pt`).
#[derive(Clone, Debug)]
pub struct ResizeTableColumnCommand {
    pub page_id: PageId,
    pub node_id: NodeId,
    pub col_index: usize,
    pub new_width: f64,
    previous_width: Option<f64>,
    previous_bounds: Option<Rect>,
    previous_node_dirty: Option<bool>,
    previous_page_state: Option<PageState>,
}

impl ResizeTableColumnCommand {
    #[must_use]
    pub fn new(page_id: PageId, node_id: NodeId, col_index: usize, new_width: f64) -> Self {
        Self {
            page_id,
            node_id,
            col_index,
            new_width,
            previous_width: None,
            previous_bounds: None,
            previous_node_dirty: None,
            previous_page_state: None,
        }
    }
}

impl EditCommand for ResizeTableColumnCommand {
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
        let SceneNode::Table(table) = node else {
            return Err(ModelError::CommandFailed(format!(
                "node {:?} is not a TableNode",
                self.node_id
            )));
        };
        let col_len = table.col_widths.len();
        let width = table
            .col_widths
            .get_mut(self.col_index)
            .ok_or(ModelError::InvalidIndex {
                index: self.col_index,
                len: col_len,
            })?;
        let prev_width = *width;
        let clamped = if self.new_width.is_finite() {
            self.new_width.max(MIN_TABLE_EXTENT)
        } else {
            MIN_TABLE_EXTENT
        };
        let prev_bounds = table.bounds;
        let prev_dirty = table.dirty;

        *width = clamped;
        let total_w: f64 = table.col_widths.iter().sum();
        table.bounds = Rect::new(
            table.bounds.x0,
            table.bounds.y0,
            table.bounds.x0 + total_w,
            table.bounds.y1,
        );
        table.dirty = true;
        page.mark_dirty();

        self.previous_width = Some(prev_width);
        self.previous_bounds = Some(prev_bounds);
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
        let SceneNode::Table(table) = node else {
            return Err(ModelError::CommandFailed(format!(
                "node {:?} is not a TableNode",
                self.node_id
            )));
        };
        if let Some(prev_width) = self.previous_width.take()
            && let Some(slot) = table.col_widths.get_mut(self.col_index)
        {
            *slot = prev_width;
        }
        if let Some(prev_bounds) = self.previous_bounds.take() {
            table.bounds = prev_bounds;
        }
        if let Some(prev_dirty) = self.previous_node_dirty.take() {
            table.dirty = prev_dirty;
        }
        if let Some(prev_state) = self.previous_page_state.take() {
            page.state = prev_state;
        }
        Ok(())
    }

    fn description(&self) -> &str {
        "Resize table column"
    }
}

/// Resizes a single row of a [`crate::TableNode`] (clamped to `>= 12.0pt`).
#[derive(Clone, Debug)]
pub struct ResizeTableRowCommand {
    pub page_id: PageId,
    pub node_id: NodeId,
    pub row_index: usize,
    pub new_height: f64,
    previous_height: Option<f64>,
    previous_bounds: Option<Rect>,
    previous_node_dirty: Option<bool>,
    previous_page_state: Option<PageState>,
}

impl ResizeTableRowCommand {
    #[must_use]
    pub fn new(page_id: PageId, node_id: NodeId, row_index: usize, new_height: f64) -> Self {
        Self {
            page_id,
            node_id,
            row_index,
            new_height,
            previous_height: None,
            previous_bounds: None,
            previous_node_dirty: None,
            previous_page_state: None,
        }
    }
}

impl EditCommand for ResizeTableRowCommand {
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
        let SceneNode::Table(table) = node else {
            return Err(ModelError::CommandFailed(format!(
                "node {:?} is not a TableNode",
                self.node_id
            )));
        };
        let row_len = table.row_heights.len();
        let height = table
            .row_heights
            .get_mut(self.row_index)
            .ok_or(ModelError::InvalidIndex {
                index: self.row_index,
                len: row_len,
            })?;
        let prev_height = *height;
        let clamped = if self.new_height.is_finite() {
            self.new_height.max(MIN_TABLE_EXTENT)
        } else {
            MIN_TABLE_EXTENT
        };
        let prev_bounds = table.bounds;
        let prev_dirty = table.dirty;

        *height = clamped;
        let total_h: f64 = table.row_heights.iter().sum();
        table.bounds = Rect::new(
            table.bounds.x0,
            table.bounds.y0,
            table.bounds.x1,
            table.bounds.y0 + total_h,
        );
        table.dirty = true;
        page.mark_dirty();

        self.previous_height = Some(prev_height);
        self.previous_bounds = Some(prev_bounds);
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
        let SceneNode::Table(table) = node else {
            return Err(ModelError::CommandFailed(format!(
                "node {:?} is not a TableNode",
                self.node_id
            )));
        };
        if let Some(prev_height) = self.previous_height.take()
            && let Some(slot) = table.row_heights.get_mut(self.row_index)
        {
            *slot = prev_height;
        }
        if let Some(prev_bounds) = self.previous_bounds.take() {
            table.bounds = prev_bounds;
        }
        if let Some(prev_dirty) = self.previous_node_dirty.take() {
            table.dirty = prev_dirty;
        }
        if let Some(prev_state) = self.previous_page_state.take() {
            page.state = prev_state;
        }
        Ok(())
    }

    fn description(&self) -> &str {
        "Resize table row"
    }
}

/// Inserts a blank row into a [`crate::TableNode`].
#[derive(Clone, Debug)]
pub struct InsertTableRowCommand {
    pub page_id: PageId,
    pub node_id: NodeId,
    pub row_index: usize,
    pub height: f64,
    previous_bounds: Option<Rect>,
    previous_node_dirty: Option<bool>,
    previous_page_state: Option<PageState>,
}

impl InsertTableRowCommand {
    #[must_use]
    pub fn new(page_id: PageId, node_id: NodeId, row_index: usize, height: f64) -> Self {
        Self {
            page_id,
            node_id,
            row_index,
            height,
            previous_bounds: None,
            previous_node_dirty: None,
            previous_page_state: None,
        }
    }
}

impl EditCommand for InsertTableRowCommand {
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
        let SceneNode::Table(table) = node else {
            return Err(ModelError::CommandFailed(format!(
                "node {:?} is not a TableNode",
                self.node_id
            )));
        };
        if self.row_index > table.row_heights.len() {
            return Err(ModelError::InvalidIndex {
                index: self.row_index,
                len: table.row_heights.len(),
            });
        }
        let h = self.height.max(MIN_TABLE_EXTENT);
        let template_borders = table
            .cells
            .first()
            .and_then(|r| r.first())
            .map(|c| c.borders.clone())
            .unwrap_or_else(|| CellBorders::all(crate::table::BorderStyle::default()));
        let new_row: Vec<TableCell> = table
            .col_widths
            .iter()
            .map(|&cw| blank_table_cell(cw, h, template_borders.clone()))
            .collect();

        let prev_bounds = table.bounds;
        let prev_dirty = table.dirty;

        table.row_heights.insert(self.row_index, h);
        table.cells.insert(self.row_index, new_row);
        let total_h: f64 = table.row_heights.iter().sum();
        table.bounds = Rect::new(
            table.bounds.x0,
            table.bounds.y0,
            table.bounds.x1,
            table.bounds.y0 + total_h,
        );
        table.dirty = true;
        page.mark_dirty();

        self.previous_bounds = Some(prev_bounds);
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
        let SceneNode::Table(table) = node else {
            return Err(ModelError::CommandFailed(format!(
                "node {:?} is not a TableNode",
                self.node_id
            )));
        };
        if self.row_index < table.row_heights.len() {
            table.row_heights.remove(self.row_index);
        }
        if self.row_index < table.cells.len() {
            table.cells.remove(self.row_index);
        }
        if let Some(prev_bounds) = self.previous_bounds.take() {
            table.bounds = prev_bounds;
        }
        if let Some(prev_dirty) = self.previous_node_dirty.take() {
            table.dirty = prev_dirty;
        }
        if let Some(prev_state) = self.previous_page_state.take() {
            page.state = prev_state;
        }
        Ok(())
    }

    fn description(&self) -> &str {
        "Insert table row"
    }
}

/// Deletes a row from a [`crate::TableNode`] (refuses to delete the last remaining row).
#[derive(Clone, Debug)]
pub struct DeleteTableRowCommand {
    pub page_id: PageId,
    pub node_id: NodeId,
    pub row_index: usize,
    removed_height: Option<f64>,
    removed_cells: Option<Vec<TableCell>>,
    previous_bounds: Option<Rect>,
    previous_node_dirty: Option<bool>,
    previous_page_state: Option<PageState>,
}

impl DeleteTableRowCommand {
    #[must_use]
    pub fn new(page_id: PageId, node_id: NodeId, row_index: usize) -> Self {
        Self {
            page_id,
            node_id,
            row_index,
            removed_height: None,
            removed_cells: None,
            previous_bounds: None,
            previous_node_dirty: None,
            previous_page_state: None,
        }
    }
}

impl EditCommand for DeleteTableRowCommand {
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
        let SceneNode::Table(table) = node else {
            return Err(ModelError::CommandFailed(format!(
                "node {:?} is not a TableNode",
                self.node_id
            )));
        };
        if table.row_heights.len() <= 1 {
            return Err(ModelError::CommandFailed(
                "cannot delete the last remaining row".to_owned(),
            ));
        }
        if self.row_index >= table.row_heights.len() || self.row_index >= table.cells.len() {
            return Err(ModelError::InvalidIndex {
                index: self.row_index,
                len: table.row_heights.len(),
            });
        }
        let prev_bounds = table.bounds;
        let prev_dirty = table.dirty;

        let h = table.row_heights.remove(self.row_index);
        let row = table.cells.remove(self.row_index);
        let total_h: f64 = table.row_heights.iter().sum();
        table.bounds = Rect::new(
            table.bounds.x0,
            table.bounds.y0,
            table.bounds.x1,
            table.bounds.y0 + total_h,
        );
        table.dirty = true;
        page.mark_dirty();

        self.removed_height = Some(h);
        self.removed_cells = Some(row);
        self.previous_bounds = Some(prev_bounds);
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
        let SceneNode::Table(table) = node else {
            return Err(ModelError::CommandFailed(format!(
                "node {:?} is not a TableNode",
                self.node_id
            )));
        };
        if let Some(h) = self.removed_height.take() {
            let idx = self.row_index.min(table.row_heights.len());
            table.row_heights.insert(idx, h);
        }
        if let Some(row) = self.removed_cells.take() {
            let idx = self.row_index.min(table.cells.len());
            table.cells.insert(idx, row);
        }
        if let Some(prev_bounds) = self.previous_bounds.take() {
            table.bounds = prev_bounds;
        }
        if let Some(prev_dirty) = self.previous_node_dirty.take() {
            table.dirty = prev_dirty;
        }
        if let Some(prev_state) = self.previous_page_state.take() {
            page.state = prev_state;
        }
        Ok(())
    }

    fn description(&self) -> &str {
        "Delete table row"
    }
}

/// Inserts a blank column into a [`crate::TableNode`].
#[derive(Clone, Debug)]
pub struct InsertTableColumnCommand {
    pub page_id: PageId,
    pub node_id: NodeId,
    pub col_index: usize,
    pub width: f64,
    previous_bounds: Option<Rect>,
    previous_node_dirty: Option<bool>,
    previous_page_state: Option<PageState>,
}

impl InsertTableColumnCommand {
    #[must_use]
    pub fn new(page_id: PageId, node_id: NodeId, col_index: usize, width: f64) -> Self {
        Self {
            page_id,
            node_id,
            col_index,
            width,
            previous_bounds: None,
            previous_node_dirty: None,
            previous_page_state: None,
        }
    }
}

impl EditCommand for InsertTableColumnCommand {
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
        let SceneNode::Table(table) = node else {
            return Err(ModelError::CommandFailed(format!(
                "node {:?} is not a TableNode",
                self.node_id
            )));
        };
        if self.col_index > table.col_widths.len() {
            return Err(ModelError::InvalidIndex {
                index: self.col_index,
                len: table.col_widths.len(),
            });
        }
        let w = self.width.max(MIN_TABLE_EXTENT);
        let template_borders = table
            .cells
            .first()
            .and_then(|r| r.first())
            .map(|c| c.borders.clone())
            .unwrap_or_else(|| CellBorders::all(crate::table::BorderStyle::default()));

        let prev_bounds = table.bounds;
        let prev_dirty = table.dirty;

        table.col_widths.insert(self.col_index, w);
        for (row_idx, row) in table.cells.iter_mut().enumerate() {
            let rh = table.row_heights.get(row_idx).copied().unwrap_or(24.0);
            let idx = self.col_index.min(row.len());
            row.insert(idx, blank_table_cell(w, rh, template_borders.clone()));
        }
        let total_w: f64 = table.col_widths.iter().sum();
        table.bounds = Rect::new(
            table.bounds.x0,
            table.bounds.y0,
            table.bounds.x0 + total_w,
            table.bounds.y1,
        );
        table.dirty = true;
        page.mark_dirty();

        self.previous_bounds = Some(prev_bounds);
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
        let SceneNode::Table(table) = node else {
            return Err(ModelError::CommandFailed(format!(
                "node {:?} is not a TableNode",
                self.node_id
            )));
        };
        if self.col_index < table.col_widths.len() {
            table.col_widths.remove(self.col_index);
        }
        for row in &mut table.cells {
            if self.col_index < row.len() {
                row.remove(self.col_index);
            }
        }
        if let Some(prev_bounds) = self.previous_bounds.take() {
            table.bounds = prev_bounds;
        }
        if let Some(prev_dirty) = self.previous_node_dirty.take() {
            table.dirty = prev_dirty;
        }
        if let Some(prev_state) = self.previous_page_state.take() {
            page.state = prev_state;
        }
        Ok(())
    }

    fn description(&self) -> &str {
        "Insert table column"
    }
}

/// Deletes a column from a [`crate::TableNode`] (refuses to delete the last remaining column).
#[derive(Clone, Debug)]
pub struct DeleteTableColumnCommand {
    pub page_id: PageId,
    pub node_id: NodeId,
    pub col_index: usize,
    removed_width: Option<f64>,
    removed_cells: Option<Vec<TableCell>>,
    previous_bounds: Option<Rect>,
    previous_node_dirty: Option<bool>,
    previous_page_state: Option<PageState>,
}

impl DeleteTableColumnCommand {
    #[must_use]
    pub fn new(page_id: PageId, node_id: NodeId, col_index: usize) -> Self {
        Self {
            page_id,
            node_id,
            col_index,
            removed_width: None,
            removed_cells: None,
            previous_bounds: None,
            previous_node_dirty: None,
            previous_page_state: None,
        }
    }
}

impl EditCommand for DeleteTableColumnCommand {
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
        let SceneNode::Table(table) = node else {
            return Err(ModelError::CommandFailed(format!(
                "node {:?} is not a TableNode",
                self.node_id
            )));
        };
        if table.col_widths.len() <= 1 {
            return Err(ModelError::CommandFailed(
                "cannot delete the last remaining column".to_owned(),
            ));
        }
        if self.col_index >= table.col_widths.len() {
            return Err(ModelError::InvalidIndex {
                index: self.col_index,
                len: table.col_widths.len(),
            });
        }
        let prev_bounds = table.bounds;
        let prev_dirty = table.dirty;

        let w = table.col_widths.remove(self.col_index);
        let mut removed_cells = Vec::with_capacity(table.cells.len());
        for row in &mut table.cells {
            if self.col_index < row.len() {
                removed_cells.push(row.remove(self.col_index));
            }
        }
        let total_w: f64 = table.col_widths.iter().sum();
        table.bounds = Rect::new(
            table.bounds.x0,
            table.bounds.y0,
            table.bounds.x0 + total_w,
            table.bounds.y1,
        );
        table.dirty = true;
        page.mark_dirty();

        self.removed_width = Some(w);
        self.removed_cells = Some(removed_cells);
        self.previous_bounds = Some(prev_bounds);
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
        let SceneNode::Table(table) = node else {
            return Err(ModelError::CommandFailed(format!(
                "node {:?} is not a TableNode",
                self.node_id
            )));
        };
        if let Some(w) = self.removed_width.take() {
            let idx = self.col_index.min(table.col_widths.len());
            table.col_widths.insert(idx, w);
        }
        if let Some(cells) = self.removed_cells.take() {
            for (row, cell) in table.cells.iter_mut().zip(cells) {
                let idx = self.col_index.min(row.len());
                row.insert(idx, cell);
            }
        }
        if let Some(prev_bounds) = self.previous_bounds.take() {
            table.bounds = prev_bounds;
        }
        if let Some(prev_dirty) = self.previous_node_dirty.take() {
            table.dirty = prev_dirty;
        }
        if let Some(prev_state) = self.previous_page_state.take() {
            page.state = prev_state;
        }
        Ok(())
    }

    fn description(&self) -> &str {
        "Delete table column"
    }
}

/// Updates the fill color and borders of a single cell in a [`crate::TableNode`].
#[derive(Clone, Debug)]
pub struct StyleTableCellCommand {
    pub page_id: PageId,
    pub node_id: NodeId,
    pub row: usize,
    pub col: usize,
    pub new_fill: Option<Color>,
    pub new_borders: CellBorders,
    previous_fill: Option<Option<Color>>,
    previous_borders: Option<CellBorders>,
    previous_node_dirty: Option<bool>,
    previous_page_state: Option<PageState>,
}

impl StyleTableCellCommand {
    #[must_use]
    pub fn new(
        page_id: PageId,
        node_id: NodeId,
        row: usize,
        col: usize,
        new_fill: Option<Color>,
        new_borders: CellBorders,
    ) -> Self {
        Self {
            page_id,
            node_id,
            row,
            col,
            new_fill,
            new_borders,
            previous_fill: None,
            previous_borders: None,
            previous_node_dirty: None,
            previous_page_state: None,
        }
    }
}

impl EditCommand for StyleTableCellCommand {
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
        let SceneNode::Table(table) = node else {
            return Err(ModelError::CommandFailed(format!(
                "node {:?} is not a TableNode",
                self.node_id
            )));
        };
        let rows_len = table.cells.len();
        let row = table
            .cells
            .get_mut(self.row)
            .ok_or(ModelError::InvalidIndex {
                index: self.row,
                len: rows_len,
            })?;
        let row_len = row.len();
        let cell = row.get_mut(self.col).ok_or(ModelError::InvalidIndex {
            index: self.col,
            len: row_len,
        })?;
        let prev_fill = cell.fill;
        let prev_borders = cell.borders.clone();
        let prev_dirty = table.dirty;

        cell.fill = self.new_fill;
        cell.borders = self.new_borders.clone();
        table.dirty = true;
        page.mark_dirty();

        self.previous_fill = Some(prev_fill);
        self.previous_borders = Some(prev_borders);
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
        let SceneNode::Table(table) = node else {
            return Err(ModelError::CommandFailed(format!(
                "node {:?} is not a TableNode",
                self.node_id
            )));
        };
        if let Some(row) = table.cells.get_mut(self.row)
            && let Some(cell) = row.get_mut(self.col)
        {
            if let Some(prev_fill) = self.previous_fill.take() {
                cell.fill = prev_fill;
            }
            if let Some(prev_borders) = self.previous_borders.take() {
                cell.borders = prev_borders;
            }
        }
        if let Some(prev_dirty) = self.previous_node_dirty.take() {
            table.dirty = prev_dirty;
        }
        if let Some(prev_state) = self.previous_page_state.take() {
            page.state = prev_state;
        }
        Ok(())
    }

    fn description(&self) -> &str {
        "Style table cell"
    }
}

/// Replaces a single [`AnchorPoint`] inside a [`crate::VectorPathNode`] subpath.
#[derive(Clone, Debug)]
pub struct EditBezierPointCommand {
    pub page_id: PageId,
    pub node_id: NodeId,
    pub subpath_index: usize,
    pub point_index: usize,
    pub new_point: AnchorPoint,
    previous_point: Option<AnchorPoint>,
    previous_node_dirty: Option<bool>,
    previous_page_state: Option<PageState>,
}

impl EditBezierPointCommand {
    #[must_use]
    pub fn new(
        page_id: PageId,
        node_id: NodeId,
        subpath_index: usize,
        point_index: usize,
        new_point: AnchorPoint,
    ) -> Self {
        Self {
            page_id,
            node_id,
            subpath_index,
            point_index,
            new_point,
            previous_point: None,
            previous_node_dirty: None,
            previous_page_state: None,
        }
    }
}

impl EditCommand for EditBezierPointCommand {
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
        let SceneNode::VectorPath(path) = node else {
            return Err(ModelError::CommandFailed(format!(
                "node {:?} is not a VectorPathNode",
                self.node_id
            )));
        };
        let sp_len = path.subpaths.len();
        let sp = path
            .subpaths
            .get_mut(self.subpath_index)
            .ok_or(ModelError::InvalidIndex {
                index: self.subpath_index,
                len: sp_len,
            })?;
        let pt_len = sp.points.len();
        let pt = sp
            .points
            .get_mut(self.point_index)
            .ok_or(ModelError::InvalidIndex {
                index: self.point_index,
                len: pt_len,
            })?;

        let prev_point = *pt;
        let prev_dirty = path.dirty;

        *pt = self.new_point;
        path.dirty = true;
        page.mark_dirty();

        self.previous_point = Some(prev_point);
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
        let SceneNode::VectorPath(path) = node else {
            return Err(ModelError::CommandFailed(format!(
                "node {:?} is not a VectorPathNode",
                self.node_id
            )));
        };
        if let Some(prev_point) = self.previous_point.take()
            && let Some(sp) = path.subpaths.get_mut(self.subpath_index)
            && let Some(pt) = sp.points.get_mut(self.point_index)
        {
            *pt = prev_point;
        }
        if let Some(prev_dirty) = self.previous_node_dirty.take() {
            path.dirty = prev_dirty;
        }
        if let Some(prev_state) = self.previous_page_state.take() {
            page.state = prev_state;
        }
        Ok(())
    }

    fn description(&self) -> &str {
        "Edit Bézier point"
    }
}

/// Inserts an [`AnchorPoint`] into a [`crate::VectorPathNode`] subpath.
#[derive(Clone, Debug)]
pub struct InsertBezierPointCommand {
    pub page_id: PageId,
    pub node_id: NodeId,
    pub subpath_index: usize,
    pub insert_index: usize,
    pub point: AnchorPoint,
    previous_node_dirty: Option<bool>,
    previous_page_state: Option<PageState>,
}

impl InsertBezierPointCommand {
    #[must_use]
    pub fn new(
        page_id: PageId,
        node_id: NodeId,
        subpath_index: usize,
        insert_index: usize,
        point: AnchorPoint,
    ) -> Self {
        Self {
            page_id,
            node_id,
            subpath_index,
            insert_index,
            point,
            previous_node_dirty: None,
            previous_page_state: None,
        }
    }
}

impl EditCommand for InsertBezierPointCommand {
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
        let SceneNode::VectorPath(path) = node else {
            return Err(ModelError::CommandFailed(format!(
                "node {:?} is not a VectorPathNode",
                self.node_id
            )));
        };
        let sp_len = path.subpaths.len();
        let sp = path
            .subpaths
            .get_mut(self.subpath_index)
            .ok_or(ModelError::InvalidIndex {
                index: self.subpath_index,
                len: sp_len,
            })?;
        if self.insert_index > sp.points.len() {
            return Err(ModelError::InvalidIndex {
                index: self.insert_index,
                len: sp.points.len(),
            });
        }

        let prev_dirty = path.dirty;
        sp.points.insert(self.insert_index, self.point);
        path.dirty = true;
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
        let SceneNode::VectorPath(path) = node else {
            return Err(ModelError::CommandFailed(format!(
                "node {:?} is not a VectorPathNode",
                self.node_id
            )));
        };
        if let Some(sp) = path.subpaths.get_mut(self.subpath_index)
            && self.insert_index < sp.points.len()
        {
            sp.points.remove(self.insert_index);
        }
        if let Some(prev_dirty) = self.previous_node_dirty.take() {
            path.dirty = prev_dirty;
        }
        if let Some(prev_state) = self.previous_page_state.take() {
            page.state = prev_state;
        }
        Ok(())
    }

    fn description(&self) -> &str {
        "Insert Bézier point"
    }
}

/// Deletes an [`AnchorPoint`] from a [`crate::VectorPathNode`] subpath (refuses if `< 2` points would remain).
#[derive(Clone, Debug)]
pub struct DeleteBezierPointCommand {
    pub page_id: PageId,
    pub node_id: NodeId,
    pub subpath_index: usize,
    pub point_index: usize,
    removed_point: Option<AnchorPoint>,
    previous_node_dirty: Option<bool>,
    previous_page_state: Option<PageState>,
}

impl DeleteBezierPointCommand {
    #[must_use]
    pub fn new(page_id: PageId, node_id: NodeId, subpath_index: usize, point_index: usize) -> Self {
        Self {
            page_id,
            node_id,
            subpath_index,
            point_index,
            removed_point: None,
            previous_node_dirty: None,
            previous_page_state: None,
        }
    }
}

impl EditCommand for DeleteBezierPointCommand {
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
        let SceneNode::VectorPath(path) = node else {
            return Err(ModelError::CommandFailed(format!(
                "node {:?} is not a VectorPathNode",
                self.node_id
            )));
        };
        let sp_len = path.subpaths.len();
        let sp = path
            .subpaths
            .get_mut(self.subpath_index)
            .ok_or(ModelError::InvalidIndex {
                index: self.subpath_index,
                len: sp_len,
            })?;
        if sp.points.len() <= 2 {
            return Err(ModelError::CommandFailed(
                "cannot delete point: subpath must have at least 2 anchor points".to_owned(),
            ));
        }
        if self.point_index >= sp.points.len() {
            return Err(ModelError::InvalidIndex {
                index: self.point_index,
                len: sp.points.len(),
            });
        }

        let prev_dirty = path.dirty;
        let removed = sp.points.remove(self.point_index);
        path.dirty = true;
        page.mark_dirty();

        self.removed_point = Some(removed);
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
        let SceneNode::VectorPath(path) = node else {
            return Err(ModelError::CommandFailed(format!(
                "node {:?} is not a VectorPathNode",
                self.node_id
            )));
        };
        if let Some(removed) = self.removed_point.take()
            && let Some(sp) = path.subpaths.get_mut(self.subpath_index)
        {
            let idx = self.point_index.min(sp.points.len());
            sp.points.insert(idx, removed);
        }
        if let Some(prev_dirty) = self.previous_node_dirty.take() {
            path.dirty = prev_dirty;
        }
        if let Some(prev_state) = self.previous_page_state.take() {
            page.state = prev_state;
        }
        Ok(())
    }

    fn description(&self) -> &str {
        "Delete Bézier point"
    }
}

/// Updates fill and stroke styling on a [`crate::VectorPathNode`].
#[derive(Clone, Debug)]
pub struct StyleVectorCommand {
    pub page_id: PageId,
    pub node_id: NodeId,
    pub new_fill: Option<Paint>,
    pub new_stroke: Option<StrokeStyle>,
    previous_fill: Option<Option<Paint>>,
    previous_stroke: Option<Option<StrokeStyle>>,
    previous_node_dirty: Option<bool>,
    previous_page_state: Option<PageState>,
}

impl StyleVectorCommand {
    #[must_use]
    pub fn new(
        page_id: PageId,
        node_id: NodeId,
        new_fill: Option<Paint>,
        new_stroke: Option<StrokeStyle>,
    ) -> Self {
        Self {
            page_id,
            node_id,
            new_fill,
            new_stroke,
            previous_fill: None,
            previous_stroke: None,
            previous_node_dirty: None,
            previous_page_state: None,
        }
    }
}

impl EditCommand for StyleVectorCommand {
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
        let SceneNode::VectorPath(path) = node else {
            return Err(ModelError::CommandFailed(format!(
                "node {:?} is not a VectorPathNode",
                self.node_id
            )));
        };

        let prev_fill = path.fill;
        let prev_stroke = path.stroke.clone();
        let prev_dirty = path.dirty;

        path.fill = self.new_fill;
        path.stroke = self.new_stroke.clone();
        path.dirty = true;
        page.mark_dirty();

        self.previous_fill = Some(prev_fill);
        self.previous_stroke = Some(prev_stroke);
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
        let SceneNode::VectorPath(path) = node else {
            return Err(ModelError::CommandFailed(format!(
                "node {:?} is not a VectorPathNode",
                self.node_id
            )));
        };
        if let Some(prev_fill) = self.previous_fill.take() {
            path.fill = prev_fill;
        }
        if let Some(prev_stroke) = self.previous_stroke.take() {
            path.stroke = prev_stroke;
        }
        if let Some(prev_dirty) = self.previous_node_dirty.take() {
            path.dirty = prev_dirty;
        }
        if let Some(prev_state) = self.previous_page_state.take() {
            page.state = prev_state;
        }
        Ok(())
    }

    fn description(&self) -> &str {
        "Style vector path"
    }
}

/// Moves a top-level [`SceneNode`] to a new z-order index inside a page.
#[derive(Clone, Debug)]
pub struct ReorderNodeZOrderCommand {
    pub page_id: PageId,
    pub node_id: NodeId,
    pub new_index: usize,
    previous_index: Option<usize>,
    previous_page_state: Option<PageState>,
}

impl ReorderNodeZOrderCommand {
    #[must_use]
    pub fn new(page_id: PageId, node_id: NodeId, new_index: usize) -> Self {
        Self {
            page_id,
            node_id,
            new_index,
            previous_index: None,
            previous_page_state: None,
        }
    }
}

impl EditCommand for ReorderNodeZOrderCommand {
    fn apply(&mut self, doc: &mut Document) -> Result<(), ModelError> {
        let page = doc
            .page_mut(self.page_id)
            .ok_or(ModelError::PageNotFound(self.page_id))?;
        let old_index = page
            .node_index(self.node_id)
            .ok_or(ModelError::NodeNotFound {
                page_id: self.page_id,
                node_id: self.node_id,
            })?;
        let len = page.nodes.len();
        if self.new_index >= len {
            return Err(ModelError::InvalidIndex {
                index: self.new_index,
                len,
            });
        }
        let prev_state = page.state;
        let node = page.nodes.remove(old_index);
        page.nodes.insert(self.new_index, node);
        page.mark_dirty();

        self.previous_index = Some(old_index);
        self.previous_page_state = Some(prev_state);
        Ok(())
    }

    fn revert(&mut self, doc: &mut Document) -> Result<(), ModelError> {
        let page = doc
            .page_mut(self.page_id)
            .ok_or(ModelError::PageNotFound(self.page_id))?;
        let old_index = self.previous_index.take().ok_or_else(|| {
            ModelError::CommandFailed(
                "ReorderNodeZOrderCommand cannot be reverted before apply".to_owned(),
            )
        })?;
        let current_index = page
            .node_index(self.node_id)
            .ok_or(ModelError::NodeNotFound {
                page_id: self.page_id,
                node_id: self.node_id,
            })?;
        let node = page.nodes.remove(current_index);
        let target = old_index.min(page.nodes.len());
        page.nodes.insert(target, node);
        if let Some(prev_state) = self.previous_page_state.take() {
            page.state = prev_state;
        }
        Ok(())
    }

    fn description(&self) -> &str {
        "Reorder z-order"
    }
}
