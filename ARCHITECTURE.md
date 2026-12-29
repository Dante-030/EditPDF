# EditPDF — Piano e Architettura Completa (100% Pure Rust, Offline)

## 1. Visione e Principi Architetturali

**Obiettivo:** costruire un editor PDF desktop **100% offline**, scritto in **100% Pure Rust** (zero dipendenze C/C++ come PDFium, MuPDF o TeX Live), con target primario **Windows** e codebase **cross-platform** (Windows/Linux/macOS), capace di modificare **qualsiasi elemento** di PDF contenenti testo, immagini, tabelle e grafica vettoriale (incluse curve di Bézier), con una **GUI visuale stile Word (WYSIWYG)** e la **massima fedeltà possibile** rispetto al documento originale.

### Perché NON usare `PDF → .tex → PDF`
Il PDF è un formato di *presentazione* (coordinate assolute di glifi, immagini e path vettoriali), non un formato semantico. Convertire un PDF arbitrario in LaTeX e ricompilarlo distrugge inevitabilmente font, margini, posizionamento, colonne e grafiche.

### L'approccio scelto: **Direct Scene Graph + Patch Chirurgica sul Content Stream**
Al posto di un formato testuale intermedio, il formato intermedio è un **Scene Graph in memoria** estratto direttamente dagli stream del PDF, in cui ogni oggetto conserva la propria **provenienza (`StreamOrigin`)** nello stream PDF originale:

1. **Fedeltà 100% sulle pagine intatte:** le pagine `Pristine` vengono copiate byte-for-byte dal PDF originale al salvataggio.
2. **Patch chirurgica sulle pagine modificate:** sulle pagine `Dirty` vengono rimossi o sostituiti *solo* gli operatori degli oggetti effettivamente modificati o eliminati, appendendo le modifiche nel content stream e lasciando intatto tutto il resto della pagina (sfumature, trasparenze, pattern, XObject complessi, annotazioni).
3. **Esperienza stile Word & Vector Editor:** il layout clustering ricostruisce paragrafi con reflow automatico e tabelle dinamiche modificabili (righe/colonne), mentre i path vettoriali espongono ancore e maniglie Bézier editabili direttamente sul canvas.
4. **Core disaccoppiato dalla GUI:** tutta la logica PDF, layout, testo e rendering vive in librerie Rust indipendenti, completamente testabili senza interfaccia grafica.

---

## 2. Stack Tecnologico Fissato (100% Pure Rust)

| Livello | Crate Rust | Ruolo | Perché questa scelta |
| :--- | :--- | :--- | :--- |
| **Parsing PDF low-level** | `hayro-syntax`, `lopdf` | Lettura sintassi/operatori PDF (`hayro-syntax`) e manipolazione grafo oggetti/XRef/dizionari (`lopdf`) | Pure Rust, permettono mappatura precisa degli operatori e patch strutturale |
| **Interpretazione PDF** | `hayro-interpret` | Interpreta i content stream in comandi grafici astratti tramite il trait `Device` | Consente di costruire il Scene Graph agganciando un `Device` custom con tracking degli operatori |
| **Rendering PDF** | `hayro` | Rasterizzazione CPU fedele delle pagine PDF (inclusi JPEG2000, JBIG2, CCITT) | Motore Pure Rust completo, zero bindings C/C++ |
| **Scrittura PDF** | `pdf-writer` | Generazione spec-compliant (ISO 32000) di frammenti di content stream, risorse, font subsetted e `ToUnicode` CMap | Ecosistema Typst: zero-allocation, veloce, conforme allo standard |
| **Testo, Shaping & Layout** | `parley` + `fontique` | Layout tipografico di precisione, giustificazione, cursore/selezione, fallback per singolo glifo e risoluzione font di sistema | Stessa famiglia di `kurbo` (usato da `hayro`), controllo granulare per export PDF |
| **Font Subsetting** | `subsetter` | Estrae dai font TTF/OTF di sistema solo i glifi realmente aggiunti | Mantiene i PDF salvati compatti quando si usa il fallback per-glifo |
| **Geometria & 2D** | `kurbo`, `tiny-skia` | Curve di Bézier, ancore/maniglie, hit-testing, rasterizzazione live del layer attivo | Standard dell'ecosistema grafico Rust |
| **GUI Desktop** | `eframe` / `egui` | Interfaccia nativa stile Word (tema custom) con canvas interattivo a 60 FPS | Ideale per canvas complessi (maniglie Bézier, divisori tabella, zoom/pan, overlay live) |
| **Concorrenza & I/O** | `rayon`, `crossbeam-channel`, `rfd` | Rendering/parsing su worker thread dedicati, file dialog nativi OS | Mantiene la GUI reattiva a 60 FPS anche su PDF pesanti |

