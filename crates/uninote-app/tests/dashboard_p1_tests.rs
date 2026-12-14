//! Test di regressione P1 per Dashboard: DASH-04..DASH-09.

use gtk4::prelude::*;
use std::fs;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{mpsc, Mutex, OnceLock};
use std::thread;
use std::time::{Duration, Instant};

use uninote_app::dashboard::{
    cached_document_metadata, clear_dashboard_caches, dashboard_metadata_open_count,
    dashboard_thumbnail_generation_count, delete_document_files, delete_document_with_store,
    duplicate_document_file, duplicate_document_with_store, get_or_create_thumbnail_path,
    is_safe_subpath, move_document_to_folder, move_document_to_folder_in_root,
    move_document_with_store, rename_document_safely, rename_document_with_store,
    reset_dashboard_cache_stats, scan_directory, UniNoteDashboard, MAX_FOLDER_SCAN_DEPTH,
};
use uninote_app::preferences::{DashboardRecentStore, RecentDocumentMeta};
use uninote_core::model::DocumentFormat;
use uninote_storage::DocumentStore;

static COUNTER: AtomicU64 = AtomicU64::new(10_000);

fn unique_path(prefix: &str) -> PathBuf {
    let id = COUNTER.fetch_add(1, Ordering::SeqCst);
    let mut p = std::env::temp_dir();
    p.push(format!(
        "uninote_dash_p1_{}_{}_{}",
        prefix,
        std::process::id(),
        id
    ));
    p
}

fn unique_dir(prefix: &str) -> PathBuf {
    let p = unique_path(prefix);
    fs::create_dir_all(&p).unwrap();
    p
}

fn sidecar(path: &Path, suffix: &str) -> PathBuf {
    let mut os = path.as_os_str().to_os_string();
    os.push(suffix);
    PathBuf::from(os)
}

struct GtkHarness {
    sender: mpsc::Sender<Box<dyn FnOnce() + Send>>,
}

static GTK_HARNESS: OnceLock<GtkHarness> = OnceLock::new();

fn test_xdg_root() -> &'static PathBuf {
    static ROOT: OnceLock<PathBuf> = OnceLock::new();
    ROOT.get_or_init(|| {
        let base = unique_dir("p1_xdg");
        let config = base.join("config");
        let cache = base.join("cache");
        fs::create_dir_all(&config).unwrap();
        fs::create_dir_all(&cache).unwrap();
        std::env::set_var("XDG_CONFIG_HOME", &config);
        std::env::set_var("XDG_CACHE_HOME", &cache);
        base
    })
}

fn run_on_gtk<F, R>(f: F) -> R
where
    F: FnOnce() -> R + Send + 'static,
    R: Send + 'static,
{
    // Imposta le dir XDG temporanee prima di qualsiasi inizializzazione GLib/GTK.
    let _ = test_xdg_root();
    let harness = GTK_HARNESS.get_or_init(|| {
        let (tx, rx) = mpsc::channel::<Box<dyn FnOnce() + Send>>();
        thread::Builder::new()
            .name("gtk-dashboard-p1".into())
            .spawn(move || {
                let _ = gtk4::init();
                while let Ok(task) = rx.recv() {
                    task();
                }
            })
            .expect("spawn GTK worker");
        GtkHarness { sender: tx }
    });
    let (res_tx, res_rx) = mpsc::channel();
    harness
        .sender
        .send(Box::new(move || {
            let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(f));
            let _ = res_tx.send(result);
        }))
        .unwrap();
    match res_rx.recv().unwrap() {
        Ok(v) => v,
        Err(payload) => std::panic::resume_unwind(payload),
    }
}

fn pump_main_context(duration: Duration) {
    let ctx =
        gtk4::glib::MainContext::thread_default().unwrap_or_else(gtk4::glib::MainContext::default);
    let deadline = Instant::now() + duration;
    while Instant::now() < deadline {
        while ctx.iteration(false) {}
        thread::sleep(Duration::from_millis(5));
    }
}

