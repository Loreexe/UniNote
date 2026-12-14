//! Test di regressione P0-B1: lifecycle di salvataggio, export, chiusura e creazione documenti
//! (finding AC-01, AC-02, C-01, C-02, C-03).

use std::fs;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::mpsc;
use std::sync::OnceLock;
use std::thread;

use gtk4::cairo;
use gtk4::glib;
use uninote_app::canvas::NoteCanvas;
use uninote_app::hud::DiagnosticHud;
use uninote_core::model::{DocumentFormat, ImageItem, Item, ItemKind, PageBackground, TextLayer};
use uninote_storage::DocumentStore;
use uninote_stroke::Rect;

struct GtkTestHarness {
    sender: mpsc::Sender<Box<dyn FnOnce() + Send>>,
}

static GTK_HARNESS: OnceLock<GtkTestHarness> = OnceLock::new();

fn run_on_gtk_thread<F, R>(f: F) -> R
where
    F: FnOnce() -> R + Send + 'static,
    R: Send + 'static,
{
    let harness = GTK_HARNESS.get_or_init(|| {
        let (tx, rx) = mpsc::channel::<Box<dyn FnOnce() + Send>>();
        thread::Builder::new()
            .name("gtk-document-lifecycle-test-worker".into())
            .spawn(move || {
                let _ = gtk4::init();
                while let Ok(task) = rx.recv() {
                    task();
                }
            })
            .expect("Failed to spawn GTK test worker thread");
        GtkTestHarness { sender: tx }
    });

    let (res_tx, res_rx) = mpsc::channel();
    harness
        .sender
        .send(Box::new(move || {
            let res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(f));
            let _ = res_tx.send(res);
        }))
        .expect("Failed to send task to GTK test worker");

    match res_rx.recv().expect("Failed to receive test result") {
        Ok(val) => val,
        Err(err) => std::panic::resume_unwind(err),
    }
}