---

## 3. Architettura ad Alto Livello e Flusso Dati

```mermaid
flowchart TD
    A["File PDF Originale (.pdf)<br/>(+ password se criptato)"] --> B["editpdf-import<br/>(hayro-syntax + lopdf)"]
    B --> C["Lettura PieceInfo/XMP<br/>(se salvato da EditPDF)"]
    B --> D["SceneGraphBuilderDevice<br/>(impl hayro_interpret::Device + StreamOrigin)"]
    D --> E["Layout & Table Clustering<br/>(Glifi → Paragrafi / Griglie → TableNode)"]
    C --> F["editpdf-model<br/>(Scene Graph + Undo/Redo Stack)"]
    E --> F

    F --> G["editpdf-render (Compositor 2 Livelli)"]
    B --> G
    G -- "Layer 1: Sfondo hayro (nodi non attivi)<br/>Layer 2: Nodi attivi live 60 FPS" --> H["editpdf-app<br/>(GUI WYSIWYG egui/eframe)"]
    H -- "EditCommand (testo, tabelle, immagini, Bézier, pagine)" --> F

    F <--> I["editpdf-text<br/>(parley + fontique, fallback per-glifo)"]

    F -- "Salva .pdf (+ PieceInfo opzionale)" --> J["editpdf-export"]
    J --> K{"Pagina modificata?"}
    K -- "No (Pristine)" --> L["Copia byte-for-byte<br/>(lopdf)"]
    K -- "Sì (Dirty)" --> M["Patch chirurgica content stream<br/>+ subsetter + pdf-writer"]
    L --> N["Nuovo File PDF (.pdf)<br/>(scrittura atomica)"]
    M --> N
```

---

## 4. Struttura del Cargo Workspace

```text
c:\EditPDF\
├── Cargo.toml                  # Workspace manifest
├── ARCHITECTURE.md             # Questo documento
├── assets/                     # Icone UI, font fallback open-source (es. Liberation/Inter)
├── tests/
│   ├── fixtures/               # Corpus PDF di test (testo, tabelle, immagini, vettoriali, criptati)
│   └── roundtrip_tests.rs      # Test di fedeltà pre/post salvataggio (SSIM / pixel diff)
└── crates/
    ├── editpdf-model/          # Scene Graph, StreamOrigin, TableNode, Bézier Path, Undo/Redo
    ├── editpdf-import/         # Parser PDF, Device custom su hayro-interpret, Layout & Table Detector, PieceInfo reader
    ├── editpdf-text/           # parley + fontique, editing in-place, copertura glifi embedded, fallback per-glifo
    ├── editpdf-render/         # Compositor ibrido a 2 livelli (hayro background + tiny-skia live layer + LRU tile cache)
    ├── editpdf-export/         # Patch chirurgica content stream, lopdf, pdf-writer, subsetter, ToUnicode CMap, PieceInfo writer
    └── editpdf-app/            # Binario GUI desktop (eframe/egui) + auto-save di emergenza
```

---

## 5. Modello Dati Core (`editpdf-model`)

Ogni nodo estratto dal PDF porta con sé la propria **`StreamOrigin`**, fondamentale per la patch chirurgica in fase di esportazione e per l'esclusione selettiva durante il rendering ibrido.

