use thiserror::Error;

/// Errors that can occur during font resolution, glyph coverage checks, or text layout.
#[derive(Debug, Error)]
pub enum TextError {
    /// Requested font family or face could not be found.
    #[error("font not found: {0}")]
    FontNotFound(String),

    /// No glyph is available in the embedded font or fallback collection for the character.
    #[error("missing glyph for character '{0}'")]
    MissingGlyph(char),

    /// Text shaping or paragraph layout failed.
    #[error("text layout error: {0}")]
    Layout(String),
}