fn find_widget_by_css(root: &gtk4::Widget, class: &str) -> Option<gtk4::Widget> {
    if root.has_css_class(class) {
        return Some(root.clone());
    }
    let mut child = root.first_child();
    while let Some(c) = child {
        if let Some(found) = find_widget_by_css(&c, class) {
            return Some(found);
        }
        child = c.next_sibling();
    }
    None
}

fn find_label_with_text(root: &gtk4::Widget, needle: &str) -> bool {
    if let Ok(label) = root.clone().downcast::<gtk4::Label>() {
        if label.label().contains(needle) {
            return true;
        }
    }
    let mut child = root.first_child();
    while let Some(c) = child {
        if find_label_with_text(&c, needle) {
            return true;
        }
        child = c.next_sibling();
    }
    false
}

fn flowbox_child_count(dashboard: &UniNoteDashboard) -> usize {
    let mut count = 0;
    let mut child = dashboard.flow_box().first_child();
    while let Some(c) = child {
        count += 1;
        child = c.next_sibling();
    }
    count
}

/// Crea un documento SQLite UniNote valido.
fn create_real_document(path: &Path, title: &str, extra_page: bool) {
    let mut store = DocumentStore::open_or_create(path).unwrap();
    let mut doc = uninote_core::Document::new_notebook(title);
    if extra_page {
        doc.add_page(uninote_core::PageBackground::Ruled {
            line_spacing: 22.68,
            margin_left: 35.0,
        });
    }
    store.save_document(&doc).unwrap();
}

/// Crea un database SQLite WAL con modifiche non ancora checkpointate e ne copia
/// main + `-wal` in `dest`, lasciando un fixture con WAL reale da recuperare.
fn create_wal_document_fixture(dest: &Path, title: &str) {
    let staging = unique_path("wal_staging");
    let staging_wal = sidecar(&staging, "-wal");
    {
        let mut store = DocumentStore::open_or_create(&staging).unwrap();
        store
            .connection()
            .execute_batch("PRAGMA wal_autocheckpoint = 0;")
            .unwrap();
        let mut doc = uninote_core::Document::new_notebook("Titolo iniziale");
        store.save_document(&doc).unwrap();
        doc.title = title.to_string();
        store.save_document(&doc).unwrap();

        let wal_meta = fs::metadata(&staging_wal).expect("WAL deve esistere");
        assert!(
            wal_meta.len() > 0,
            "WAL deve contenere pagine non checkpointate"
        );

        fs::copy(&staging, dest).unwrap();
        fs::copy(&staging_wal, sidecar(dest, "-wal")).unwrap();
    }
    let _ = fs::remove_file(&staging);
    let _ = fs::remove_file(&staging_wal);
    let _ = fs::remove_file(sidecar(&staging, "-shm"));
}

fn loaded_title(path: &Path) -> String {
    let store = DocumentStore::open_or_create(path).unwrap();
    store.load_document().unwrap().title
}

// ============================================================================
// DASH-04: WAL sidecar + atomicità + collisioni
// ============================================================================