```rust
pub struct Document {
    pub source_bytes: Arc<Vec<u8>>, // PDF originale immutabile in memoria
    pub metadata: DocumentMetadata,
    pub security: SecurityState,    // Encryption/password info + rilevamento firme digitali
    pub pages: Vec<Page>,
    pub resources: ResourceStore,   // Font incorporati/sistema, immagini originali deduplicate
    pub history: UndoRedoStack,     // Stack di EditCommand reversibili
}

pub struct Page {
    pub id: PageId,
    pub source_page_index: Option<usize>, // None se pagina nuova creata da zero
    pub media_box: Rect,
    pub crop_box: Option<Rect>,
    pub rotation: Rotation,
    pub state: PageState,                 // Pristine | Loaded | Dirty
    pub nodes: Vec<SceneNode>,            // Ordinati per z-index (ordine di disegno)
    pub removed_origins: Vec<StreamOrigin>, // Operatori da sopprimere al salvataggio
}

pub struct StreamOrigin {
    pub content_stream_index: usize,
    pub op_range: Range<usize>,       // Indici degli operatori nel content stream originale
    pub xobject_path: Vec<ObjectId>,  // Vuoto se nello stream principale, altrimenti percorso Form XObject
}

pub enum SceneNode {
    TextBlock(TextBlockNode),
    Table(TableNode),
    Image(ImageNode),
    VectorPath(VectorPathNode),
    Group(GroupNode), // Clip path, opacità, blend mode e trasformazioni annidate
}
```

### Dettaglio dei nodi di prima classe (v1)
- **`TextBlockNode`**: `id`, `origin: Option<StreamOrigin>`, `dirty: bool`, `bounds: Rect`, `transform: Affine`, `paragraphs: Vec<Paragraph>` (con `TextRun`, font, size, colore, tracking, interlinea, allineamento) e `reflow_mode: ReflowMode` (`AutoWrap` | `FixedPosition`).
- **`TableNode`**: `id`, `origins: Vec<StreamOrigin>` (sia gli stream di testo delle celle sia le linee/rettangoli dei bordi e sfondi), `bounds: Rect`, `col_widths: Vec<f64>`, `row_heights: Vec<f64>`, `cells: Vec<Vec<TableCell>>` (ciascuna con `TextBlockNode`, bordi, riempimento, padding, `rowspan`/`colspan`). Ridimensionare una colonna o aggiungere una riga aggiorna atomicamente geometria, bordi vettoriali e reflow interno delle celle.
- **`VectorPathNode`**: `id`, `origin: Option<StreamOrigin>`, `dirty: bool`, `subpaths: Vec<EditableSubpath>` (sequenza di `AnchorPoint { pos: Point, handle_in: Option<Point>, handle_out: Option<Point>, smooth: bool }`, `closed: bool`), `fill: Option<Paint>`, `stroke: Option<StrokeStyle>`, `transform: Affine`, `clip_path: Option<BezPath>`. Supporta spostamento/inserimento/eliminazione di singoli nodi e maniglie Bézier.
- **`ImageNode`**: `id`, `origin: Option<StreamOrigin>`, `dirty: bool`, `image_ref: ImageResourceId`, `transform: Affine`, `clip_path: Option<BezPath>`, `opacity: f32`. I byte compressi originali (JPEG/PNG/Flate) sono preservati nel `ResourceStore` senza ricompressione lossy.

### Undo / Redo (Command Pattern)
Ogni azione genera un `EditCommand` atomico e reversibile (`MoveNode`, `ResizeNode`, `EditText`, `EditBezierPoint`, `InsertBezierPoint`, `ResizeTableColumn`, `InsertTableRow`, `ReplaceImage`, `DeleteNode`, `ReorderPages`, `StyleChange`, ecc.) applicato tramite `apply(&mut Document)` / `revert(&mut Document)`.

---

## 6. Risoluzione delle Sfide Tecniche Critiche

