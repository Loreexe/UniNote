//! Test mirati per finding Medi/Bassi area app-dashboard:
//! DASH-10..16, IMG-01..03, ICON-01/02, CSS-01/02.

use gtk4::cairo::{Context, Format, ImageSurface};
use gtk4::prelude::*;
use std::cell::RefCell;
use std::fs;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{mpsc, OnceLock};
use std::thread;
use std::time::{Duration, Instant, SystemTime};

use uninote_app::dashboard::{
    cached_document_metadata, cleanup_stale_thumbnails, clear_dashboard_caches,
    dashboard_thumbnail_generation_count, document_drag_content_provider, duplicate_document_file,
    get_or_create_thumbnail_path, is_drop_source_document, remove_thumbnails_for_document,
    render_document_thumbnail, reset_dashboard_cache_stats, sanitize_folder_name,
    thumbnail_cache_dir, UniNoteDashboard, UNINOTE_DOCUMENT_MIME,
};
use uninote_app::image_cache::{ImageCacheManager, MAX_IMAGE_BYTES, MAX_IMAGE_DIMENSION};
use uninote_app::preferences::{DashboardRecentStore, RecentDocumentMeta};
use uninote_core::model::DocumentFormat;
use uninote_storage::DocumentStore;

static COUNTER: AtomicU64 = AtomicU64::new(50_000);