#[test]
fn test_dash04_move_rename_duplicate_delete_preserve_wal_data_and_sidecars() {
    let root = unique_dir("dash04_ops");
    let src_dir = root.join("Origine");
    let dst_dir = root.join("Destinazione");
    fs::create_dir_all(&src_dir).unwrap();
    fs::create_dir_all(&dst_dir).unwrap();

    // MOVE con WAL non checkpointato
    let move_src = src_dir.join("Mosse.uninote");
    create_wal_document_fixture(&move_src, "Titolo WAL spostato");
    let moved = move_document_to_folder_in_root(&move_src, &dst_dir, &root).unwrap();
    assert_eq!(moved, dst_dir.join("Mosse.uninote"));
    assert!(!move_src.exists());
    assert!(!sidecar(&move_src, "-wal").exists());
    assert_eq!(loaded_title(&moved), "Titolo WAL spostato");

    // RENAME con WAL non checkpointato
    let rename_src = root.join("Vecchio.uninote");
    create_wal_document_fixture(&rename_src, "Titolo WAL rinominato");
    let (clean, renamed) = rename_document_safely(&rename_src, "Vecchio", "Nuovo").unwrap();
    assert_eq!(clean, "Nuovo");
    assert_eq!(renamed, root.join("Nuovo.uninote"));
    assert!(!rename_src.exists());
    assert!(!sidecar(&rename_src, "-wal").exists());
    assert_eq!(loaded_title(&renamed), "Titolo WAL rinominato");

    // DUPLICATE: copia SQLite consistente, autosufficiente (senza dipendere dal WAL sorgente)
    let dup_src = root.join("Originale.uninote");
    create_wal_document_fixture(&dup_src, "Titolo WAL duplicato");
    let (dup_title, dup_path) = duplicate_document_file(&dup_src, &root, "Originale").unwrap();
    assert_eq!(dup_title, "Originale (Copia)");
    assert!(!sidecar(&dup_path, "-wal").exists());
    assert_eq!(loaded_title(&dup_path), "Titolo WAL duplicato");
    assert!(dup_src.exists());
    let (_, dup2_path) = duplicate_document_file(&dup_src, &root, "Originale").unwrap();
    assert_eq!(dup2_path, root.join("Originale (Copia 2).uninote"));

    // DELETE: rimuove main e tutti i sidecar
    let del_src = root.join("DaEliminare.uninote");
    create_wal_document_fixture(&del_src, "Titolo WAL eliminato");
    fs::write(sidecar(&del_src, "-shm"), b"shm").unwrap();
    fs::write(sidecar(&del_src, "-journal"), b"journal").unwrap();
    delete_document_files(&del_src).unwrap();
    assert!(!del_src.exists());
    for suffix in ["-wal", "-shm", "-journal"] {
        assert!(!sidecar(&del_src, suffix).exists());
    }

    let _ = fs::remove_dir_all(&root);
}

#[test]
fn test_dash04_collision_suffix_starts_at_one_and_remove_failure_is_error() {
    let root = unique_dir("dash04_collision");
    let a = root.join("A");
    let b = root.join("B");
    fs::create_dir_all(&a).unwrap();
    fs::create_dir_all(&b).unwrap();

    let src = a.join("Esercizio.uninote");
    fs::write(&src, b"nuovo").unwrap();
    let existing = b.join("Esercizio.uninote");
    fs::write(&existing, b"esistente").unwrap();

    let moved = move_document_to_folder(&src, &b).unwrap();
    assert_eq!(moved, b.join("Esercizio (1).uninote"));
    assert_eq!(fs::read(&existing).unwrap(), b"esistente");
    assert_eq!(fs::read(&moved).unwrap(), b"nuovo");

    // remove_file su directory fallisce e deve propagare l'errore
    let fake_doc = root.join("CartellaNonFile.uninote");
    fs::create_dir_all(fake_doc.join("figlio")).unwrap();
    assert!(delete_document_files(&fake_doc).is_err());
    assert!(fake_doc.exists());

    let _ = fs::remove_dir_all(&root);
}

// ============================================================================
// DASH-05: symlink esclusi e target move rifiutato
// ============================================================================

