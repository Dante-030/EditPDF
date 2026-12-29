use crate::error::ImportError;

/// Text and confidence score produced by an [`OcrProvider`].
#[derive(Debug, Clone, PartialEq)]
pub struct OcrResult {
    /// Recognized UTF-8 text content.
    pub text: String,
    /// Mean confidence score in the range `0.0..=1.0`.
    pub confidence: f32,
}

/// Extension point for 100% offline Pure Rust OCR engines (e.g. `ocrs`).
pub trait OcrProvider: Send + Sync {
    /// Human-readable identifier of the OCR engine implementation.
    fn name(&self) -> &str;

    /// Performs optical character recognition on raw image bytes.
    fn recognize_image(&self, image_bytes: &[u8]) -> Result<OcrResult, ImportError>;
}
