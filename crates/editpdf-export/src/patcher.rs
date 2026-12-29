use std::path::Path;

use editpdf_model::{Document, Page, PageState, StreamOrigin};

use crate::error::ExportError;

/// Configuration options controlling how an edited [`Document`] is written back to PDF.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SaveOptions {
    /// Embed lightweight EditPDF `PieceInfo` metadata so edited tables and paragraphs reopen
    /// with their exact logical structure intact.
    pub embed_piece_info: bool,
    /// Write to a temporary file and atomically rename into the destination path.
    pub atomic_write: bool,
    /// Allow saving even when `doc.security.has_digital_signatures` is `true`
    /// (which invalidates cryptographic signatures).
    pub allow_invalidate_signatures: bool,
}

impl Default for SaveOptions {
    fn default() -> Self {
        Self {
            embed_piece_info: true,
            atomic_write: true,
            allow_invalidate_signatures: false,
        }
    }
}

/// Content-stream surgical patcher that strips modified/deleted [`StreamOrigin`] operator ranges
/// while preserving `q`/`Q` graphics-state balance on dirty pages.
#[derive(Debug, Default, Clone)]
pub struct SurgicalPatcher;

impl SurgicalPatcher {
    /// Creates a new [`SurgicalPatcher`].
    pub fn new() -> Self {
        Self
    }

    /// Produces a patched content stream for `page` with `origins_to_remove` suppressed.
    ///
    /// Full operator parsing and `q`/`Q` state balancing will be implemented in Milestone 2.
    pub fn patch_page_origins(
        &self,
        page: &Page,
        origins_to_remove: &[StreamOrigin],
    ) -> Result<Vec<u8>, ExportError> {
        tracing::debug!(
            origins_count = origins_to_remove.len(),
            is_dirty = matches!(page.state, PageState::Dirty),
            "patch_page_origins invoked (Milestone 0 stub)"
        );
        Err(ExportError::UnsupportedFeature(
            "Surgical content-stream patching will be implemented in Milestone 2".into(),
        ))
    }
}

/// High-level PDF exporter combining byte-for-byte copying of [`PageState::Pristine`] pages
/// with surgical content-stream patching of [`PageState::Dirty`] pages.
#[derive(Debug, Default, Clone)]
pub struct PdfExporter;

impl PdfExporter {
    /// Creates a new [`PdfExporter`].
    pub fn new() -> Self {
        Self
    }

    /// Exports `doc` into an in-memory PDF byte vector according to `options`.
    pub fn export_to_bytes(
        &self,
        doc: &Document,
        options: &SaveOptions,
    ) -> Result<Vec<u8>, ExportError> {
        if doc.security.has_digital_signatures && !options.allow_invalidate_signatures {
            return Err(ExportError::SignatureInvalidationBlocked);
        }

        let pristine_count = doc
            .pages
            .iter()
            .filter(|page| matches!(page.state, PageState::Pristine))
            .count();
        let dirty_count = doc
            .pages
            .iter()
            .filter(|page| matches!(page.state, PageState::Dirty))
            .count();

        tracing::debug!(
            total_pages = doc.pages.len(),
            pristine_count,
            dirty_count,
            embed_piece_info = options.embed_piece_info,
            "export_to_bytes invoked (Milestone 0 stub)"
        );

        Err(ExportError::UnsupportedFeature(
            "PDF export (pristine byte copy + dirty surgical patch) will be implemented in Milestone 2"
                .into(),
        ))
    }

    /// Exports `doc` to `path` on disk, performing an atomic write-and-rename when
    /// [`SaveOptions::atomic_write`] is `true`.
    pub fn export_to_path(
        &self,
        doc: &Document,
        path: &Path,
        options: &SaveOptions,
    ) -> Result<(), ExportError> {
        let bytes = self.export_to_bytes(doc, options)?;
        if options.atomic_write {
            let temp_path = path.with_extension("pdf.tmp");
            std::fs::write(&temp_path, &bytes)?;
            std::fs::rename(&temp_path, path)?;
        } else {
            std::fs::write(path, &bytes)?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn signature_invalidation_is_blocked_unless_explicitly_allowed() {
        let mut doc = Document::new_empty();
        doc.security.has_digital_signatures = true;

        let exporter = PdfExporter::default();
        let default_opts = SaveOptions::default();
        assert!(default_opts.embed_piece_info);
        assert!(default_opts.atomic_write);
        assert!(!default_opts.allow_invalidate_signatures);

        let err = exporter
            .export_to_bytes(&doc, &default_opts)
            .expect_err("signed document must block export by default");
        assert!(matches!(err, ExportError::SignatureInvalidationBlocked));

        let allow_opts = SaveOptions {
            allow_invalidate_signatures: true,
            ..SaveOptions::default()
        };
        let err_allowed = exporter
            .export_to_bytes(&doc, &allow_opts)
            .expect_err("Milestone 0 stub returns UnsupportedFeature once signature check passes");
        assert!(matches!(err_allowed, ExportError::UnsupportedFeature(_)));
    }
}
