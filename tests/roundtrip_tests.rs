//! Integration test harness for EditPDF surgical round-trip fidelity.
//!
//! Note: Because `tests/roundtrip_tests.rs` sits at the workspace root (which is a virtual
//! Cargo workspace without a root `[package]`), these tests serve as the workspace-level
//! round-trip specification and can also be wired as integration tests once the Milestone 2
//! surgical exporter (`editpdf-export`) and raster comparison harness (`editpdf-render`) land.

#[test]
#[ignore = "Milestone 2: requires surgical exporter"]
fn pristine_roundtrip_preserves_bytes() {
    // Apri -> Salva senza modifiche:
    // Verifica che le pagine `PageState::Pristine` siano copiate byte-for-byte
    // e che link (/Annots), segnalibri (/Outlines) e moduli (/AcroForm) restino intatti.
}

#[test]
#[ignore = "Milestone 2: requires surgical exporter"]
fn dirty_page_patch_preserves_untouched_pixels() {
    // Apri -> Modifica 1 elemento (TextBlock, TableNode o VectorPathNode) -> Salva -> Ri-renderizza con hayro:
    // Verifica tramite confronto SSIM / pixel-diff che tutte le regioni della pagina
    // esterne al bounding box dell'elemento modificato restino identiche al pixel.
}

#[test]
#[ignore = "Milestone 2: requires surgical exporter"]
fn piece_info_roundtrip_preserves_structure() {
    // Salva con metadati opzionali PieceInfo/XMP -> Riapri in EditPDF:
    // Verifica che TableNode e TextBlockNode vengano ricostruiti con la stessa
    // struttura logica mantenendo la piena compatibilità con lettori PDF standard.
}