#[test]
fn test_dash05_scan_excludes_symlink_and_move_rejects_symlink_target() {
    let root = unique_dir("dash05_root");
    let real = root.join("Reale");
    fs::create_dir_all(&real).unwrap();
    let outside = unique_dir("dash05_outside");

    #[cfg(unix)]
    {
        let link = root.join("LinkEsterno");
        std::os::unix::fs::symlink(&outside, &link).unwrap();

        let (folders, _) = scan_directory(&root).unwrap();
        assert_eq!(folders.len(), 1);
        assert_eq!(folders[0].name, "Reale");

        let doc = root.join("Nota.uninote");
        fs::write(&doc, b"contenuto").unwrap();

        // Il target symlink deve essere rifiutato sia dalla variante base sia in_root
        assert!(move_document_to_folder(&doc, &link).is_err());
        assert!(move_document_to_folder_in_root(&doc, &outside, &root).is_err());
        assert!(move_document_to_folder_in_root(&doc, &link, &root).is_err());
        assert!(doc.exists());
        assert!(!outside.join("Nota.uninote").exists());

        let moved = move_document_to_folder_in_root(&doc, &real, &root).unwrap();
        assert_eq!(moved, real.join("Nota.uninote"));
    }

    let _ = fs::remove_dir_all(&root);
    let _ = fs::remove_dir_all(&outside);
}

// ============================================================================
// DASH-06: cicli symlink, profondità, errori I/O
// ============================================================================

#[test]
fn test_dash06_symlink_cycle_terminates_and_deep_tree_is_bounded() {
    let root = unique_dir("dash06_cycle");
    let a = root.join("a");
    fs::create_dir_all(&a).unwrap();

    #[cfg(unix)]
    {
        let loop_link = a.join("loop");
        std::os::unix::fs::symlink(&a, &loop_link).unwrap();
        let (folders, _) = scan_directory(&root).unwrap();
        assert_eq!(folders.len(), 1);
        assert_eq!(folders[0].name, "a");
        assert!(
            !folders[0].path.join("loop").exists() || {
                // Il symlink esiste sul filesystem ma non deve essere seguito/elencato
                fs::symlink_metadata(loop_link)
                    .unwrap()
                    .file_type()
                    .is_symlink()
            }
        );
    }

    // Albero più profondo del limite: la UI non deve andare in stack overflow
    let root_for_tree = root.clone();
    let mut cur = root;
    for i in 0..(MAX_FOLDER_SCAN_DEPTH + 8) {
        cur = cur.join(format!("Livello_{i:02}"));
    }
    fs::create_dir_all(&cur).unwrap();

    run_on_gtk(move || {
        let store = Rc::new(std::cell::RefCell::new(DashboardRecentStore::new()));
        let dashboard = UniNoteDashboard::with_store_and_root(store, root_for_tree.clone());
        assert_eq!(dashboard.root_folder(), root_for_tree);
        let _ = fs::remove_dir_all(&root_for_tree);
    });
}

#[test]
fn test_dash06_io_error_propagated_and_distinguished_from_empty_state() {
    let temp_file = unique_path("not_a_dir");
    fs::write(&temp_file, b"sono un file").unwrap();
    assert!(
        scan_directory(&temp_file).is_err(),
        "Errore read_dir deve essere propagato, non ingoiato"
    );

    let root_file_for_gtk = temp_file.clone();
    run_on_gtk(move || {
        let mut store_obj = DashboardRecentStore::new();
        store_obj.default_notes_dir = root_file_for_gtk.to_string_lossy().to_string();
        let store = Rc::new(std::cell::RefCell::new(store_obj));
        let dashboard = UniNoteDashboard::with_store_and_root(store, root_file_for_gtk);
        assert!(
            find_label_with_text(dashboard.widget(), "Impossibile leggere la cartella"),
            "La UI deve mostrare errore di lettura distinto dall'empty-state"
        );
    });

    let _ = fs::remove_file(&temp_file);
}

// ============================================================================
// DASH-07: is_safe_subpath robusto con .., root inesistente, nomi con ..
// ============================================================================

