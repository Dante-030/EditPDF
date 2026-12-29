use std::fmt;

use kurbo::{Affine, BezPath, Rect};

use crate::document::{Document, ImageResourceId};
use crate::error::ModelError;
use crate::page::{Page, PageId, PageState, Rotation};
use crate::scene::{NodeId, Paragraph, SceneNode, TextAlign, TextStyle};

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
    previous_node_dirty: Option<bool>,
    previous_page_state: Option<PageState>,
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
            previous_node_dirty: None,
            previous_page_state: None,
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

        let node = page
            .node_mut(self.node_id)
            .ok_or(ModelError::NodeNotFound {
                page_id: self.page_id,
                node_id: self.node_id,
            })?;
        let prev_dirty = node.is_dirty();
        let (ax, ay) = node.bounds().map_or((0.0, 0.0), |b| (b.x0, b.y0));
        let scale_around = Affine::translate((ax, ay))
            * Affine::scale_non_uniform(self.scale_x, self.scale_y)
            * Affine::translate((-ax, -ay));

        match node {
            SceneNode::TextBlock(n) => {
                self.previous_transform = Some(n.transform);
                self.previous_table_bounds = None;
                n.transform = scale_around * n.transform;
            }
            SceneNode::Image(n) => {
                self.previous_transform = Some(n.transform);
                self.previous_table_bounds = None;
                n.transform = scale_around * n.transform;
            }
            SceneNode::VectorPath(n) => {
                self.previous_transform = Some(n.transform);
                self.previous_table_bounds = None;
                n.transform = scale_around * n.transform;
            }
            SceneNode::Group(n) => {
                self.previous_transform = Some(n.transform);
                self.previous_table_bounds = None;
                n.transform = scale_around * n.transform;
            }
            SceneNode::Table(n) => {
                self.previous_transform = None;
                self.previous_table_bounds = Some(n.bounds);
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
        if let Some(prev_state) = self.previous_page_state.take() {
            page.state = prev_state;
        }
        Ok(())
    }

    fn description(&self) -> &str {
        "Resize node"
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
        }
    }
}

impl EditCommand for EditTextCommand {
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
        let SceneNode::TextBlock(tb) = node else {
            return Err(ModelError::CommandFailed(format!(
                "node {:?} is not a TextBlockNode",
                self.node_id
            )));
        };

        let prev_paragraphs = tb.paragraphs.clone();
        let prev_dirty = tb.dirty;

        tb.paragraphs = self.new_paragraphs.clone();
        tb.dirty = true;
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
        if let Some(prev_state) = self.previous_page_state.take() {
            page.state = prev_state;
        }
        Ok(())
    }

    fn description(&self) -> &str {
        "Edit text"
    }
}

/// Applies a [`TextStyle`] (and optional [`TextAlign`]) across every run of a [`crate::TextBlockNode`].
#[derive(Clone, Debug)]
pub struct StyleTextCommand {
    pub page_id: PageId,
    pub node_id: NodeId,
    pub new_style: TextStyle,
    pub new_alignment: Option<TextAlign>,
    previous_paragraphs: Option<Vec<Paragraph>>,
    previous_node_dirty: Option<bool>,
    previous_page_state: Option<PageState>,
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
            previous_paragraphs: None,
            previous_node_dirty: None,
            previous_page_state: None,
        }
    }
}

impl EditCommand for StyleTextCommand {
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
        let SceneNode::TextBlock(tb) = node else {
            return Err(ModelError::CommandFailed(format!(
                "node {:?} is not a TextBlockNode",
                self.node_id
            )));
        };

        let prev_paragraphs = tb.paragraphs.clone();
        let prev_dirty = tb.dirty;

        for paragraph in &mut tb.paragraphs {
            if let Some(align) = self.new_alignment {
                paragraph.alignment = align;
            }
            for run in &mut paragraph.runs {
                run.style = self.new_style.clone();
            }
        }
        tb.dirty = true;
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

            let node = page.node_mut(*node_id).ok_or(ModelError::NodeNotFound {
                page_id: *page_id,
                node_id: *node_id,
            })?;
            let SceneNode::TextBlock(tb) = node else {
                return Err(ModelError::CommandFailed(format!(
                    "node {node_id:?} is not a TextBlockNode"
                )));
            };

            saved.push(SavedTextState {
                page_id: *page_id,
                node_id: *node_id,
                paragraphs: tb.paragraphs.clone(),
                node_dirty: tb.dirty,
                page_state: prev_page_state,
            });

            tb.paragraphs = new_paragraphs.clone();
            tb.dirty = true;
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
            page.state = state.page_state;
        }
        Ok(())
    }

    fn description(&self) -> &str {
        "Replace text"
    }
}
