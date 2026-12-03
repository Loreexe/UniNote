# Stato Porting — Windows e Android

Aggiornato: 2026-12-03. Fonte di verità del piano: [PLAN.md](PLAN.md). Versione corrente: **0.6.2**.

Legenda stato: `Da avviare` · `In corso` · `In review` · `Bloccato` · `Fatto`.

## Riepilogo ondate

| Ondata | Obiettivo | Stato | Note |
|---|---|---|---|
| W0 | Fondamenta (display list, trait, CI matrice) | In corso | PLAT-01 completato |
| W1 | Windows MVP (build, path, shell, input, packaging) | Da avviare | dipende da W0 |
| W2 | Windows parità (PDF, testo, prestazioni) | Da avviare | dipende da W1 |
| A3 | Android fondamenta (FFI, NDK, storage, input, PDF/testo) | Da avviare | dipende da W0 |
| A4 | Android skeleton (Compose, canvas, SAF) | Da avviare | dipende da A3 |
| H | Hardening e chiusura | Da avviare | dipende da W2 + A4 |

## Task

| ID | Ondata | Owner | Stato | Branch | PR | Note |
|---|---|---|---|---|---|---|
| PLAT-01 | W0 | PLAT | Fatto | main | — | crate `uninote-scene`, 12 test, ADR-045 |
| PLAT-02 | W0 | PLAT | In corso | main | — | `PathsProvider` + `StaticPaths` (trait pronto, wiring app in CI) |
| PLAT-03 | W0 | PLAT | In corso | main | — | `TextMeasurer` + `TextMeasurement` (impl Pango in W1) |
| PLAT-04 | W0 | PLAT | In corso | main | — | `PdfEngine` + `PdfError` + `RasterImage` (impl Poppler in W1) |
| PLAT-05 | W0 | PLAT | Fatto | main | — | selezione pura spostata in `uninote-scene`, re-export app, 14 test |
| QA-01 | W0 | QA | In corso | main | — | job CI Windows core (x64 test + ARM64 check), Android da aggiungere |
| DOCS-01 | W0 | DOCS | Da avviare | — | — | ADR |
| WIN-01 | W1 | WIN-BUILD | Da avviare | — | — | toolchain |
| WIN-02 | W1 | WIN-BUILD | Da avviare | — | — | spike Poppler |
| WIN-03 | W1 | WIN-RUNTIME | Da avviare | — | — | path Windows |
| WIN-04 | W1 | WIN-RUNTIME | Da avviare | — | — | shell |
| WIN-05 | W1 | INPUT | Da avviare | — | — | profili input |
| WIN-06 | W1 | WIN-BUILD | Da avviare | — | — | installer |
| INPUT-01 | W1 | INPUT | Da avviare | — | — | astrazione input |
| AND-01..06 | A3 | AND-FFI/PDF-TEXT | Da avviare | — | — | fondamenta Android |
| AND-10..13 | A4 | AND-SHELL | Da avviare | — | — | skeleton Android |

## Decisioni chiuse (ADR-044, 2026-12-03)

Windows prima, poi Android · MSVC + gvsbuild · Win10/11 x64+ARM64 · NSIS + ZIP · nessuna firma · tema di sistema · updater dormiente · PDF Windows da spike · Android: APK GitHub + AAB, minSdk 29, M3 + token DMS, editor minimo, front-buffered, UniFFI, Compose/StaticLayout + LaTeX raster, app-private + SAF, `io.github.loreexe.uninote`, digitizer auto-rilevato · merge autonomo salvo cambi strutturali · parallelismo adattivo · italiano + i18n · zero telemetria.

## Aperti

- **PDF Windows**: Poppler-glib vs Pdfium (WIN-02, ADR dedicato).
- **PDF Android**: PdfRenderer vs Pdfium (AND-06, ADR dedicato).
- **Hardware Android**: nessun tablet con penna disponibile → collaudo stilo Android rinviato; la fase resta predisposizione.
- **Firma Windows**: nessun certificato; passo opzionale non attivo.

