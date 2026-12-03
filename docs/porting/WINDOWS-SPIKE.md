# Spike WIN-02 — Toolchain Windows, PDF e ARM64

Data: 2026-12-03. Esito dello spike preliminare alla build completa dell'app Windows.

## 1. Evidenze raccolte

### gvsbuild (runtime GTK4/Libadwaita MSVC)
- Ultima release: **2026.10.0** (GTK 4.24.1).
- Asset disponibili: `GTK4_Gvsbuild_2026.10.0_x64.zip` (~299 MB) e `GTK3_..._x64.zip`.
- **Solo x64**: non esiste un bundle ARM64 precompilato.
- Il progetto include `libadwaita.py`, ma **non esiste un progetto poppler** in `gvsbuild/projects/`.

### Poppler
- `poppler = 0.6.0` (Rust) è un binding a **poppler-glib**, non al core C++.
- gvsbuild non lo fornisce.
- vcpkg ha un port `poppler` con feature `glib` + `cairo`, ma **non ha un port `gtk4`**: userebbe glib/cairo propri, con rischio concreto di due runtime GLib nello stesso processo (ABI incompatibile con il bundle gvsbuild).
- Costruire poppler-glib contro il glib/cairo di gvsbuild è tecnicamente possibile ma richiede una build CMake custom con dipendenze aggiuntive (freetype/fontconfig/lcms2/openjpeg/libjpeg) e non è validata.

### Pdfium
- `pdfium-render = 0.9.6` (wrapper Rust) + binari precompilati `bblanchon/pdfium-binaries`.
- Asset disponibili per **Windows x64 e ARM64** (BSD-3-Clause), oltre a Linux/Android.
- Rasterizzazione pagine disponibile; **non** offre l'equivalente di `render_for_printing` (reiniezione vettoriale delle pagine PDF nell'export).

### Codice attuale
- `pdf_cache.rs` e `pdf_export.rs` importano `poppler::{PopplerDocument, PopplerPage}` direttamente.
- L'export PDF usa `page.render_for_printing(&cr)` per mantenere vettoriali gli sfondi PDF; su Windows con Pdfium questo diventerebbe raster.

## 2. Opzioni

| Opzione | Pro | Contro |
|---|---|---|
| **A. Pdfium su Windows** (Poppler resta su Linux) | Binari pronti x64/ARM64, build Windows sbloccata subito, licenza BSD | Sfondi PDF raster nell'export Windows; due backend dietro il trait; nuove dipendenze |
| **B. Poppler-glib compilato per MSVC** | Parità vettoriale completa con Linux | Build custom non validata, dipendenze native aggiuntive, tempi CI e fragilità elevati |
| **C. Pdfium su tutte le piattaforme** | Un solo backend, codice più semplice | Perdita della reiniezione vettoriale anche su Linux; impatto sui test e sulla qualità PDF attuale |
| **D. PDF disabilitato su Windows (MVP)** | Rischio minimo, build rapida | Niente import/export PDF su Windows; funzionalità accademica chiave assente |

## 3. Raccomandazione

**Opzione A**: Pdfium come backend di import/rasterizzazione su Windows, Poppler invariato su Linux, export PDF tramite Cairo (con sfondi PDF rasterizzati solo su Windows). È l'unica strada che sblocca la build MSVC senza una build custom di poppler-glib, e mantiene intatto il comportamento Linux già collaudato.

## 4. Impatto ARM64

Il bundle gvsbuild precompilato è **solo x64**. Per Windows ARM64 servirebbe:
- compilare l'intero stack GTK4/Libadwaita per ARM64 con gvsbuild (lungo e non validato), oppure
- rinviare ARM64 a una fase successiva e partire con x64.

## 5. Decisioni richieste

1. Backend PDF Windows: **A (Pdfium)**, B (Poppler custom), C (Pdfium ovunque) o D (PDF disabilitato).
2. Windows ARM64: **rinvio** a dopo il MVP x64, oppure impegno immediato alla build GTK ARM64.

## 6. Esito (2026-12-03)

- PDF Windows: **A — Pdfium**, Poppler invariato su Linux (ADR-048).
- Windows ARM64: build nativa confermata dall'utente, ma **gvsbuild non supporta ARM64**: serve una toolchain dedicata (WIN-01a) prima di dichiarare la piattaforma. Il job CI `windows-app` copre x64.

