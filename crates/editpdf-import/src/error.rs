use thiserror::Error;

/// Errors that can occur while importing or parsing a PDF document.
#[derive(Debug, Error)]
pub enum ImportError {
    /// Underlying I/O failure while reading a PDF source.
    #[error("I/O error while reading PDF: {0}")]
    Io(#[from] std::io::Error),

    /// Malformed or syntactically invalid PDF structure.
    #[error("invalid PDF structure: {0}")]
    InvalidPdf(String),

    /// The PDF is encrypted and requires a user or owner password.
    #[error("password required to open encrypted PDF")]
    PasswordRequired,

    /// The supplied password failed to decrypt the PDF.
    #[error("invalid password for encrypted PDF")]
    InvalidPassword,

    /// Requested page index is outside the bounds of the document.
    #[error("page index {0} is out of range")]
    PageOutOfRange(usize),

    /// The PDF relies on a feature not yet supported by the importer.
    #[error("unsupported PDF feature: {0}")]
    UnsupportedFeature(String),

    /// Optical character recognition failed on a scanned image or page.
    #[error("OCR error: {0}")]
    Ocr(String),
}
