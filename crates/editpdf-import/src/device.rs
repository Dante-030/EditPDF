use editpdf_model::SceneNode;

/// Interpreter device skeleton that records PDF drawing commands into [`SceneNode`]s
/// while tracking exact content-stream provenance (`StreamOrigin`).
///
/// Full `hayro_interpret::Device` integration is scheduled for Milestone 1.
#[derive(Debug)]
pub struct SceneGraphBuilderDevice {
    page_index: usize,
    /// Index of the content stream currently being interpreted on the page.
    pub current_stream_index: usize,
    /// Zero-based operator index within [`Self::current_stream_index`].
    pub current_op_index: usize,
    nodes: Vec<SceneNode>,
}

impl SceneGraphBuilderDevice {
    /// Creates a new builder targeting the given zero-based `page_index`.
    pub fn new(page_index: usize) -> Self {
        Self {
            page_index,
            current_stream_index: 0,
            current_op_index: 0,
            nodes: Vec::new(),
        }
    }

    /// Returns the zero-based index of the page being interpreted.
    pub fn page_index(&self) -> usize {
        self.page_index
    }

    /// Appends an extracted [`SceneNode`] in z-order.
    pub fn push_node(&mut self, node: SceneNode) {
        self.nodes.push(node);
    }

    /// Consumes the builder and returns all extracted [`SceneNode`]s in drawing order.
    pub fn finish(self) -> Vec<SceneNode> {
        self.nodes
    }
}
