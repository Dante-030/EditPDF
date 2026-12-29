use thiserror::Error;

/// Errors that can occur during background PDF rasterization or hybrid layer compositing.
#[derive(Debug, Error)]
pub enum RenderError {
    /// Requested page index does not exist in the document.
    #[error("page index {0} is out of range")]
    PageOutOfRange(usize),

    /// Background or active-layer rasterization failed.
    #[error("rasterization error: {0}")]
    Rasterize(String),

    /// Tile cache lookup or storage operation failed.
    #[error("tile cache error: {0}")]
    CacheError(String),
}