fn unique_path(prefix: &str) -> PathBuf {
    let id = COUNTER.fetch_add(1, Ordering::SeqCst);
    let mut p = std::env::temp_dir();
    p.push(format!(
        "uninote_dash_med_{}_{}_{}",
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

fn init_test_env() -> &'static PathBuf {
    static ROOT: OnceLock<PathBuf> = OnceLock::new();
    ROOT.get_or_init(|| {
        let base = unique_dir("xdg");
        let config = base.join("config");
        let cache = base.join("cache");
        fs::create_dir_all(&config).unwrap();
        fs::create_dir_all(&cache).unwrap();
        std::env::set_var("XDG_CONFIG_HOME", &config);
        std::env::set_var("XDG_CACHE_HOME", &cache);
        base
    })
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

fn sidecar(path: &Path, suffix: &str) -> PathBuf {
    let mut os = path.as_os_str().to_os_string();
    os.push(suffix);
    PathBuf::from(os)
}

fn create_small_png(width: i32, height: i32) -> Vec<u8> {
    let surface = ImageSurface::create(Format::ARgb32, width, height).unwrap();
    let cr = Context::new(&surface).unwrap();
    cr.set_source_rgb(0.2, 0.6, 0.9);
    let _ = cr.paint();
    drop(cr);
    let mut bytes = Vec::new();
    surface.write_to_png(&mut bytes).unwrap();
    bytes
}

struct GtkHarness {
    sender: mpsc::Sender<Box<dyn FnOnce() + Send>>,
}

static GTK_HARNESS: OnceLock<GtkHarness> = OnceLock::new();

fn run_on_gtk<F, R>(f: F) -> R
where
    F: FnOnce() -> R + Send + 'static,
    R: Send + 'static,
{
    let _ = init_test_env();
    let harness = GTK_HARNESS.get_or_init(|| {
        let (tx, rx) = mpsc::channel::<Box<dyn FnOnce() + Send>>();
        thread::Builder::new()
            .name("gtk-dashboard-medium".into())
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

// ============================================================================
// DASH-10: nome file miniatura troncato e sempre creabile
// ============================================================================

#[test]
fn test_dash10_long_and_emoji_titles_create_valid_short_thumbnail_filename() {
    let _ = init_test_env();
    for (idx, title) in [
        "A".repeat(500),
        "🚀✨📚".repeat(200),
        "punteggiatura!!!***///".repeat(100),
    ]
    .into_iter()
    .enumerate()
    {
        let meta = recent_meta(&unique_path(&format!("dash10_{idx}")), &title);
        let thumb = get_or_create_thumbnail_path(&meta);
        let name = thumb.file_name().unwrap().to_string_lossy().to_string();
        assert!(
            name.len() <= 255,
            "thumbnail filename must fit filesystem limit: {} bytes",
            name.len()
        );
        assert!(thumb.exists(), "thumbnail must actually be generated");
        let bytes = fs::read(&thumb).unwrap();
        assert_eq!(&bytes[0..8], b"\x89PNG\r\n\x1a\n");
        let _ = fs::remove_file(&thumb);
    }
}

// ============================================================================
// DASH-11: scrittura atomica, invalidazione, failure cache e pulizia
// ============================================================================

#[test]
fn test_dash11_atomic_thumbnail_write_and_failure_cache() {
    let _ = init_test_env();
    let doc = uninote_core::Document::new_notebook("Atomica");
    let target = unique_path("dash11_atomic").with_extension("png");
    render_document_thumbnail(&doc, &target).expect("render thumbnail");
    assert!(target.exists());
    // Riscrittura su file esistente: contenuto valido e nessun temporaneo residuo.
    render_document_thumbnail(&doc, &target).expect("overwrite thumbnail");
    let bytes = fs::read(&target).unwrap();
    assert_eq!(&bytes[0..8], b"\x89PNG\r\n\x1a\n");
    let parent = target.parent().unwrap();
    let leftovers: Vec<_> = fs::read_dir(parent)
        .unwrap()
        .flatten()
        .filter(|e| {
            let n = e.file_name().to_string_lossy().to_string();
            n.starts_with(".uninote_dash_med_dash11_atomic") && n.contains(".thumb-")
        })
        .collect();
    assert!(
        leftovers.is_empty(),
        "temporary thumbnail must be cleaned up"
    );

    // Fallimento di pubblicazione (target è una directory): errore e nessun file parziale.
    let bad_target = unique_path("dash11_bad_target");
    fs::create_dir_all(&bad_target).unwrap();
    assert!(render_document_thumbnail(&doc, &bad_target).is_err());
    assert!(bad_target.is_dir());
    let _ = fs::remove_dir_all(&bad_target);
    let _ = fs::remove_file(&target);

    // Fallimento persistente: niente retry continuo a ogni refresh.
    let bad_meta = recent_meta(&unique_path("dash11_fail"), "Fallita");
    let bad_thumb = get_or_create_thumbnail_path(&bad_meta);
    let _ = fs::remove_file(&bad_thumb);
    fs::create_dir_all(&bad_thumb).unwrap();
    clear_dashboard_caches();
    reset_dashboard_cache_stats();
    let _ = get_or_create_thumbnail_path(&bad_meta);
    let _ = get_or_create_thumbnail_path(&bad_meta);
    let _ = get_or_create_thumbnail_path(&bad_meta);
    assert_eq!(
        dashboard_thumbnail_generation_count(),
        1,
        "a failed thumbnail generation must be cached to avoid retries"
    );
    let _ = fs::remove_dir_all(&bad_thumb);
}

#[test]
fn test_dash11_corrupted_thumbnail_regenerated_and_orphans_cleaned() {
    let _ = init_test_env();
    let doc_path = unique_path("dash11_doc");
    fs::write(&doc_path, b"not sqlite").unwrap();
    let meta = recent_meta(&doc_path, "Documento Test");
    let thumb = get_or_create_thumbnail_path(&meta);
    assert!(thumb.exists());
    // Corruzione del PNG: deve essere rigenerato.
    fs::write(&thumb, b"corrotto").unwrap();
    reset_dashboard_cache_stats();
    let thumb2 = get_or_create_thumbnail_path(&meta);
    assert_eq!(thumb, thumb2);
    assert_eq!(dashboard_thumbnail_generation_count(), 1);
    let bytes = fs::read(&thumb).unwrap();
    assert_eq!(&bytes[0..8], b"\x89PNG\r\n\x1a\n");

    // Rimozione su delete/rename.
    assert!(remove_thumbnails_for_document(&doc_path) >= 1);
    assert!(!thumb.exists());

    // Pulizia TTL delle miniature orfane.
    fs::create_dir_all(thumbnail_cache_dir()).unwrap();
    let stale = thumbnail_cache_dir().join("uninote_stale_thumb_test.png");
    fs::write(&stale, create_small_png(4, 4)).unwrap();
    let file = fs::File::options().write(true).open(&stale).unwrap();
    file.set_times(fs::FileTimes::new().set_modified(SystemTime::UNIX_EPOCH))
        .unwrap();
    drop(file);
    assert!(cleanup_stale_thumbnails(Duration::from_secs(3600)) >= 1);
    assert!(!stale.exists());

    let _ = fs::remove_file(&doc_path);
}

#[test]
fn test_dash11_wal_sidecar_change_invalidates_thumbnail() {
    let _ = init_test_env();
    let doc_path = unique_path("dash11_wal").with_extension("uninote");
    fs::write(&doc_path, b"not sqlite").unwrap();
    let meta = recent_meta(&doc_path, "WAL");
    let thumb = get_or_create_thumbnail_path(&meta);
    assert!(thumb.exists());
    thread::sleep(Duration::from_millis(20));
    let wal = sidecar(&doc_path, "-wal");
    fs::write(&wal, b"wal-modified").unwrap();
    reset_dashboard_cache_stats();
    let _ = get_or_create_thumbnail_path(&meta);
    assert_eq!(
        dashboard_thumbnail_generation_count(),
        1,
        "WAL modification must invalidate cached thumbnail"
    );
    let _ = fs::remove_file(&wal);
    let _ = fs::remove_file(&thumb);
    let _ = fs::remove_file(&doc_path);
}

// ============================================================================
// DASH-12: duplicazione sicura con titolo malevolo
// ============================================================================

#[test]
fn test_dash12_duplicate_sanitizes_malicious_title_and_never_escapes() {
    let parent = unique_dir("dash12_parent");
    let src = parent.join("Originale.uninote");
    fs::write(&src, b"contenuto").unwrap();
    let (title, dup) =
        duplicate_document_file(&src, &parent, "../../evil/../../brutto\\nome").unwrap();
    assert!(!title.contains('/') && !title.contains('\\'));
    assert!(!title.starts_with('.') && !title.ends_with('.'));
    assert_eq!(dup.parent(), Some(parent.as_path()));
    assert!(dup.exists());
    assert_eq!(fs::read(&dup).unwrap(), b"contenuto");

    let (_, dup2) = duplicate_document_file(&src, &parent, "Originale").unwrap();
    assert_ne!(dup, dup2);
    assert!(dup2.exists());
    let _ = fs::remove_dir_all(&parent);
}

// ============================================================================
// DASH-13: drag&drop solo documenti gestiti e MIME dedicato
// ============================================================================

#[test]
fn test_dash13_drop_source_validation_and_custom_mime() {
    let _ = init_test_env();
    let root = unique_dir("dash13_root");
    let outside = unique_dir("dash13_outside");
    let doc = root.join("Nota.uninote");
    fs::write(&doc, b"x").unwrap();
    let pdf = outside.join("Dispensa.pdf");
    fs::write(&pdf, b"%PDF-1.4\n").unwrap();
    let png = root.join("foto.png");
    fs::write(&png, b"png").unwrap();
    let outside_doc = outside.join("Esterno.uninote");
    fs::write(&outside_doc, b"x").unwrap();

    let mut store = DashboardRecentStore::new();
    store.default_notes_dir = root.to_string_lossy().to_string();
    store.add_recent(recent_meta(&pdf, "Dispensa"));
    assert!(is_drop_source_document(&root, &store, &doc));
    assert!(is_drop_source_document(&root, &store, &pdf));
    assert!(!is_drop_source_document(&root, &store, &png));
    assert!(!is_drop_source_document(&root, &store, &outside_doc));
    assert!(!is_drop_source_document(
        &root,
        &store,
        Path::new("/etc/passwd")
    ));

    #[cfg(unix)]
    {
        let link = root.join("Link.uninote");
        std::os::unix::fs::symlink(&outside_doc, &link).unwrap();
        assert!(!is_drop_source_document(&root, &store, &link));
    }

    let formats = document_drag_content_provider(&doc.to_string_lossy()).formats();
    assert!(formats.contain_mime_type(UNINOTE_DOCUMENT_MIME));

    let _ = fs::remove_dir_all(&root);
    let _ = fs::remove_dir_all(&outside);
}

// ============================================================================
// DASH-14: ricerca globale ricorsiva su disco
// ============================================================================

#[test]
fn test_dash14_search_finds_disk_documents_beyond_recent_limit_in_nested_folders() {
    let _ = init_test_env();
    let root = unique_dir("dash14_search");
    let deep = root.join("Corso").join("Modulo").join("Lezione");
    fs::create_dir_all(&deep).unwrap();
    for i in 0..35 {
        fs::write(root.join(format!("Vecchio_{i:02}.uninote")), b"x").unwrap();
    }
    let target = deep.join("Tesi_42.uninote");
    fs::write(&target, b"x").unwrap();

    let root_for_gtk = root.clone();
    run_on_gtk(move || {
        let store_obj = DashboardRecentStore::new();
        let store = Rc::new(RefCell::new(store_obj));
        let dashboard = UniNoteDashboard::with_store_and_root(store, root_for_gtk);
        let search_widget = find_widget_by_css(dashboard.widget(), "dms-search-entry")
            .expect("SearchEntry presente");
        let search_entry = search_widget.downcast::<gtk4::SearchEntry>().unwrap();
        search_entry.set_text("Tesi_42");
        pump_main_context(Duration::from_millis(300));
        assert_eq!(flowbox_child_count(&dashboard), 1);
        assert!(find_label_with_text(dashboard.widget(), "Tesi_42"));
    });
    let _ = fs::remove_dir_all(&root);
}

// ============================================================================
// DASH-15: sanitizzazione cartelle (nomi nascosti, controlli, UTF-8)
// ============================================================================

#[test]
fn test_dash15_sanitize_folder_name_hidden_control_and_utf8_limits() {
    assert!(sanitize_folder_name(".hidden").is_err());
    assert!(sanitize_folder_name("..nascosta").is_err());
    assert!(sanitize_folder_name("nome\nriga").is_err());
    assert!(sanitize_folder_name("nome\tcon\ttab").is_err());
    assert!(sanitize_folder_name("cartella.").is_err());
    assert!(sanitize_folder_name("cartella ").is_ok());

    let ok_utf8 = "è".repeat(100); // 200 byte UTF-8
    assert_eq!(sanitize_folder_name(&ok_utf8).unwrap(), ok_utf8);
    let too_long_utf8 = "è".repeat(128); // 256 byte UTF-8
    assert!(sanitize_folder_name(&too_long_utf8).is_err());
    assert!(sanitize_folder_name("Analisi 1").is_ok());
}

// ============================================================================
// DASH-16: PDF non trattato come SQLite e badge corretto
// ============================================================================

#[test]
fn test_dash16_pdf_never_opened_as_sqlite_and_shows_pdf_badge() {
    init_test_env();
    let root = unique_dir("dash16_pdf");
    let pdf = root.join("Slide.pdf");
    fs::write(&pdf, b"%PDF-1.4\n%fake\n").unwrap();
    clear_dashboard_caches();
    assert!(cached_document_metadata(&pdf).is_none());
    let meta = recent_meta(&pdf, "Slide");
    let thumb = get_or_create_thumbnail_path(&meta);
    assert!(thumb.exists());
    for suffix in ["-wal", "-shm", "-journal"] {
        assert!(
            !sidecar(&pdf, suffix).exists(),
            "PDF must not create SQLite sidecar {}",
            suffix
        );
    }
    let _ = fs::remove_file(&thumb);

    let root_for_gtk = root.clone();
    run_on_gtk(move || {
        let mut store_obj = DashboardRecentStore::new();
        store_obj.default_notes_dir = root_for_gtk.to_string_lossy().to_string();
        let store = Rc::new(RefCell::new(store_obj));
        let dashboard = UniNoteDashboard::with_store_and_root(store, root_for_gtk);
        assert!(!find_label_with_text(dashboard.widget(), "Quaderno A4"));
        assert!(find_label_with_text(dashboard.widget(), "PDF"));
    });
    for suffix in ["-wal", "-shm", "-journal"] {
        assert!(!sidecar(&pdf, suffix).exists());
    }
    let _ = fs::remove_dir_all(&root);
}

// ============================================================================
// IMG-01: cache negativa
// ============================================================================

#[test]
fn test_img01_negative_cache_avoids_repeated_store_loads() {
    let dir = unique_dir("img01");
    let db = dir.join("store.uninote");
    let store = DocumentStore::open_or_create(&db).unwrap();
    let mut cache = ImageCacheManager::new(8);
    assert!(cache
        .get_or_load_from_store("hash_mancante", &store)
        .is_none());
    assert!(cache
        .get_or_load_from_store("hash_mancante", &store)
        .is_none());
    assert!(cache
        .get_or_load_from_store("hash_mancante", &store)
        .is_none());
    assert_eq!(cache.store_load_count(), 1);
    assert!(cache.is_negative_cached("hash_mancante"));

    // Asset corrotto: stessa negative cache.
    store
        .save_asset("hash_corrotto", "image/png", b"non-un-png")
        .unwrap();
    assert!(cache
        .get_or_load_from_store("hash_corrotto", &store)
        .is_none());
    assert!(cache
        .get_or_load_from_store("hash_corrotto", &store)
        .is_none());
    assert_eq!(cache.store_load_count(), 2);

    // Dopo invalidazione salva un asset valido e lo carica.
    let png = create_small_png(6, 6);
    store.save_asset("hash_valido", "image/png", &png).unwrap();
    cache.mark_negative("hash_valido");
    assert!(cache.is_negative_cached("hash_valido"));
    cache.invalidate("hash_valido");
    let surf = cache.get_or_load_from_store("hash_valido", &store);
    assert!(surf.is_some());
    assert!(!cache.is_negative_cached("hash_valido"));
    drop(store);
    let _ = fs::remove_dir_all(&dir);
}

// ============================================================================
// IMG-02: limiti pixel/byte e budget memoria
// ============================================================================

#[test]
fn test_img02_rejects_oversized_png_header_and_enforces_memory_budget() {
    // PNG fittizio con IHDR 100000x100000: rifiutato prima di ogni allocazione.
    let mut bomb = Vec::new();
    bomb.extend_from_slice(b"\x89PNG\r\n\x1a\n");
    bomb.extend_from_slice(&13u32.to_be_bytes());
    bomb.extend_from_slice(b"IHDR");
    let dims = 100_000u32;
    bomb.extend_from_slice(&dims.to_be_bytes());
    bomb.extend_from_slice(&dims.to_be_bytes());
    bomb.extend_from_slice(&[8, 6, 0, 0, 0]);
    bomb.extend_from_slice(&[0, 0, 0, 0]);
    let mut cache = ImageCacheManager::new(8);
    assert!(cache.insert_from_png_bytes("bomb", &bomb).is_err());
    assert!(cache.insert_from_bytes("bomb", &bomb).is_err());
    assert!(cache.is_empty());

    // Header PNG con lato oltre il massimo ma pochi pixel totali.
    let mut wide = Vec::new();
    wide.extend_from_slice(b"\x89PNG\r\n\x1a\n");
    wide.extend_from_slice(&13u32.to_be_bytes());
    wide.extend_from_slice(b"IHDR");
    wide.extend_from_slice(&(MAX_IMAGE_DIMENSION + 1).to_be_bytes());
    wide.extend_from_slice(&1u32.to_be_bytes());
    wide.extend_from_slice(&[8, 6, 0, 0, 0]);
    wide.extend_from_slice(&[0, 0, 0, 0]);
    assert!(cache.insert_from_png_bytes("wide", &wide).is_err());

    // Payload oltre MAX_IMAGE_BYTES rifiutato senza decodifica (solo controllo lunghezza).
    let too_big = vec![0u8; MAX_IMAGE_BYTES + 1];
    assert!(cache.insert_from_bytes("huge", &too_big).is_err());

    // Budget byte: superfici 256x256 ARGB32 = 262144 byte ciascuna.
    let surface_bytes = 256usize * 256 * 4;
    let budget = surface_bytes * 2 + surface_bytes / 2;
    let mut budget_cache = ImageCacheManager::new_with_memory_budget(16, budget);
    for i in 0..4 {
        let s = ImageSurface::create(Format::ARgb32, 256, 256).unwrap();
        budget_cache.insert(format!("s{i}"), s, 256, 256);
    }
    assert!(budget_cache.bytes_used() <= budget);
    assert_eq!(budget_cache.len(), 2);
    assert_eq!(budget_cache.bytes_used(), surface_bytes * 2);

    // Immagine singola più grande del budget: non entra e non svuota la cache.
    let before = budget_cache.len();
    let before_bytes = budget_cache.bytes_used();
    let huge_surface = ImageSurface::create(Format::ARgb32, 1024, 1024).unwrap();
    budget_cache.insert("too_large", huge_surface, 1024, 1024);
    assert_eq!(budget_cache.len(), before);
    assert_eq!(budget_cache.bytes_used(), before_bytes);
    assert!(!budget_cache.contains("too_large"));
}

// ============================================================================
// IMG-03: update chiave esistente senza eviction e LRU corretta
// ============================================================================

#[test]
fn test_img03_insert_existing_key_does_not_evict_other_entries() {
    let mut cache = ImageCacheManager::new(4);
    for i in 0..4 {
        let s = ImageSurface::create(Format::ARgb32, 8, 8).unwrap();
        cache.insert(format!("k{i}"), s, 8, 8);
    }
    assert_eq!(cache.len(), 4);
    let replacement = ImageSurface::create(Format::ARgb32, 8, 8).unwrap();
    cache.insert("k1", replacement, 8, 8);
    assert_eq!(cache.len(), 4, "replacing an existing key must keep length");
    for i in 0..4 {
        assert!(cache.contains(&format!("k{i}")));
    }
    // Accesso che promuove k0: il nuovo inserimento deve eliminare k2 (più vecchio).
    assert!(cache.get("k0").is_some());
    let s = ImageSurface::create(Format::ARgb32, 8, 8).unwrap();
    cache.insert("k_new", s, 8, 8);
    assert!(cache.contains("k0"));
    assert!(cache.contains("k1"));
    assert!(!cache.contains("k2"));
    assert!(cache.contains("k3"));
    assert!(cache.contains("k_new"));
}

// ============================================================================
// ICON-01: tutte le icone senza panic
// ============================================================================

#[test]
fn test_icon01_all_icon_kinds_draw_cleanly_without_panic() {
    use uninote_app::icons::{draw_icon, IconKind};
    let kinds = [
        IconKind::AppLogo,
        IconKind::Undo,
        IconKind::Redo,
        IconKind::ChevronDown,
        IconKind::ChevronUp,
        IconKind::PenTool,
        IconKind::Eraser,
        IconKind::Highlighter,
        IconKind::Math,
        IconKind::Type,
        IconKind::Line,
        IconKind::Shapes,
        IconKind::Export,
        IconKind::Settings,
        IconKind::ChevronLeft,
        IconKind::ChevronRight,
        IconKind::Page,
        IconKind::Add,
        IconKind::Minus,
        IconKind::PenLine,
        IconKind::Select,
        IconKind::SelectRect,
        IconKind::MoreVertical,
        IconKind::Edit,
        IconKind::Copy,
        IconKind::Trash,
        IconKind::Folder,
        IconKind::FolderPlus,
        IconKind::FolderOpen,
        IconKind::Cloud,
        IconKind::LaserPointer,
    ];
    for kind in kinds {
        let surface = ImageSurface::create(Format::ARgb32, 32, 32).unwrap();
        let cr = Context::new(&surface).unwrap();
        draw_icon(kind, &cr, 32.0, 32.0, (1.0, 1.0, 1.0, 1.0));
        assert!(cr.status().is_ok(), "Cairo error for {kind:?}");
        drop(cr);
        let output = ImageSurface::create(Format::ARgb32, 1, 1).unwrap();
        let cr = Context::new(&output).unwrap();
        draw_icon(kind, &cr, f64::NAN, 32.0, (1.0, 1.0, 1.0, 1.0));
        draw_icon(kind, &cr, 32.0, f64::INFINITY, (1.0, 1.0, 1.0, 1.0));
        assert!(
            cr.status().is_ok(),
            "Invalid size mutated Cairo for {kind:?}"
        );
    }
}