/// Esegue il test sul thread GTK con HOME/XDG isolati in una directory temporanea:
/// i percorsi di note, configurazione, cache e recenti non toccano l'ambiente reale.
fn run_isolated_gtk<F, R>(f: F) -> R
where
    F: FnOnce() -> R + Send + 'static,
    R: Send + 'static,
{
    run_on_gtk_thread(move || {
        let home =
            std::env::temp_dir().join(format!("uninote_lifecycle_home_{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&home).expect("temp home");
        let keys = ["HOME", "XDG_CONFIG_HOME", "XDG_DATA_HOME", "XDG_CACHE_HOME"];
        let previous: Vec<(String, Option<std::ffi::OsString>)> = keys
            .iter()
            .map(|k| ((*k).to_string(), std::env::var_os(k)))
            .collect();
        std::env::set_var("HOME", &home);
        std::env::set_var("XDG_CONFIG_HOME", home.join(".config"));
        std::env::set_var("XDG_DATA_HOME", home.join(".local/share"));
        std::env::set_var("XDG_CACHE_HOME", home.join(".cache"));

        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(f));

        for (k, v) in previous {
            match v {
                Some(value) => std::env::set_var(&k, value),
                None => std::env::remove_var(&k),
            }
        }
        let _ = fs::remove_dir_all(&home);
        match result {
            Ok(value) => value,
            Err(err) => std::panic::resume_unwind(err),
        }
    })
}

fn create_test_canvas() -> NoteCanvas {
    let hud = Rc::new(DiagnosticHud::new());
    NoteCanvas::new(hud)
}

fn temp_file(prefix: &str, extension: &str) -> PathBuf {
    std::env::temp_dir().join(format!(
        "uninote_lifecycle_{}_{}.{}",
        prefix,
        uuid::Uuid::new_v4(),
        extension
    ))
}

fn cleanup_sqlite(path: &Path) {
    let _ = fs::remove_file(path);
    let mut wal = path.as_os_str().to_os_string();
    wal.push("-wal");
    let _ = fs::remove_file(PathBuf::from(wal));
    let mut shm = path.as_os_str().to_os_string();
    shm.push("-shm");
    let _ = fs::remove_file(PathBuf::from(shm));
}

fn create_test_png(width: i32, height: i32) -> Vec<u8> {
    let surface = cairo::ImageSurface::create(cairo::Format::ARgb32, width, height)
        .expect("Cairo ImageSurface");
    let cr = cairo::Context::new(&surface).expect("Cairo context");
    cr.set_source_rgb(0.2, 0.6, 0.9);
    cr.paint().expect("paint");
    drop(cr);
    let mut bytes = Vec::new();
    surface.write_to_png(&mut bytes).expect("write PNG bytes");
    bytes
}

fn sha256_hex(bytes: &[u8]) -> String {
    glib::compute_checksum_for_data(glib::ChecksumType::Sha256, bytes)
        .expect("SHA-256")
        .to_string()
}

fn create_test_pdf(path: &Path) {
    let surface = cairo::PdfSurface::new(595.0, 842.0, path).expect("Cairo PdfSurface");
    let cr = cairo::Context::new(&surface).expect("Cairo context");
    cr.set_source_rgb(1.0, 1.0, 1.0);
    cr.paint().expect("paint PDF page");
    cr.show_page().expect("show_page");
    drop(cr);
    surface.finish();
}

fn active_editor_with_text(canvas: &NoteCanvas, text: &str) {
    canvas.activate_inline_editor((120.0, 240.0), TextLayer::Normal);
    let state = canvas.state();
    let mut st = state.borrow_mut();
    assert!(st.editor.is_active(), "editor inline deve essere attivo");
    assert!(st.editor.insert_str(text));
}

fn assert_document_has_text(doc: &uninote_core::Document, expected: &str) {
    let found = doc
        .pages
        .iter()
        .flat_map(|p| p.items.iter())
        .any(|item| matches!(&item.kind, ItemKind::Text(text) if text.raw_text == expected));
    assert!(
        found,
        "il documento deve contenere il testo inline '{expected}'"
    );
}

#[test]
fn test_ac01_new_document_image_save_as_persists_asset() {
    run_isolated_gtk(|| {
        let db_path = temp_file("ac01_new", "uninote");
        let png = create_test_png(120, 80);
        let hash = sha256_hex(&png);

        {
            let canvas = create_test_canvas();
            canvas
                .insert_image_bytes(&png, Some("image/png"))
                .expect("inserimento immagine");
            let state = canvas.state();
            {
                let st = state.borrow();
                assert!(st.file_path.is_none());
                assert!(st.storage_worker.is_none());
                assert!(
                    st.pending_assets.contains_key(&hash),
                    "i byte dell'immagine devono essere bufferizzati in pending_assets"
                );
            }

            canvas.save_as(db_path.clone()).expect("save_as");
            assert!(
                !state.borrow().pending_assets.contains_key(&hash),
                "i pending asset copiati vanno rimossi dopo il salvataggio riuscito"
            );
        }

        let store = DocumentStore::open_or_create(&db_path).expect("riapertura store");
        let (mime, bytes) = store
            .load_asset_with_mime(&hash)
            .expect("load_asset_with_mime")
            .expect("asset presente nel nuovo file");
        assert_eq!(mime, "image/png");
        assert_eq!(bytes, png);
        assert_eq!(store.load_asset(&hash).expect("load_asset"), Some(png));

        let doc = store.load_document().expect("load_document");
        let mut found_image = false;
        for item in doc.pages.iter().flat_map(|p| p.items.iter()) {
            if let ItemKind::Image(image) = &item.kind {
                assert_eq!(image.asset_hash, hash);
                found_image = true;
            }
        }
        assert!(found_image, "l'item immagine deve essere persistito");
        drop(store);
        cleanup_sqlite(&db_path);
    });
}

#[test]
fn test_ac01_save_as_copies_assets_from_existing_store() {
    run_isolated_gtk(|| {
        let db_a = temp_file("ac01_src", "uninote");
        let db_b = temp_file("ac01_dst", "uninote");
        let png = create_test_png(96, 64);
        let hash = sha256_hex(&png);

        {
            let canvas = create_test_canvas();
            canvas.save_as(db_a.clone()).expect("save_as iniziale");
            canvas
                .insert_image_bytes(&png, Some("image/png"))
                .expect("inserimento immagine");
            let state = canvas.state();
            assert!(state.borrow().pending_assets.contains_key(&hash));

            // Salva sullo stesso percorso: copre pending e verifica il caso path coincidente.
            canvas
                .save_as(db_a.clone())
                .expect("save_as stesso percorso");
            assert!(!state.borrow().pending_assets.contains_key(&hash));

            // Ora l'asset esiste solo nel vecchio store: save_as deve copiarlo in B.
            canvas
                .save_as(db_b.clone())
                .expect("save_as nuovo percorso");
        }

        let store_a = DocumentStore::open_or_create(&db_a).expect("store A");
        assert!(store_a
            .load_asset_with_mime(&hash)
            .expect("asset A")
            .is_some());
        drop(store_a);
        let store_b = DocumentStore::open_or_create(&db_b).expect("store B");
        let (mime, bytes) = store_b
            .load_asset_with_mime(&hash)
            .expect("asset B")
            .expect("asset copiato nel nuovo file");
        assert_eq!(mime, "image/png");
        assert_eq!(bytes, png);
        let doc_b = store_b.load_document().expect("documento B");
        assert!(doc_b
            .pages
            .iter()
            .flat_map(|p| p.items.iter())
            .any(|item| matches!(&item.kind, ItemKind::Image(img) if img.asset_hash == hash)));
        drop(store_b);
        cleanup_sqlite(&db_a);
        cleanup_sqlite(&db_b);
    });
}

#[test]
fn test_ac01_export_portable_copy_without_file_path_includes_assets() {
    run_isolated_gtk(|| {
        let target = temp_file("ac01_portable", "uninote");
        let png = create_test_png(80, 60);
        let hash = sha256_hex(&png);

        {
            let canvas = create_test_canvas();
            canvas
                .insert_image_bytes(&png, Some("image/png"))
                .expect("inserimento immagine");
            assert!(canvas.file_path().is_none());
            canvas
                .export_portable_copy(target.clone())
                .expect("export_portable_copy senza file_path");
            assert!(canvas.file_path().is_none());
        }

        let store = DocumentStore::open_or_create(&target).expect("store copia portabile");
        let (mime, bytes) = store
            .load_asset_with_mime(&hash)
            .expect("load_asset_with_mime")
            .expect("asset incluso nella copia portabile");
        assert_eq!(mime, "image/png");
        assert_eq!(bytes, png);
        let doc = store.load_document().expect("documento copia portabile");
        assert!(doc
            .pages
            .iter()
            .flat_map(|p| p.items.iter())
            .any(|item| matches!(&item.kind, ItemKind::Image(img) if img.asset_hash == hash)));
        drop(store);
        cleanup_sqlite(&target);
    });
}

#[test]
fn test_ac02_save_as_commits_inline_editor() {
    run_isolated_gtk(|| {
        let db_path = temp_file("ac02_save_as", "uninote");
        {
            let canvas = create_test_canvas();
            active_editor_with_text(&canvas, "Testo committato da save_as");
            canvas.save_as(db_path.clone()).expect("save_as");
            let state = canvas.state();
            let st = state.borrow();
            assert!(!st.editor.is_active());
            assert_document_has_text(&st.document, "Testo committato da save_as");
        }

        let store = DocumentStore::open_or_create(&db_path).expect("store");
        let doc = store.load_document().expect("load_document");
        assert_document_has_text(&doc, "Testo committato da save_as");
        drop(store);
        cleanup_sqlite(&db_path);
    });
}

#[test]
fn test_ac02_export_pdf_commits_inline_editor() {
    run_isolated_gtk(|| {
        let pdf_path = temp_file("ac02_export", "pdf");
        {
            let canvas = create_test_canvas();
            active_editor_with_text(&canvas, "Testo committato da export_pdf");
            canvas
                .export_pdf(&pdf_path)
                .expect("export_pdf con editor attivo");
            let state = canvas.state();
            let st = state.borrow();
            assert!(!st.editor.is_active());
            assert_document_has_text(&st.document, "Testo committato da export_pdf");
        }
        assert!(pdf_path.exists());
        assert!(fs::metadata(&pdf_path).expect("metadata PDF").len() > 0);
        let _ = fs::remove_file(&pdf_path);
    });
}

#[test]
fn test_ac02_persist_changes_commits_inline_editor_and_flushes() {
    run_isolated_gtk(|| {
        let db_path = temp_file("ac02_persist", "uninote");
        {
            let canvas = create_test_canvas();
            canvas.save_as(db_path.clone()).expect("save_as iniziale");
            active_editor_with_text(&canvas, "Testo committato da persist_changes");
            canvas.persist_changes();
            {
                let state = canvas.state();
                let st = state.borrow();
                assert!(!st.editor.is_active());
                assert_document_has_text(&st.document, "Testo committato da persist_changes");
            }
            canvas.flush_finalize();
        }

        let store = DocumentStore::open_or_create(&db_path).expect("store");
        let doc = store.load_document().expect("load_document");
        assert_document_has_text(&doc, "Testo committato da persist_changes");
        drop(store);
        cleanup_sqlite(&db_path);
    });
}

#[test]
fn test_ac02_update_thumbnail_commits_inline_editor() {
    run_isolated_gtk(|| {
        let db_path = temp_file("ac02_thumb", "uninote");
        {
            let canvas = create_test_canvas();
            canvas.save_as(db_path.clone()).expect("save_as iniziale");
            active_editor_with_text(&canvas, "Testo committato da update_thumbnail");
            canvas.update_thumbnail();
            let state = canvas.state();
            let st = state.borrow();
            assert!(!st.editor.is_active());
            assert_document_has_text(&st.document, "Testo committato da update_thumbnail");
        }
        cleanup_sqlite(&db_path);
    });
}

#[test]
fn test_ac01_ac02_export_portable_copy_with_file_path_flushes_latest_revision() {
    run_isolated_gtk(|| {
        let db_path = temp_file("ac01_portable_src", "uninote");
        let target = temp_file("ac01_portable_backup", "uninote");
        let png = create_test_png(72, 48);
        let hash = sha256_hex(&png);

        {
            let canvas = create_test_canvas();
            canvas.save_as(db_path.clone()).expect("save_as iniziale");
            canvas
                .insert_image_bytes(&png, Some("image/png"))
                .expect("inserimento immagine");
            active_editor_with_text(&canvas, "Testo incluso nella copia portabile");
            canvas
                .export_portable_copy(target.clone())
                .expect("export_portable_copy con file_path");
        }

        let store = DocumentStore::open_or_create(&target).expect("backup portabile");
        let (mime, bytes) = store
            .load_asset_with_mime(&hash)
            .expect("asset backup")
            .expect("asset presente nel backup portabile");
        assert_eq!(mime, "image/png");
        assert_eq!(bytes, png);
        let doc = store.load_document().expect("documento backup");
        assert_document_has_text(&doc, "Testo incluso nella copia portabile");
        assert!(doc
            .pages
            .iter()
            .flat_map(|p| p.items.iter())
            .any(|item| matches!(&item.kind, ItemKind::Image(img) if img.asset_hash == hash)));
        drop(store);
        cleanup_sqlite(&db_path);
        cleanup_sqlite(&target);
    });
}

#[test]
fn test_c02_create_from_pdf_creates_backing_file_and_persists_changes() {
    run_isolated_gtk(|| {
        let pdf_path = temp_file("uninote_pdf:nome", "pdf");
        create_test_pdf(&pdf_path);

        let backing_path = {
            let canvas = create_test_canvas();
            canvas
                .create_from_pdf(&pdf_path)
                .expect("import PDF con backing file");
            let backing = canvas.file_path().expect("file .uninote di backing");
            assert!(backing.exists(), "il file di backing deve esistere");
            assert_eq!(
                backing.extension().and_then(|e| e.to_str()),
                Some("uninote")
            );
            assert_ne!(backing, pdf_path);
            let filename = backing
                .file_name()
                .and_then(|n| n.to_str())
                .expect("nome file backing");
            assert!(
                !filename.contains(':'),
                "il nome derivato dal PDF deve essere sanificato: {filename}"
            );
            assert_eq!(canvas.document_format(), DocumentFormat::Notebook);

            canvas.add_page(PageBackground::Blank);
            canvas.persist_changes();
            canvas.flush_finalize();

            let store = DocumentStore::open_or_create(&backing).expect("store backing");
            let doc = store.load_document().expect("documento di backing");
            assert_eq!(
                doc.pages.len(),
                2,
                "le modifiche al documento importato da PDF devono essere persistite nel backing"
            );
            drop(store);

            let backing_str = backing.to_string_lossy().to_string();
            let recents = uninote_app::preferences::DashboardRecentStore::load();
            assert!(
                recents.recent_files.iter().any(|meta| {
                    meta.file_path == backing_str
                        && meta.format == DocumentFormat::Notebook
                        && !meta.title.is_empty()
                        && meta.page_count >= 1
                }),
                "i recenti devono usare il percorso reale del file di backing"
            );
            backing
        };

        cleanup_sqlite(&backing_path);
        let _ = fs::remove_file(&pdf_path);
    });
}

#[test]
fn test_c03_new_document_creates_backing_file_and_autosaves() {
    run_isolated_gtk(|| {
        let (path1, path2) = {
            let canvas = create_test_canvas();
            canvas.new_document();
            let path1 = canvas
                .file_path()
                .expect("il nuovo documento deve avere un file fisico");
            assert!(path1.exists(), "il file del nuovo documento deve esistere");
            assert!(
                canvas.document_title().starts_with("Nuova nota"),
                "titolo generato atteso: {}",
                canvas.document_title()
            );
            canvas.add_page(PageBackground::Blank);
            canvas.persist_changes();
            canvas.flush_finalize();

            let store = DocumentStore::open_or_create(&path1).expect("store nuovo doc");
            let doc = store.load_document().expect("load_document nuovo doc");
            assert_eq!(
                doc.pages.len(),
                2,
                "le modifiche al nuovo documento devono essere autosalvate"
            );
            drop(store);

            canvas.new_document();
            let path2 = canvas
                .file_path()
                .expect("secondo nuovo documento con file fisico");
            assert_ne!(
                path1, path2,
                "il nuovo documento non deve sovrascrivere l'esistente"
            );
            assert!(path1.exists(), "il primo file deve restare intatto");
            assert!(path2.exists(), "il secondo file deve esistere");
            (path1, path2)
        };

        cleanup_sqlite(&path1);
        cleanup_sqlite(&path2);
    });
}

#[test]
fn test_ac01_save_as_rejects_missing_asset_instead_of_orphan_reference() {
    run_isolated_gtk(|| {
        let db_path = temp_file("ac01_missing_asset", "uninote");
        let canvas = create_test_canvas();
        {
            let state = canvas.state();
            let mut st = state.borrow_mut();
            let page_id = st.document.pages[0].id;
            let missing_hash = "0".repeat(64);
            let image = ImageItem::with_id(
                uuid::Uuid::new_v4(),
                page_id,
                missing_hash,
                Rect::new(10.0, 10.0, 50.0, 50.0),
                1,
                1.0,
                32,
                32,
            );
            st.document.pages[0].add_item(Item::new_image(777, 1, image));
        }
        let err = canvas
            .save_as(db_path.clone())
            .expect_err("save_as deve fallire se un asset referenziato è mancante");
        assert!(
            err.contains("Asset immagine"),
            "errore atteso su asset mancante, ottenuto: {err}"
        );
        cleanup_sqlite(&db_path);
    });
}

#[test]
fn test_ac01_export_portable_copy_rejects_missing_asset_with_worker_active() {
    run_isolated_gtk(|| {
        let db_path = temp_file("ac01_portable_missing_src", "uninote");
        let backup_path = temp_file("ac01_portable_missing_backup", "uninote");
        {
            let canvas = create_test_canvas();
            canvas.save_as(db_path.clone()).expect("save_as iniziale");
            {
                let state = canvas.state();
                let mut st = state.borrow_mut();
                let page_id = st.document.pages[0].id;
                let missing_hash = "f".repeat(64);
                let image = ImageItem::with_id(
                    uuid::Uuid::new_v4(),
                    page_id,
                    missing_hash,
                    Rect::new(10.0, 10.0, 50.0, 50.0),
                    1,
                    1.0,
                    32,
                    32,
                );
                st.document.pages[0].add_item(Item::new_image(778, 1, image));
            }
            let err = canvas
                .export_portable_copy(backup_path.clone())
                .expect_err("la copia portabile deve fallire con asset mancante");
            assert!(
                err.contains("Asset immagine"),
                "errore atteso su asset mancante, ottenuto: {err}"
            );
            assert!(
                canvas.state().borrow().storage_worker.is_some(),
                "il worker deve essere riavviato anche dopo un errore"
            );
        }
        cleanup_sqlite(&db_path);
        cleanup_sqlite(&backup_path);
    });
}

#[test]
fn test_save_as_failure_preserves_previous_worker_and_path() {
    run_isolated_gtk(|| {
        let db_path = temp_file("save_as_worker_src", "uninote");
        let bad_path = temp_file("save_as_worker_dst", "uninote");
        let canvas = create_test_canvas();
        canvas.save_as(db_path.clone()).expect("save_as iniziale");
        {
            let state = canvas.state();
            let mut st = state.borrow_mut();
            let page_id = st.document.pages[0].id;
            let missing_hash = "e".repeat(64);
            let image = ImageItem::with_id(
                uuid::Uuid::new_v4(),
                page_id,
                missing_hash,
                Rect::new(10.0, 10.0, 50.0, 50.0),
                1,
                1.0,
                32,
                32,
            );
            st.document.pages[0].add_item(Item::new_image(779, 1, image));
        }
        let err = canvas
            .save_as(bad_path.clone())
            .expect_err("save_as deve fallire su asset mancante");
        assert!(err.contains("Asset immagine"));
        {
            let state = canvas.state();
            let st = state.borrow();
            assert_eq!(
                st.file_path.as_deref(),
                Some(db_path.as_path()),
                "il percorso del documento precedente deve restare invariato"
            );
            assert!(
                st.storage_worker.is_some(),
                "il worker del documento precedente deve essere ripristinato"
            );
        }
        cleanup_sqlite(&db_path);
        cleanup_sqlite(&bad_path);
    });
}

#[test]
fn test_c01_window_flush_finalize_commits_active_editor_without_prior_persist() {
    run_isolated_gtk(|| {
        let db_path = temp_file("c01_flush_finalize", "uninote");
        {
            let canvas = create_test_canvas();
            canvas.save_as(db_path.clone()).expect("save_as iniziale");
            active_editor_with_text(&canvas, "Testo committato solo da flush_finalize");
            canvas.flush_finalize();
            let state = canvas.state();
            let st = state.borrow();
            assert!(!st.editor.is_active());
            assert!(
                st.storage_worker.is_none(),
                "flush_finalize deve aver chiuso e atteso il worker"
            );
            assert_document_has_text(&st.document, "Testo committato solo da flush_finalize");
        }
        let store = DocumentStore::open_or_create(&db_path).expect("store");
        let doc = store.load_document().expect("load_document");
        assert_document_has_text(&doc, "Testo committato solo da flush_finalize");
        drop(store);
        cleanup_sqlite(&db_path);
    });
}

#[test]
fn test_ac01_export_pdf_unsaved_uses_pending_assets_with_cold_image_cache() {
    run_isolated_gtk(|| {
        let pdf_path = temp_file("ac01_unsaved_pdf", "pdf");
        let png = create_test_png(64, 48);
        {
            let canvas = create_test_canvas();
            canvas
                .insert_image_bytes(&png, Some("image/png"))
                .expect("inserimento immagine");
            // Svuota la cache RAM per forzare l'accesso all'asset dal archivio pending.
            let cache = uninote_app::image_cache::get_global_image_cache();
            cache.borrow_mut().clear();
            canvas
                .export_pdf(&pdf_path)
                .expect("export PDF documento non salvato");
        }
        assert!(pdf_path.exists());
        assert!(fs::metadata(&pdf_path).expect("metadata PDF").len() > 0);
        let _ = fs::remove_file(&pdf_path);
    });
}
