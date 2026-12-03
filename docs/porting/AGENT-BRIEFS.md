# Brief di Ingaggio — Team di Porting UniNote

Brief pronti da usare per avviare i sub-agenti. Ogni brief è autosufficiente: include contesto, perimetro, vincoli, deliverable e criteri di accettazione.

## Preambolo comune (valido per tutti)

```
Progetto: UniNote — /home/dev/progetti/UniNote (workspace Cargo multi-crate, GPL-3.0, Rust 2021).
Leggi prima: .uninote-wiki/INDEX.md, RULES.md, PROJECT.md, CODEMAP.md, DECISIONS.md (ADR-014).
Piano di riferimento: docs/porting/PLAN.md.

Vincoli non negoziabili:
- Non fare release, tag, publish su store, né bump major. Vietati `git tag` e `gh release`.
- Non cambiare lo stack desktop Linux (RULES §2.1).
- Ogni deliverable va committato e pushato su origin (branch dedicato, PR verso main).
- Qualità: cargo fmt --all --check, cargo clippy --workspace --all-targets -- -D warnings,
  cargo test --workspace devono essere verdi prima dell'handoff.
- La wiki .uninote-wiki resta locale (non push): segnala all'orchestratore le pagine da aggiornare.
- Non dichiarare verificati test hardware (penna, touch, tablet): servono prove dell'utente.

Handoff finale (formato fisso):
1) branch + SHA push;
2) elenco file toccati e nuovi moduli;
3) comandi eseguiti con esito (fmt/clippy/test);
4) cosa NON è coperto / rischi;
5) pagine wiki da aggiornare e bozza di modifica.
```

## O — Orchestratore

```
Missione: coordinare le ondate, fare da unico merge gate e mantenere git, CI e wiki coerenti.
- Crea i worktree/branch porting/w<N>-<slug>, assegna i brief, verifica che non ci siano path condivisi.
- Mergia solo branch verdi (fmt/clippy/test Linux + job matrice della ondata), squash su main.
- Aggiorna le pagine wiki impattate dopo ogni merge, esegue check_freshness.py e --record a ondata chiusa.
- Registra un ADR in DECISIONS.md prima di ogni decisione strutturale.
- Aggiorna docs/porting/STATUS.md a ogni chiusura di task.
- Non fa release, non crea tag, non bumpa major.
```

## PLAT — Platform Abstraction (Ondata 0)

```
Missione: isolare la logica indipendente dalla piattaforma per riusarla su Windows e Android.
Deliverable:
1. Nuovo crate uninote-scene (dipende solo da uninote-core/uninote-stroke), nessuna dipendenza GTK/Cairo/glib:
   - display list tipizzata SceneItem {Stroke, Image, Text, Grid, SelectionOverlay, Caret, Laser};
   - ordinamento z deterministico, culling per rettangolo viewport, hit-testing, calcolo maniglie;
   - test unitari headless.
2. PathsProvider {config_dir, cache_dir, documents_dir, temp_dir} con:
   - impl desktop basata su glib (comportamento attuale, XDG);
   - impl iniettabile per test/Windows/Android;
   - elimina i fallback letterali "~/Documents/UniNote".
3. TextMeasurer (larghezza/altezza/baseline/caret) + DTO serializzabili; impl Pango resta in uninote-app.
4. PdfEngine (open/render_page/export) con impl Poppler attuale incapsulata; nessuna API poppler fuori dal backend.
5. Sposta AppSelectionEngine e le funzioni pure di selection.rs in uninote-scene senza cambiare semantica.
Vincolo: zero regressioni funzionali; i test esistenti non vanno riscritti per far passare il refactor.
Ownership: crates/uninote-scene/**, crates/uninote-app/src/{selection.rs,preferences.rs,pdf_*.rs}, Cargo.toml workspace members.
DoD: suite Linux verde, nuovi test per scene/paths/measurer, nessuna dipendenza GTK nel nuovo crate.
```

## WIN-BUILD — Windows build & packaging (Ondate 1–2)

```
Missione: rendere UniNote compilabile, pacchettizzabile e installabile su Windows senza prerequisiti manuali.
Decisioni (ADR-044): MSVC + gvsbuild, Windows 10/11 x64 e ARM64, NSIS + ZIP portable, nessuna firma.
Deliverable:
1. scripts/windows/build.ps1: target x86_64-pc-windows-msvc (e aarch64-pc-windows-msvc), GTK4/Libadwaita via gvsbuild,
   PKG_CONFIG_PATH, versioni pinnate, build release. MSYS2 solo come fallback documentato.
2. Job CI windows-latest: cache, build x64 (ARM64 se il runner/build lo consente), test dei soli crate logici.
3. Bundle runtime: DLL GTK/Adwaita/Cairo/Pango/gdk-pixbuf, loader cache (incluso SVG), schemi GSettings, icone, font.
4. Installer NSIS + ZIP portable: associazione .uninote (ProgID), voce Start Menu, icona .ico multi-size.
5. Spike Poppler: build poppler-glib per Windows vs adapter pdfium-render; ADR con decisione e motivazione.
Vincolo: nessun tag/release; artefatti solo come artifact CI.
DoD: build release verde su Windows, installer generato, smoke test (avvio, dashboard, canvas) su VM; documento limiti noti.
```

## WIN-RUNTIME — Adattamento runtime Windows (Ondata 1)

