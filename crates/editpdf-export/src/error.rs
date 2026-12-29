use editpdf_model::ModelError;
use thiserror::Error;

/// Errors that can occur while surgically patching or exporting a PDF document.
#[derive(Debug, Error)]
pub enum ExportError {
    /// Underlying filesystem or stream I/O failure.
    #[error("I/O error while writing PDF: {0}")]
    Io(#[from] std::io::Error),

    /// Document scene-graph or model invariant error.
    #[error("document model error: {0}")]
    Model(#[from] ModelError),

    /// Saving modifications would invalidate existing digital signatures without user consent.
    #[error("saving would invalidate existing digital signatures; explicit confirmation required")]
    SignatureInvalidationBlocked,

    /// Surgical content-stream patching failed on a modified page.
    #[error("content-stream surgical patch failed: {0}")]
    PatchFailed(String),

    /// The requested export operation relies on a feature not yet implemented.
    #[error("unsupported export feature: {0}")]
    UnsupportedFeature(String),
}
