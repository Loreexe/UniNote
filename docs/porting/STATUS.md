# Stato Porting — Windows e Android

Aggiornato: 2026-12-03. Fonte di verità del piano: [PLAN.md](PLAN.md). Versione corrente: **0.7.0**.

Legenda stato: `Da avviare` · `In corso` · `In review` · `Bloccato` · `Fatto`.

## Riepilogo ondate

| Ondata | Obiettivo | Stato | Note |
|---|---|---|---|
| W0 | Fondamenta (display list, trait, CI matrice) | Fatto | parte condivisa; wiring impl desktop in W1 |
| W1 | Windows MVP (build, path, shell, input, packaging) | Da avviare | dipende da W0; include WIR-01 |
| W2 | Windows parità (PDF, testo, prestazioni) | Da avviare | dipende da W1 |
| A3 | Android fondamenta (FFI, NDK, storage, input, PDF/testo) | Da avviare | dipende da W0 |
| A4 | Android skeleton (Compose, canvas, SAF) | Da avviare | dipende da A3 |
| H | Hardening e chiusura | Da avviare | dipende da W2 + A4 |

## Task

| ID | Ondata | Owner | Stato | Branch | PR | Note |
|---|---|---|---|---|---|---|
| PLAT-01 | W0 | PLAT | Fatto | main | — | crate `uninote-scene`, 12 test, ADR-045 |
| PLAT-02 | W0 | PLAT | Fatto | main | — | `PathsProvider` + `StaticPaths`; wiring in WIR-01 |
| PLAT-03 | W0 | PLAT | Fatto | main | — | `TextMeasurer` + `TextMeasurement`; impl Pango in WIR-01 |
| PLAT-04 | W0 | PLAT | Fatto | main | — | `PdfEngine` + `PdfError` + `RasterImage`; impl Poppler in WIR-01 |
| PLAT-05 | W0 | PLAT | Fatto | main | — | selezione pura spostata in `uninote-scene`, 14 test |
| QA-01 | W0 | QA | Fatto | main | — | CI Windows x64 test + ARM64 check; job Android in A3 |
| DOCS-01 | W0 | DOCS | Fatto | main | — | ADR-044..047 |
| WIR-01 | W1 | PLAT/WIN-RUNTIME | Fatto | main | — | `GlibPaths` + wiring directory; adapter Pango/Poppler con 5 test; migrazione call-site testo/PDF in W2 |
| WIN-01 | W1 | WIN-BUILD | Fatto | main | — | build x64 CI verde (gvsbuild + Pdfium), smoke `--version`; packaging in WIN-06 |
| WIN-01a | W1 | WIN-BUILD | Bloccato | — | — | ARM64: gvsbuild non supporta ARM64, serve toolchain dedicata |
| WIN-02 | W1 | WIN-BUILD | Fatto | main | — | decisione: Pdfium su Windows, Poppler su Linux (ADR-048) |
| WIN-03 | W1 | WIN-RUNTIME | Da avviare | — | — | path Windows |
| WIN-04 | W1 | WIN-RUNTIME | Da avviare | — | — | shell |
| WIN-05 | W1 | INPUT | Da avviare | — | — | profili input |
| WIN-06 | W1 | WIN-BUILD | Fatto | main | — | installer NSIS `UniNote-Setup-0.7.0-x64.exe` come artifact CI; collaudo GUI su hardware utente pendente |
| INPUT-01 | W1 | INPUT | Da avviare | — | — | astrazione input |
| AND-01..06 | A3 | AND-FFI/PDF-TEXT | Da avviare | — | — | fondamenta Android |
| AND-10..13 | A4 | AND-SHELL | Da avviare | — | — | skeleton Android |

## Decisioni chiuse (ADR-044, 2026-12-03)

Windows prima, poi Android · MSVC + gvsbuild · Win10/11 x64+ARM64 · NSIS + ZIP · nessuna firma · tema di sistema · updater dormiente · PDF Windows da spike · Android: APK GitHub + AAB, minSdk 29, M3 + token DMS, editor minimo, front-buffered, UniFFI, Compose/StaticLayout + LaTeX raster, app-private + SAF, `io.github.loreexe.uninote`, digitizer auto-rilevato · merge autonomo salvo cambi strutturali · parallelismo adattivo · italiano + i18n · zero telemetria.

## Aperti

- **Backend PDF Windows**: Pdfium vs Poppler custom vs PDF disabilitato (WIN-02, decisione richiesta; vedi [WINDOWS-SPIKE.md](WINDOWS-SPIKE.md)).
- **Windows ARM64**: gvsbuild precompilato è solo x64; decidere rinvio o build GTK ARM64 (WIN-01).
- **PDF Android**: PdfRenderer vs Pdfium (AND-06, ADR dedicato).
- **Hardware Android**: nessun tablet con penna disponibile → collaudo stilo Android rinviato; la fase resta predisposizione.
- **Firma Windows**: nessun certificato; passo opzionale non attivo.

