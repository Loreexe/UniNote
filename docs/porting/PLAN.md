# Piano di Porting — Windows (Fase 7) + Predisposizione Android (Fase 8)

Documento operativo per l'esecuzione con un team di agenti. Riferimenti: [ROADMAP.md](../../.uninote-wiki/ROADMAP.md) Fasi 7 e 8, ADR-014, [RULES.md](../../.uninote-wiki/RULES.md).

## 0. Goal e perimetro

**Goal**: portare UniNote su Windows (app nativa utilizzabile) e predisporre le fondamenta per Android (core condiviso, bridge FFI, shell nativa e pipeline di build), senza regressions sul desktop Linux.

**Dentro il perimetro**
- Windows: build MSVC, runtime GTK4/Libadwaita, adattamenti path/input/shell, import/export PDF, installer, CI.
- Android: crate FFI (`uniffi`), build NDK, app Compose minima con canvas e input stilo, accesso storage/SAF, spike PDF/testo, CI.
- Refactoring trasversale necessario a non duplicare la logica (display list, trait di piattaforma).

**Fuori dal perimetro (esplicito)**
- Nessuna release GitHub, nessun tag, nessun bump a 1.0.0, nessuna pubblicazione su store/AUR/Flathub.
- Parità funzionale completa su Android (post-predisposizione).
- iOS/iPadOS (Fase 9).
- Modifiche allo stack desktop Linux (RULES §2.1).

## 0.1 Decisioni approvate (2026-12-03)

Fissate con l'utente e registrate in ADR-044:

| Tema | Decisione |
|---|---|
| Hardware | 2-in-1 Windows con penna disponibile; **nessun tablet Android con penna** |
| Sequenza | Windows completo (W0→W2), poi Android (A3→A4) |
| Toolchain Windows | MSVC + gvsbuild (`x86_64-pc-windows-msvc`) |
| Target Windows | Windows 10/11 **x64 + ARM64** |
| Distribuzione Windows | NSIS + ZIP portable, associazione `.uninote`, Start Menu |
| Firma | Nessuna ora; predisposizione opzionale futura |
| PDF Windows | Spike Poppler-glib vs Pdfium → ADR prima della chiusura W2 |
| Tema Windows | Segue il sistema; scheda DMS/Niri nascosta |
| Aggiornamenti | Updater Windows predisposto ma dormiente (niente release) |
| Distribuzione Android | APK GitHub + AAB pronto, nessuno store ora |
| Android minSdk | 29 (Android 10) |
| UI Android | Compose Material 3 + token DMS |
| Scope Android | Editor minimo completo (quaderno + lavagna, penna, gomma, pan/zoom, save) |
| Renderer Android | Front-buffered da subito (`SurfaceView` + `GLFrontBufferedRenderer`) con fallback |
| FFI | UniFFI |
| Testo/math Android | Compose/StaticLayout + LaTeX rasterizzato (`latex-rust`) |
| Storage Android | App-private + SAF import/export; cloud in Fase 6 |
| Identità | `io.github.loreexe.uninote` (Android e Windows); Linux invariato |
| Digitizer Windows | Auto-rilevamento, supporto MPP/AES/EMR + calibrazione guidata |
| Merge | Review utente solo su cambi strutturali |
| Parallelismo | Adattivo, default 3 agenti |
| Lingua | Italiano + struttura i18n |
| Privacy | Zero telemetria, zero crash report automatici |

## 1. Stato di partenza (verificato sul codice)

| Componente | Stato | Implicazione |
|---|---|---|
| `uninote-core` | Rust puro | riusabile ovunque |
| `uninote-stroke` | Rust puro (pipeline, palm, forme, slice, selezione) | riusabile ovunque |
| `uninote-storage` | SQLite WAL, `rusqlite` bundled | compila su MSVC e NDK, serve iniettare il path |
| `uninote-app` | GTK4 + Libadwaita + Cairo + Pango + Poppler, ~19k righe | riusabile su Windows, **non** su Android |
| `selection.rs`, `preferences.rs` | già privi di GTK (usano solo `glib` per le directory) | base per l'estrazione |
| `latex-rust` | STIX Two Math incorporato, output SVG/PNG | riusabile su Android senza font di sistema |
| `.uninote` | SQLite | cross-platform, nessuna migrazione di formato |

Vincolo architetturale: `canvas.rs` (6098 righe) disegna direttamente su `GtkDrawingArea`; senza un livello "display list" il porting Android duplicherebbe la logica. L'estrazione è la prima ondata.

