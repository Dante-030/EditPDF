# EditPDF

Editor PDF desktop **100% Pure Rust** e **100% offline**, con zero dipendenze C/C++ (nessun PDFium, MuPDF o TeX Live).  
Target primario **Windows** con architettura **cross-platform** (Windows/Linux/macOS), basata su **Direct Scene Graph + Patch chirurgica sul Content Stream**.

Per l'architettura completa e le scelte di design consultare [ARCHITECTURE.md](./ARCHITECTURE.md).

---

## Funzionalità v1 implementate

- **Viewer e rendering asincrono (`hayro`)**: apertura PDF con worker thread dedicato, cache LRU delle tile e miniature laterali.
- **Scene Graph + Inspector**: estrazione di blocchi di testo, immagini, tabelle e path vettoriali con `StreamOrigin`, overlay bounding box e controllo dello z-order.
- **Patch chirurgica sul content stream**: le pagine non modificate vengono copiate byte-for-byte; le pagine modificate aggiornano solo gli operatori interessati.
- **Compositor live a 2 livelli (`tiny-skia`)**: sfondo statico rasterizzato da `hayro` + overlay vettoriale/testuale live reattivo durante editing e drag-and-drop.
- **Testo, shaping e fallback per-glifo (`parley` + `fontique` + `subsetter`)**: editing in-place, selezione/risoluzione font di sistema e subsetting compatto dei glifi aggiunti.
- **Layout clustering**: ricostruzione di paragrafi con reflow automatico.
- **Tabelle dinamiche e Table Detector**: rilevamento automatico delle griglie, editing celle, ridimensionamento righe/colonne tramite divisori trascinabili, inserimento/rimozione righe e colonne, stili e bordi.
- **Editing vettoriale Bézier completo**: modalità di modifica ancore e maniglie (`handle_in` / `handle_out`), inserimento/rimozione punti, toggle smooth e styling fill/stroke.
- **Round-trip `PieceInfo`**: salvataggio e ricaricamento opzionale dei metadati strutturali di EditPDF.
- **Cerca e sostituisci (`Ctrl+F` / `Ctrl+H`)**: ricerca case-sensitive/insensitive nel documento con sostituzione singola o globale.
- **Auto-save e ripristino sessione (Crash Recovery)**: snapshot automatico periodico in directory temporanea con modale di ripristino all'avvio successivo.
- **Avviso firme digitali**: rilevamento di firme crittografiche e conferma esplicita prima dell'invalidazione in salvataggio.
- **Apertura PDF criptati**: supporto alla richiesta e verifica della password.

---

## Comandi di build, test e pacchettizzazione

### Test del workspace
```powershell
cargo test --workspace
```

### Esecuzione in release
```powershell
cargo run --release -p editpdf-app
```

### Pacchettizzazione Windows (`.zip`)
```powershell
.\scripts\package-windows.ps1
```
Lo script compila `editpdf-app` in modalità release, include `README.md` e `ARCHITECTURE.md` e genera l'archivio `dist/EditPDF-v0.1.2-windows-x86_64.zip`.

---

## Mappa dei crate del workspace

| Crate | Ruolo |
| :--- | :--- |
| `crates/editpdf-model` | Scene Graph, `StreamOrigin`, `TableNode`, path Bézier e stack Undo/Redo (`EditCommand`) |
| `crates/editpdf-import` | Parser PDF (`hayro-syntax`, `lopdf`), estrazione Scene Graph, Layout & Table Detector, lettura `PieceInfo` |
| `crates/editpdf-text` | Layout e shaping (`parley` + `fontique`), ricerca/sostituzione e fallback per singolo glifo |
| `crates/editpdf-render` | Compositor ibrido a 2 livelli (`hayro` + `tiny-skia`), worker asincrono e cache tile |
| `crates/editpdf-export` | Patch chirurgica content stream, `pdf-writer`, `subsetter`, scrittura atomica e `PieceInfo` writer |
| `crates/editpdf-app` | GUI desktop WYSIWYG (`eframe` / `egui`) e gestione auto-save / crash recovery |

Tutti i crate adottano `edition = "2024"`, `unsafe_code = "forbid"` e `clippy::all = "warn"`.
