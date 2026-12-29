//! PDF parser, `SceneGraphBuilderDevice`, layout/table detector, and OCR extension traits.

pub mod device;
pub mod error;
pub mod ocr;

pub use device::SceneGraphBuilderDevice;
pub use error::ImportError;
pub use ocr::{OcrProvider, OcrResult};

use editpdf_model::Document;

/// Options controlling how a PDF document is imported into an EditPDF [`Document`].
#[derive(Debug, Clone)]
pub struct ImportOptions {
    /// Optional password for opening encrypted PDF files.
    pub password: Option<String>,
    /// Whether to read EditPDF `PieceInfo` metadata to preserve structured tables and paragraphs.
    pub read_piece_info: bool,
}

impl Default for ImportOptions {
    fn default() -> Self {
        Self {
            password: None,
            read_piece_info: true,
        }
    }
}

/// Parses raw PDF bytes into an editable [`Document`] scene graph.
///
/// This is a Milestone 0 stub; full `hayro-syntax` + `hayro-interpret` + `lopdf` import
/// will be implemented in Milestone 1.
pub fn load_document(bytes: Vec<u8>, options: &ImportOptions) -> Result<Document, ImportError> {
    tracing::debug!(
        byte_len = bytes.len(),
        has_password = options.password.is_some(),
        read_piece_info = options.read_piece_info,
        "load_document invoked (Milestone 0 stub)"
    );
    Err(ImportError::UnsupportedFeature(
        "PDF import will be implemented in Milestone 1".into(),
    ))
}