## 2. Team di agenti

Un agente per workstream, con ownership esclusiva dei path. L'orchestratore è l'unico che fa merge, bump di versione e aggiornamento wiki.

| ID | Ruolo | Ownership (path) | Deliverable principali |
|---|---|---|---|
| **O** | Orchestratore | merge, `Cargo.toml`, wiki, git | gate di qualità, merge, push, stato, coordinamento |
| **PLAT** | Platform Abstraction | `crates/uninote-scene/`, trait in `core`/`app` | display list, `PathsProvider`, `TextMeasurer`, `PdfEngine` |
| **WIN-BUILD** | Windows build & packaging | `scripts/windows/`, `.github/workflows/`, `packaging/windows/` | toolchain, bundle runtime, installer, CI Windows |
| **WIN-RUNTIME** | Windows runtime adaptation | `preferences.rs`, `dashboard.rs`, `window.rs`, `main.rs` | path Windows, clipboard, DnD, associazioni, dialoghi |
| **INPUT** | Input & ink fidelity | `canvas.rs` (solo input/hit-test), `uninote-stroke` | profili input, calibrazione stilo, mapping pressione/tilt |
| **PDF-TEXT** | PDF & text engines | `pdf_cache.rs`, `pdf_export.rs`, `markdown_renderer.rs`, `inline_text_editor.rs` | backend PDF, trait testo, spike Android |
| **AND-FFI** | Android FFI & build | `crates/uninote-ffi/`, `android/` (Gradle) | `cdylib` UniFFI, DTO, build NDK, test host |
| **AND-SHELL** | Android shell & renderer | `android/app/` | Compose, canvas, SAF, lifecycle, APK debug |
| **QA** | CI, test & licenze | `.github/workflows/`, `docs/porting/` | matrici CI, test matrix, audit licenze, guardia no-release |
| **DOCS** | Docs & wiki | `docs/porting/`, `.uninote-wiki/` | ADR, stato, freshness, protocolli hardware |

Regole di parallelismo:
- massimo **3 agenti attivi** contemporaneamente (merge sostenibile);
- nessun path condiviso tra due agenti nella stessa ondata;
- ogni agente lavora su un worktree/branch dedicato;
- ordine di merge deciso dall'orchestratore, rebase prima del merge.

## 3. Ondate, dipendenze e gate

```mermaid
flowchart LR
    W0[W0 Fondamenta<br/>PLAT + QA + DOCS] --> W1[W1 Windows MVP<br/>WIN-BUILD + WIN-RUNTIME + INPUT]
    W1 --> W2[W2 Windows parità<br/>PDF-TEXT + INPUT + WIN-BUILD]
    W0 --> A3[A3 Android fondamenta<br/>AND-FFI + INPUT + PDF-TEXT]
    A3 --> A4[A4 Android skeleton<br/>AND-SHELL + AND-FFI]
    W2 --> H[Hardening e parità]
    A4 --> H
```

### W0 — Fondamenta (bloccante)
1. **PLAT-01** Nuovo crate `uninote-scene`: display list tipizzata (`SceneItem::{Stroke, Image, Text, Grid, SelectionOverlay, Caret, Laser}`), ordine z, clipping/culling, hit-testing e maniglie. Nessuna dipendenza GTK/Cairo.
2. **PLAT-02** `PathsProvider` (config/cache/documents/temp) con impl desktop basata su `glib` e impl iniettabile; elimina i path hardcoded/`~` da `preferences.rs` e `dashboard.rs`.
3. **PLAT-03** `TextMeasurer` (larghezza/altezza/baseline/caret) con impl Pango nel crate app e DTO serializzabili.
4. **PLAT-04** `PdfEngine` (open/render_page/export) con impl Poppler attuale; predisposizione backend alternativo.
5. **PLAT-05** Spostare `AppSelectionEngine` e le funzioni pure da `selection.rs` in `uninote-scene`/`core` senza cambiare semantica.
6. **QA-01** CI: job Linux invariato + job Windows `cargo check` + job Android `cargo ndk` (non bloccanti finché W1/A3 non chiudono).
7. **DOCS-01** ADR in `DECISIONS.md` per: nuovi crate, trait di piattaforma, UniFFI, backend PDF.

**Gate W0**: `cargo fmt --check`, `clippy -D warnings`, `cargo test --workspace` verdi su Linux; nessuna regressione visiva; suite esistente invariata (nessun test riscritto per far passare il refactor).