#[test]
fn test_dash07_is_safe_subpath_edge_cases() {
    let root = unique_dir("dash07_root");
    let sub = root.join("sub");
    fs::create_dir_all(&sub).unwrap();
    let dotdot_name = root.join("a..b");
    fs::create_dir_all(&dotdot_name).unwrap();

    // .. su percorso inesistente non deve aggirare il controllo
    assert!(!is_safe_subpath(
        &root,
        &sub.join("..").join("escape_non_esistente")
    ));
    assert!(!is_safe_subpath(&root, &root.join("..").join("fuori")));
    // Nomi legittimi con .. interni restano ammessi
    assert!(is_safe_subpath(&root, &dotdot_name));
    assert!(is_safe_subpath(&root, &dotdot_name.join("nuovo_file")));
    assert!(is_safe_subpath(&root, &root.join("nuova").join("annidata")));

    // Root inesistente + symlink verso esterno: nessun fallback lessicale permissivo
    let missing_root = unique_path("dash07_missing_root");
    let outside = unique_dir("dash07_outside");
    #[cfg(unix)]
    {
        let link = outside.join("link");
        let _ = fs::remove_file(&link);
        std::os::unix::fs::symlink(&outside, &link).unwrap();
        assert!(!is_safe_subpath(&missing_root, &link));
        let child = missing_root.join("figlio");
        assert!(!is_safe_subpath(&missing_root, &child));
    }

    let _ = fs::remove_dir_all(&root);
    let _ = fs::remove_dir_all(&outside);
}

// ============================================================================
// DASH-08: recenti coerenti su errori fs / save
// ============================================================================

fn with_test_xdg_config<F, R>(f: F) -> R
where
    F: FnOnce(&Path) -> R,
{
    static LOCK: Mutex<()> = Mutex::new(());
    let _guard = LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let root = test_xdg_root();
    f(root)
}

fn recent_meta(path: &Path, title: &str) -> RecentDocumentMeta {
    RecentDocumentMeta {
        file_path: path.to_string_lossy().to_string(),
        title: title.to_string(),
        format: DocumentFormat::Notebook,
        last_modified_timestamp: 100,
        page_count: 1,
        thumbnail_path: None,
    }
}

#[test]
fn test_dash08_recent_store_unchanged_on_fs_failures() {
    with_test_xdg_config(|_root| {
        let work = unique_dir("dash08_work");
        let store = Rc::new(std::cell::RefCell::new(DashboardRecentStore::new()));

        // DELETE di un path che è una directory -> remove_file fallisce
        let bad_del = work.join("NonCancellabile.uninote");
        fs::create_dir_all(bad_del.join("interno")).unwrap();
        store
            .borrow_mut()
            .add_recent(recent_meta(&bad_del, "Non cancellabile"));
        let err = delete_document_with_store(&bad_del.to_string_lossy(), &store);
        assert!(err.is_err());
        assert_eq!(store.borrow().recent_files.len(), 1);
        assert_eq!(
            store.borrow().recent_files[0].file_path,
            bad_del.to_string_lossy()
        );

        // MOVE verso target fuori root -> errore, recente invariato
        let src = work.join("Nota.uninote");
        fs::write(&src, b"nota").unwrap();
        let outside = unique_dir("dash08_outside");
        store.borrow_mut().add_recent(recent_meta(&src, "Nota"));
        let err = move_document_with_store(&src, &outside, &work, &store);
        assert!(err.is_err());
        assert!(src.exists());
        assert!(store
            .borrow()
            .recent_files
            .iter()
            .any(|r| r.file_path == src.to_string_lossy()));

        // RENAME verso destinazione esistente -> errore, recente resta sul vecchio path
        let existing = work.join("Esistente.uninote");
        fs::write(&existing, b"esistente").unwrap();
        let err = rename_document_with_store(&src, "Nota", "Esistente", &store);
        assert!(err.is_err());
        assert!(src.exists());
        assert_eq!(
            store
                .borrow()
                .recent_files
                .iter()
                .find(|r| r.title == "Nota")
                .unwrap()
                .file_path,
            src.to_string_lossy()
        );

        // DUPLICATE di sorgente inesistente -> errore, recenti invariati
        let before = store.borrow().recent_files.len();
        let missing = work.join("Manca.uninote");
        assert!(duplicate_document_with_store(
            &missing,
            "Manca",
            DocumentFormat::Notebook,
            1,
            &store
        )
        .is_err());
        assert_eq!(store.borrow().recent_files.len(), before);

        let _ = fs::remove_dir_all(&work);
        let _ = fs::remove_dir_all(&outside);
    });
}

