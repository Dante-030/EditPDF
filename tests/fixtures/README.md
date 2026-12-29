# EditPDF — Corpus PDF di Test (`tests/fixtures/`)

Questa directory ospita i file PDF di riferimento utilizzati dai test di integrazione e dai test di fedeltà round-trip (`tests/roundtrip_tests.rs`).

> **Regola importante su copyright e privacy:**  
> **NON committare mai PDF protetti da copyright, documenti aziendali riservati o file contenenti dati personali/privati.**  
> Tutti i PDF committati in `tests/fixtures/` devono essere generati appositamente per i test (sintetici) o rilasciati con licenza aperta compatibile (`MIT` / `Apache-2.0` / pubblico dominio).

## Categorie del Corpus (da `ARCHITECTURE.md`)

Per garantire la massima fedeltà della **patch chirurgica sul content stream**, del **layout/table clustering** e del **fallback per singolo glifo**, il corpus copre le seguenti categorie eterogenee:

1. **Word (`word_*.pdf`)** — Documenti esportati da Microsoft Word (paragrafi multi-colonna, stili misti, intestazioni/piè di pagina).
2. **LibreOffice (`libreoffice_*.pdf`)** — Documenti generati da LibreOffice Writer/Calc.
3. **LaTeX (`latex_*.pdf`)** — PDF prodotti con `pdflatex` / `lualatex` (font Type1/OpenType matematici, posizionamento tipografico fine, kerning).
4. **Chrome / Web (`chrome_*.pdf`)** — Pagine stampate su PDF da Chromium/Chrome.
5. **Illustrator / Figma (`vector_design_*.pdf`)** — Layout grafici ricchi di gruppi, clip path, trasparenze e trasformazioni annidate.
6. **Tabelle complesse (`tables_*.pdf`)** — Griglie con bordi vettoriali, sfondi cella, `rowspan`/`colspan` e testo multi-riga per la validazione del `TableNode`.
7. **Curve di Bézier (`bezier_*.pdf`)** — Tracciati vettoriali cubici, subpath chiusi/aperti, stili di stroke/fill e gradienti.
8. **Immagini CMYK / JPEG2000 (`images_*.pdf`)** — `ImageNode` con spazi colore CMYK/ICCBased, filtri `DCTDecode` (JPEG), `JPXDecode` (JPEG2000) e maschere soft.
9. **Font subsetted (`subset_fonts_*.pdf`)** — PDF con font incorporati come subset parziali e `ToUnicode` CMap per testare lo split e il fallback per singolo glifo.
10. **Link, Segnalibri e AcroForms (`interactive_*.pdf`)** — Documenti con `/Annots` (link ipertestuali, commenti), `/Outlines` (segnalibri) e campi modulo `/AcroForm` che devono restare intatti al salvataggio.
11. **PDF protetti da password (`encrypted_*.pdf`)** — PDF criptati con password di apertura/permessi di test documentata (es. `test1234`) per verificare la decrittazione all'importazione.