**Esito W0 (2026-12-03, v0.7.0)**: completati PLAT-01 (crate `uninote-scene`), PLAT-02/03/04 (trait `PathsProvider`, `TextMeasurer`, `PdfEngine` nel core con test), PLAT-05 (motore di selezione spostato in `uninote-scene`) e QA-01 (job CI Windows x64 con test dei crate logici + check ARM64). Il wiring delle implementazioni desktop (glib/Pango/Poppler) è spostato a **WIR-01** in W1: richiede modifiche a `uninote-app`, non compilabili nell'ambiente locale privo di GTK, e va validato dalla CI Linux.

### W1 — Windows MVP
0. **WIR-01** Wiring delle implementazioni desktop ai trait di W0: `GlibPaths` (config/cache/documents/temp), `PangoTextMeasurer` (metriche/caret) e `PopplerPdfEngine` (page_count/size/raster); `preferences.rs` e `dashboard.rs` passano da `glib::user_*` diretti al provider.
1. **WIN-01** Toolchain: `x86_64-pc-windows-msvc` (+ `aarch64-pc-windows-msvc`), GTK4/Libadwaita via gvsbuild, `pkg-config`, script `scripts/windows/build.ps1`, versioni pinnate. MSYS2 solo fallback documentato.
2. **WIN-02** Spike Poppler: build `poppler-glib` per Windows vs adapter `pdfium-render`; decisione documentata (ADR) entro la fine dell'ondata.
3. **WIN-03** Path: `%APPDATA%`, `%LOCALAPPDATA%`, `%USERPROFILE%\Documents`; correzione del fallback letterale `~/Documents/UniNote`; rename cross-volume già coperto.
4. **WIN-04** Shell: dialoghi file, clipboard, drag & drop, istanza singola, associazione `.uninote` (ProgID), `--new-notebook`/`--new-whiteboard` via collegamenti.
5. **WIN-05** Input: profilo `InputProfile` (soglie, anti-blip, 1€) selezionabile per backend; auto-rilevamento del digitizer (MPP/AES/EMR); HUD che mostra gli assi grezzi.
6. **WIN-06** Packaging: bundle DLL, loader gdk-pixbuf (SVG), schemi, icone, `.ico`, installer NSIS + ZIP portable; nessuna firma in questa fase (passo opzionale predisposto).
7. **INPUT-01** Astrazione eventi stilo (`TabletSample`) comune a GDK e MotionEvent Android.

**Gate W1**: build Windows verde in CI; smoke test su VM Windows; apertura/salvataggio `.uninote`; disegno con pressione su hardware reale **collaudato dall'utente** (mai dichiarato dall'agente).

### W2 — Windows parità
- PDF import/export (backend scelto), formule/SVG, tema e font, miniature, impostazioni, scheda GitHub.
- Telemetria HUD e verifica prestazioni su Surface; target 120 FPS come sul desktop.
- Checklist di accettazione completa + installer firmato (se disponibile) + aggiornamento documentazione.

### A3 — Android fondamenta
1. **AND-01** Crate `uninote-ffi` (`cdylib`), API UniFFI: `DocumentHandle`, `StoreHandle`, `InputSample`, `DocCommand`, `selection`, `render_snapshot() -> Vec<SceneItem>`, errori tipizzati.
2. **AND-02** Build NDK: `cargo ndk -t arm64-v8a -t x86_64`, `minSdk` coerente, test host + emulatore.
3. **AND-03** Storage: path iniettato (`filesDir`), import/export via SAF, backup/share, MIME `.uninote`.
4. **AND-04** Input: mapping `MotionEvent` → `InputSample` (historical, pressure, tilt, pulsanti), palm su `TOOL_TYPE_STYLUS`/`FINGER`.
5. **AND-05** Testo/math spike: `latex-rust` → PNG/SVG → Bitmap; testo con `StaticLayout`/Compose; `TextMeasurer` Android.
6. **AND-06** PDF spike: `PdfRenderer` (API 21) vs Pdfium; export con `PdfDocument`; decisione in ADR.
7. **PDF-TEXT-01/02** Implementazioni Android dietro i trait di W0.

**Gate A3**: `uninote-ffi` compila per `aarch64-linux-android` e `x86_64-linux-android`; test host verdi; smoke su emulatore; nessuna API Android-specifica nel core.