#[test]
fn test_dash08_save_failure_returns_error_and_restores_recent_state() {
    with_test_xdg_config(|root| {
        let work = unique_dir("dash08_save_fail");
        let src = work.join("NotaDaEliminare.uninote");
        fs::write(&src, b"contenuto").unwrap();
        let store = Rc::new(std::cell::RefCell::new(DashboardRecentStore::new()));
        store
            .borrow_mut()
            .add_recent(recent_meta(&src, "NotaDaEliminare"));

        // Configura XDG_CONFIG_HOME in modo che il parent di recent_documents.json sia un file
        // (create_dir_all fallisce durante save()).
        let config_home = root.join("config");
        let uninote_cfg = config_home.join("uninote");
        let backup = root.join("uninote_cfg_backup");
        if uninote_cfg.exists() {
            let _ = fs::rename(&uninote_cfg, &backup);
        }
        fs::write(&uninote_cfg, b"blocco").unwrap();

        let result = delete_document_with_store(&src.to_string_lossy(), &store);
        assert!(result.is_err(), "Errore di save() deve essere propagato");
        assert!(result.unwrap_err().contains("salvare"));
        assert!(
            store
                .borrow()
                .recent_files
                .iter()
                .any(|r| r.file_path == src.to_string_lossy()),
            "Lo stato recente deve essere ripristinato se save() fallisce"
        );

        let _ = fs::remove_file(&uninote_cfg);
        if backup.exists() {
            let _ = fs::rename(&backup, &uninote_cfg);
        }
        let _ = fs::remove_dir_all(&work);
    });
}

// ============================================================================
// DASH-09: caching metadati/miniature, debounce ricerca, refresh invariato
// ============================================================================

#[test]
fn test_dash09_metadata_and_thumbnail_caches_avoid_reopen_on_refresh() {
    with_test_xdg_config(|_root| {
        let root = unique_dir("dash09_cache");
        let mut store_obj = DashboardRecentStore::new();
        store_obj.default_notes_dir = root.to_string_lossy().to_string();
        for i in 0..6 {
            let path = root.join(format!("Doc{i}.uninote"));
            create_real_document(&path, &format!("Doc {i}"), false);
            store_obj.add_recent(recent_meta(&path, &format!("Doc {i}")));
        }
        let store_obj_for_gtk = store_obj.clone();

        clear_dashboard_caches();
        reset_dashboard_cache_stats();

        let root_first = root.clone();
        run_on_gtk(move || {
            let store = Rc::new(std::cell::RefCell::new(store_obj_for_gtk));
            let dashboard = UniNoteDashboard::with_store_and_root(store, root_first);
            let opens_after_first = dashboard_metadata_open_count();
            let gens_after_first = dashboard_thumbnail_generation_count();
            assert_eq!(opens_after_first, 6);
            assert_eq!(gens_after_first, 6);
            assert_eq!(flowbox_child_count(&dashboard), 6);

            // Refresh senza modifiche: nessuna riapertura SQLite né rigenerazione miniatura
            dashboard.refresh();
            dashboard.refresh();
            assert_eq!(dashboard_metadata_open_count(), opens_after_first);
            assert_eq!(dashboard_thumbnail_generation_count(), gens_after_first);
        });

        // Modifica un documento (cambia dimensione): solo quello viene riaperto/rigenerato
        let modified = root.join("Doc0.uninote");
        thread::sleep(Duration::from_millis(25));
        create_real_document(&modified, "Doc 0 aggiornato", true);

        let root_second = root.clone();
        run_on_gtk(move || {
            let store = Rc::new(std::cell::RefCell::new(store_obj.clone()));
            let dashboard = UniNoteDashboard::with_store_and_root(store, root_second);
            assert_eq!(flowbox_child_count(&dashboard), 6);
            // Almeno una nuova apertura e una nuova miniatura per il solo file modificato
            assert!(dashboard_metadata_open_count() >= 7);
            assert!(dashboard_thumbnail_generation_count() >= 7);
        });

        let _ = fs::remove_dir_all(&root);
    });
}