### 6.1 Patch Chirurgica sul Content Stream (`editpdf-export`)
Per preservare al 100% elementi PDF complessi (sfumature, trasparenze, pattern, layer non toccati):
- **Pagine `Pristine`:** copiate integralmente tramite `lopdf`.
- **Pagine `Dirty`:**
  1. Si parserizza il content stream della pagina in una sequenza indicizzata di operatori mantenendo traccia dello stack dello stato grafico (`q`/`Q`, `cm`, colori, clip).
  2. Per ogni `StreamOrigin` appartenente a un nodo eliminato o modificato (`dirty == true`), gli operatori corrispondenti vengono rimossi preservando il bilancio di `q`/`Q` e lo stato grafico per gli operatori successivi.
  3. I nuovi/modificati `SceneNode` vengono serializzati con `pdf-writer` (ognuno isolato in un proprio blocco `q ... Q` con trasformazioni, font e risorse esplicite) e inseriti nella posizione z-order corretta (o in coda allo stream).
  4. Le pagine create da zero vengono invece generate interamente con `pdf-writer`.
- **Scrittura atomica:** scrittura su file temporaneo + verifica integrità + rename atomico.

### 6.2 Compositing Ibrido a 2 Livelli (`editpdf-render`)
Per garantire **60 FPS** durante digitazione, drag di immagini, spostamento nodi Bézier e resize di tabelle senza perdere fedeltà:
1. **Layer 1 (Sfondo Cached — `hayro`):** renderizza la pagina PDF originale *escludendo* i soli nodi attualmente `dirty` o in fase di modifica (tramite il content stream patchato in memoria su worker thread).
2. **Layer 2 (Active Layer — `tiny-skia` + `egui` Painter):** disegna in tempo reale i nodi attivi/modificati (testo impaginato con `parley`, curve Bézier e maniglie, griglia/celle tabella, immagini trascinate) esattamente sopra lo sfondo.
3. **Ri-sincronizzazione:** al termine dell'azione (o in idle dopo pochi ms), lo stream patchato viene ri-renderizzato in background da `hayro` così l'anteprima coincide al pixel con il PDF finale.

### 6.3 Font Subsetting e Fallback per Singolo Glifo (`editpdf-text` + `editpdf-export`)
Per preservare al massimo il font originale del PDF anche quando è incorporato come subset incompleto:
1. **Analisi copertura glifi:** per ogni font incorporato nel PDF si costruisce la mappa dei caratteri disponibili (dal `ToUnicode` CMap / encoding + tabella glifi).
2. **Split per-glifo trasparente:** se l'utente digita caratteri assenti dal subset originale, `editpdf-text` mantiene il font incorporato `/F_orig` su tutti i caratteri esistenti e applica il fallback **solo sui singoli glifi mancanti**, scegliendo tramite `fontique` il font di sistema (o incorporato in `assets/`) con metriche più vicine (x-height, peso, larghezza) per minimizzare la disuniformità visiva.
3. **Export pulito:** `subsetter` crea un subset compatto del font di fallback contenente solo i glifi aggiunti, e `pdf-writer` scrive la relativa `ToUnicode` CMap così selezione, ricerca e copia-incolla nel PDF salvato funzionano perfettamente.
4. *(Se l'utente cambia esplicitamente il font dalla toolbar, l'intera selezione passa al nuovo font scelto.)*

### 6.4 Layout & Table Clustering (`editpdf-import`)
1. **Estrazione:** `SceneGraphBuilderDevice` intercetta glifi, immagini e path vettoriali registrando coordinate, stili e `StreamOrigin`.
2. **Table Detector:** identifica gruppi di linee/rettangoli ortogonali allineati (o griglie di testo regolarmente allineate in righe/colonne) e li promuove a `TableNode` associando ogni cella ai propri `TextBlockNode` e bordi.
3. **Text Clustering:** raggruppa i glifi residui in `Parole → Righe → TextBlockNode` in base a baseline, spaziatura, interlinea e colonne.

