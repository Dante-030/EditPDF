//! Crash-recovery auto-save manager for EditPDF.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use editpdf_export::{PdfExporter, SaveOptions};
use editpdf_model::Document;

/// Metadata describing an auto-saved recovery snapshot found on disk.
#[derive(Debug, Clone)]
pub struct RecoveryInfo {
    /// Path to the auto-saved recovery PDF file.
    pub recovery_pdf_path: PathBuf,
    /// Original file path the user was editing, if the document had one.
    pub original_path: Option<PathBuf>,
    /// Unix epoch timestamp (in seconds) when the recovery snapshot was written.
    pub saved_epoch_secs: u64,
}

/// Manages periodic crash-recovery snapshots in a dedicated directory.
pub struct AutoSaveManager {
    dir: PathBuf,
}

impl AutoSaveManager {
    /// Creates an [`AutoSaveManager`] using the default OS temp recovery directory.
    #[must_use]
    pub fn default_location() -> Self {
        Self::new(std::env::temp_dir().join("editpdf_recovery"))
    }

    /// Creates an [`AutoSaveManager`] backed by `dir`.
    #[must_use]
    pub fn new(dir: PathBuf) -> Self {
        Self { dir }
    }

    /// Returns the path to the recovery PDF snapshot (`recovery.pdf`).
    #[must_use]
    pub fn recovery_pdf_path(&self) -> PathBuf {
        self.dir.join("recovery.pdf")
    }

    /// Returns the path to the recovery metadata file (`recovery_meta.txt`).
    #[must_use]
    pub fn recovery_meta_path(&self) -> PathBuf {
        self.dir.join("recovery_meta.txt")
    }

    /// Checks whether a non-empty recovery snapshot exists on disk.
    #[must_use]
    pub fn find_pending_recovery(&self) -> Option<RecoveryInfo> {
        let pdf_path = self.recovery_pdf_path();
        let meta = fs::metadata(&pdf_path).ok()?;
        if !meta.is_file() || meta.len() == 0 {
            return None;
        }

        let (saved_epoch_secs, original_path) = fs::read_to_string(self.recovery_meta_path())
            .ok()
            .map(|content| {
                let mut lines = content.lines();
                let epoch = lines
                    .next()
                    .and_then(|line| line.trim().parse::<u64>().ok())
                    .unwrap_or(0);
                let orig = lines
                    .next()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(PathBuf::from);
                (epoch, orig)
            })
            .unwrap_or((0, None));

        Some(RecoveryInfo {
            recovery_pdf_path: pdf_path,
            original_path,
            saved_epoch_secs,
        })
    }

    /// Saves a recovery snapshot of `doc` and writes associated metadata atomically.
    pub fn save_snapshot(
        &self,
        doc: &Document,
        original_path: Option<&Path>,
    ) -> Result<(), String> {
        fs::create_dir_all(&self.dir)
            .map_err(|err| format!("Impossibile creare directory di ripristino: {err}"))?;

        let options = SaveOptions {
            embed_piece_info: true,
            atomic_write: true,
            allow_invalidate_signatures: true,
        };

        PdfExporter
            .export_to_path(doc, &self.recovery_pdf_path(), &options)
            .map_err(|err| format!("Errore salvataggio snapshot di ripristino: {err}"))?;

        let epoch_secs = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);

        let meta_content = match original_path {
            Some(path) => format!("{epoch_secs}\n{}", path.display()),
            None => format!("{epoch_secs}\n"),
        };

        fs::write(self.recovery_meta_path(), meta_content)
            .map_err(|err| format!("Errore scrittura metadati di ripristino: {err}"))?;

        Ok(())
    }

    /// Deletes any recovery snapshot and metadata files, ignoring `NotFound`.
    pub fn clear_recovery(&self) {
        remove_ignore_not_found(&self.recovery_pdf_path());
        remove_ignore_not_found(&self.recovery_meta_path());
    }
}

fn remove_ignore_not_found(path: &Path) {
    if let Err(err) = fs::remove_file(path)
        && err.kind() != io::ErrorKind::NotFound
    {
        tracing::warn!(
            path = %path.display(),
            error = %err,
            "Impossibile rimuovere file di ripristino"
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use editpdf_model::Page;
    use kurbo::Rect;

    fn unique_temp_dir(label: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        std::env::temp_dir().join(format!(
            "editpdf_autosave_test_{label}_{}_{nanos}",
            std::process::id()
        ))
    }

    #[test]
    fn autosave_roundtrip_and_clear() {
        let dir = unique_temp_dir("roundtrip");
        let manager = AutoSaveManager::new(dir.clone());

        assert!(manager.find_pending_recovery().is_none());

        let mut doc = Document::new_empty();
        let page_id = doc.next_page_id();
        doc.pages
            .push(Page::new_blank(page_id, Rect::new(0.0, 0.0, 595.0, 842.0)));

        let original = Path::new("esempio_originale.pdf");
        manager
            .save_snapshot(&doc, Some(original))
            .expect("save_snapshot should succeed");

        let info = manager
            .find_pending_recovery()
            .expect("recovery info should be present");
        assert_eq!(info.recovery_pdf_path, manager.recovery_pdf_path());
        assert_eq!(info.original_path.as_deref(), Some(original));
        assert!(info.saved_epoch_secs > 0);

        manager.clear_recovery();
        assert!(manager.find_pending_recovery().is_none());

        // Calling clear_recovery again when files are missing should be a no-op.
        manager.clear_recovery();

        let _ = fs::remove_dir_all(&dir);
    }
}