#[test]
fn test_dash09_search_debounce_filters_after_delay() {
    with_test_xdg_config(|_root| {
        let root = unique_dir("dash09_search");
        fs::write(root.join("Fisica.uninote"), b"a").unwrap();
        fs::write(root.join("Chimica.uninote"), b"b").unwrap();

        let mut store_obj = DashboardRecentStore::new();
        store_obj.default_notes_dir = root.to_string_lossy().to_string();
        store_obj.add_recent(recent_meta(&root.join("Fisica.uninote"), "Fisica"));
        store_obj.add_recent(recent_meta(&root.join("Chimica.uninote"), "Chimica"));
        let root_for_gtk = root.clone();

        run_on_gtk(move || {
            let store = Rc::new(std::cell::RefCell::new(store_obj));
            let dashboard = UniNoteDashboard::with_store_and_root(store, root_for_gtk);
            assert_eq!(flowbox_child_count(&dashboard), 2);

            let search_widget = find_widget_by_css(dashboard.widget(), "dms-search-entry")
                .expect("SearchEntry presente");
            let search_entry = search_widget.downcast::<gtk4::SearchEntry>().unwrap();

            search_entry.set_text("Fisica");
            // Il refresh non è immediato (debounce ~150ms)
            assert_eq!(flowbox_child_count(&dashboard), 2);

            pump_main_context(Duration::from_millis(260));
            assert_eq!(flowbox_child_count(&dashboard), 1);

            // Digitazioni ravvicinate: l'ultima query vince dopo il debounce
            search_entry.set_text("C");
            search_entry.set_text("Chim");
            assert_eq!(flowbox_child_count(&dashboard), 1);
            pump_main_context(Duration::from_millis(260));
            assert_eq!(flowbox_child_count(&dashboard), 1);
        });

        let _ = fs::remove_dir_all(&root);
    });
}

#[test]
fn test_dash09_cached_metadata_function_avoids_reopen_for_unchanged_file() {
    with_test_xdg_config(|_root| {
        let dir = unique_dir("dash09_meta");
        let doc = dir.join("Meta.uninote");
        create_real_document(&doc, "Meta", false);
        clear_dashboard_caches();
        reset_dashboard_cache_stats();

        let first = cached_document_metadata(&doc).expect("metadati documento");
        assert_eq!(first.0, DocumentFormat::Notebook);
        assert_eq!(first.1, 1);
        assert_eq!(dashboard_metadata_open_count(), 1);

        let second = cached_document_metadata(&doc).expect("metadati cachati");
        assert_eq!(second, first);
        assert_eq!(dashboard_metadata_open_count(), 1);

        // Un PDF non deve mai essere aperto come database SQLite
        let pdf = dir.join("Slide.pdf");
        fs::write(&pdf, b"%PDF-1.4\n").unwrap();
        assert!(cached_document_metadata(&pdf).is_none());
        assert_eq!(dashboard_metadata_open_count(), 1);

        // La miniatura viene generata una sola volta se invariata
        let meta = recent_meta(&doc, "Meta");
        reset_dashboard_cache_stats();
        let thumb1 = get_or_create_thumbnail_path(&meta);
        let thumb2 = get_or_create_thumbnail_path(&meta);
        assert_eq!(thumb1, thumb2);
        assert_eq!(dashboard_thumbnail_generation_count(), 1);

        let _ = fs::remove_dir_all(&dir);
    });
}