### 6.5 Elementi Strutturali Speciali, Persistenza e Punto di Estensione OCR
- **Elementi speciali PDF:** link ipertestuali (`/Annots`), segnalibri (`/Outlines`), annotazioni/commenti e campi modulo (`/AcroForm`) non toccati vengono preservati intatti da `lopdf`.
- **Firme digitali:** rilevate all'apertura (`SecurityState::has_digital_signatures`); prima del salvataggio l'app mostra un avviso chiaro indicando che salvare le modifiche invaliderà la firma digitale (con opzione *"Salva con nome"*).
- **PDF criptati:** supporto all'apertura tramite prompt password per PDF protetti.
- **Metadati `PieceInfo` / XMP (opzionali):** al salvataggio su `.pdf` standard, EditPDF può includere metadati leggeri standard PDF (`PieceInfo` privato dell'applicazione) contenenti la struttura di `TableNode` e `TextBlockNode`. Alla riapertura, se il contenuto della pagina corrisponde, tabelle e paragrafi si riaprono esattamente come lasciati, mantenendo comunque il `.pdf` 100% compatibile con qualsiasi lettore standard.
- **Auto-save di emergenza:** snapshot periodici del delta di sessione in directory temporanea locale per il recupero in caso di crash.
- **PDF scansionati & estensione OCR (post-v1):** nella v1 le pagine scansionate si aprono come `ImageNode` (su cui si può comunque sovrapporre testo, forme, oscuramenti e immagini). `editpdf-import` esporrà un trait `OcrProvider` pronto per integrare in futuro un motore OCR 100% Pure Rust offline (es. `ocrs`).

---

## 7. Design della GUI (`editpdf-app`, `egui` / `eframe` Stile Word)

```text
┌────────────────────────────────────────────────────────────────────────────┐
│ [File] [Home] [Inserisci] [Tabella] [Vettori] [Visualizza]   [Undo] [Redo] │
│ [Font ▼][12 ▼] [B][I][U] [Colore] [Allin.] | [+Testo][+Img][+Tab][+Bézier] │
├──────────────┬──────────────────────────────────────────┬──────────────────┤
│  Miniature   │                                          │    Ispettore     │
│  ┌────────┐  │          ┌────────────────────┐          │  Proprietà       │
│  │ Pag. 1 │  │          │  [TextBlock]       │          │  ──────────────  │
│  └────────┘  │          │  Modificabile con  │          │  Posizione X / Y │
│  ┌────────┐  │          │  cursore e reflow  │          │  Larghezza / H   │
│  │ Pag. 2 │  │          ├──────────┬─────────┤          │  Font / Fallback │
│  └────────┘  │          │ Cella A1 │ Cella B1│◄─drag    │  Bordi Tabella   │
│  [+ Pagina]  │          ├──────────┼─────────┤          │  Nodi Bézier     │
│              │          │   o──●──o (Bézier) │          │  Opacità / Z-Ord │
├──────────────┴──────────┴────────────────────┴──────────┴──────────────────┤
│ Pagina 1 di 12 | Oggetto: Table #1 | 100% Pure Rust Offline | Zoom 125%    │
└────────────────────────────────────────────────────────────────────────────┘
```

### Interazioni chiave sul Canvas
- **Modalità Selezione:** click singolo seleziona blocchi, immagini, tabelle o vettori con maniglie di ridimensionamento/rotazione e guide magnetiche (*snap*).
- **Modalità Testo (In-Place):** doppio click su `TextBlock` o cella di `TableNode` attiva cursore, selezione, copia/incolla, scorciatoie (`Ctrl+B/I/U/Z/Y`) e reflow live via `parley`.
- **Modalità Tabella:** trascinamento diretto dei divisori di riga/colonna sul canvas, pulsanti rapidi `+/-` per inserire/rimuovere righe e colonne, toolbar contestuale per bordi, padding e sfondi.
- **Modalità Bézier:** doppio click su `VectorPathNode` entra in modalità editing nodi (selezione ancore, trascinamento maniglie `handle_in`/`handle_out`, click su segmento per inserire un nodo, `Canc` per rimuoverlo, toggle nodo angolo/morbido).
- **Gestione Pagine:** drag-and-drop delle miniature per riordinare; menu contestuale per ruotare, duplicare, eliminare o inserire pagine vuote / da un altro PDF.

---

## 8. Piano di Sviluppo Incrementale (Roadmap v1)

### Milestone 0 — Bootstrap & Infrastruttura
- Inizializzazione Cargo Workspace con le 6 crate (`model`, `import`, `text`, `render`, `export`, `app`).
- Setup `tracing`, `thiserror`, CI/test harness e corpus iniziale `tests/fixtures/`.

### Milestone 1 — MVP Viewer, Scene Graph & Provenienza (`StreamOrigin`)
- Apertura PDF locali (incluso prompt password per PDF criptati e rilevamento firme digitali).
- Rendering asincrono tramite `hayro` con zoom, pan, tile cache LRU e pannello miniature.
- Implementazione di `SceneGraphBuilderDevice` su `hayro-interpret` con tracciamento `StreamOrigin`.
- Modalità "Inspector" nella GUI per visualizzare bounding box, nodi estratti e gerarchia z-order.

### Milestone 2 — Struttura Pagine, Immagini & Patch Chirurgica
- Gestione pagine: riordino, rotazione, eliminazione, inserimento pagina vuota e merge da altro PDF.
- Modifica oggetti: spostamento, resize, ritaglio, eliminazione e sostituzione `ImageNode`; aggiunta nuovi blocchi/forme.
- Implementazione di `editpdf-export`: copia byte-for-byte pagine `Pristine`, **patch chirurgica sul content stream** per pagine `Dirty` preservando annotazioni/link/segnalibri/AcroForms, scrittura atomica e avviso firma digitale.
- Compositing ibrido a 2 livelli (`editpdf-render`) + `Undo/Redo` completo.

### Milestone 3 — Editing Testo In-Place (`parley`) & Font Fallback Per-Glifo
- Layout Clustering (glifi → parole → righe → `TextBlockNode`).
- Editing in-place sul canvas con `parley` + `fontique` (cursore, selezione, copia/incolla, reflow, stili).
- Pipeline completa **copertura glifi embedded → fallback per singolo glifo → `subsetter` → `ToUnicode` CMap**.
- Ricerca e sostituzione testo (`Ctrl+F` / `Ctrl+H`).

### Milestone 4 — Tabelle Dinamiche & Editing Bézier Completo (v1 Feature Complete)
- **Tabelle dinamiche:** Table Detector in `editpdf-import`, `TableNode` modificabile sul canvas (drag righe/colonne, aggiungi/elimina righe e colonne, modifica celle in-place, bordi e sfondi).
- **Editing Bézier completo:** conversione path in `EditableSubpath`, editing interattivo di ancore e maniglie di controllo, inserimento/eliminazione vertici, modifica fill/stroke/opacità/z-order.
- Lettura/scrittura metadati opzionali `PieceInfo`/XMP per riaprire tabelle e paragrafi con la stessa struttura.

### Milestone 5 — Stabilità, Performance & Distribuzione v1
- Ottimizzazione rendering a tile multi-thread su PDF grandi (>200 pagine) e profiling memoria.
- Auto-save di emergenza locale + crash recovery all'avvio.
- Suite completa di **test di regressione visiva** (round-trip SSIM / pixel diff).
- Packaging binario nativo Windows (`.exe`/installer) e build cross-platform Linux/macOS.

### Post-v1 (Estensioni predisposte)
- Integrazione OCR 100% offline Pure Rust (`ocrs`) tramite trait `OcrProvider` per PDF scansionati.
- Editing interattivo diretto di moduli AcroForms e annotazioni/commenti.

---

## 9. Strategia di Testing e Garanzia di Fedeltà

1. **Test Unitari per Crate:** tracciamento `StreamOrigin`, bilanciamento `q`/`Q` nella patch chirurgica, layout & table clustering, geometria Bézier, undo/redo, fallback per-glifo e subsetting.
2. **Test di Round-Trip (Fedeltà):**
   - *Apri → Salva senza modifiche:* pagine `Pristine` identiche al byte, link/segnalibri/AcroForms intatti.
   - *Apri → Modifica 1 elemento (testo, cella tabella o nodo Bézier) → Salva → Ri-renderizza con `hayro`:* verifica pixel-by-pixel (SSIM / diff) che le aree non modificate della pagina restino identiche.
   - *Riapertura con `PieceInfo`:* verifica che tabelle e paragrafi modificati si riaprano con struttura preservata.
3. **Corpus di Test Eterogeneo:** PDF generati da Word, LibreOffice, LaTeX, Chrome, Illustrator/Figma, PDF con tabelle complesse, curve Bézier, immagini CMYK/JPEG2000, font subsetted, link/segnalibri e PDF protetti da password.