### A4 — Android skeleton
1. **AND-10** App Compose (Material 3 + token DMS, minSdk 29): dashboard minima, crea/apre `.uninote`, canvas che consuma la display list.
2. **AND-11** Renderer front-buffered (`SurfaceView` + `GLFrontBufferedRenderer`) con culling e zoom/pan; fallback Compose Canvas per emulatori.
3. **AND-12** Persistenza app-private + SAF, autosave/lifecycle, clipboard, impostazioni minime.
4. **AND-13** CI: APK debug come artifact (nessuna release), test emulatore dove possibile.

**Gate A4**: su tablet reale con S-Pen (collaudo utente) scrittura fluida e roundtrip documento; nessuna perdita dati su kill dell'app.

## 4. Backlog sintetico

| ID | Ondata | Owner | Task | DoD |
|---|---|---|---|---|
| PLAT-01 | W0 | PLAT | Crate `uninote-scene` + display list | test unitari, zero deps GTK |
| PLAT-02 | W0 | PLAT | `PathsProvider` | test path Windows/Android |
| PLAT-03 | W0 | PLAT | `TextMeasurer` | parità metriche Pango |
| PLAT-04 | W0 | PLAT | `PdfEngine` | Poppler dietro trait |
| PLAT-05 | W0 | PLAT | Spostamento selezione pura | test esistenti verdi |
| WIN-01..06 | W1/W2 | WIN-* | build, path, shell, input, packaging | gate W1/W2 |
| INPUT-01 | W1 | INPUT | astrazione input | test con sessioni registrate |
| AND-01..06 | A3 | AND-* | FFI, build, storage, input, testo, PDF | gate A3 |
| AND-10..13 | A4 | AND-SHELL | app Compose + canvas | gate A4 |
| QA-01..03 | tutte | QA | CI, licenze, guardia no-release | pipeline verde |
| DOCS-01..03 | tutte | DOCS | ADR, stato, freshness | wiki allineata |

## 5. Protocollo Git (obbligatorio)

- **Salvataggio**: ogni deliverable viene committato e pushato su `origin` **nello stesso giorno**; nessun lavoro resta solo locale. Branch/PR visibili su GitHub.
- **Branch**: `porting/w<N>-<slug>`; PR verso `main`; squash merge; il merge lo fa solo l'orchestratore.
- **Commit**: Conventional Commits, un tema per commit, messaggio in italiano o inglese coerente col repo.
- **Gate pre-merge**: `cargo fmt --all --check`, `cargo clippy --workspace --all-targets -- -D warnings`, `cargo test --workspace` (Linux) + job Windows/Android della matrice.
- **Nessuna release**: vietati `git tag`, `gh release`, publish su store/AUR/Flathub e bump major. Bump patch per fix, minor a chiusura ondata, sempre allineando `Cargo.toml` e badge UI (RULES §2.5).
- **Blocco**: se un task non può essere verde, si pusha il branch WIP con nota del blocco e non si mergia.

## 6. Protocollo Wiki (obbligatorio)

- La wiki `.uninote-wiki/` resta **locale e fuori da Git** (RULES §2.3): non viene pushata su GitHub.
- A ogni merge l'orchestratore aggiorna solo le pagine impattate (`PROJECT.md`, `CODEMAP.md`, `ROADMAP.md`, `DECISIONS.md`), esegue `python3 .uninote-wiki/check_freshness.py` e registra con `--record` a ondata chiusa.
- Ogni decisione strutturale (nuovi crate, UniFFI, backend PDF, profili input) diventa un ADR in `DECISIONS.md` **prima** dell'implementazione.
- Il repo contiene solo la parte non sensibile: `docs/porting/` (questo piano, brief, stato). Nessun contenuto della wiki viene copiato nel repo.

## 7. Criteri di accettazione

### Windows (MVP)
- [ ] Build release x64 (e ARM64) su `windows-latest` verde.
- [ ] App avviabile su Windows 10/11 senza installare GTK a mano.
- [ ] Dashboard, editor, apertura/salvataggio `.uninote`, import/export PDF funzionanti.
- [ ] Scrittura con pressione su hardware Windows reale (MPP/AES/EMR auto-rilevato), collaudata dall'utente.
- [ ] Installer NSIS + ZIP portable, associazione `.uninote` e voce Start Menu.
- [ ] Tema di sistema chiaro/scuro, nessuna scheda DMS/Niri.
- [ ] Suite Linux invariata (fmt/clippy/test verdi).