```
Missione: correggere i punti Linux-specifici dell'app desktop per Windows.
Deliverable:
1. Path: %APPDATA% config, %LOCALAPPDATA% cache, %USERPROFILE%\Documents; rimozione fallback "~"; test dedicati.
2. Shell: dialoghi file GTK su Win32, clipboard (GdkClipboard), drag & drop card/cartelle, istanza singola.
3. --new-notebook/--new-whiteboard senza .desktop: collegamenti Start Menu/menu contestuale; associazione MIME via registro.
4. Tema/font: verifica Libadwaita su Windows, fallback font, DPI scaling, fullscreen.
5. Chiusura finestra/salvataggio: semantica rename/atomic save su NTFS.
Ownership: crates/uninote-app/src/{preferences.rs,dashboard.rs,window.rs,main.rs}; nessun intervento su canvas.rs (INPUT).
DoD: percorso completo nuovo documento -> scrittura -> salvataggio -> riapertura su Windows; path corretti nei test.
```

## INPUT — Input e fedeltà del tratto (Ondate 1–3)

```
Missione: astrarre l'input stilo e garantire la stessa qualità di tratto su GDK (Linux/Windows) e Android.
Deliverable:
1. TabletSample/InputProfile comuni (pressione, tilt, pulsanti, timestamp monotono ns, kind).
2. Adapter GDK: mantiene il comportamento attuale; HUD mostra assi grezzi e profilo attivo.
3. Calibrazione: auto-rilevamento del digitizer (MPP, Wacom AES, EMR), profili separati e calibrazione guidata;
   soglie anti-blip/anti-hover/1€ configurabili.
4. Adapter Android (con AND-FFI): MotionEvent -> InputSample (historical, pressure, tilt, TOOL_TYPE_*), palm rejection.
5. Test con sessioni registrate (uninote-stroke::recorder) e replay deterministico.
Vincolo: non reintrodurre buffering in aria; non alterare la semantica di pending_down.
DoD: test di replay verdi, nessuna regressione Linux, profilo documentato per piattaforma.
```

## PDF-TEXT — Motori PDF e testo (Ondate 2–3)

```
Missione: rendere PDF e testo sostituibili per piattaforma, mantenendo l'output vettoriale sul desktop.
Deliverable:
1. Implementazione desktop dietro PdfEngine (Poppler) invariata nei risultati.
2. Backend Android: PdfRenderer (API 21) vs Pdfium -> ADR; import pagine come sfondo e export con PdfDocument.
3. TextMeasurer Android: StaticLayout/Compose, caret e word-wrap; formule via latex-rust -> PNG/SVG -> Bitmap.
4. Test di fedeltà: PDF multi-pagina, sfondi eterogenei, formule, reflow.
DoD: trait rispettati, test desktop verdi, spike Android documentato con misure (qualità e tempi).
```

## AND-FFI — Bridge e build Android (Ondata 3)

```
Missione: esporre il core Rust a Kotlin in modo stabile e testabile.
Deliverable:
1. crates/uninote-ffi (cdylib + rlib), UniFFI: DocumentHandle, StoreHandle, InputSample, DocCommand,
   selezione, render_snapshot() -> Vec<SceneItem>, errori tipizzati, versioning API.
2. Build NDK: cargo ndk -t arm64-v8a -t x86_64-linux-android, minSdk coerente, script/Gradle wiring.
3. Test host (cargo test) + smoke su emulatore; niente dipendenze GTK nel crate.
4. Documentazione API e limiti.
Vincolo: nessuna logica di business nel bridge; solo adattamento e DTO.
DoD: compilazione per le due ABI, test verdi, esempio minimo di chiamata da Kotlin.
```

## AND-SHELL — App Android e renderer (Ondata 4)

```
Missione: scheletro Android nativo che dimostri il flusso completo.
Decisioni (ADR-044): minSdk 29, Compose Material 3 + token DMS, front-buffered da subito, app-private + SAF, editor minimo completo.
Deliverable:
1. App Kotlin/Jetpack Compose in android/: dashboard minima, crea/apre/salva .uninote.
2. Canvas front-buffered (SurfaceView + GLFrontBufferedRenderer) che consuma render_snapshot, zoom/pan, penna/gomma, culling;
   fallback Compose Canvas per emulatori/dispositivi senza supporto.
3. requestUnbufferedDispatch per la latenza; misura FPS.
4. Storage app-private + SAF per import/export e PDF; clipboard; lifecycle e autosave.
5. CI: APK debug come artifact (nessuna release), test emulatore dove possibile.
DoD: su emulatore e tablet reale (collaudo utente) scrittura fluida, roundtrip documento, nessuna perdita su kill.
```

## QA — CI, test e licenze (trasversale)

```
Missione: garantire che ogni ondata sia verificabile e che il vincolo "no release" sia rispettato.
Deliverable:
1. Matrice CI: Linux (esistente), Windows check/build, Android cargo ndk + APK debug.
2. Guardia no-release: check che fallisce su tag/release/bump major non autorizzati.
3. Audit licenze dipendenze nuove (GTK LGPL, Poppler GPL, Pdfium BSD, Compose Apache) e note in docs.
4. Test matrix per ondata + report tempi (build, test, dimensione bundle).
DoD: pipeline verde, report leggibile, nessun segreto nei log.
```

## DOCS — Documentazione e wiki (trasversale)

```
Missione: mantenere allineati piano, stato e wiki privata.
Deliverable:
1. Aggiornare docs/porting/STATUS.md a ogni chiusura task (owner, branch, PR, esito, data).
2. ADR in .uninote-wiki/DECISIONS.md per: uninote-scene, uninote-ffi, PdfEngine, profili input, packaging Windows.
3. Aggiornare CODEMAP/PROJECT/ROADMAP solo per le parti impattate.
4. Eseguire check_freshness.py a ogni merge e --record a ondata chiusa.
DoD: nessuna pagina obsoleta, riferimenti incrociati corretti, wiki mai pushata.
```