### Android (predisposizione)
- [ ] `uninote-ffi` compila per `arm64-v8a` e `x86_64` (minSdk 29).
- [ ] Core/stroke/storage esposti via UniFFI e testati su host.
- [ ] App Compose M3 + token DMS: crea/apre/salva, disegna, gomma, zoom/pan.
- [ ] Renderer front-buffered con fallback; input S-Pen con pressione su tablet reale (collaudo utente, oggi non disponibile).
- [ ] Import/export PDF e testo/math con decisione tecnica documentata.
- [ ] APK debug prodotto da CI come artifact (nessuna release).

## 8. Rischi e mitigazioni

| Rischio | Impatto | Mitigazione |
|---|---|---|
| `poppler-glib` difficile su Windows | alto | spike W1, fallback `pdfium-render` dietro `PdfEngine` |
| Libadwaita non ufficiale su Windows | medio | smoke test precoci, fallback a widget GTK puri per i punti critici |
| Build ARM64 di GTK/Poppler | medio | matrice separata, verificare gvsbuild ARM64 in W1; ARM64 non blocca x64 |
| Cairo/Pango non portabili su Android | alto | non portare; renderer front-buffered (Skia) che consuma la display list |
| Front-buffered: integrazione con UI Compose | medio | SurfaceView dedicato + fallback a Compose Canvas per emulatori |
| UniFFI e tipi non esposti | medio | DTO semplici, niente serde opaco nell'API pubblica |
| Variabilità stilo (MPP/AES/EMR/S-Pen) | alto | auto-rilevamento, profilo generico, calibrazione guidata, protocollo di test utente |
| Nessun tablet Android con penna | alto | Android resta predisposizione: nessuna dichiarazione di collaudo stilo/hardware |
| Nessun hardware Windows/Android in CI | alto | gate manuale utente esplicito, mai dichiarato dall'agente |
| Licenze dipendenze | medio | audit in QA (GTK LGPL, Poppler GPL, Pdfium BSD, Compose Apache) |
| Dimensione bundle Windows | medio | bundle minimale, esclusione asset non usati, misura in CI |
| Path/case/symlink diversi | medio | `PathsProvider` + test dedicati |

## 9. Collaudo hardware (solo utente)

Gli agenti non possono dichiarare verificati test con penna, touch o tablet. Per ogni ondata serve una prova utente:
1. **Windows**: Surface o 2-in-1, scrittura veloce di `E`, `T`, formule, 30 minuti con palmo appoggiato, sospensione/ripresa.
2. **Android**: tablet con S-Pen, latenza percepita, palmo, rotazione schermo, kill/ripresa dell'app.
   *Nota 2026-12-03*: l'utente non dispone attualmente di un tablet Android con penna. La fase A3–A4 resta **predisposizione tecnica**: nessun criterio Android può essere dichiarato "verificato" finché non c'è hardware disponibile.
3. Esito registrato in `BUGS.md` se anomalo, senza fix immediati fuori sessione.

## 10. Ordine di esecuzione e avvio

1. **Ondata 0**: PLAT + QA-01 + DOCS-01 (3 agenti). Blocca tutto il resto.
2. **Ondata 1**: WIN-BUILD + WIN-RUNTIME + INPUT (3 agenti).
3. **Ondata 2**: WIN-BUILD + PDF-TEXT + INPUT (chiusura Windows).
4. **Ondata 3**: AND-FFI + PDF-TEXT + INPUT (fondamenta Android).
5. **Ondata 4**: AND-SHELL + AND-FFI (skeleton Android).
6. **Ondata 5**: hardening, parità, documentazione, chiusura con collaudo utente.

Stime indicative (non vincolanti): W0 1–2 settimane; Windows MVP 2–4 settimane; parità Windows 2–3 settimane; A3 2–4 settimane; A4 3–6 settimane.

## 11. Prossimo passo

Il piano e le decisioni (ADR-044) sono fissati. Per partire serve l'approvazione esplicita dell'utente su:
- creazione del crate `uninote-scene` e del crate `uninote-ffi` (modifica al workspace);
- ondata 0 con agenti in parallelo (adattivo, default 3);
- conferma che la wiki resta locale e che su GitHub vanno solo i documenti in `docs/porting/` e il codice.

Le scelte chiuse non vanno riaperte senza un nuovo ADR. Restano aperti solo i due spike tecnici (Poppler vs Pdfium su Windows; PdfRenderer vs Pdfium su Android) e la disponibilità futura di un tablet Android con penna.
