use crate::icons::{create_icon, IconKind};
use crate::preferences::{
    next_available_note_path_in_dir, DashboardRecentStore, RecentDocumentMeta,
};
use gtk4::cairo::{Context, Format, ImageSurface};
use gtk4::gdk;
use gtk4::gio;
use gtk4::glib;
use gtk4::prelude::*;
use gtk4::{
    Align, Box as GtkBox, Button, DragSource, DropTarget, Entry, FileDialog, FlowBox, FlowBoxChild,
    GestureClick, Label, ListBox, ListBoxRow, Orientation, Picture, ScrolledWindow, SearchEntry,
    Window,
};
use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, MutexGuard, OnceLock};
use std::time::{Duration, SystemTime};
use uninote_core::model::{DocumentFormat, PageBackground, MAX_BACKGROUND_LINES};
use uninote_core::platform::PathsProvider;

/// Durata del debounce applicato alla barra di ricerca della Dashboard.
pub const SEARCH_DEBOUNCE_MS: u64 = 150;
/// Profondità massima esplorata dalla scansione ricorsiva delle sottocartelle.
pub const MAX_FOLDER_SCAN_DEPTH: usize = 32;
/// Numero massimo di sottocartelle raccolte in una singola scansione ricorsiva.
pub const MAX_FOLDER_SCAN_ENTRIES: usize = 10_000;
/// Messaggio univoco per collisioni di nome destinazione (usato per il retry atomico).
const ERR_DESTINATION_EXISTS: &str = "Esiste già un documento con questo nome";

/// Cartella predefinita per la cache delle miniature Cairo.
pub fn thumbnail_cache_dir() -> PathBuf {
    crate::platform::default_paths()
        .app_cache_dir()
        .join("thumbnails")
}

/// Indica se il tema scuro è attivo (default scuro in contesti headless).
pub fn is_dark_theme_active() -> bool {
    if gtk4::is_initialized_main_thread() {
        libadwaita::StyleManager::default().is_dark()
    } else {
        true
    }
}

fn lock_or_recover<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn path_with_suffix(path: &Path, suffix: &str) -> PathBuf {
    let mut os = path.as_os_str().to_os_string();
    os.push(suffix);
    PathBuf::from(os)
}

fn document_sidecars(path: &Path) -> [PathBuf; 3] {
    [
        path_with_suffix(path, "-wal"),
        path_with_suffix(path, "-shm"),
        path_with_suffix(path, "-journal"),
    ]
}

/// Impronta leggera del documento e del relativo WAL per invalidare le cache solo su modifica reale.
#[derive(Clone, Debug, PartialEq, Eq)]
struct FileStamp {
    modified: Option<SystemTime>,
    len: u64,
    wal_modified: Option<SystemTime>,
    wal_len: u64,
}

fn file_stamp(path: &Path) -> Option<FileStamp> {
    let metadata = fs::metadata(path).ok()?;
    let wal_metadata = fs::metadata(path_with_suffix(path, "-wal")).ok();
    Some(FileStamp {
        modified: metadata.modified().ok(),
        len: metadata.len(),
        wal_modified: wal_metadata.as_ref().and_then(|m| m.modified().ok()),
        wal_len: wal_metadata.as_ref().map(|m| m.len()).unwrap_or(0),
    })
}

fn newest_document_mtime(path: &Path) -> Option<SystemTime> {
    let main = fs::metadata(path).and_then(|m| m.modified()).ok();
    let wal = fs::metadata(path_with_suffix(path, "-wal"))
        .and_then(|m| m.modified())
        .ok();
    match (main, wal) {
        (Some(a), Some(b)) => Some(a.max(b)),
        (Some(a), None) => Some(a),
        (None, Some(b)) => Some(b),
        (None, None) => None,
    }
}

/// Verifica l'header SQLite senza aprire una connessione (evita di trattare PDF/testo come DB).
fn is_sqlite_database(path: &Path) -> bool {
    use std::io::Read;
    let Ok(mut file) = fs::File::open(path) else {
        return false;
    };
    let mut header = [0u8; 16];
    file.read_exact(&mut header).is_ok() && &header == b"SQLite format 3\0"
}

fn is_pdf_path(path: &Path) -> bool {
    path.extension()
        .and_then(|ext| ext.to_str())
        .map(|ext| ext.eq_ignore_ascii_case("pdf"))
        .unwrap_or(false)
}

fn format_cache_code(format: DocumentFormat) -> u8 {
    match format {
        DocumentFormat::Notebook => 0,
        DocumentFormat::Whiteboard => 1,
    }
}

#[derive(Clone)]
struct CachedDocumentMetadata {
    stamp: FileStamp,
    format: DocumentFormat,
    page_count: usize,
}

const PNG_SIGNATURE: &[u8; 8] = b"\x89PNG\r\n\x1a\n";

#[derive(Clone, PartialEq, Eq)]
struct ThumbnailCacheEntry {
    stamp: Option<FileStamp>,
    title: String,
    format_code: u8,
    is_dark: bool,
    valid: bool,
}

static DOC_METADATA_CACHE: OnceLock<Mutex<HashMap<PathBuf, CachedDocumentMetadata>>> =
    OnceLock::new();
static THUMBNAIL_STATE_CACHE: OnceLock<Mutex<HashMap<PathBuf, ThumbnailCacheEntry>>> =
    OnceLock::new();
static METADATA_OPEN_COUNT: AtomicU64 = AtomicU64::new(0);
static THUMBNAIL_GENERATION_COUNT: AtomicU64 = AtomicU64::new(0);

fn metadata_cache() -> &'static Mutex<HashMap<PathBuf, CachedDocumentMetadata>> {
    DOC_METADATA_CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

fn thumbnail_state_cache() -> &'static Mutex<HashMap<PathBuf, ThumbnailCacheEntry>> {
    THUMBNAIL_STATE_CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

/// Azzera i contatori diagnostici usati dai test di caching/performance.
pub fn reset_dashboard_cache_stats() {
    METADATA_OPEN_COUNT.store(0, Ordering::Relaxed);
    THUMBNAIL_GENERATION_COUNT.store(0, Ordering::Relaxed);
}

/// Numero di aperture dello store SQLite eseguite per leggere i metadati dei documenti.
pub fn dashboard_metadata_open_count() -> u64 {
    METADATA_OPEN_COUNT.load(Ordering::Relaxed)
}

/// Numero di generazioni effettive di miniature eseguite dalla Dashboard.
pub fn dashboard_thumbnail_generation_count() -> u64 {
    THUMBNAIL_GENERATION_COUNT.load(Ordering::Relaxed)
}

/// Svuota le cache in memoria di metadati e miniature (utile nei test).
pub fn clear_dashboard_caches() {
    lock_or_recover(metadata_cache()).clear();
    lock_or_recover(thumbnail_state_cache()).clear();
}

/// Legge formato e numero pagine memorizzandoli in cache; riapre SQLite solo se l'impronta cambia.
pub fn cached_document_metadata(path: &Path) -> Option<(DocumentFormat, usize)> {
    if is_pdf_path(path) {
        return None;
    }
    let stamp = file_stamp(path)?;
    {
        let cache = lock_or_recover(metadata_cache());
        if let Some(entry) = cache.get(path) {
            if entry.stamp == stamp {
                return Some((entry.format, entry.page_count));
            }
        }
    }
    if !is_sqlite_database(path) {
        return None;
    }
    METADATA_OPEN_COUNT.fetch_add(1, Ordering::Relaxed);
    let result = {
        let store = uninote_storage::DocumentStore::open_or_create(path).ok()?;
        let doc = store.load_document().ok()?;
        (doc.format, doc.pages.len())
    };
    // Ricalcola l'impronta dopo la chiusura dello store: l'apertura può consolidare/rimuovere
    // il WAL e cambiare i metadati dei sidecar senza che il contenuto sia cambiato.
    let post_stamp = file_stamp(path).unwrap_or(stamp);
    let mut cache = lock_or_recover(metadata_cache());
    if cache.len() >= 1024 {
        cache.clear();
    }
    cache.insert(
        path.to_path_buf(),
        CachedDocumentMetadata {
            stamp: post_stamp,
            format: result.0,
            page_count: result.1,
        },
    );
    Some(result)
}

fn sanitize_thumbnail_title(title: &str) -> String {
    let mut out = String::new();
    for ch in title.chars() {
        let mapped = if ch.is_alphanumeric() { ch } else { '_' };
        if out.len() + mapped.len_utf8() > 64 {
            break;
        }
        out.push(mapped);
    }
    if out.is_empty() {
        out.push_str("documento");
    }
    out
}

fn thumbnail_hash_for_path(file_path: &str) -> u64 {
    use std::collections::hash_map::DefaultHasher;
    use std::hash::{Hash, Hasher};
    let mut hasher = DefaultHasher::new();
    file_path.hash(&mut hasher);
    hasher.finish()
}

fn thumbnail_path_for_hash(
    cache_dir: &Path,
    sanitized_title: &str,
    file_hash: u64,
    is_dark: bool,
) -> PathBuf {
    let theme_suffix = if is_dark { "dark" } else { "light" };
    cache_dir.join(format!(
        "{}_{:x}_{}.png",
        sanitized_title, file_hash, theme_suffix
    ))
}

fn thumbnail_path_for_meta(meta: &RecentDocumentMeta) -> PathBuf {
    let cache_dir = thumbnail_cache_dir();
    let sanitized_title = sanitize_thumbnail_title(&meta.title);
    let file_hash = thumbnail_hash_for_path(&meta.file_path);
    thumbnail_path_for_hash(
        &cache_dir,
        &sanitized_title,
        file_hash,
        is_dark_theme_active(),
    )
}

fn is_valid_png_file(path: &Path) -> bool {
    use std::io::Read;
    let Ok(meta) = fs::metadata(path) else {
        return false;
    };
    if !meta.is_file() || meta.len() < PNG_SIGNATURE.len() as u64 {
        return false;
    }
    let Ok(mut file) = fs::File::open(path) else {
        return false;
    };
    let mut sig = [0u8; 8];
    file.read_exact(&mut sig).is_ok() && &sig == PNG_SIGNATURE
}

fn remove_state_entries_for_thumbnail(thumb_path: &Path) {
    let mut cache = lock_or_recover(thumbnail_state_cache());
    cache.remove(thumb_path);
}

fn thumbnail_matches_document_path(file_name: &str, hash_suffix: &str) -> bool {
    file_name.ends_with(&format!("{hash_suffix}dark.png"))
        || file_name.ends_with(&format!("{hash_suffix}light.png"))
}

/// Rimuove tutte le miniature (entrambi i temi) associate a un percorso documento.
pub fn remove_thumbnails_for_document(file_path: &Path) -> usize {
    let cache_dir = thumbnail_cache_dir();
    let Ok(entries) = fs::read_dir(&cache_dir) else {
        return 0;
    };
    let hash_suffix = format!(
        "_{:x}_",
        thumbnail_hash_for_path(&file_path.to_string_lossy())
    );
    let mut removed = 0usize;
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().to_string();
        if thumbnail_matches_document_path(&name, &hash_suffix) {
            let path = entry.path();
            if fs::remove_file(&path).is_ok() {
                remove_state_entries_for_thumbnail(&path);
                removed += 1;
            }
        }
    }
    removed
}

/// Rimuove dalla cache su disco le miniature più vecchie di `max_age`.
pub fn cleanup_stale_thumbnails(max_age: Duration) -> usize {
    let cache_dir = thumbnail_cache_dir();
    let Ok(entries) = fs::read_dir(&cache_dir) else {
        return 0;
    };
    let now = SystemTime::now();
    let mut removed = 0usize;
    for entry in entries.flatten() {
        let path = entry.path();
        if path.extension().and_then(|e| e.to_str()) != Some("png") {
            continue;
        }
        let Ok(meta) = entry.metadata() else {
            continue;
        };
        let stale = meta
            .modified()
            .ok()
            .and_then(|modified| now.duration_since(modified).ok())
            .map(|age| age > max_age)
            .unwrap_or(false);
        if stale && fs::remove_file(&path).is_ok() {
            remove_state_entries_for_thumbnail(&path);
            removed += 1;
        }
    }
    removed
}

fn maybe_cleanup_stale_thumbnails() {
    static LAST_GC: OnceLock<Mutex<Option<std::time::Instant>>> = OnceLock::new();
    let now = std::time::Instant::now();
    let mut guard = lock_or_recover(LAST_GC.get_or_init(|| Mutex::new(None)));
    if matches!(*guard, Some(last) if now.duration_since(last) < Duration::from_secs(3600)) {
        return;
    }
    *guard = Some(now);
    drop(guard);
    let _ = cleanup_stale_thumbnails(Duration::from_secs(7 * 24 * 3600));
}

/// Genera o restituisce il percorso della miniatura PNG associata al documento.
/// La generazione avviene solo se la miniatura manca/corrotta o documento/WAL sono cambiati.
pub fn get_or_create_thumbnail_path(meta: &RecentDocumentMeta) -> PathBuf {
    maybe_cleanup_stale_thumbnails();
    let thumb_path = thumbnail_path_for_meta(meta);
    let is_dark = is_dark_theme_active();
    let current_stamp = file_stamp(Path::new(&meta.file_path));
    let cache_entry = ThumbnailCacheEntry {
        stamp: current_stamp,
        title: meta.title.clone(),
        format_code: format_cache_code(meta.format),
        is_dark,
        valid: true,
    };
    {
        let cache = lock_or_recover(thumbnail_state_cache());
        if let Some(cached) = cache.get(&thumb_path) {
            let same_state = cached.stamp == cache_entry.stamp
                && cached.title == cache_entry.title
                && cached.format_code == cache_entry.format_code
                && cached.is_dark == cache_entry.is_dark;
            if same_state {
                // Un fallimento persistente viene memorizzato per lo stesso stato del documento
                // per evitare retry continui a ogni refresh; se la miniatura è valida la si riusa.
                if !cached.valid {
                    return thumb_path;
                }
                if is_valid_png_file(&thumb_path) {
                    return thumb_path;
                }
            }
        }
    }

    let needs_generation = if !is_valid_png_file(&thumb_path) {
        true
    } else {
        let doc_mtime = newest_document_mtime(Path::new(&meta.file_path));
        let thumb_mtime = fs::metadata(&thumb_path).and_then(|m| m.modified()).ok();
        match (doc_mtime, thumb_mtime) {
            (Some(dm), Some(tm)) => dm > tm,
            _ => true,
        }
    };

    if needs_generation {
        THUMBNAIL_GENERATION_COUNT.fetch_add(1, Ordering::Relaxed);
        let p = Path::new(&meta.file_path);
        let rendered_real = if p.exists() && !is_pdf_path(p) && is_sqlite_database(p) {
            // Limite residuo: uninote-storage non espone ancora un open read-only, quindi
            // l'apertura avviene solo su cache miss e non a ogni refresh/tasto di ricerca.
            // La generazione resta sincrona solo al primo accesso o dopo modifica.
            if let Ok(store) = uninote_storage::DocumentStore::open_or_create(p) {
                if let Ok(doc) = store.load_document() {
                    render_document_thumbnail_with_store(&doc, &thumb_path, Some(&store)).is_ok()
                } else {
                    false
                }
            } else {
                false
            }
        } else {
            false
        };

        if !rendered_real {
            let _ = render_cairo_thumbnail(&meta.title, meta.format, &thumb_path);
        }
    }
    let valid = is_valid_png_file(&thumb_path);
    {
        let mut cache = lock_or_recover(thumbnail_state_cache());
        if cache.len() >= 1024 {
            cache.clear();
        }
        let post_entry = ThumbnailCacheEntry {
            stamp: file_stamp(Path::new(&meta.file_path)).or(cache_entry.stamp),
            title: cache_entry.title,
            format_code: cache_entry.format_code,
            is_dark: cache_entry.is_dark,
            valid,
        };
        cache.insert(thumb_path.clone(), post_entry);
    }
    thumb_path
}

/// Rigenera immediatamente e in modo sincrono la miniatura per il documento corrente.
pub fn update_document_thumbnail_now(
    meta: &RecentDocumentMeta,
    doc: &uninote_core::Document,
    store: Option<&uninote_storage::DocumentStore>,
) -> PathBuf {
    let thumb_path = thumbnail_path_for_meta(meta);
    THUMBNAIL_GENERATION_COUNT.fetch_add(1, Ordering::Relaxed);
    let _ = render_document_thumbnail_with_store(doc, &thumb_path, store);
    let valid = is_valid_png_file(&thumb_path);
    {
        let mut cache = lock_or_recover(thumbnail_state_cache());
        cache.insert(
            thumb_path.clone(),
            ThumbnailCacheEntry {
                stamp: file_stamp(Path::new(&meta.file_path)),
                title: meta.title.clone(),
                format_code: format_cache_code(meta.format),
                is_dark: is_dark_theme_active(),
                valid,
            },
        );
    }
    thumb_path
}

/// Restituisce l'etichetta testuale del badge DMS per il formato documento specificato.
pub fn format_badge_label(format: DocumentFormat) -> &'static str {
    match format {
        DocumentFormat::Notebook => "Quaderno A4",
        DocumentFormat::Whiteboard => "Lavagna Infinita",
    }
}

/// Mostra una finestra di dialogo modale di conferma per azioni distruttive o conferme DMS.
pub fn show_confirmation_dialog<F>(
    parent: Option<&Window>,
    title: &str,
    message: &str,
    confirm_label: &str,
    is_destructive: bool,
    on_confirm: F,
) where
    F: FnOnce() + 'static,
{
    let dlg = Window::builder()
        .title(title)
        .modal(true)
        .default_width(400)
        .default_height(160)
        .css_classes(["uninote-dialog", "dms-dialog"])
        .build();

    if !libadwaita::StyleManager::default().is_dark() {
        dlg.add_css_class("light-theme");
    }

    if let Some(p) = parent {
        dlg.set_transient_for(Some(p));
    }

    let dlg_box = GtkBox::builder()
        .orientation(Orientation::Vertical)
        .spacing(14)
        .margin_start(20)
        .margin_end(20)
        .margin_top(20)
        .margin_bottom(20)
        .build();

    let lbl = Label::builder()
        .label(message)
        .wrap(true)
        .xalign(0.0)
        .css_classes(["dim-label"])
        .build();
    dlg_box.append(&lbl);

    let act_box = GtkBox::builder()
        .orientation(Orientation::Horizontal)
        .spacing(10)
        .halign(Align::End)
        .build();

    let btn_cancel = Button::builder()
        .label("Annulla")
        .css_classes(["dms-dialog-btn"])
        .build();

    let confirm_builder = Button::builder().label(confirm_label);
    let btn_confirm = if is_destructive {
        confirm_builder
            .css_classes(["destructive-action", "dms-btn-primary"])
            .build()
    } else {
        confirm_builder
            .css_classes(["suggested-action", "dms-btn-primary"])
            .build()
    };

    act_box.append(&btn_cancel);
    act_box.append(&btn_confirm);
    dlg_box.append(&act_box);
    dlg.set_child(Some(&dlg_box));

    let dlg_cancel = dlg.clone();
    btn_cancel.connect_clicked(move |_| {
        dlg_cancel.close();
    });

    let dlg_conf = dlg.clone();
    let on_confirm_cell = std::rc::Rc::new(std::cell::RefCell::new(Some(on_confirm)));
    btn_confirm.connect_clicked(move |_| {
        dlg_conf.close();
        if let Some(cb) = on_confirm_cell.borrow_mut().take() {
            cb();
        }
    });

    dlg.present();
}

/// Disegna un tratto della miniatura in un unico path/stroke per ridurre il costo di rendering.
fn draw_thumbnail_stroke(
    cr: &Context,
    stroke: &uninote_stroke::Stroke,
    is_dark: bool,
    min_width: f64,
) {
    if stroke.points.is_empty() {
        return;
    }
    let adapted = crate::canvas::adapt_ink_color(stroke.style.color, is_dark);
    cr.set_source_rgba(adapted.0, adapted.1, adapted.2, adapted.3);
    cr.set_line_cap(gtk4::cairo::LineCap::Round);
    cr.set_line_join(gtk4::cairo::LineJoin::Round);

    if stroke.points.len() == 1 {
        let p = &stroke.points[0];
        cr.arc(
            p.x,
            p.y,
            (p.width / 2.0).max(1.0),
            0.0,
            2.0 * std::f64::consts::PI,
        );
        let _ = cr.fill();
        return;
    }

    let base_width = stroke.style.base_width;
    cr.set_line_width(if base_width.is_finite() && base_width > 0.0 {
        base_width.max(min_width)
    } else {
        min_width
    });
    let first = &stroke.points[0];
    cr.move_to(first.x, first.y);
    for p in stroke.points.iter().skip(1) {
        cr.line_to(p.x, p.y);
    }
    let _ = cr.stroke();
}

/// Genera la miniatura per il documento renderizzando la prima pagina (o fallback a sfondo procedurale).
pub fn render_document_thumbnail(
    doc: &uninote_core::Document,
    output_png: &Path,
) -> Result<(), String> {
    render_document_thumbnail_with_store(doc, output_png, None)
}

/// Genera la miniatura per il documento con supporto opzionale al DocumentStore per caricamento asset.
pub fn render_document_thumbnail_with_store(
    doc: &uninote_core::Document,
    output_png: &Path,
    store: Option<&uninote_storage::DocumentStore>,
) -> Result<(), String> {
    let is_dark = is_dark_theme_active();
    let (w, h) = (240, 340);
    let surface = ImageSurface::create(Format::ARgb32, w, h)
        .map_err(|e| format!("Thumbnail surface error: {:?}", e))?;
    let cr = Context::new(&surface).map_err(|e| format!("Thumbnail context error: {:?}", e))?;

    // Sfondo perimetrale esterno del canvas miniatura conforme al tema
    if is_dark {
        cr.set_source_rgb(0.039, 0.082, 0.102); // Dark Deep Slate (#0A151A)
    } else {
        cr.set_source_rgb(0.910, 0.925, 0.937); // Light Canvas (#E8ECEF)
    }
    cr.rectangle(0.0, 0.0, w as f64, h as f64);
    cr.fill().map_err(|e| format!("{:?}", e))?;

    match doc.format {
        DocumentFormat::Notebook => {
            // Disegna il foglio A4 proporzionato fedele al tema attivo
            let pad = 12.0;
            let paper_w = w as f64 - pad * 2.0;
            let paper_h =
                paper_w * (uninote_core::model::A4_HEIGHT_PT / uninote_core::model::A4_WIDTH_PT);
            let paper_x = pad;
            let paper_y = (h as f64 - paper_h) / 2.0;

            // Ombra
            if is_dark {
                cr.set_source_rgba(0.0, 0.0, 0.0, 0.65);
            } else {
                cr.set_source_rgba(0.0, 0.0, 0.0, 0.14);
            }
            cr.rectangle(paper_x - 1.0, paper_y + 2.0, paper_w + 2.0, paper_h + 2.0);
            let _ = cr.fill();

            // Corpo foglio A4 (Fedele al tema: Dark Deep Slate #172126 o Natural White #FAF9F6)
            if is_dark {
                cr.set_source_rgb(0.090, 0.129, 0.149);
            } else {
                cr.set_source_rgb(0.985, 0.980, 0.965);
            }
            cr.rectangle(paper_x, paper_y, paper_w, paper_h);
            let _ = cr.fill();

            // Bordo foglio
            if is_dark {
                cr.set_source_rgba(0.243, 0.282, 0.306, 0.80);
            } else {
                cr.set_source_rgba(0.0, 0.0, 0.0, 0.12);
            }
            cr.set_line_width(0.8);
            cr.rectangle(paper_x, paper_y, paper_w, paper_h);
            let _ = cr.stroke();

            // Clip all'interno del foglio
            let _ = cr.save();
            cr.rectangle(paper_x, paper_y, paper_w, paper_h);
            cr.clip();

            if let Some(first_page) = doc.pages.first() {
                // Rigatura o quadretti tenui coordinati col tema
                match &first_page.background {
                    PageBackground::Blank => {}
                    PageBackground::Ruled {
                        line_spacing,
                        margin_left,
                    } => {
                        let scale = paper_w / uninote_core::model::A4_WIDTH_PT;
                        let safe_scale = if scale.is_finite() && scale > 0.0 {
                            scale
                        } else {
                            1.0
                        };
                        let spacing_px = (PageBackground::safe_line_spacing(*line_spacing)
                            * safe_scale)
                            .max(0.25);
                        let margin_px = PageBackground::safe_margin_left(*margin_left) * safe_scale;
                        let margin_px = if margin_px.is_finite() {
                            margin_px
                        } else {
                            uninote_core::model::DEFAULT_RULED_MARGIN_LEFT_PT * safe_scale
                        };

                        if is_dark {
                            cr.set_source_rgba(1.0, 0.706, 0.670, 0.35); // Corallo DMS
                        } else {
                            cr.set_source_rgba(0.88, 0.35, 0.35, 0.30);
                        }
                        cr.set_line_width(0.8);
                        cr.move_to(paper_x + margin_px, paper_y);
                        cr.line_to(paper_x + margin_px, paper_y + paper_h);
                        let _ = cr.stroke();

                        if is_dark {
                            cr.set_source_rgba(0.427, 0.824, 1.0, 0.18);
                        } else {
                            cr.set_source_rgba(0.35, 0.50, 0.70, 0.25);
                        }
                        cr.set_line_width(0.6);
                        let mut ly = paper_y + spacing_px * 2.0;
                        let mut drawn = 0usize;
                        while ly < paper_y + paper_h && drawn < MAX_BACKGROUND_LINES {
                            cr.move_to(paper_x, ly);
                            cr.line_to(paper_x + paper_w, ly);
                            ly += spacing_px;
                            drawn += 1;
                        }
                        let _ = cr.stroke();
                    }
                    PageBackground::Grid { grid_size } => {
                        let scale = paper_w / uninote_core::model::A4_WIDTH_PT;
                        let safe_scale = if scale.is_finite() && scale > 0.0 {
                            scale
                        } else {
                            1.0
                        };
                        let raw_grid_px = PageBackground::safe_grid_size(*grid_size) * safe_scale;
                        let grid_px = if raw_grid_px.is_finite() && raw_grid_px > 0.0 {
                            raw_grid_px.clamp(0.25, 4096.0)
                        } else {
                            3.0
                        };
                        if is_dark {
                            cr.set_source_rgba(0.427, 0.824, 1.0, 0.14);
                        } else {
                            cr.set_source_rgba(0.45, 0.60, 0.80, 0.22);
                        }
                        cr.set_line_width(0.5);

                        let mut gx = paper_x + grid_px;
                        let mut drawn = 0usize;
                        while gx < paper_x + paper_w && drawn < MAX_BACKGROUND_LINES {
                            cr.move_to(gx, paper_y);
                            cr.line_to(gx, paper_y + paper_h);
                            gx += grid_px;
                            drawn += 1;
                        }
                        let mut gy = paper_y + grid_px;
                        drawn = 0;
                        while gy < paper_y + paper_h && drawn < MAX_BACKGROUND_LINES {
                            cr.move_to(paper_x, gy);
                            cr.line_to(paper_x + paper_w, gy);
                            gy += grid_px;
                            drawn += 1;
                        }
                        let _ = cr.stroke();
                    }
                    _ => {}
                }

                // Renderizza elementi reali della pagina 1 (tratti e immagini con contrasto adattato)
                let scale = paper_w / uninote_core::model::A4_WIDTH_PT;
                let _ = cr.save();
                cr.translate(paper_x, paper_y);
                cr.scale(scale, scale);

                for item in &first_page.items {
                    match &item.kind {
                        uninote_core::ItemKind::Stroke(stroke) => {
                            draw_thumbnail_stroke(&cr, stroke, is_dark, 1.2);
                        }
                        uninote_core::ItemKind::Image(img) => {
                            let cache_rc = crate::image_cache::get_global_image_cache();
                            let mut cache = cache_rc.borrow_mut();
                            let surface_opt = if let Some(surf) = cache.get(&img.asset_hash) {
                                Some(surf)
                            } else if let Some(st) = store {
                                cache.get_or_load_from_store(&img.asset_hash, st)
                            } else {
                                None
                            };

                            if let Some(surface) = surface_opt {
                                let surf_w = surface.width() as f64;
                                let surf_h = surface.height() as f64;
                                if surf_w > 0.0 && surf_h > 0.0 {
                                    let dest_x = img.bbox.min_x;
                                    let dest_y = img.bbox.min_y;
                                    let dest_w = img.bbox.width();
                                    let dest_h = img.bbox.height();
                                    if dest_w > 0.0 && dest_h > 0.0 {
                                        let _ = cr.save();
                                        cr.translate(dest_x, dest_y);
                                        cr.scale(dest_w / surf_w, dest_h / surf_h);
                                        let _ = cr.set_source_surface(&surface, 0.0, 0.0);
                                        let pattern = cr.source();
                                        pattern.set_filter(gtk4::cairo::Filter::Bilinear);
                                        let opacity = img.opacity.clamp(0.0, 1.0);
                                        if opacity < 0.999 {
                                            let _ = cr.paint_with_alpha(opacity);
                                        } else {
                                            let _ = cr.paint();
                                        }
                                        let _ = cr.restore();
                                    }
                                }
                            }
                        }
                        uninote_core::ItemKind::Text(text) => {
                            crate::markdown_renderer::draw_text_item(&cr, text, is_dark);
                        }
                    }
                }
                let _ = cr.restore();
            }

            let _ = cr.restore();
        }
        DocumentFormat::Whiteboard => {
            // Matrice di punti per la lavagna procedurale (griglia discreta di sfondo conforme al tema)
            if is_dark {
                cr.set_source_rgba(0.475, 0.851, 0.647, 0.12);
            } else {
                cr.set_source_rgba(0.20, 0.35, 0.50, 0.18);
            }
            let mut x = 24.0;
            while x < w as f64 - 20.0 {
                let mut y = 24.0;
                while y < h as f64 - 20.0 {
                    cr.arc(x, y, 1.2, 0.0, 2.0 * std::f64::consts::PI);
                    cr.fill().map_err(|e| format!("{:?}", e))?;
                    y += 24.0;
                }
                x += 24.0;
            }

            // Inquadratura dinamica automatica del contenuto reale (senza cerchi artificiali)
            if let Some(first_page) = doc.pages.first() {
                if !first_page.items.is_empty() {
                    let mut bbox_opt: Option<(f64, f64, f64, f64)> = None;
                    for item in &first_page.items {
                        if let Some(b) = item.bounding_box() {
                            if b.min_x.is_finite()
                                && b.min_y.is_finite()
                                && b.max_x.is_finite()
                                && b.max_y.is_finite()
                            {
                                bbox_opt = match bbox_opt {
                                    None => Some((b.min_x, b.min_y, b.max_x, b.max_y)),
                                    Some((x1, y1, x2, y2)) => Some((
                                        x1.min(b.min_x),
                                        y1.min(b.min_y),
                                        x2.max(b.max_x),
                                        y2.max(b.max_y),
                                    )),
                                };
                            }
                        }
                    }

                    let (trans_x, trans_y, scale) =
                        if let Some((min_x, min_y, max_x, max_y)) = bbox_opt {
                            let content_w = (max_x - min_x).max(1.0);
                            let content_h = (max_y - min_y).max(1.0);
                            let pad = 24.0;
                            let avail_w = (w as f64 - pad * 2.0).max(10.0);
                            let avail_h = (h as f64 - pad * 2.0).max(10.0);
                            let s = (avail_w / content_w).min(avail_h / content_h).min(1.0);
                            let cx = (min_x + max_x) / 2.0;
                            let cy = (min_y + max_y) / 2.0;
                            ((w as f64 / 2.0) - cx * s, (h as f64 / 2.0) - cy * s, s)
                        } else {
                            (w as f64 / 2.0, h as f64 / 2.0, 0.3)
                        };

                    let _ = cr.save();
                    cr.translate(trans_x, trans_y);
                    cr.scale(scale, scale);
                    for item in &first_page.items {
                        match &item.kind {
                            uninote_core::ItemKind::Stroke(stroke) => {
                                draw_thumbnail_stroke(&cr, stroke, is_dark, 1.5);
                            }
                            uninote_core::ItemKind::Image(img) => {
                                let cache_rc = crate::image_cache::get_global_image_cache();
                                let mut cache = cache_rc.borrow_mut();
                                let surface_opt = if let Some(surf) = cache.get(&img.asset_hash) {
                                    Some(surf)
                                } else if let Some(st) = store {
                                    cache.get_or_load_from_store(&img.asset_hash, st)
                                } else {
                                    None
                                };

                                if let Some(surface) = surface_opt {
                                    let surf_w = surface.width() as f64;
                                    let surf_h = surface.height() as f64;
                                    if surf_w > 0.0 && surf_h > 0.0 {
                                        let dest_x = img.bbox.min_x;
                                        let dest_y = img.bbox.min_y;
                                        let dest_w = img.bbox.width();
                                        let dest_h = img.bbox.height();
                                        if dest_w > 0.0 && dest_h > 0.0 {
                                            let _ = cr.save();
                                            cr.translate(dest_x, dest_y);
                                            cr.scale(dest_w / surf_w, dest_h / surf_h);
                                            let _ = cr.set_source_surface(&surface, 0.0, 0.0);
                                            let pattern = cr.source();
                                            pattern.set_filter(gtk4::cairo::Filter::Bilinear);
                                            let opacity = img.opacity.clamp(0.0, 1.0);
                                            if opacity < 0.999 {
                                                let _ = cr.paint_with_alpha(opacity);
                                            } else {
                                                let _ = cr.paint();
                                            }
                                            let _ = cr.restore();
                                        }
                                    }
                                }
                            }
                            uninote_core::ItemKind::Text(text) => {
                                crate::markdown_renderer::draw_text_item(&cr, text, is_dark);
                            }
                        }
                    }
                    let _ = cr.restore();
                }
            }
        }
    }

    if let Some(parent) = output_png.parent() {
        if !parent.exists() {
            fs::create_dir_all(parent)
                .map_err(|e| format!("Errore creazione cartella miniature: {e}"))?;
        }
    }

    // Scrittura atomica: prima su file temporaneo nella stessa directory, poi rename.
    let tmp_path = unique_sibling_temp_path(output_png, "thumb");
    let write_result = (|| -> Result<(), String> {
        let mut file = fs::File::create(&tmp_path).map_err(|e| e.to_string())?;
        surface
            .write_to_png(&mut file)
            .map_err(|e| format!("PNG write error: {:?}", e))?;
        file.sync_all().map_err(|e| e.to_string())?;
        drop(file);
        match fs::rename(&tmp_path, output_png) {
            Ok(()) => Ok(()),
            Err(err) => {
                // Su filesystem che non consentono rename sovrascrittura, sostituisci in due passi.
                if err.kind() == std::io::ErrorKind::AlreadyExists && output_png.is_file() {
                    fs::remove_file(output_png).map_err(|e| e.to_string())?;
                    fs::rename(&tmp_path, output_png).map_err(|e| e.to_string())
                } else {
                    Err(format!("Errore pubblicazione miniatura: {err}"))
                }
            }
        }
    })();
    if write_result.is_err() {
        let _ = fs::remove_file(&tmp_path);
    }
    write_result
}

/// Genera una miniatura visiva 240x340 px in Cairo per una card del quaderno o della lavagna (fallback rapido).
pub fn render_cairo_thumbnail(
    _title: &str,
    format: DocumentFormat,
    output_png: &Path,
) -> Result<(), String> {
    let doc = match format {
        DocumentFormat::Notebook => uninote_core::Document::new_notebook("Quaderno"),
        DocumentFormat::Whiteboard => uninote_core::Document::new_whiteboard(PageBackground::Blank),
    };
    render_document_thumbnail(&doc, output_png)
}

/// Rappresenta una cartella o sottocartella rilevata nel filesystem UniNote.
#[derive(Debug, Clone, PartialEq)]
pub struct FolderEntry {
    pub path: PathBuf,
    pub name: String,
    pub item_count: usize,
    pub last_modified: u64,
}

/// Lunghezza massima in byte del titolo di un documento (componente singolo del nome file).
pub const MAX_DOCUMENT_TITLE_BYTES: usize = 200;

/// Valida un titolo come singolo componente di nome file, rifiutando percorsi, caratteri
/// di controllo/illegali e nomi riservati. Restituisce il titolo ripulito dagli spazi esterni.
pub fn validate_document_title(raw: &str) -> Result<String, &'static str> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("Il titolo del documento non può essere vuoto");
    }
    if trimmed.len() > MAX_DOCUMENT_TITLE_BYTES {
        return Err("Il titolo del documento supera i 200 byte");
    }
    if trimmed == "." || trimmed == ".." {
        return Err("Titolo documento riservato non consentito");
    }
    if trimmed.starts_with('.') || trimmed.ends_with('.') {
        return Err("Il titolo non può iniziare o terminare con un punto");
    }
    if Path::new(trimmed).is_absolute()
        || trimmed.contains('/')
        || trimmed.contains('\\')
        || trimmed.contains('\0')
    {
        return Err("Il titolo contiene caratteri di percorso non consentiti");
    }
    if trimmed.chars().any(|c| c.is_control()) {
        return Err("Il titolo contiene caratteri di controllo non consentiti");
    }
    if trimmed
        .chars()
        .any(|c| matches!(c, ':' | '*' | '?' | '"' | '<' | '>' | '|'))
    {
        return Err("Il titolo contiene caratteri non consentiti");
    }
    Ok(trimmed.to_string())
}

/// Costruisce un titolo e un percorso `.uninote` sicuro e univoco nella cartella indicata.
/// Per un titolo vuoto mantiene la numerazione automatica "Nuova nota N".
pub fn safe_new_document_path(
    dir: &Path,
    raw_title: &str,
) -> Result<(String, PathBuf), &'static str> {
    if raw_title.trim().is_empty() {
        let (auto_title, path) = next_available_note_path_in_dir(dir);
        return Ok((auto_title, path));
    }
    let clean_title = validate_document_title(raw_title)?;
    let path = crate::canvas::unique_note_path_in_dir(dir, &clean_title);
    Ok((clean_title, path))
}

/// Esegue il checkpoint WAL del database SQLite sorgente prima di spostarlo/rinominarlo/eliminarlo.
/// Per file non SQLite (testo/PDF) non apre alcun database.
fn checkpoint_sqlite_if_needed(path: &Path) -> Result<(), String> {
    if !is_sqlite_database(path) {
        return Ok(());
    }
    let store = uninote_storage::DocumentStore::open_or_create(path)
        .map_err(|e| format!("Errore apertura database per checkpoint WAL: {e}"))?;
    store
        .connection()
        .execute_batch("PRAGMA wal_checkpoint(TRUNCATE);")
        .map_err(|e| format!("Errore checkpoint WAL: {e}"))?;
    Ok(())
}

/// Rinomina `src` in `dst` garantendo atomicamente l'assenza di sovrascrittura.
fn rename_without_overwrite(src: &Path, dst: &Path) -> Result<(), String> {
    match fs::hard_link(src, dst) {
        Ok(()) => {
            if let Err(e) = fs::remove_file(src) {
                let _ = fs::remove_file(dst);
                return Err(format!("Errore rinomina: {}", e));
            }
            Ok(())
        }
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
            Err(ERR_DESTINATION_EXISTS.to_string())
        }
        Err(_) => {
            // Fallback per filesystem senza hard link: riserva esclusiva del nome destinazione.
            match fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(dst)
            {
                Ok(_) => match fs::rename(src, dst) {
                    Ok(()) => Ok(()),
                    Err(rename_err) => {
                        let _ = fs::remove_file(dst);
                        match copy_file_without_overwrite(src, dst) {
                            Ok(()) => {
                                if let Err(rm_err) = fs::remove_file(src) {
                                    let _ = fs::remove_file(dst);
                                    return Err(format!(
                                        "Errore rimozione origine dopo copia: {rm_err}"
                                    ));
                                }
                                Ok(())
                            }
                            Err(copy_err) => Err(format!(
                                "Errore rinomina ({rename_err}); copia fallback: {copy_err}"
                            )),
                        }
                    }
                },
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                    Err(ERR_DESTINATION_EXISTS.to_string())
                }
                Err(e) => Err(format!("Errore rinomina: {}", e)),
            }
        }
    }
}

/// Copia `src` in `dst` senza mai sovrascrivere un file esistente (apertura esclusiva).
fn copy_file_without_overwrite(src: &Path, dst: &Path) -> Result<(), String> {
    use std::io::Write;
    let mut input = fs::File::open(src).map_err(|e| format!("Errore apertura duplicato: {e}"))?;
    let mut output = match fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(dst)
    {
        Ok(file) => file,
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
            return Err(ERR_DESTINATION_EXISTS.to_string());
        }
        Err(e) => return Err(format!("Errore creazione duplicato: {e}")),
    };
    if let Err(e) = std::io::copy(&mut input, &mut output)
        .and_then(|_| output.flush())
        .and_then(|_| output.sync_all())
    {
        let _ = fs::remove_file(dst);
        return Err(format!("Errore copia duplicato: {e}"));
    }
    Ok(())
}

fn destination_taken(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok()
        || document_sidecars(path)
            .iter()
            .any(|sidecar| fs::symlink_metadata(sidecar).is_ok())
}

fn path_contains_symlink(path: &Path) -> bool {
    use std::path::Component;
    let mut current = PathBuf::new();
    for comp in path.components() {
        match comp {
            Component::RootDir | Component::Prefix(_) => current.push(comp.as_os_str()),
            Component::CurDir => {
                current.push(comp.as_os_str());
                continue;
            }
            Component::ParentDir => {
                current.pop();
                continue;
            }
            Component::Normal(part) => current.push(part),
        }
        match fs::symlink_metadata(&current) {
            Ok(meta) => {
                if meta.file_type().is_symlink() {
                    return true;
                }
            }
            Err(_) => {
                // Da qui in poi il percorso non esiste ancora: nessun ulteriore symlink possibile.
                return false;
            }
        }
    }
    false
}

fn same_directory(a: &Path, b: &Path) -> bool {
    match (a.canonicalize(), b.canonicalize()) {
        (Ok(canon_a), Ok(canon_b)) => canon_a == canon_b,
        _ => a == b,
    }
}

/// Sposta main file e sidecar SQLite (`-wal`, `-shm`, `-journal`) senza sovrascrivere.
fn move_file_with_sidecars_no_overwrite(src: &Path, dst: &Path) -> Result<(), String> {
    if src == dst {
        return Ok(());
    }
    checkpoint_sqlite_if_needed(src)?;
    let src_sidecars = document_sidecars(src);
    let dst_sidecars = document_sidecars(dst);
    for dst_side in &dst_sidecars {
        if fs::symlink_metadata(dst_side).is_ok() {
            return Err(ERR_DESTINATION_EXISTS.to_string());
        }
    }
    rename_without_overwrite(src, dst)?;
    let mut moved_sidecars: Vec<(PathBuf, PathBuf)> = Vec::new();
    for (src_side, dst_side) in src_sidecars.iter().zip(dst_sidecars.iter()) {
        if fs::symlink_metadata(src_side).is_ok() {
            if let Err(err) = rename_without_overwrite(src_side, dst_side) {
                for (moved_src, moved_dst) in moved_sidecars.into_iter().rev() {
                    let _ = rename_without_overwrite(&moved_dst, &moved_src);
                }
                let _ = rename_without_overwrite(dst, src);
                return Err(format!("Errore spostamento sidecar SQLite: {err}"));
            }
            moved_sidecars.push((src_side.clone(), dst_side.clone()));
        }
    }
    Ok(())
}

static FILE_OP_TMP_COUNTER: AtomicU64 = AtomicU64::new(0);

fn unique_sibling_temp_path(dst: &Path, tag: &str) -> PathBuf {
    let parent = dst.parent().unwrap_or_else(|| Path::new("."));
    let name = dst
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("documento");
    let id = FILE_OP_TMP_COUNTER.fetch_add(1, Ordering::Relaxed);
    parent.join(format!(".{name}.{tag}-{}-{id}", std::process::id()))
}

fn cleanup_sidecars(path: &Path) {
    for sidecar in document_sidecars(path) {
        let _ = fs::remove_file(sidecar);
    }
}

/// Duplica un documento SQLite con Online Backup API (copia consistente anche con WAL aperto)
/// e pubblica il risultato solo con rename atomico senza overwrite.
fn duplicate_sqlite_consistent(src: &Path, dst: &Path) -> Result<(), String> {
    let store = uninote_storage::DocumentStore::open_or_create(src)
        .map_err(|e| format!("Errore apertura database da duplicare: {e}"))?;
    let tmp_path = unique_sibling_temp_path(dst, "dup");
    match uninote_storage::export_portable_copy(store.connection(), &tmp_path) {
        Ok(()) => {
            drop(store);
            let result = rename_without_overwrite(&tmp_path, dst);
            if result.is_err() {
                let _ = fs::remove_file(&tmp_path);
                cleanup_sidecars(&tmp_path);
            }
            result
        }
        Err(e) => {
            drop(store);
            let _ = fs::remove_file(&tmp_path);
            cleanup_sidecars(&tmp_path);
            Err(format!("Errore copia database: {e}"))
        }
    }
}

fn duplicate_file_without_overwrite(src: &Path, dst: &Path) -> Result<(), String> {
    if is_sqlite_database(src) {
        duplicate_sqlite_consistent(src, dst)
    } else {
        copy_file_without_overwrite(src, dst)
    }
}

/// Duplica un documento in `parent` generando un nome univoco "(Copia)" / "(Copia N)".
pub fn duplicate_document_file(
    src_path: &Path,
    parent: &Path,
    base_title: &str,
) -> Result<(String, PathBuf), String> {
    if !src_path.exists() {
        return Err("Il file del documento non esiste".to_string());
    }
    let ext = src_path
        .extension()
        .and_then(|e| e.to_str())
        .filter(|e| !e.is_empty())
        .unwrap_or("uninote");
    let base = crate::canvas::sanitize_note_stem(base_title);
    let mut copy_idx = 1u64;
    loop {
        let suffix = if copy_idx == 1 {
            " (Copia)".to_string()
        } else {
            format!(" (Copia {copy_idx})")
        };
        let mut candidate_base = base.clone();
        let mut new_title = String::new();
        while !candidate_base.is_empty() {
            let candidate = format!("{candidate_base}{suffix}");
            if validate_document_title(&candidate).is_ok() {
                new_title = candidate;
                break;
            }
            candidate_base.pop();
        }
        if new_title.is_empty() {
            return Err("Impossibile generare un titolo valido per la copia".to_string());
        }
        let candidate_path = parent.join(format!("{}.{}", new_title, ext));
        if !destination_taken(&candidate_path) {
            match duplicate_file_without_overwrite(src_path, &candidate_path) {
                Ok(()) => return Ok((new_title, candidate_path)),
                Err(e) if e == ERR_DESTINATION_EXISTS => {}
                Err(e) => return Err(e),
            }
        }
        copy_idx = copy_idx.saturating_add(1);
        if copy_idx > 100_000 {
            return Err("Troppe copie esistenti dello stesso documento".to_string());
        }
    }
}

/// Elimina il file documento e tutti i sidecar SQLite, segnalando ogni errore reale.
pub fn delete_document_files(path: &Path) -> Result<(), String> {
    fs::remove_file(path).map_err(|e| format!("Errore eliminazione documento: {e}"))?;
    for sidecar in document_sidecars(path) {
        match fs::remove_file(&sidecar) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => {
                return Err(format!(
                    "Errore eliminazione sidecar {}: {e}",
                    sidecar.display()
                ));
            }
        }
    }
    let _ = remove_thumbnails_for_document(path);
    Ok(())
}

/// Salva lo store recenti propagando gli errori senza fingere successo.
fn save_store_checked(store: &Rc<RefCell<DashboardRecentStore>>) -> Result<(), String> {
    store
        .borrow()
        .save()
        .map_err(|e| format!("Impossibile salvare i documenti recenti: {e}"))
}

/// Mostra un dialogo modale di errore con pulsante di chiusura.
pub fn show_error_dialog(parent: Option<&Window>, title: &str, message: &str) {
    let dlg = Window::builder()
        .title(title)
        .modal(true)
        .default_width(420)
        .default_height(170)
        .css_classes(["uninote-dialog", "dms-dialog"])
        .build();
    if !libadwaita::StyleManager::default().is_dark() {
        dlg.add_css_class("light-theme");
    }
    if let Some(p) = parent {
        dlg.set_transient_for(Some(p));
    }
    let dlg_box = GtkBox::builder()
        .orientation(Orientation::Vertical)
        .spacing(14)
        .margin_start(20)
        .margin_end(20)
        .margin_top(20)
        .margin_bottom(20)
        .build();
    let lbl = Label::builder()
        .label(message)
        .wrap(true)
        .xalign(0.0)
        .css_classes(["dim-label"])
        .build();
    dlg_box.append(&lbl);
    let btn = Button::builder()
        .label("Chiudi")
        .halign(Align::End)
        .css_classes(["suggested-action", "dms-btn-primary"])
        .build();
    let dlg_btn = dlg.clone();
    btn.connect_clicked(move |_| dlg_btn.close());
    dlg_box.append(&btn);
    dlg.set_child(Some(&dlg_box));
    dlg.present();
}

fn set_empty_state_message(empty_box: &GtkBox, title: &str, description: &str) {
    if let Some(first) = empty_box.first_child() {
        if let Ok(lbl) = first.clone().downcast::<Label>() {
            lbl.set_label(title);
        }
        if let Some(second) = first.next_sibling() {
            if let Ok(lbl) = second.downcast::<Label>() {
                lbl.set_label(description);
            }
        }
    }
}

/// Rinomina un documento su disco senza mai sovrascrivere file esistenti, preservando i sidecar WAL.
/// Restituisce `(titolo_validato, nuovo_percorso)`.
pub fn rename_document_safely(
    old_path: &Path,
    current_title: &str,
    new_title: &str,
) -> Result<(String, PathBuf), String> {
    let clean_title = validate_document_title(new_title).map_err(|e| e.to_string())?;
    if clean_title == current_title.trim() {
        return Err("Il documento ha già questo nome".to_string());
    }
    if !old_path.exists() {
        return Err("Il file del documento non esiste".to_string());
    }
    let parent = old_path
        .parent()
        .ok_or_else(|| "Percorso del documento non valido".to_string())?;
    let ext = old_path
        .extension()
        .and_then(|e| e.to_str())
        .filter(|e| !e.is_empty())
        .unwrap_or("uninote");
    let new_path = parent.join(format!("{}.{}", clean_title, ext));
    if new_path == old_path {
        return Err("Il documento ha già questo nome".to_string());
    }
    if destination_taken(&new_path) {
        return Err(ERR_DESTINATION_EXISTS.to_string());
    }
    move_file_with_sidecars_no_overwrite(old_path, &new_path)?;
    Ok((clean_title, new_path))
}

/// Rinomina documento e aggiorna lo store solo se fs e save riescono; in caso di errore ripristina.
pub fn rename_document_with_store(
    old_path: &Path,
    current_title: &str,
    new_title: &str,
    store: &Rc<RefCell<DashboardRecentStore>>,
) -> Result<(String, PathBuf), String> {
    let old_str = old_path.to_string_lossy().to_string();
    let (clean_title, new_path) = rename_document_safely(old_path, current_title, new_title)?;
    let snapshot = store.borrow().recent_files.clone();
    store
        .borrow_mut()
        .rename_recent(&old_str, &new_path.to_string_lossy(), &clean_title);
    if let Err(err) = save_store_checked(store) {
        store.borrow_mut().recent_files = snapshot;
        let _ = move_file_with_sidecars_no_overwrite(&new_path, old_path);
        return Err(err);
    }
    let _ = remove_thumbnails_for_document(old_path);
    Ok((clean_title, new_path))
}

/// Valida e sanitizza il nome di una cartella per prevenire attacchi di path traversal o caratteri illegali.
pub fn sanitize_folder_name(name: &str) -> Result<String, &'static str> {
    let trimmed = name.trim();
    if trimmed.is_empty() {
        return Err("Il nome della cartella non può essere vuoto");
    }
    if trimmed.starts_with('.') {
        return Err("Il nome della cartella non può iniziare con un punto");
    }
    if trimmed.ends_with('.') {
        return Err("Il nome della cartella non può terminare con un punto");
    }
    if trimmed.len() > 255 {
        return Err("Il nome della cartella supera i 255 byte");
    }
    if trimmed.contains('/') || trimmed.contains('\\') || trimmed.contains('\0') {
        return Err("Il nome contiene caratteri di percorso non consentiti");
    }
    if trimmed == "." || trimmed == ".." {
        return Err("Nome cartella riservato non consentito");
    }
    if trimmed.chars().any(|c| c.is_control()) {
        return Err("Il nome contiene caratteri di controllo non consentiti");
    }
    if trimmed
        .chars()
        .any(|c| matches!(c, ':' | '*' | '?' | '"' | '<' | '>' | '|'))
    {
        return Err("Il nome contiene caratteri non consentiti");
    }
    Ok(trimmed.to_string())
}

/// Normalizza lessicalmente un percorso risolvendo `.` e rifiutando componenti `..`.
fn lexical_without_parent_dir(path: &Path) -> Option<PathBuf> {
    use std::path::Component;
    let mut normalized = PathBuf::new();
    for comp in path.components() {
        match comp {
            Component::ParentDir => return None,
            Component::CurDir => {}
            Component::Prefix(_) | Component::RootDir | Component::Normal(_) => {
                normalized.push(comp.as_os_str());
            }
        }
    }
    Some(normalized)
}

/// Verifica difensivamente che un percorso sia un sottopercorso sicuro all'interno della cartella radice.
/// Rifiuta `..`, symlink fuori root, genitori non risolvibili e radici inesistenti.
pub fn is_safe_subpath(root: &Path, candidate: &Path) -> bool {
    let Ok(canonical_root) = root.canonicalize() else {
        return false;
    };
    let Some(normalized_candidate) = lexical_without_parent_dir(candidate) else {
        return false;
    };
    if !normalized_candidate.is_absolute() {
        let Ok(cwd) = std::env::current_dir() else {
            return false;
        };
        let Some(abs_candidate) = lexical_without_parent_dir(&cwd.join(&normalized_candidate))
        else {
            return false;
        };
        return is_safe_subpath_canonical(&canonical_root, &abs_candidate);
    }
    is_safe_subpath_canonical(&canonical_root, &normalized_candidate)
}

fn is_safe_subpath_canonical(canonical_root: &Path, normalized_candidate: &Path) -> bool {
    if let Ok(canonical_candidate) = normalized_candidate.canonicalize() {
        return canonical_candidate.starts_with(canonical_root);
    }
    // Il candidato non esiste ancora: canonicalizza l'antenato esistente più vicino
    // e ricompone il suffisso (già privo di `..` e quindi esente da escape).
    let mut ancestor = normalized_candidate.to_path_buf();
    let mut suffix: Vec<std::ffi::OsString> = Vec::new();
    loop {
        if let Ok(canon_ancestor) = ancestor.canonicalize() {
            let mut resolved = canon_ancestor;
            for part in suffix.iter().rev() {
                resolved.push(part);
            }
            return resolved.starts_with(canonical_root);
        }
        let Some(file_name) = ancestor.file_name().map(|n| n.to_os_string()) else {
            return false;
        };
        suffix.push(file_name);
        if !ancestor.pop() {
            return false;
        }
    }
}

/// Sposta un documento nella cartella target validando che il target non sia un symlink.
/// La variante `_in_root` verifica inoltre l'appartenenza alla root e rifiuta escape.
fn move_document_impl(
    src_path: &Path,
    target_dir: &Path,
    root: Option<&Path>,
) -> Result<PathBuf, String> {
    if !src_path.exists() {
        return Err("Il file di origine non esiste".to_string());
    }
    if target_dir
        .components()
        .any(|c| matches!(c, std::path::Component::ParentDir))
    {
        return Err("La cartella di destinazione non può contenere '..'".to_string());
    }
    if path_contains_symlink(target_dir) {
        return Err("La cartella di destinazione non può essere un symlink".to_string());
    }
    if let Some(root) = root {
        if !is_safe_subpath(root, target_dir) {
            return Err("La cartella di destinazione è fuori dalla root UniNote".to_string());
        }
    }
    if !target_dir.exists() {
        fs::create_dir_all(target_dir)
            .map_err(|e| format!("Impossibile creare la cartella di destinazione: {}", e))?;
    }
    if path_contains_symlink(target_dir) {
        return Err("La cartella di destinazione non può essere un symlink".to_string());
    }

    let file_name = src_path
        .file_name()
        .ok_or_else(|| "Nome file non valido".to_string())?;
    if let Some(src_parent) = src_path.parent() {
        if same_directory(src_parent, target_dir) {
            return Ok(src_path.to_path_buf());
        }
    }

    let stem = src_path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("documento");
    let ext = src_path
        .extension()
        .and_then(|s| s.to_str())
        .unwrap_or("uninote");

    let mut idx = 1usize;
    loop {
        let candidate = if idx == 1 {
            target_dir.join(file_name)
        } else {
            target_dir.join(format!("{} ({}).{}", stem, idx - 1, ext))
        };
        if !destination_taken(&candidate) {
            match move_file_with_sidecars_no_overwrite(src_path, &candidate) {
                Ok(()) => return Ok(candidate),
                Err(e) if e == ERR_DESTINATION_EXISTS => {}
                Err(e) => return Err(e),
            }
        }
        idx = idx.saturating_add(1);
        if idx > 100_000 {
            return Err("Troppe collisioni di nome nella cartella di destinazione".to_string());
        }
    }
}

/// Sposta in modo atomico e sicuro un file da un percorso sorgente a una cartella di destinazione,
/// gestendo sidecar SQLite WAL, collisioni con suffisso da (1) e fallback copy+remove.
pub fn move_document_to_folder(src_path: &Path, target_dir: &Path) -> Result<PathBuf, String> {
    move_document_impl(src_path, target_dir, None)
}

/// Variante di [`move_document_to_folder`] che rifiuta target fuori root o symlink.
pub fn move_document_to_folder_in_root(
    src_path: &Path,
    target_dir: &Path,
    root: &Path,
) -> Result<PathBuf, String> {
    move_document_impl(src_path, target_dir, Some(root))
}

/// Sposta documento, aggiorna recenti e salva solo dopo successo fs; ripristina in caso di errore.
pub fn move_document_with_store(
    src_path: &Path,
    target_dir: &Path,
    root: &Path,
    store: &Rc<RefCell<DashboardRecentStore>>,
) -> Result<PathBuf, String> {
    let src_str = src_path.to_string_lossy().to_string();
    let new_path = move_document_to_folder_in_root(src_path, target_dir, root)?;
    let new_title = new_path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("Documento")
        .to_string();
    let snapshot = store.borrow().recent_files.clone();
    store
        .borrow_mut()
        .move_or_rename_recent(&src_str, &new_path.to_string_lossy(), &new_title);
    if let Err(err) = save_store_checked(store) {
        store.borrow_mut().recent_files = snapshot;
        let _ = move_file_with_sidecars_no_overwrite(&new_path, src_path);
        return Err(err);
    }
    let _ = remove_thumbnails_for_document(src_path);
    Ok(new_path)
}

/// Duplica documento, registra il nuovo recente e salva solo dopo successo; ripristina su errore.
pub fn duplicate_document_with_store(
    src_path: &Path,
    title: &str,
    format: DocumentFormat,
    page_count: usize,
    store: &Rc<RefCell<DashboardRecentStore>>,
) -> Result<(String, PathBuf), String> {
    let parent = src_path
        .parent()
        .ok_or_else(|| "Percorso del documento non valido".to_string())?;
    let (new_title, new_path) = duplicate_document_file(src_path, parent, title)?;
    let new_meta = RecentDocumentMeta {
        file_path: new_path.to_string_lossy().to_string(),
        title: new_title.clone(),
        format,
        last_modified_timestamp: SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0),
        page_count: page_count.max(1),
        thumbnail_path: None,
    };
    let snapshot = store.borrow().recent_files.clone();
    store.borrow_mut().add_recent(new_meta);
    if let Err(err) = save_store_checked(store) {
        store.borrow_mut().recent_files = snapshot;
        let _ = delete_document_files(&new_path);
        return Err(err);
    }
    Ok((new_title, new_path))
}

/// Elimina documento, aggiorna il recente e salva lo store prima della rimozione fisica:
/// se il salvataggio fallisce il file resta al suo posto; se la rimozione fallisce il recente
/// viene ripristinato e salvato.
pub fn delete_document_with_store(
    file_path: &str,
    store: &Rc<RefCell<DashboardRecentStore>>,
) -> Result<(), String> {
    let snapshot = store.borrow().recent_files.clone();
    store.borrow_mut().remove_recent(file_path);
    if let Err(err) = save_store_checked(store) {
        store.borrow_mut().recent_files = snapshot;
        return Err(err);
    }
    if let Err(err) = delete_document_files(Path::new(file_path)) {
        store.borrow_mut().recent_files = snapshot;
        let _ = save_store_checked(store);
        return Err(err);
    }
    Ok(())
}

/// Elimina una cartella e i suoi recenti: salva prima lo store, poi rimuove la directory;
/// in caso di errore fs ripristina e salva i recenti originali.
pub fn delete_folder_with_store(
    folder: &Path,
    store: &Rc<RefCell<DashboardRecentStore>>,
) -> Result<(), String> {
    if let Ok(meta) = fs::symlink_metadata(folder) {
        if meta.file_type().is_symlink() {
            return Err("Non è possibile eliminare una cartella tramite symlink".to_string());
        }
    }
    let snapshot = store.borrow().recent_files.clone();
    let removed_paths: Vec<PathBuf> = snapshot
        .iter()
        .filter(|r| Path::new(&r.file_path).starts_with(folder))
        .map(|r| PathBuf::from(&r.file_path))
        .collect();
    store.borrow_mut().remove_recents_under(folder);
    if let Err(err) = save_store_checked(store) {
        store.borrow_mut().recent_files = snapshot;
        return Err(err);
    }
    if let Err(err) = fs::remove_dir_all(folder) {
        store.borrow_mut().recent_files = snapshot;
        let _ = save_store_checked(store);
        return Err(format!("Errore eliminazione cartella: {err}"));
    }
    for path in removed_paths {
        let _ = remove_thumbnails_for_document(&path);
    }
    Ok(())
}

/// Rinomina una cartella e aggiorna i recenti solo dopo successo fs, con rollback su errore save.
pub fn rename_folder_with_store(
    old_path: &Path,
    new_name: &str,
    store: &Rc<RefCell<DashboardRecentStore>>,
) -> Result<PathBuf, String> {
    let clean_name = sanitize_folder_name(new_name).map_err(|e| e.to_string())?;
    let parent = old_path
        .parent()
        .ok_or_else(|| "Percorso cartella non valido".to_string())?;
    let new_path = parent.join(&clean_name);
    if destination_taken(&new_path) {
        return Err("Esiste già una cartella con questo nome".to_string());
    }
    if old_path
        .file_name()
        .and_then(|n| n.to_str())
        .map(|n| n == clean_name)
        .unwrap_or(false)
    {
        return Ok(old_path.to_path_buf());
    }
    fs::rename(old_path, &new_path).map_err(|e| format!("Errore rinomina: {e}"))?;
    let snapshot = store.borrow().recent_files.clone();
    let old_recent_paths: Vec<PathBuf> = snapshot
        .iter()
        .filter(|r| Path::new(&r.file_path).starts_with(old_path))
        .map(|r| PathBuf::from(&r.file_path))
        .collect();
    store.borrow_mut().update_folder_rename(old_path, &new_path);
    if let Err(err) = save_store_checked(store) {
        store.borrow_mut().recent_files = snapshot;
        let _ = fs::rename(&new_path, old_path);
        return Err(err);
    }
    for path in old_recent_paths {
        let _ = remove_thumbnails_for_document(&path);
    }
    Ok(new_path)
}

/// MIME dedicato ai trascinamenti interni dei documenti UniNote.
pub const UNINOTE_DOCUMENT_MIME: &str = "application/x-uninote-document-path";

fn drag_value_to_path(val: &glib::Value) -> Option<PathBuf> {
    if let Some(s) = val.get::<String>().ok().filter(|s| !s.is_empty()) {
        return Some(PathBuf::from(s));
    }
    let decoded = val
        .get::<glib::Bytes>()
        .ok()
        .and_then(|bytes| String::from_utf8(bytes.as_ref().to_vec()).ok())?;
    if decoded.is_empty() {
        None
    } else {
        Some(PathBuf::from(decoded))
    }
}

fn same_file_path(a: &Path, b: &Path) -> bool {
    match (a.canonicalize(), b.canonicalize()) {
        (Ok(ca), Ok(cb)) => ca == cb,
        _ => a == b,
    }
}

/// Verifica che una sorgente di drag&drop sia un documento UniNote gestito dalla Dashboard
/// (estensione ammessa, file regolare non symlink, dentro la root o presente nei recenti).
pub fn is_drop_source_document(root: &Path, store: &DashboardRecentStore, path: &Path) -> bool {
    if !path.is_absolute() {
        return false;
    }
    let Ok(meta) = fs::symlink_metadata(path) else {
        return false;
    };
    if !meta.file_type().is_file() {
        return false;
    }
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    if ext != "uninote" && ext != "pdf" {
        return false;
    }
    let in_root = is_safe_subpath(root, path);
    let in_recents = store
        .recent_files
        .iter()
        .any(|recent| same_file_path(Path::new(&recent.file_path), path));
    in_root || in_recents
}

/// Provider GDK usato dalle card documento per i trascinamenti interni.
pub fn document_drag_content_provider(path: &str) -> gdk::ContentProvider {
    let bytes = glib::Bytes::from(path.as_bytes());
    let custom = gdk::ContentProvider::for_bytes(UNINOTE_DOCUMENT_MIME, &bytes);
    let text = gdk::ContentProvider::for_value(&path.to_value());
    gdk::ContentProvider::new_union(&[custom, text])
}

/// Collega un controller `DropTarget` GTK4 a un contenitore cartella (nella sidebar o nel flowbox),
/// consentendo di ricevere file trascinati da card di documenti e spostarli istantaneamente.
pub fn attach_folder_drop_target(
    widget: &GtkBox,
    target_dir: PathBuf,
    store: &Rc<RefCell<DashboardRecentStore>>,
    refresh_cb: &Rc<dyn Fn()>,
) {
    let formats = gdk::ContentFormatsBuilder::new()
        .add_type(glib::Type::STRING)
        .add_mime_type(UNINOTE_DOCUMENT_MIME)
        .build();
    let drop_target = DropTarget::builder()
        .actions(gdk::DragAction::MOVE)
        .formats(&formats)
        .build();
    let store_clone = store.clone();
    let ref_clone = refresh_cb.clone();
    let target_clone = target_dir;
    let root_dir = PathBuf::from(&store_clone.borrow().default_notes_dir);
    let widget_weak = widget.downgrade();
    drop_target.connect_enter(move |_, _, _| {
        if let Some(w) = widget_weak.upgrade() {
            w.add_css_class("dms-drop-active");
        }
        gdk::DragAction::MOVE
    });
    let widget_weak2 = widget.downgrade();
    drop_target.connect_leave(move |_| {
        if let Some(w) = widget_weak2.upgrade() {
            w.remove_css_class("dms-drop-active");
        }
    });
    let widget_weak3 = widget.downgrade();
    drop_target.connect_drop(move |_, val, _, _| {
        let widget_now = widget_weak3.upgrade();
        if let Some(w) = &widget_now {
            w.remove_css_class("dms-drop-active");
        }
        if let Some(src) = drag_value_to_path(val) {
            let valid_source = {
                let borrowed = store_clone.borrow();
                is_drop_source_document(&root_dir, &borrowed, &src)
            };
            if !valid_source {
                return false;
            }
            let same_parent = src
                .parent()
                .map(|p| same_directory(p, &target_clone))
                .unwrap_or(false);
            if !same_parent {
                match move_document_with_store(&src, &target_clone, &root_dir, &store_clone) {
                    Ok(_) => {
                        ref_clone();
                        return true;
                    }
                    Err(err) => {
                        let parent = widget_now
                            .as_ref()
                            .and_then(|w| w.root())
                            .and_then(|r| r.downcast::<Window>().ok());
                        show_error_dialog(parent.as_ref(), "Errore spostamento documento", &err);
                    }
                }
            }
        }
        false
    });
    widget.add_controller(drop_target);
}

/// Esegue la scansione di una directory del filesystem, enumerando sottocartelle e file di appunti UniNote.
/// I symlink vengono esclusi; gli errori di lettura vengono propagati al chiamante.
pub fn scan_directory(dir: &Path) -> Result<(Vec<FolderEntry>, Vec<PathBuf>), std::io::Error> {
    if !dir.exists() {
        return Ok((Vec::new(), Vec::new()));
    }
    let mut folders = Vec::new();
    let mut files = Vec::new();

    let entries = fs::read_dir(dir)?;
    for entry in entries {
        let entry = entry?;
        let file_type = entry.file_type()?;
        if file_type.is_symlink() {
            continue;
        }
        let p = entry.path();
        let fname = entry.file_name().to_string_lossy().to_string();
        if fname.starts_with('.') {
            continue;
        }
        if file_type.is_dir() {
            let mut item_count = 0;
            for se in fs::read_dir(&p)? {
                let se = se?;
                let sft = se.file_type()?;
                if sft.is_symlink() {
                    continue;
                }
                let sp = se.path();
                let s_ext = sp.extension().and_then(|e| e.to_str()).unwrap_or("");
                if sft.is_file() && (s_ext == "uninote" || s_ext.eq_ignore_ascii_case("pdf")) {
                    item_count += 1;
                }
            }
            let last_modified = entry
                .metadata()
                .ok()
                .and_then(|m| m.modified().ok())
                .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                .map(|d| d.as_secs())
                .unwrap_or(0);

            folders.push(FolderEntry {
                path: p,
                name: fname,
                item_count,
                last_modified,
            });
        } else if file_type.is_file() {
            let ext = p.extension().and_then(|e| e.to_str()).unwrap_or("");
            if ext == "uninote" || ext.eq_ignore_ascii_case("pdf") {
                files.push(p);
            }
        }
    }

    folders.sort_by_key(|a| a.name.to_lowercase());
    files.sort_by(|a, b| a.file_name().cmp(&b.file_name()));

    Ok((folders, files))
}

/// Dialogo modale per la creazione di una nuova cartella nel filesystem.
pub struct CreateFolderDialog;

impl CreateFolderDialog {
    pub fn show<F>(parent: Option<&impl IsA<Window>>, current_dir: PathBuf, on_created: F)
    where
        F: Fn(PathBuf) + 'static,
    {
        let window = Window::builder()
            .title("Nuova Cartella — UniNote")
            .modal(true)
            .default_width(460)
            .default_height(260)
            .css_classes(["uninote-dialog", "dms-dialog"])
            .build();

        if !libadwaita::StyleManager::default().is_dark() {
            window.add_css_class("light-theme");
        }

        if let Some(p) = parent {
            window.set_transient_for(Some(p.as_ref()));
        }

        let main_box = GtkBox::builder()
            .orientation(Orientation::Vertical)
            .spacing(14)
            .margin_start(24)
            .margin_end(24)
            .margin_top(20)
            .margin_bottom(20)
            .build();

        let lbl_title = Label::builder()
            .label("Crea Nuova Cartella")
            .xalign(0.0)
            .css_classes(["title-2", "brand-title"])
            .build();
        main_box.append(&lbl_title);

        let parent_name = current_dir
            .file_name()
            .map(|n| n.to_string_lossy().to_string())
            .unwrap_or_else(|| "Radice".into());
        let lbl_location = Label::builder()
            .label(format!("Destinazione: {}", parent_name))
            .xalign(0.0)
            .css_classes(["dim-label"])
            .build();
        main_box.append(&lbl_location);

        let entry_name = Entry::builder()
            .placeholder_text("Nome cartella (es. Analisi 1, Fisica)")
            .css_classes(["dms-entry"])
            .build();
        main_box.append(&entry_name);

        let lbl_error = Label::builder()
            .label("")
            .xalign(0.0)
            .css_classes(["dms-dialog-error"])
            .visible(false)
            .build();
        main_box.append(&lbl_error);

        let actions_box = GtkBox::builder()
            .orientation(Orientation::Horizontal)
            .spacing(12)
            .halign(Align::End)
            .margin_top(12)
            .build();

        let btn_cancel = Button::builder()
            .label("Annulla")
            .css_classes(["dms-dialog-btn"])
            .build();

        let btn_create = Button::builder()
            .label("Crea Cartella")
            .css_classes(["suggested-action", "dms-btn-primary"])
            .build();

        actions_box.append(&btn_cancel);
        actions_box.append(&btn_create);
        main_box.append(&actions_box);

        let win_cancel = window.clone();
        btn_cancel.connect_clicked(move |_| {
            win_cancel.close();
        });

        let win_create = window.clone();
        let cur_dir = current_dir.clone();
        let cb = Rc::new(on_created);
        let entry_for_create = entry_name.clone();
        let err_label = lbl_error.clone();

        let do_create = move || {
            let raw_text = entry_for_create.text().to_string();
            match sanitize_folder_name(&raw_text) {
                Err(err_msg) => {
                    err_label.set_label(err_msg);
                    err_label.set_visible(true);
                }
                Ok(clean_name) => {
                    let target = cur_dir.join(&clean_name);
                    match fs::create_dir(&target) {
                        Ok(()) => {
                            win_create.close();
                            cb(target);
                        }
                        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                            err_label.set_label("Esiste già una cartella con questo nome");
                            err_label.set_visible(true);
                        }
                        Err(e) => {
                            err_label.set_label(&format!("Errore creazione: {}", e));
                            err_label.set_visible(true);
                        }
                    }
                }
            }
        };

        let do_create_click = do_create.clone();
        btn_create.connect_clicked(move |_| {
            do_create_click();
        });

        entry_name.connect_activate(move |_| {
            do_create();
        });

        window.set_child(Some(&main_box));
        window.present();
    }
}

/// Dialogo modale per la scelta del formato alla creazione di un nuovo documento.
pub struct CreateDocumentDialog;

impl CreateDocumentDialog {
    pub fn show<F>(parent: Option<&impl IsA<Window>>, on_created: F)
    where
        F: Fn(String, DocumentFormat, PageBackground) + 'static,
    {
        let store = DashboardRecentStore::load();
        let default_dir = PathBuf::from(&store.default_notes_dir);
        Self::show_in_folder(parent, default_dir, on_created);
    }

    pub fn show_in_folder<F>(
        parent: Option<&impl IsA<Window>>,
        target_folder: PathBuf,
        on_created: F,
    ) where
        F: Fn(String, DocumentFormat, PageBackground) + 'static,
    {
        let window = Window::builder()
            .title("Nuovo Documento — UniNote")
            .modal(true)
            .default_width(540)
            .default_height(540)
            .css_classes(["uninote-dialog", "dms-dialog"])
            .build();

        if !libadwaita::StyleManager::default().is_dark() {
            window.add_css_class("light-theme");
        }

        if let Some(p) = parent {
            window.set_transient_for(Some(p.as_ref()));
        }

        let main_box = GtkBox::builder()
            .orientation(Orientation::Vertical)
            .spacing(16)
            .margin_start(28)
            .margin_end(28)
            .margin_top(24)
            .margin_bottom(24)
            .build();

        let lbl_title = Label::builder()
            .label("Crea Nuovo Documento")
            .xalign(0.0)
            .css_classes(["title-1", "heading"])
            .build();
        main_box.append(&lbl_title);

        let folder_name = target_folder
            .file_name()
            .map(|n| n.to_string_lossy().to_string())
            .unwrap_or_else(|| "UniNote".into());
        let lbl_subtitle = Label::builder()
            .label(format!(
                "Destinazione: {} — Scegli formato e layout",
                folder_name
            ))
            .xalign(0.0)
            .css_classes(["dim-label"])
            .build();
        main_box.append(&lbl_subtitle);

        // Nome Documento
        let lbl_name = Label::builder()
            .label("Titolo Documento:")
            .xalign(0.0)
            .css_classes(["heading"])
            .build();
        main_box.append(&lbl_name);

        let entry_name = Entry::builder()
            .text("")
            .placeholder_text("Nuova nota (lascia vuoto per nome automatico)")
            .css_classes(["dms-entry"])
            .build();
        main_box.append(&entry_name);

        let lbl_error = Label::builder()
            .label("")
            .xalign(0.0)
            .css_classes(["dms-dialog-error"])
            .visible(false)
            .build();
        main_box.append(&lbl_error);

        // Selezione Formato
        let lbl_format = Label::builder()
            .label("Formato di Studio:")
            .xalign(0.0)
            .css_classes(["heading"])
            .build();
        main_box.append(&lbl_format);

        let format_box = GtkBox::builder()
            .orientation(Orientation::Horizontal)
            .spacing(14)
            .homogeneous(true)
            .build();

        let make_format_card =
            |icon_kind: IconKind, title: &str, subtitle: &str| -> (Button, GtkBox) {
                let card_content = GtkBox::builder()
                    .orientation(Orientation::Vertical)
                    .spacing(4)
                    .valign(Align::Center)
                    .build();
                let header_row = GtkBox::builder()
                    .orientation(Orientation::Horizontal)
                    .spacing(8)
                    .valign(Align::Center)
                    .build();
                header_row.append(&create_icon(icon_kind, 20, None));
                header_row.append(
                    &Label::builder()
                        .label(title)
                        .css_classes(["heading"])
                        .xalign(0.0)
                        .build(),
                );
                card_content.append(&header_row);
                card_content.append(
                    &Label::builder()
                        .label(subtitle)
                        .css_classes(["dim-label"])
                        .xalign(0.0)
                        .build(),
                );
                let btn = Button::builder()
                    .child(&card_content)
                    .css_classes(["dms-format-card"])
                    .build();
                (btn, card_content)
            };

        let (btn_notebook, _) = make_format_card(
            IconKind::Page,
            "Quaderno A4",
            "Pagine discrete standard verticali",
        );
        btn_notebook.add_css_class("selected");

        let (btn_whiteboard, _) = make_format_card(
            IconKind::Line,
            "Lavagna Infinita",
            "Spazio libero continuo (-∞, +∞)",
        );

        format_box.append(&btn_notebook);
        format_box.append(&btn_whiteboard);
        main_box.append(&format_box);

        let selected_format = Rc::new(RefCell::new(DocumentFormat::Notebook));

        // Sfondo Pagina (valido per Quaderno A4) - 3 Card Selezionabili
        let bg_container = GtkBox::builder()
            .orientation(Orientation::Vertical)
            .spacing(8)
            .build();

        let lbl_bg = Label::builder()
            .label("Sfondo Pagina Quaderno:")
            .xalign(0.0)
            .css_classes(["heading"])
            .build();
        bg_container.append(&lbl_bg);

        let paper_cards_box = GtkBox::builder()
            .orientation(Orientation::Horizontal)
            .spacing(10)
            .homogeneous(true)
            .build();

        let selected_bg = Rc::new(Cell::new(0u32)); // 0 = Grid, 1 = Ruled, 2 = Blank

        let make_paper_card = |title: &str, subtitle: &str| -> Button {
            let c = GtkBox::builder()
                .orientation(Orientation::Vertical)
                .spacing(2)
                .valign(Align::Center)
                .build();
            c.append(
                &Label::builder()
                    .label(title)
                    .css_classes(["heading"])
                    .xalign(0.5)
                    .build(),
            );
            c.append(
                &Label::builder()
                    .label(subtitle)
                    .css_classes(["dim-label"])
                    .xalign(0.5)
                    .build(),
            );
            Button::builder()
                .child(&c)
                .css_classes(["dms-paper-preview-card"])
                .build()
        };

        let btn_bg_grid = make_paper_card("Quadretti", "5 mm");
        btn_bg_grid.add_css_class("selected");
        let btn_bg_ruled = make_paper_card("Righe", "8 mm");
        let btn_bg_blank = make_paper_card("Bianco", "Naturale");

        paper_cards_box.append(&btn_bg_grid);
        paper_cards_box.append(&btn_bg_ruled);
        paper_cards_box.append(&btn_bg_blank);
        bg_container.append(&paper_cards_box);
        main_box.append(&bg_container);

        let s_bg_g = selected_bg.clone();
        let b_g1 = btn_bg_grid.clone();
        let b_r1 = btn_bg_ruled.clone();
        let b_b1 = btn_bg_blank.clone();
        btn_bg_grid.connect_clicked(move |_| {
            s_bg_g.set(0);
            b_g1.add_css_class("selected");
            b_r1.remove_css_class("selected");
            b_b1.remove_css_class("selected");
        });

        let s_bg_r = selected_bg.clone();
        let b_g2 = btn_bg_grid.clone();
        let b_r2 = btn_bg_ruled.clone();
        let b_b2 = btn_bg_blank.clone();
        btn_bg_ruled.connect_clicked(move |_| {
            s_bg_r.set(1);
            b_r2.add_css_class("selected");
            b_g2.remove_css_class("selected");
            b_b2.remove_css_class("selected");
        });

        let s_bg_b = selected_bg.clone();
        let b_g3 = btn_bg_grid.clone();
        let b_r3 = btn_bg_ruled.clone();
        let b_b3 = btn_bg_blank.clone();
        btn_bg_blank.connect_clicked(move |_| {
            s_bg_b.set(2);
            b_b3.add_css_class("selected");
            b_g3.remove_css_class("selected");
            b_r3.remove_css_class("selected");
        });

        let sf_nb = selected_format.clone();
        let b_nb = btn_notebook.clone();
        let b_wb = btn_whiteboard.clone();
        let bg_cont_nb = bg_container.clone();
        btn_notebook.connect_clicked(move |_| {
            *sf_nb.borrow_mut() = DocumentFormat::Notebook;
            b_nb.add_css_class("selected");
            b_wb.remove_css_class("selected");
            bg_cont_nb.set_visible(true);
        });

        let sf_wb = selected_format.clone();
        let b_nb2 = btn_notebook.clone();
        let b_wb2 = btn_whiteboard.clone();
        let bg_cont_wb = bg_container.clone();
        btn_whiteboard.connect_clicked(move |_| {
            *sf_wb.borrow_mut() = DocumentFormat::Whiteboard;
            b_wb2.add_css_class("selected");
            b_nb2.remove_css_class("selected");
            bg_cont_wb.set_visible(false);
        });

        // Pulsanti azione
        let actions_box = GtkBox::builder()
            .orientation(Orientation::Horizontal)
            .spacing(12)
            .halign(Align::End)
            .margin_top(16)
            .build();

        let btn_cancel = Button::builder()
            .label("Annulla")
            .css_classes(["dms-dialog-btn"])
            .build();

        let btn_create = Button::builder()
            .label("Crea Documento")
            .css_classes(["dms-btn-primary"])
            .build();

        actions_box.append(&btn_cancel);
        actions_box.append(&btn_create);
        main_box.append(&actions_box);

        let win_cancel = window.clone();
        btn_cancel.connect_clicked(move |_| {
            win_cancel.close();
        });

        let win_create = window.clone();
        let callback = Rc::new(on_created);
        let folder_for_create = target_folder.clone();
        let s_bg_final = selected_bg.clone();
        let err_label_create = lbl_error.clone();
        btn_create.connect_clicked(move |_| {
            let title = entry_name.text().to_string();
            let final_title = if title.trim().is_empty() {
                let (auto_name, _) = next_available_note_path_in_dir(&folder_for_create);
                auto_name
            } else {
                match validate_document_title(&title) {
                    Ok(clean_title) => clean_title,
                    Err(err_msg) => {
                        err_label_create.set_label(err_msg);
                        err_label_create.set_visible(true);
                        return;
                    }
                }
            };
            let format = *selected_format.borrow();
            let background = if format == DocumentFormat::Whiteboard {
                PageBackground::Blank
            } else {
                match s_bg_final.get() {
                    1 => PageBackground::Ruled {
                        line_spacing: 22.68,
                        margin_left: 35.0,
                    },
                    2 => PageBackground::Blank,
                    _ => PageBackground::Grid { grid_size: 14.17 },
                }
            };

            win_create.close();
            callback(final_title, format, background);
        });

        window.set_child(Some(&main_box));
        window.present();
    }
}

pub type OpenDocCallback = Rc<RefCell<Option<Box<dyn Fn(PathBuf)>>>>;
pub type CreateDocCallback =
    Rc<RefCell<Option<Box<dyn Fn(String, DocumentFormat, PageBackground)>>>>;
pub type OpenSettingsCallback = Rc<RefCell<Option<Box<dyn Fn()>>>>;
pub type ImportPdfCallback = Rc<RefCell<Option<Box<dyn Fn(PathBuf)>>>>;

/// Componente Hub Documenti / Dashboard iniziale di UniNote.
pub struct UniNoteDashboard {
    container: GtkBox,
    flow_box: FlowBox,
    search_entry: SearchEntry,
    empty_box: GtkBox,
    folder_list_box: GtkBox,
    breadcrumbs_bar: GtkBox,
    btn_up: Button,
    store: Rc<RefCell<DashboardRecentStore>>,
    root_folder: PathBuf,
    current_folder: Rc<RefCell<PathBuf>>,
    on_open_document: OpenDocCallback,
    on_create_document: CreateDocCallback,
    on_open_settings: OpenSettingsCallback,
    on_import_pdf: ImportPdfCallback,
}

impl Default for UniNoteDashboard {
    fn default() -> Self {
        Self::new()
    }
}

impl UniNoteDashboard {
    /// Inizializza una nuova Dashboard caricando l'archivio dei documenti recenti.
    pub fn new() -> Self {
        let store = Rc::new(RefCell::new(DashboardRecentStore::load()));
        let root = PathBuf::from(&store.borrow().default_notes_dir);
        Self::with_store_and_root(store, root)
    }

    /// Inizializza la Dashboard a partire da uno store condiviso.
    pub fn with_store(store: Rc<RefCell<DashboardRecentStore>>) -> Self {
        let root = PathBuf::from(&store.borrow().default_notes_dir);
        Self::with_store_and_root(store, root)
    }

    /// Inizializza la Dashboard a partire da uno store condiviso e da una cartella radice specifica.
    pub fn with_store_and_root(
        store: Rc<RefCell<DashboardRecentStore>>,
        root_folder: PathBuf,
    ) -> Self {
        if !root_folder.exists() {
            let _ = fs::create_dir_all(&root_folder);
        }

        let current_folder = Rc::new(RefCell::new(root_folder.clone()));

        // Contenitore principale orizzontale: Sidebar a sinistra + Area Contenuti a destra
        let main_box = GtkBox::builder()
            .orientation(Orientation::Horizontal)
            .spacing(0)
            .hexpand(true)
            .vexpand(true)
            .can_target(true)
            .css_classes(["dms-dashboard", "dms-dashboard-split"])
            .build();

        // -------------------------------------------------------------------------
        // 1. BARRA LATERALE (SIDEBAR ~260px)
        // -------------------------------------------------------------------------
        let sidebar_box = GtkBox::builder()
            .orientation(Orientation::Vertical)
            .spacing(12)
            .width_request(260)
            .margin_start(16)
            .margin_end(0)
            .margin_top(20)
            .margin_bottom(20)
            .css_classes(["dms-dashboard-sidebar"])
            .build();

        let sidebar_header_box = GtkBox::builder()
            .orientation(Orientation::Horizontal)
            .spacing(8)
            .valign(Align::Center)
            .build();

        let lbl_sidebar_title = Label::builder()
            .label("Cartelle")
            .xalign(0.0)
            .hexpand(true)
            .css_classes(["title-3", "heading"])
            .build();
        sidebar_header_box.append(&lbl_sidebar_title);
        sidebar_box.append(&sidebar_header_box);

        let btn_new_folder = {
            let b = GtkBox::builder()
                .orientation(Orientation::Horizontal)
                .spacing(6)
                .valign(Align::Center)
                .halign(Align::Center)
                .build();
            b.append(&create_icon(IconKind::FolderPlus, 16, None));
            b.append(&Label::builder().label("Nuova Cartella").build());
            Button::builder()
                .child(&b)
                .css_classes(["dms-btn-new-folder"])
                .build()
        };
        sidebar_box.append(&btn_new_folder);

        let folder_list_box = GtkBox::builder()
            .orientation(Orientation::Vertical)
            .spacing(4)
            .build();

        let folder_scroll = ScrolledWindow::builder()
            .child(&folder_list_box)
            .hscrollbar_policy(gtk4::PolicyType::Never)
            .vscrollbar_policy(gtk4::PolicyType::Automatic)
            .vexpand(true)
            .build();
        sidebar_box.append(&folder_scroll);

        main_box.append(&sidebar_box);

        // Separatore verticale DMS
        let vsep = GtkBox::builder()
            .css_classes(["dms-sidebar-separator"])
            .width_request(1)
            .build();
        main_box.append(&vsep);

        // -------------------------------------------------------------------------
        // 2. AREA CONTENUTI DESTRA
        // -------------------------------------------------------------------------
        let content_box = GtkBox::builder()
            .orientation(Orientation::Vertical)
            .spacing(16)
            .hexpand(true)
            .vexpand(true)
            .margin_start(24)
            .margin_end(24)
            .margin_top(20)
            .margin_bottom(28)
            .build();

        // Top Bar
        let top_bar = GtkBox::builder()
            .orientation(Orientation::Horizontal)
            .spacing(12)
            .valign(Align::Center)
            .build();

        let brand_box = GtkBox::builder()
            .orientation(Orientation::Horizontal)
            .spacing(10)
            .valign(Align::Center)
            .css_classes(["dms-dashboard-brand"])
            .build();

        let logo_icon = create_icon(IconKind::AppLogo, 36, None);
        brand_box.append(&logo_icon);

        let brand_labels = GtkBox::builder()
            .orientation(Orientation::Vertical)
            .valign(Align::Center)
            .build();

        let lbl_app_title = Label::builder()
            .label("UniNote")
            .xalign(0.0)
            .css_classes(["title-2", "brand-title"])
            .build();
        brand_labels.append(&lbl_app_title);

        let lbl_hub_subtitle = Label::builder()
            .label("Hub Documenti Accademico")
            .xalign(0.0)
            .css_classes(["dim-label"])
            .build();
        brand_labels.append(&lbl_hub_subtitle);
        brand_box.append(&brand_labels);
        top_bar.append(&brand_box);

        let spacer_left = GtkBox::builder().hexpand(true).build();
        top_bar.append(&spacer_left);

        let search_entry = SearchEntry::builder()
            .placeholder_text("Cerca quaderni e appunti...")
            .width_request(320)
            .css_classes(["dms-search-entry"])
            .build();
        top_bar.append(&search_entry);

        let spacer_right = GtkBox::builder().hexpand(true).build();
        top_bar.append(&spacer_right);

        let btn_new_doc = {
            let b = GtkBox::builder()
                .orientation(Orientation::Horizontal)
                .spacing(6)
                .valign(Align::Center)
                .build();
            b.append(&create_icon(IconKind::Add, 16, None));
            b.append(&Label::builder().label("Nuovo Documento").build());
            Button::builder()
                .child(&b)
                .css_classes(["dms-header-btn-primary"])
                .valign(Align::Center)
                .build()
        };
        top_bar.append(&btn_new_doc);

        let btn_import_pdf = {
            let b = GtkBox::builder()
                .orientation(Orientation::Horizontal)
                .spacing(6)
                .valign(Align::Center)
                .build();
            b.append(&create_icon(IconKind::Page, 16, None));
            b.append(&Label::new(Some("Nuovo da PDF")));
            Button::builder()
                .child(&b)
                .tooltip_text("Importa dispense o slide accademiche creando un quaderno")
                .css_classes(["dms-header-btn-secondary"])
                .valign(Align::Center)
                .build()
        };
        top_bar.append(&btn_import_pdf);

        let btn_open_file = {
            let b = GtkBox::builder()
                .orientation(Orientation::Horizontal)
                .spacing(6)
                .valign(Align::Center)
                .build();
            b.append(&create_icon(IconKind::FolderOpen, 16, None));
            b.append(&Label::new(Some("Apri File")));
            Button::builder()
                .child(&b)
                .css_classes(["dms-header-btn-secondary"])
                .valign(Align::Center)
                .build()
        };
        top_bar.append(&btn_open_file);

        let btn_settings = Button::builder()
            .child(&create_icon(IconKind::Settings, 18, None))
            .tooltip_text("Impostazioni UniNote")
            .css_classes(["dms-header-btn-icon"])
            .valign(Align::Center)
            .build();
        top_bar.append(&btn_settings);

        content_box.append(&top_bar);

        // Barra dei Breadcrumbs con pulsante livello superiore
        let breadcrumbs_bar = GtkBox::builder()
            .orientation(Orientation::Horizontal)
            .spacing(8)
            .valign(Align::Center)
            .css_classes(["dms-breadcrumbs-bar"])
            .build();

        let btn_up = Button::builder()
            .child(&create_icon(IconKind::ChevronLeft, 14, None))
            .tooltip_text("Livello superiore")
            .css_classes(["dms-btn-up", "dms-action-btn"])
            .valign(Align::Center)
            .build();

        content_box.append(&breadcrumbs_bar);

        // FlowBox per documenti e cartelle
        let flow_box = FlowBox::builder()
            .valign(Align::Start)
            .halign(Align::Start)
            .column_spacing(24)
            .row_spacing(24)
            .min_children_per_line(1)
            .max_children_per_line(6)
            .selection_mode(gtk4::SelectionMode::None)
            .homogeneous(false)
            .css_classes(["dms-dashboard-grid"])
            .build();

        let empty_box = GtkBox::builder()
            .orientation(Orientation::Vertical)
            .spacing(12)
            .halign(Align::Center)
            .valign(Align::Center)
            .vexpand(true)
            .margin_top(60)
            .margin_bottom(60)
            .build();

        let empty_title = Label::builder()
            .label("Nessun documento trovato")
            .css_classes(["title-2"])
            .build();
        let empty_desc = Label::builder()
            .label("Crea un nuovo quaderno A4 o una lavagna infinita per iniziare a scrivere.")
            .css_classes(["dim-label"])
            .build();

        empty_box.append(&empty_title);
        empty_box.append(&empty_desc);
        empty_box.set_visible(false);

        let grid_content_box = GtkBox::builder()
            .orientation(Orientation::Vertical)
            .spacing(12)
            .build();
        grid_content_box.append(&flow_box);
        grid_content_box.append(&empty_box);

        let content_scrolled = ScrolledWindow::builder()
            .child(&grid_content_box)
            .hscrollbar_policy(gtk4::PolicyType::Never)
            .vscrollbar_policy(gtk4::PolicyType::Automatic)
            .hexpand(true)
            .vexpand(true)
            .build();

        content_box.append(&content_scrolled);
        main_box.append(&content_box);

        let on_open_document = Rc::new(RefCell::new(None));
        let on_create_document = Rc::new(RefCell::new(None));
        let on_open_settings = Rc::new(RefCell::new(None));
        let on_import_pdf = Rc::new(RefCell::new(None));

        let dashboard = Self {
            container: main_box,
            flow_box,
            search_entry,
            empty_box,
            folder_list_box,
            breadcrumbs_bar,
            btn_up: btn_up.clone(),
            store,
            root_folder,
            current_folder,
            on_open_document,
            on_create_document,
            on_open_settings,
            on_import_pdf,
        };

        dashboard.wire_signals(
            btn_new_doc,
            btn_new_folder,
            btn_up,
            btn_import_pdf,
            btn_open_file,
            btn_settings,
        );
        dashboard.refresh();

        dashboard
    }

    /// Collega i segnali di ricerca, apertura file, importazione PDF, cartelle e creazione documento.
    fn wire_signals(
        &self,
        btn_new_doc: Button,
        btn_new_folder: Button,
        btn_up: Button,
        btn_import: Button,
        btn_open: Button,
        btn_settings: Button,
    ) {
        let store_ref = self.store.clone();
        let flow_ref = self.flow_box.clone();
        let empty_ref = self.empty_box.clone();
        let open_cb = self.on_open_document.clone();
        let cur_folder = self.current_folder.clone();
        let root_folder = self.root_folder.clone();
        let folder_list_box = self.folder_list_box.clone();
        let breadcrumbs_bar = self.breadcrumbs_bar.clone();
        let btn_up_ref = btn_up.clone();
        let search_entry_for_search = self.search_entry.clone();

        let nav_cb: Rc<dyn Fn(PathBuf)> = {
            let cur_f = cur_folder.clone();
            let fl = flow_ref.clone();
            let em = empty_ref.clone();
            let st = store_ref.clone();
            let se = search_entry_for_search.clone();
            let flb = folder_list_box.clone();
            let bcb = breadcrumbs_bar.clone();
            let b_up = btn_up_ref.clone();
            let root_f = root_folder.clone();
            let od = open_cb.clone();
            Rc::new(move |target: PathBuf| {
                let is_valid = is_safe_subpath(&root_f, &target) || target == root_f;
                if is_valid {
                    *cur_f.borrow_mut() = target;
                } else {
                    *cur_f.borrow_mut() = root_f.clone();
                }
                Self::refresh_all(
                    &st,
                    &cur_f,
                    &root_f,
                    &se.text(),
                    &flb,
                    &bcb,
                    &b_up,
                    &fl,
                    &em,
                    &od,
                );
            })
        };

        let refresh_cb: Rc<dyn Fn()> = {
            let cur_f = cur_folder.clone();
            let fl = flow_ref.clone();
            let em = empty_ref.clone();
            let st = store_ref.clone();
            let se = search_entry_for_search;
            let flb = folder_list_box;
            let bcb = breadcrumbs_bar;
            let b_up = btn_up_ref;
            let root_f = root_folder.clone();
            let od = open_cb.clone();
            Rc::new(move || {
                Self::refresh_all(
                    &st,
                    &cur_f,
                    &root_f,
                    &se.text(),
                    &flb,
                    &bcb,
                    &b_up,
                    &fl,
                    &em,
                    &od,
                );
            })
        };

        // Ricerca con debounce (~150 ms): aggiorna solo la FlowBox, non sidebar/breadcrumb.
        let debounce_source: Rc<RefCell<Option<glib::SourceId>>> = Rc::new(RefCell::new(None));
        let search_store = store_ref.clone();
        let search_cur = cur_folder.clone();
        let search_root = root_folder.clone();
        let search_flow = flow_ref;
        let search_empty = empty_ref;
        let search_open = open_cb.clone();
        let search_nav = nav_cb.clone();
        let search_refresh = refresh_cb.clone();
        // Uso il segnale `changed` (immediato) con debounce esplicito a ~150 ms:
        // `search-changed` di GtkSearchEntry aggiungerebbe un ulteriore ritardo interno.
        self.search_entry.connect_changed(move |entry| {
            if let Some(id) = debounce_source.borrow_mut().take() {
                id.remove();
            }
            let query = entry.text().to_string();
            let st = search_store.clone();
            let cur_f = search_cur.clone();
            let root_f = search_root.clone();
            let fl = search_flow.clone();
            let em = search_empty.clone();
            let od = search_open.clone();
            let nav = search_nav.clone();
            let refresh = search_refresh.clone();
            let holder = debounce_source.clone();
            let source_id = glib::timeout_add_local_once(
                Duration::from_millis(SEARCH_DEBOUNCE_MS),
                move || {
                    *holder.borrow_mut() = None;
                    let cur = cur_f.borrow().clone();
                    Self::populate_flowbox(
                        &fl, &em, &st, &cur, &root_f, &query, &od, &nav, &refresh,
                    );
                },
            );
            *debounce_source.borrow_mut() = Some(source_id);
        });

        // Pulsante Livello Superiore
        let cur_f_up = cur_folder.clone();
        let root_f_up = root_folder.clone();
        let nav_cb_up = nav_cb.clone();
        btn_up.connect_clicked(move |_| {
            let cur = cur_f_up.borrow().clone();
            if cur != root_f_up {
                if let Some(parent) = cur.parent() {
                    if parent.starts_with(&root_f_up) {
                        nav_cb_up(parent.to_path_buf());
                        return;
                    }
                }
                nav_cb_up(root_f_up.clone());
            }
        });

        // Pulsante + Nuova Cartella
        let cur_f_mkdir = cur_folder.clone();
        let nav_cb_mkdir = nav_cb.clone();
        btn_new_folder.connect_clicked(move |btn| {
            let parent_win = btn.root().and_then(|r| r.downcast::<Window>().ok());
            let target_dir = cur_f_mkdir.borrow().clone();
            let nav = nav_cb_mkdir.clone();
            CreateFolderDialog::show(parent_win.as_ref(), target_dir, move |new_folder| {
                nav(new_folder);
            });
        });

        // Pulsante + Nuovo Documento
        let cur_f_doc = cur_folder;
        let create_cb = self.on_create_document.clone();
        btn_new_doc.connect_clicked(move |btn| {
            let parent_win = btn.root().and_then(|r| r.downcast::<Window>().ok());
            let target_dir = cur_f_doc.borrow().clone();
            let c_cb = create_cb.clone();
            CreateDocumentDialog::show_in_folder(
                parent_win.as_ref(),
                target_dir,
                move |title, format, bg| {
                    if let Some(ref cb) = *c_cb.borrow() {
                        cb(title, format, bg);
                    }
                },
            );
        });

        // Pulsante Nuovo da PDF...
        let import_cb = self.on_import_pdf.clone();
        let store_for_import = self.store.clone();
        let ref_import = refresh_cb.clone();
        btn_import.connect_clicked(move |btn| {
            let parent_win = btn.root().and_then(|r| r.downcast::<Window>().ok());
            let dialog = FileDialog::builder()
                .title("Seleziona File PDF da Importare")
                .modal(true)
                .build();

            let filter = gtk4::FileFilter::new();
            filter.set_name(Some("Documenti PDF (*.pdf)"));
            filter.add_pattern("*.pdf");
            filter.add_mime_type("application/pdf");
            let filters = gio::ListStore::new::<gtk4::FileFilter>();
            filters.append(&filter);
            dialog.set_filters(Some(&filters));

            let imp_cb = import_cb.clone();
            let st = store_for_import.clone();
            let do_ref = ref_import.clone();
            let parent_for_err = parent_win.clone();

            dialog.open(parent_win.as_ref(), gio::Cancellable::NONE, move |res| {
                if let Ok(file) = res {
                    if let Some(path) = file.path() {
                        let path_clone = path.clone();
                        let title = path
                            .file_stem()
                            .and_then(|s| s.to_str())
                            .unwrap_or("Documento PDF")
                            .to_string();

                        let meta = RecentDocumentMeta {
                            file_path: path.to_string_lossy().to_string(),
                            title,
                            format: DocumentFormat::Notebook,
                            last_modified_timestamp: std::time::SystemTime::now()
                                .duration_since(std::time::UNIX_EPOCH)
                                .map(|d| d.as_secs())
                                .unwrap_or(0),
                            page_count: 1,
                            thumbnail_path: None,
                        };

                        let snapshot = st.borrow().recent_files.clone();
                        st.borrow_mut().add_recent(meta);
                        if let Err(err) = save_store_checked(&st) {
                            st.borrow_mut().recent_files = snapshot;
                            show_error_dialog(
                                parent_for_err.as_ref(),
                                "Errore salvataggio recenti",
                                &err,
                            );
                            return;
                        }
                        do_ref();

                        if let Some(ref cb) = *imp_cb.borrow() {
                            cb(path_clone);
                        }
                    }
                }
            });
        });

        // Pulsante Apri File...
        let open_doc_cb = self.on_open_document.clone();
        let store_for_open = self.store.clone();
        let ref_open = refresh_cb;
        btn_open.connect_clicked(move |btn| {
            let parent_win = btn.root().and_then(|r| r.downcast::<Window>().ok());
            let dialog = FileDialog::builder()
                .title("Apri Documento UniNote o PDF")
                .modal(true)
                .build();

            let filter = gtk4::FileFilter::new();
            filter.set_name(Some("Documenti UniNote e PDF (*.uninote, *.pdf)"));
            filter.add_pattern("*.uninote");
            filter.add_pattern("*.pdf");
            filter.add_mime_type("application/pdf");
            let filters = gio::ListStore::new::<gtk4::FileFilter>();
            filters.append(&filter);
            dialog.set_filters(Some(&filters));

            let od_cb = open_doc_cb.clone();
            let st = store_for_open.clone();
            let do_ref = ref_open.clone();
            let parent_for_err = parent_win.clone();
            dialog.open(parent_win.as_ref(), gio::Cancellable::NONE, move |res| {
                if let Ok(file) = res {
                    if let Some(path) = file.path() {
                        let path_clone = path.clone();
                        let title = path
                            .file_stem()
                            .and_then(|s| s.to_str())
                            .unwrap_or("Documento")
                            .to_string();

                        let meta = RecentDocumentMeta {
                            file_path: path.to_string_lossy().to_string(),
                            title,
                            format: DocumentFormat::Notebook,
                            last_modified_timestamp: std::time::SystemTime::now()
                                .duration_since(std::time::UNIX_EPOCH)
                                .map(|d| d.as_secs())
                                .unwrap_or(0),
                            page_count: 1,
                            thumbnail_path: None,
                        };

                        let snapshot = st.borrow().recent_files.clone();
                        st.borrow_mut().add_recent(meta);
                        if let Err(err) = save_store_checked(&st) {
                            st.borrow_mut().recent_files = snapshot;
                            show_error_dialog(
                                parent_for_err.as_ref(),
                                "Errore salvataggio recenti",
                                &err,
                            );
                            return;
                        }
                        do_ref();

                        if let Some(ref cb) = *od_cb.borrow() {
                            cb(path_clone);
                        }
                    }
                }
            });
        });

        // Pulsante Impostazioni
        let settings_cb = self.on_open_settings.clone();
        btn_settings.connect_clicked(move |_| {
            if let Some(ref cb) = *settings_cb.borrow() {
                cb();
            }
        });
    }

    /// Ricarica e sincronizza simultaneamente sidebar, breadcrumb e flowbox.
    #[allow(clippy::too_many_arguments)]
    fn refresh_all(
        store: &Rc<RefCell<DashboardRecentStore>>,
        current_folder: &Rc<RefCell<PathBuf>>,
        root_folder: &Path,
        query: &str,
        folder_list_box: &GtkBox,
        breadcrumbs_bar: &GtkBox,
        btn_up: &Button,
        flow_box: &FlowBox,
        empty_box: &GtkBox,
        open_cb: &OpenDocCallback,
    ) {
        store.borrow_mut().sanitize_existing_files();

        let cur_f_rc = current_folder.clone();
        let st_rc = store.clone();
        let fl_rc = flow_box.clone();
        let em_rc = empty_box.clone();
        let flb_rc = folder_list_box.clone();
        let bcb_rc = breadcrumbs_bar.clone();
        let b_up_rc = btn_up.clone();
        let od_rc = open_cb.clone();
        let root_f_rc = root_folder.to_path_buf();
        let q_string = query.to_string();

        let nav_cb: Rc<dyn Fn(PathBuf)> = {
            let cur_f = cur_f_rc.clone();
            let st = st_rc.clone();
            let fl = fl_rc.clone();
            let em = em_rc.clone();
            let flb = flb_rc.clone();
            let bcb = bcb_rc.clone();
            let b_up = b_up_rc.clone();
            let root_f = root_f_rc.clone();
            let od = od_rc.clone();
            let q = q_string.clone();
            Rc::new(move |target: PathBuf| {
                let is_valid = is_safe_subpath(&root_f, &target) || target == root_f;
                if is_valid {
                    *cur_f.borrow_mut() = target;
                } else {
                    *cur_f.borrow_mut() = root_f.clone();
                }
                Self::refresh_all(&st, &cur_f, &root_f, &q, &flb, &bcb, &b_up, &fl, &em, &od);
            })
        };

        let ref_cb: Rc<dyn Fn()> = {
            let cur_f = cur_f_rc;
            let st = st_rc;
            let fl = fl_rc;
            let em = em_rc;
            let flb = flb_rc;
            let bcb = bcb_rc;
            let b_up = b_up_rc;
            let root_f = root_f_rc;
            let od = od_rc;
            let q = q_string;
            Rc::new(move || {
                Self::refresh_all(&st, &cur_f, &root_f, &q, &flb, &bcb, &b_up, &fl, &em, &od);
            })
        };

        let cur_folder_borrow = current_folder.borrow();
        Self::populate_sidebar(
            folder_list_box,
            root_folder,
            &cur_folder_borrow,
            &nav_cb,
            store,
            &ref_cb,
        );

        Self::populate_breadcrumbs(
            breadcrumbs_bar,
            root_folder,
            &cur_folder_borrow,
            btn_up,
            &nav_cb,
        );

        Self::populate_flowbox(
            flow_box,
            empty_box,
            store,
            &cur_folder_borrow,
            root_folder,
            query,
            open_cb,
            &nav_cb,
            &ref_cb,
        );
    }

    /// Popola la barra laterale delle cartelle con "Tutti i Documenti" e le sottocartelle.
    fn populate_sidebar(
        folder_list_box: &GtkBox,
        root_folder: &Path,
        current_folder: &Path,
        nav_cb: &Rc<dyn Fn(PathBuf)>,
        store: &Rc<RefCell<DashboardRecentStore>>,
        refresh_cb: &Rc<dyn Fn()>,
    ) {
        while let Some(child) = folder_list_box.first_child() {
            folder_list_box.remove(&child);
        }

        let is_at_root = current_folder == root_folder;

        // 2. Sottocartelle ricorsive (scansione limitata e senza symlink)
        let mut all_subfolders = Vec::new();
        Self::collect_subfolders_recursive(root_folder, 1, &mut all_subfolders);
        let root_files_count = scan_directory(root_folder)
            .map(|(_, files)| files.len())
            .unwrap_or(0);
        let total_docs = root_files_count
            + all_subfolders
                .iter()
                .map(|(_, _, count, _)| *count)
                .sum::<usize>();

        // 1. Voce Radice: "Tutti i Documenti"
        let root_item = GtkBox::builder()
            .orientation(Orientation::Horizontal)
            .spacing(8)
            .margin_start(8)
            .margin_end(8)
            .margin_top(2)
            .margin_bottom(2)
            .css_classes(if is_at_root {
                vec!["dms-sidebar-item", "active"]
            } else {
                vec!["dms-sidebar-item"]
            })
            .build();

        let root_icon = create_icon(
            if is_at_root {
                IconKind::FolderOpen
            } else {
                IconKind::Folder
            },
            16,
            None,
        );
        root_item.append(&root_icon);

        let root_label = Label::builder()
            .label("Tutti i Documenti")
            .xalign(0.0)
            .hexpand(true)
            .css_classes(["dms-sidebar-item-label"])
            .build();
        root_item.append(&root_label);

        let root_badge = Label::builder()
            .label(format!("{}", total_docs))
            .css_classes(["dms-sidebar-item-badge"])
            .build();
        root_item.append(&root_badge);

        let gesture_root = GestureClick::new();
        let nav_root = nav_cb.clone();
        let rf = root_folder.to_path_buf();
        gesture_root.connect_pressed(move |_, _, _, _| {
            nav_root(rf.clone());
        });
        root_item.add_controller(gesture_root);
        attach_folder_drop_target(&root_item, root_folder.to_path_buf(), store, refresh_cb);
        folder_list_box.append(&root_item);

        for (path, name, count, depth) in all_subfolders {
            let is_active = current_folder == path;
            let item_box = GtkBox::builder()
                .orientation(Orientation::Horizontal)
                .spacing(8)
                .margin_start(8 + (depth - 1) as i32 * 14)
                .margin_end(8)
                .margin_top(2)
                .margin_bottom(2)
                .css_classes(if is_active {
                    vec!["dms-sidebar-item", "active"]
                } else {
                    vec!["dms-sidebar-item"]
                })
                .build();

            let folder_icon = create_icon(
                if is_active {
                    IconKind::FolderOpen
                } else {
                    IconKind::Folder
                },
                16,
                None,
            );
            item_box.append(&folder_icon);

            let lbl = Label::builder()
                .label(&name)
                .xalign(0.0)
                .hexpand(true)
                .ellipsize(gtk4::pango::EllipsizeMode::End)
                .css_classes(["dms-sidebar-item-label"])
                .build();
            item_box.append(&lbl);

            let badge = Label::builder()
                .label(format!("{}", count))
                .css_classes(["dms-sidebar-item-badge"])
                .build();
            item_box.append(&badge);

            let gesture = GestureClick::new();
            let nav = nav_cb.clone();
            let target_p = path.clone();
            gesture.connect_pressed(move |_, _, _, _| {
                nav(target_p.clone());
            });
            item_box.add_controller(gesture);
            attach_folder_drop_target(&item_box, path.clone(), store, refresh_cb);
            folder_list_box.append(&item_box);
        }
    }

    fn collect_subfolders_recursive(
        dir: &Path,
        depth: usize,
        out: &mut Vec<(PathBuf, String, usize, usize)>,
    ) {
        let mut visited = HashSet::new();
        let mut scanned = 0usize;
        Self::collect_subfolders_guarded(dir, depth, out, &mut visited, &mut scanned);
    }

    fn collect_subfolders_guarded(
        dir: &Path,
        depth: usize,
        out: &mut Vec<(PathBuf, String, usize, usize)>,
        visited: &mut HashSet<PathBuf>,
        scanned: &mut usize,
    ) {
        if depth > MAX_FOLDER_SCAN_DEPTH || *scanned >= MAX_FOLDER_SCAN_ENTRIES {
            return;
        }
        let visit_key = dir.canonicalize().unwrap_or_else(|_| dir.to_path_buf());
        if !visited.insert(visit_key) {
            return;
        }
        let Ok((subfolders, _)) = scan_directory(dir) else {
            return;
        };
        for sub in subfolders {
            if *scanned >= MAX_FOLDER_SCAN_ENTRIES {
                return;
            }
            *scanned += 1;
            out.push((sub.path.clone(), sub.name, sub.item_count, depth));
            if depth < MAX_FOLDER_SCAN_DEPTH {
                Self::collect_subfolders_guarded(&sub.path, depth + 1, out, visited, scanned);
            }
        }
    }

    fn collect_files_recursive(
        dir: &Path,
        depth: usize,
        visited: &mut HashSet<PathBuf>,
        scanned: &mut usize,
        out: &mut Vec<PathBuf>,
    ) {
        if depth > MAX_FOLDER_SCAN_DEPTH || *scanned >= MAX_FOLDER_SCAN_ENTRIES {
            return;
        }
        let visit_key = dir.canonicalize().unwrap_or_else(|_| dir.to_path_buf());
        if !visited.insert(visit_key) {
            return;
        }
        let Ok((subfolders, files)) = scan_directory(dir) else {
            return;
        };
        for file in files {
            if *scanned >= MAX_FOLDER_SCAN_ENTRIES {
                return;
            }
            *scanned += 1;
            out.push(file);
        }
        if depth < MAX_FOLDER_SCAN_DEPTH {
            for sub in subfolders {
                if *scanned >= MAX_FOLDER_SCAN_ENTRIES {
                    return;
                }
                Self::collect_files_recursive(&sub.path, depth + 1, visited, scanned, out);
            }
        }
    }

    /// Popola la barra dei breadcrumb mostrando i segmenti cliccabili del percorso attivo.
    fn populate_breadcrumbs(
        breadcrumbs_bar: &GtkBox,
        root_folder: &Path,
        current_folder: &Path,
        btn_up: &Button,
        nav_cb: &Rc<dyn Fn(PathBuf)>,
    ) {
        while let Some(child) = breadcrumbs_bar.first_child() {
            breadcrumbs_bar.remove(&child);
        }

        let is_at_root = current_folder == root_folder;

        if !is_at_root {
            btn_up.set_visible(true);
            btn_up.set_sensitive(true);
            breadcrumbs_bar.append(btn_up);
        } else {
            btn_up.set_visible(false);
            btn_up.set_sensitive(false);
        }

        let btn_root = Button::builder()
            .label("UniNote")
            .css_classes(if is_at_root {
                vec!["dms-breadcrumb-btn", "active"]
            } else {
                vec!["dms-breadcrumb-btn"]
            })
            .build();
        let nav_r = nav_cb.clone();
        let rf = root_folder.to_path_buf();
        btn_root.connect_clicked(move |_| {
            nav_r(rf.clone());
        });
        breadcrumbs_bar.append(&btn_root);

        if !is_at_root {
            if let Ok(rel) = current_folder.strip_prefix(root_folder) {
                let mut accumulated = root_folder.to_path_buf();
                let components: Vec<_> = rel.components().collect();
                let num_components = components.len();

                for (idx, comp) in components.iter().enumerate() {
                    let sep = Label::builder()
                        .label("/")
                        .css_classes(["dms-breadcrumb-sep"])
                        .build();
                    breadcrumbs_bar.append(&sep);

                    accumulated = accumulated.join(comp);
                    let is_last = idx == num_components - 1;
                    let comp_name = comp.as_os_str().to_string_lossy().to_string();

                    let btn_comp = Button::builder()
                        .label(&comp_name)
                        .css_classes(if is_last {
                            vec!["dms-breadcrumb-btn", "active"]
                        } else {
                            vec!["dms-breadcrumb-btn"]
                        })
                        .build();

                    let nav_c = nav_cb.clone();
                    let target_p = accumulated.clone();
                    btn_comp.connect_clicked(move |_| {
                        nav_c(target_p.clone());
                    });
                    breadcrumbs_bar.append(&btn_comp);
                }
            }
        }
    }

    /// Popola la FlowBox con card cartella e card documenti secondo la cartella attiva o query di ricerca.
    #[allow(clippy::too_many_arguments)]
    fn populate_flowbox(
        flow_box: &FlowBox,
        empty_box: &GtkBox,
        store: &Rc<RefCell<DashboardRecentStore>>,
        current_folder: &Path,
        root_folder: &Path,
        query: &str,
        open_cb: &OpenDocCallback,
        nav_cb: &Rc<dyn Fn(PathBuf)>,
        refresh_cb: &Rc<dyn Fn()>,
    ) {
        while let Some(child) = flow_box.first_child() {
            flow_box.remove(&child);
        }

        let is_searching = !query.trim().is_empty();
        let (subfolders, files_on_disk) = match scan_directory(current_folder) {
            Ok(result) => result,
            Err(err) => {
                set_empty_state_message(
                    empty_box,
                    "Impossibile leggere la cartella",
                    &format!("Errore di accesso a {}: {err}", current_folder.display()),
                );
                empty_box.set_visible(true);
                flow_box.set_visible(false);
                return;
            }
        };
        let mut displayed_count = 0;

        if is_searching {
            let q = query.trim().to_lowercase();
            // Ricerca globale ricorsiva sotto la root: cartelle corrispondenti
            let mut all_folders = Vec::new();
            Self::collect_subfolders_recursive(root_folder, 1, &mut all_folders);
            for (path, name, count, _depth) in all_folders {
                if name.to_lowercase().contains(&q) {
                    let folder = FolderEntry {
                        path,
                        name,
                        item_count: count,
                        last_modified: 0,
                    };
                    let card = Self::create_folder_card(
                        &folder,
                        nav_cb.clone(),
                        refresh_cb.clone(),
                        store,
                    );
                    flow_box.append(&card);
                    displayed_count += 1;
                }
            }

            let mut seen_paths = HashSet::new();
            // Documenti su disco trovati ricorsivamente (anche mai aperti / oltre i 30 recenti)
            let mut all_files = Vec::new();
            let mut visited = HashSet::new();
            let mut scanned = 0usize;
            Self::collect_files_recursive(
                root_folder,
                1,
                &mut visited,
                &mut scanned,
                &mut all_files,
            );
            for file_path in all_files {
                let path_str = file_path.to_string_lossy().to_string();
                if !seen_paths.insert(path_str.clone()) {
                    continue;
                }
                let stem_lower = file_path
                    .file_stem()
                    .map(|s| s.to_string_lossy().to_lowercase())
                    .unwrap_or_default();
                let rel_lower = file_path
                    .strip_prefix(root_folder)
                    .map(|p| p.to_string_lossy().to_lowercase())
                    .unwrap_or_default();
                if !stem_lower.contains(&q) && !rel_lower.contains(&q) {
                    continue;
                }
                let mut meta = store
                    .borrow()
                    .recent_files
                    .iter()
                    .find(|r| r.file_path == path_str)
                    .cloned()
                    .unwrap_or_else(|| {
                        let title = file_path
                            .file_stem()
                            .map(|s| s.to_string_lossy().to_string())
                            .unwrap_or_else(|| "Nuova nota".to_string());
                        RecentDocumentMeta {
                            file_path: path_str,
                            title,
                            format: DocumentFormat::Notebook,
                            last_modified_timestamp: SystemTime::now()
                                .duration_since(std::time::UNIX_EPOCH)
                                .map(|d| d.as_secs())
                                .unwrap_or(0),
                            page_count: 1,
                            thumbnail_path: None,
                        }
                    });
                if let Some((format, page_count)) = cached_document_metadata(&file_path) {
                    meta.format = format;
                    meta.page_count = page_count;
                }
                let card =
                    Self::create_card_with_refresh(&meta, open_cb, store, refresh_cb.clone());
                flow_box.append(&card);
                displayed_count += 1;
            }

            // Recenti esterni alla root o con titolo corrispondente non già visualizzati
            let filtered_recents = store.borrow().filter_by_query(&q);
            for meta in filtered_recents {
                if seen_paths.contains(&meta.file_path) {
                    continue;
                }
                seen_paths.insert(meta.file_path.clone());
                let mut resolved_meta = meta;
                let p = Path::new(&resolved_meta.file_path);
                if p.exists() {
                    if let Some((format, page_count)) = cached_document_metadata(p) {
                        resolved_meta.format = format;
                        resolved_meta.page_count = page_count;
                    }
                }
                let card = Self::create_card_with_refresh(
                    &resolved_meta,
                    open_cb,
                    store,
                    refresh_cb.clone(),
                );
                flow_box.append(&card);
                displayed_count += 1;
            }
        } else {
            // Vista normale della cartella corrente
            // 1. Mostra card per ogni sottocartella diretta
            for folder in subfolders {
                let card =
                    Self::create_folder_card(&folder, nav_cb.clone(), refresh_cb.clone(), store);
                flow_box.append(&card);
                displayed_count += 1;
            }

            // 2. Mostra card per ogni documento in current_folder
            let mut seen_paths = std::collections::HashSet::new();

            // File fisici su disco nella cartella corrente
            for file_path in files_on_disk {
                let path_str = file_path.to_string_lossy().to_string();
                seen_paths.insert(path_str.clone());

                let mut meta = store
                    .borrow()
                    .recent_files
                    .iter()
                    .find(|r| r.file_path == path_str)
                    .cloned()
                    .unwrap_or_else(|| {
                        let title = file_path
                            .file_stem()
                            .map(|s| s.to_string_lossy().to_string())
                            .unwrap_or_else(|| "Nuova nota".to_string());
                        RecentDocumentMeta {
                            file_path: path_str,
                            title,
                            format: DocumentFormat::Notebook,
                            last_modified_timestamp: std::time::SystemTime::now()
                                .duration_since(std::time::UNIX_EPOCH)
                                .map(|d| d.as_secs())
                                .unwrap_or(0),
                            page_count: 1,
                            thumbnail_path: None,
                        }
                    });

                // Se il file esiste su disco, sincronizziamo formato reale e page_count (da cache)
                if let Some((format, page_count)) = cached_document_metadata(&file_path) {
                    meta.format = format;
                    meta.page_count = page_count;
                }

                let card =
                    Self::create_card_with_refresh(&meta, open_cb, store, refresh_cb.clone());
                flow_box.append(&card);
                displayed_count += 1;
            }

            // Se ci troviamo alla radice, includiamo eventuali file recenti esterni (non memorizzati dentro root_folder o sue sottocartelle)
            if current_folder == root_folder {
                for meta in &store.borrow().recent_files {
                    let p = Path::new(&meta.file_path);
                    if p.exists()
                        && !p.starts_with(root_folder)
                        && !seen_paths.contains(&meta.file_path)
                    {
                        seen_paths.insert(meta.file_path.clone());
                        let mut resolved_meta = meta.clone();
                        if let Some((format, page_count)) = cached_document_metadata(p) {
                            resolved_meta.format = format;
                            resolved_meta.page_count = page_count;
                        }
                        let card = Self::create_card_with_refresh(
                            &resolved_meta,
                            open_cb,
                            store,
                            refresh_cb.clone(),
                        );
                        flow_box.append(&card);
                        displayed_count += 1;
                    }
                }
            }
        }

        if displayed_count == 0 {
            set_empty_state_message(
                empty_box,
                "Nessun documento trovato",
                "Crea un nuovo quaderno A4 o una lavagna infinita per iniziare a scrivere.",
            );
            empty_box.set_visible(true);
            flow_box.set_visible(false);
        } else {
            empty_box.set_visible(false);
            flow_box.set_visible(true);
        }
    }

    /// Restituisce l'etichetta testuale del badge DMS per il formato documento specificato.
    pub fn format_badge_label(format: DocumentFormat) -> &'static str {
        format_badge_label(format)
    }

    /// Mostra una finestra di dialogo modale di conferma per azioni distruttive o conferme DMS.
    pub fn show_confirmation_dialog<F>(
        parent: Option<&Window>,
        title: &str,
        message: &str,
        confirm_label: &str,
        is_destructive: bool,
        on_confirm: F,
    ) where
        F: FnOnce() + 'static,
    {
        show_confirmation_dialog(
            parent,
            title,
            message,
            confirm_label,
            is_destructive,
            on_confirm,
        )
    }

    /// Crea il widget grafico di una card per una cartella nella `GtkFlowBox`.
    pub fn create_folder_card(
        folder: &FolderEntry,
        nav_cb: Rc<dyn Fn(PathBuf)>,
        refresh_cb: Rc<dyn Fn()>,
        store: &Rc<RefCell<DashboardRecentStore>>,
    ) -> FlowBoxChild {
        let child = FlowBoxChild::new();
        child.add_css_class("dms-flowbox-child");

        let card_box = GtkBox::builder()
            .orientation(Orientation::Vertical)
            .spacing(8)
            .width_request(240)
            .css_classes(["dms-dashboard-card", "dms-folder-card"])
            .can_target(true)
            .build();

        // Area grafica / Icona Cartella a tutta larghezza ed altezza uniforme 260px
        let art_box = GtkBox::builder()
            .orientation(Orientation::Vertical)
            .hexpand(true)
            .halign(Align::Fill)
            .valign(Align::Fill)
            .height_request(260)
            .css_classes(["dms-folder-art"])
            .build();

        let icon_folder = create_icon(IconKind::Folder, 72, None);
        icon_folder.set_halign(Align::Center);
        icon_folder.set_valign(Align::Center);
        icon_folder.set_vexpand(true);
        icon_folder.set_hexpand(true);
        art_box.append(&icon_folder);
        card_box.append(&art_box);

        // Dettagli cartella (titolo + menu contestuale 3 puntini)
        let info_box = GtkBox::builder()
            .orientation(Orientation::Vertical)
            .spacing(4)
            .margin_start(10)
            .margin_end(10)
            .margin_bottom(10)
            .build();

        let title_row = GtkBox::builder()
            .orientation(Orientation::Horizontal)
            .spacing(6)
            .valign(Align::Center)
            .build();

        let lbl_title = Label::builder()
            .label(&folder.name)
            .xalign(0.0)
            .hexpand(true)
            .ellipsize(gtk4::pango::EllipsizeMode::End)
            .css_classes(["dms-folder-title", "heading"])
            .build();
        title_row.append(&lbl_title);

        // Menu contestuale 3 puntini per la cartella
        let btn_menu = Button::builder()
            .child(&create_icon(IconKind::MoreVertical, 14, None))
            .tooltip_text("Opzioni cartella...")
            .css_classes(["dms-card-menu-btn"])
            .valign(Align::Center)
            .halign(Align::End)
            .build();

        let popover = gtk4::Popover::builder()
            .css_classes(["dms-popover", "dms-context-popover"])
            .build();

        let menu_box = GtkBox::builder()
            .orientation(Orientation::Vertical)
            .spacing(2)
            .margin_start(4)
            .margin_end(4)
            .margin_top(4)
            .margin_bottom(4)
            .build();

        let make_folder_menu_item =
            |icon_kind: IconKind, label_text: &str, is_destructive: bool| -> Button {
                let row = GtkBox::builder()
                    .orientation(Orientation::Horizontal)
                    .spacing(10)
                    .valign(Align::Center)
                    .build();
                let icon_color = if is_destructive {
                    Some(gtk4::gdk::RGBA::new(1.0, 0.42, 0.42, 1.0))
                } else {
                    None
                };
                row.append(&create_icon(icon_kind, 16, icon_color));
                row.append(
                    &Label::builder()
                        .label(label_text)
                        .xalign(0.0)
                        .hexpand(true)
                        .build(),
                );
                let mut classes = vec!["dms-menu-item-btn"];
                if is_destructive {
                    classes.push("destructive-action");
                }
                Button::builder().child(&row).css_classes(classes).build()
            };

        let btn_rename = make_folder_menu_item(IconKind::Edit, "Rinomina", false);
        let btn_delete = make_folder_menu_item(IconKind::Trash, "Elimina", true);

        menu_box.append(&btn_rename);
        menu_box.append(&btn_delete);
        popover.set_child(Some(&menu_box));
        popover.set_parent(&btn_menu);

        let pop_clone = popover.clone();
        btn_menu.connect_clicked(move |_| {
            pop_clone.popup();
        });

        // Azione Rinomina Cartella
        let pop_for_ren = popover.clone();
        let folder_for_ren = folder.clone();
        let store_for_ren = store.clone();
        let ref_for_ren = refresh_cb.clone();
        btn_rename.connect_clicked(move |btn| {
            pop_for_ren.popdown();
            let parent_win = btn.root().and_then(|r| r.downcast::<Window>().ok());

            let dlg = Window::builder()
                .title("Rinomina Cartella — UniNote")
                .modal(true)
                .default_width(380)
                .default_height(160)
                .css_classes(["uninote-dialog", "dms-dialog"])
                .build();

            if !libadwaita::StyleManager::default().is_dark() {
                dlg.add_css_class("light-theme");
            }

            if let Some(ref p) = parent_win {
                dlg.set_transient_for(Some(p));
            }

            let dlg_box = GtkBox::builder()
                .orientation(Orientation::Vertical)
                .spacing(12)
                .margin_start(20)
                .margin_end(20)
                .margin_top(20)
                .margin_bottom(20)
                .build();

            let lbl = Label::builder()
                .label("Nuovo nome della cartella:")
                .xalign(0.0)
                .css_classes(["heading"])
                .build();
            dlg_box.append(&lbl);

            let entry = Entry::builder()
                .text(&folder_for_ren.name)
                .css_classes(["dms-entry"])
                .build();
            dlg_box.append(&entry);

            let lbl_err = Label::builder()
                .label("")
                .xalign(0.0)
                .css_classes(["dms-dialog-error"])
                .visible(false)
                .build();
            dlg_box.append(&lbl_err);

            let act_box = GtkBox::builder()
                .orientation(Orientation::Horizontal)
                .spacing(10)
                .halign(Align::End)
                .build();

            let btn_cancel = Button::builder()
                .label("Annulla")
                .css_classes(["dms-dialog-btn"])
                .build();

            let btn_ok = Button::builder()
                .label("Salva")
                .css_classes(["suggested-action", "dms-btn-primary"])
                .build();

            act_box.append(&btn_cancel);
            act_box.append(&btn_ok);
            dlg_box.append(&act_box);
            dlg.set_child(Some(&dlg_box));

            let dlg_cancel = dlg.clone();
            btn_cancel.connect_clicked(move |_| {
                dlg_cancel.close();
            });

            let dlg_ok = dlg.clone();
            let f_old = folder_for_ren.clone();
            let st = store_for_ren.clone();
            let ref_cb = ref_for_ren.clone();
            let err_lbl = lbl_err.clone();
            let ent = entry.clone();

            let do_rename = move || {
                let raw_text = ent.text().to_string();
                let clean_name = match sanitize_folder_name(&raw_text) {
                    Ok(name) => name,
                    Err(e) => {
                        err_lbl.set_label(e);
                        err_lbl.set_visible(true);
                        return;
                    }
                };
                if clean_name == f_old.name {
                    dlg_ok.close();
                    return;
                }
                match rename_folder_with_store(&f_old.path, &clean_name, &st) {
                    Ok(_) => {
                        dlg_ok.close();
                        ref_cb();
                    }
                    Err(err) => {
                        err_lbl.set_label(&err);
                        err_lbl.set_visible(true);
                    }
                }
            };

            let do_ren_btn = do_rename.clone();
            btn_ok.connect_clicked(move |_| {
                do_ren_btn();
            });
            entry.connect_activate(move |_| {
                do_rename();
            });

            dlg.present();
        });

        // Azione Elimina Cartella
        let pop_for_del = popover.clone();
        let folder_for_del = folder.clone();
        let store_for_del = store.clone();
        let ref_for_del = refresh_cb.clone();
        btn_delete.connect_clicked(move |btn| {
            pop_for_del.popdown();
            let parent_win = btn.root().and_then(|r| r.downcast::<Window>().ok());
            let f_del = folder_for_del.clone();
            let st_del = store_for_del.clone();
            let ref_cb = ref_for_del.clone();
            let msg = format!(
                "Sei sicuro di voler eliminare la cartella \"{}\" e tutti i file contenuti?",
                f_del.name
            );
            let parent_for_err = parent_win.clone();

            show_confirmation_dialog(
                parent_win.as_ref(),
                "Elimina Cartella — UniNote",
                &msg,
                "Elimina",
                true,
                move || {
                    if let Err(err) = delete_folder_with_store(&f_del.path, &st_del) {
                        show_error_dialog(
                            parent_for_err.as_ref(),
                            "Errore eliminazione cartella",
                            &err,
                        );
                    }
                    ref_cb();
                },
            );
        });

        title_row.append(&btn_menu);
        info_box.append(&title_row);

        // Badge conteggio elementi nella cartella
        let badge_text = if folder.item_count == 1 {
            "1 elemento".to_string()
        } else {
            format!("{} elementi", folder.item_count)
        };
        let lbl_badge = Label::builder()
            .label(&badge_text)
            .xalign(0.0)
            .css_classes(["dms-folder-badge", "dim-label"])
            .build();
        info_box.append(&lbl_badge);

        card_box.append(&info_box);

        // Cliccando sulla card (esclusi controlli interni come btn_menu) si naviga nella cartella!
        let gesture = GestureClick::new();
        let target_path = folder.path.clone();
        let nav = nav_cb.clone();
        gesture.connect_pressed(move |_, _, _, _| {
            nav(target_path.clone());
        });
        art_box.add_controller(gesture);

        // Aggiungiamo anche il gesture su lbl_title
        let gesture_lbl = GestureClick::new();
        let target_path_lbl = folder.path.clone();
        let nav_lbl = nav_cb;
        gesture_lbl.connect_pressed(move |_, _, _, _| {
            nav_lbl(target_path_lbl.clone());
        });
        lbl_title.add_controller(gesture_lbl);

        // Collega DropTarget per ricevere note trascinate col cursore
        attach_folder_drop_target(&card_box, folder.path.clone(), store, &refresh_cb);

        child.set_child(Some(&card_box));
        child
    }

    /// Mostra il dialogo Adwaita per spostare un documento tra cartelle e sottocartelle.
    pub fn open_move_dialog(
        meta: &RecentDocumentMeta,
        store: &Rc<RefCell<DashboardRecentStore>>,
        refresh_cb: Rc<dyn Fn()>,
        parent_win: Option<&Window>,
    ) {
        let src_path = PathBuf::from(&meta.file_path);
        let current_parent = src_path.parent().map(|p| p.to_path_buf());
        let root_dir = PathBuf::from(&store.borrow().default_notes_dir);

        let dlg = Window::builder()
            .title("Sposta Documento — UniNote")
            .modal(true)
            .default_width(460)
            .default_height(480)
            .css_classes(["uninote-dialog", "dms-dialog"])
            .build();

        if !libadwaita::StyleManager::default().is_dark() {
            dlg.add_css_class("light-theme");
        }

        if let Some(p) = parent_win {
            dlg.set_transient_for(Some(p));
        }

        let main_box = GtkBox::builder()
            .orientation(Orientation::Vertical)
            .spacing(12)
            .margin_start(20)
            .margin_end(20)
            .margin_top(20)
            .margin_bottom(20)
            .build();

        let lbl_title = Label::builder()
            .label(format!("Sposta \"{}\"", meta.title))
            .css_classes(["heading"])
            .xalign(0.0)
            .ellipsize(gtk4::pango::EllipsizeMode::End)
            .build();
        main_box.append(&lbl_title);

        let cur_dir_name = if current_parent.as_ref() == Some(&root_dir) {
            "Tutti i Documenti (Cartella principale)".to_string()
        } else {
            current_parent
                .as_ref()
                .and_then(|p| p.file_name())
                .and_then(|s| s.to_str())
                .unwrap_or("Sconosciuta")
                .to_string()
        };

        let lbl_cur = Label::builder()
            .label(format!("Posizione attuale: {}", cur_dir_name))
            .css_classes(["dim-label"])
            .xalign(0.0)
            .build();
        main_box.append(&lbl_cur);

        let lbl_select = Label::builder()
            .label("Seleziona cartella di destinazione:")
            .css_classes(["caption"])
            .xalign(0.0)
            .margin_top(4)
            .build();
        main_box.append(&lbl_select);

        // Raccoglie tutte le destinazioni possibili
        let mut dests: Vec<(PathBuf, String, usize, bool)> = Vec::new();

        // 1. Cartella Principale
        let is_root_curr = current_parent.as_ref() == Some(&root_dir);
        dests.push((
            root_dir.clone(),
            "Tutti i Documenti (Cartella principale)".to_string(),
            0,
            is_root_curr,
        ));

        // 2. Sottocartelle ricorsive (solo target sicuri dentro la root)
        let mut subs = Vec::new();
        Self::collect_subfolders_recursive(&root_dir, 1, &mut subs);
        for (p, name, _, depth) in subs {
            if path_contains_symlink(&p) || !is_safe_subpath(&root_dir, &p) {
                continue;
            }
            let is_curr = current_parent.as_ref() == Some(&p);
            dests.push((p, name, depth, is_curr));
        }

        let list_box = ListBox::builder()
            .selection_mode(gtk4::SelectionMode::Single)
            .css_classes(["dms-folder-picker-list"])
            .build();

        let dest_paths: Rc<RefCell<Vec<PathBuf>>> =
            Rc::new(RefCell::new(dests.iter().map(|d| d.0.clone()).collect()));
        let dest_is_curr: Rc<RefCell<Vec<bool>>> =
            Rc::new(RefCell::new(dests.iter().map(|d| d.3).collect()));

        for (_p, name, depth, is_curr) in &dests {
            let row = ListBoxRow::new();
            row.add_css_class("dms-folder-picker-row");
            let hbox = GtkBox::builder()
                .orientation(Orientation::Horizontal)
                .spacing(10)
                .margin_start(8 + (*depth as i32 * 14))
                .margin_end(8)
                .margin_top(6)
                .margin_bottom(6)
                .build();

            let icon = create_icon(
                if *is_curr {
                    IconKind::FolderOpen
                } else {
                    IconKind::Folder
                },
                16,
                None,
            );
            hbox.append(&icon);

            let lbl = Label::builder()
                .label(name)
                .hexpand(true)
                .xalign(0.0)
                .ellipsize(gtk4::pango::EllipsizeMode::End)
                .build();
            hbox.append(&lbl);

            if *is_curr {
                let badge = Label::builder()
                    .label("(attuale)")
                    .css_classes(["dim-label", "dms-folder-badge"])
                    .build();
                hbox.append(&badge);
            }

            row.set_child(Some(&hbox));
            list_box.append(&row);
        }

        let scroll = ScrolledWindow::builder()
            .child(&list_box)
            .vexpand(true)
            .min_content_height(200)
            .build();
        main_box.append(&scroll);

        // Barra per creazione al volo di una nuova cartella
        let new_folder_box = GtkBox::builder()
            .orientation(Orientation::Horizontal)
            .spacing(8)
            .margin_top(4)
            .build();
        let new_folder_entry = Entry::builder()
            .placeholder_text("Nome nuova sottocartella...")
            .hexpand(true)
            .css_classes(["dms-entry"])
            .build();
        let btn_add_folder = Button::builder()
            .label("+ Nuova Cartella")
            .css_classes(["dms-dialog-btn"])
            .build();
        new_folder_box.append(&new_folder_entry);
        new_folder_box.append(&btn_add_folder);
        main_box.append(&new_folder_box);

        let lbl_err = Label::builder()
            .label("")
            .xalign(0.0)
            .wrap(true)
            .css_classes(["dms-dialog-error"])
            .visible(false)
            .build();
        main_box.append(&lbl_err);

        // Pulsanti inferiori
        let act_box = GtkBox::builder()
            .orientation(Orientation::Horizontal)
            .spacing(10)
            .halign(Align::End)
            .margin_top(8)
            .build();

        let btn_cancel = Button::builder()
            .label("Annulla")
            .css_classes(["dms-dialog-btn"])
            .build();

        let btn_move = Button::builder()
            .label("Sposta qui")
            .css_classes(["suggested-action", "dms-btn-primary"])
            .sensitive(false)
            .build();

        act_box.append(&btn_cancel);
        act_box.append(&btn_move);
        main_box.append(&act_box);

        dlg.set_child(Some(&main_box));

        let selected_target: Rc<RefCell<Option<PathBuf>>> = Rc::new(RefCell::new(None));

        let btn_move_ref = btn_move.clone();
        let dest_paths_ref = dest_paths.clone();
        let dest_is_curr_ref = dest_is_curr.clone();
        let sel_target_ref = selected_target.clone();

        list_box.connect_row_selected(move |_, row_opt| {
            if let Some(row) = row_opt {
                let idx = row.index() as usize;
                let paths = dest_paths_ref.borrow();
                let is_currs = dest_is_curr_ref.borrow();
                if idx < paths.len() {
                    let is_current = is_currs.get(idx).copied().unwrap_or(false);
                    *sel_target_ref.borrow_mut() = Some(paths[idx].clone());
                    btn_move_ref.set_sensitive(!is_current);
                } else {
                    btn_move_ref.set_sensitive(false);
                }
            } else {
                btn_move_ref.set_sensitive(false);
            }
        });

        let dlg_for_cancel = dlg.clone();
        btn_cancel.connect_clicked(move |_| {
            dlg_for_cancel.close();
        });

        // Esecuzione dello spostamento
        let dlg_for_move = dlg.clone();
        let meta_for_exec = meta.clone();
        let store_for_exec = store.clone();
        let ref_for_exec = refresh_cb;
        let sel_for_exec = selected_target.clone();
        let root_for_exec = root_dir.clone();
        let err_for_exec = lbl_err.clone();

        let execute_move = move || {
            let target_opt = sel_for_exec.borrow().clone();
            if let Some(target_dir) = target_opt {
                let src = PathBuf::from(&meta_for_exec.file_path);
                let same_parent = src
                    .parent()
                    .map(|p| same_directory(p, &target_dir))
                    .unwrap_or(false);
                if !src.exists() {
                    err_for_exec.set_label("Il file del documento non esiste più");
                    err_for_exec.set_visible(true);
                    return;
                }
                if same_parent {
                    dlg_for_move.close();
                    return;
                }
                match move_document_with_store(&src, &target_dir, &root_for_exec, &store_for_exec) {
                    Ok(_) => {
                        dlg_for_move.close();
                        ref_for_exec();
                    }
                    Err(err) => {
                        err_for_exec.set_label(&err);
                        err_for_exec.set_visible(true);
                    }
                }
            } else {
                dlg_for_move.close();
            }
        };

        let exec_clone = execute_move.clone();
        btn_move.connect_clicked(move |_| {
            exec_clone();
        });

        let exec_double = execute_move;
        let dest_is_curr_double = dest_is_curr.clone();
        list_box.connect_row_activated(move |_, row| {
            let idx = row.index() as usize;
            let is_currs = dest_is_curr_double.borrow();
            if idx < is_currs.len() && !is_currs[idx] {
                exec_double();
            }
        });

        // Gestione creazione nuova cartella
        let list_box_for_add = list_box;
        let entry_for_add = new_folder_entry;
        let sel_target_for_add = selected_target;
        let root_for_add = root_dir;
        let dest_paths_for_add = dest_paths;
        let dest_is_curr_for_add = dest_is_curr;
        let btn_move_for_add = btn_move;
        let err_for_add = lbl_err;

        let entry_input = entry_for_add.clone();
        let add_folder_action = move || {
            let raw_name = entry_input.text().trim().to_string();
            let clean_name = match sanitize_folder_name(&raw_name) {
                Ok(name) => name,
                Err(err) => {
                    err_for_add.set_label(err);
                    err_for_add.set_visible(true);
                    return;
                }
            };
            let base_dir = sel_target_for_add
                .borrow()
                .clone()
                .unwrap_or_else(|| root_for_add.clone());
            let new_dir = base_dir.join(&clean_name);
            if !is_safe_subpath(&root_for_add, &new_dir) {
                err_for_add.set_label("La nuova cartella è fuori dalla root UniNote");
                err_for_add.set_visible(true);
                return;
            }
            if dest_paths_for_add.borrow().iter().any(|p| p == &new_dir) {
                err_for_add.set_label("Esiste già una cartella con questo nome");
                err_for_add.set_visible(true);
                return;
            }
            if let Err(e) = std::fs::create_dir(&new_dir) {
                let message = if e.kind() == std::io::ErrorKind::AlreadyExists {
                    "Esiste già una cartella con questo nome".to_string()
                } else {
                    format!("Errore creazione cartella: {e}")
                };
                err_for_add.set_label(&message);
                err_for_add.set_visible(true);
                return;
            }
            err_for_add.set_visible(false);
            let depth = new_dir
                .strip_prefix(&root_for_add)
                .map(|p| p.components().count() as i32)
                .unwrap_or(0);
            let row = ListBoxRow::new();
            row.add_css_class("dms-folder-picker-row");
            let hbox = GtkBox::builder()
                .orientation(Orientation::Horizontal)
                .spacing(10)
                .margin_start(8 + depth * 14)
                .margin_end(8)
                .margin_top(6)
                .margin_bottom(6)
                .build();
            let icon = create_icon(IconKind::Folder, 16, None);
            hbox.append(&icon);
            let lbl = Label::builder()
                .label(&clean_name)
                .hexpand(true)
                .xalign(0.0)
                .build();
            hbox.append(&lbl);
            let badge = Label::builder()
                .label("(nuova)")
                .css_classes(["dim-label", "dms-folder-badge"])
                .build();
            hbox.append(&badge);
            row.set_child(Some(&hbox));

            dest_paths_for_add.borrow_mut().push(new_dir.clone());
            dest_is_curr_for_add.borrow_mut().push(false);
            list_box_for_add.append(&row);
            list_box_for_add.select_row(Some(&row));
            *sel_target_for_add.borrow_mut() = Some(new_dir);
            btn_move_for_add.set_sensitive(true);
            entry_input.set_text("");
        };

        let add_btn_clone = add_folder_action.clone();
        btn_add_folder.connect_clicked(move |_| {
            add_btn_clone();
        });
        entry_for_add.connect_activate(move |_| {
            add_folder_action();
        });

        dlg.present();
    }

    /// Crea il widget grafico di una singola card quaderno conforme a DMS.
    pub fn create_card(meta: &RecentDocumentMeta, open_cb: &OpenDocCallback) -> FlowBoxChild {
        let store = Rc::new(RefCell::new(DashboardRecentStore::new()));
        Self::create_card_with_refresh(meta, open_cb, &store, Rc::new(|| {}))
    }

    /// Crea il widget grafico di una singola card quaderno conforme a DMS con callback di refresh completo.
    pub fn create_card_with_refresh(
        meta: &RecentDocumentMeta,
        open_cb: &OpenDocCallback,
        store: &Rc<RefCell<DashboardRecentStore>>,
        refresh_cb: Rc<dyn Fn()>,
    ) -> FlowBoxChild {
        let child = FlowBoxChild::new();
        child.add_css_class("dms-flowbox-child");

        let card_box = GtkBox::builder()
            .orientation(Orientation::Vertical)
            .spacing(8)
            .width_request(240)
            .css_classes(["dms-dashboard-card"])
            .can_target(true)
            .build();

        // 1. Miniatura con altezza uniforme 260px (ContentFit::Cover scala la texture 240x340 impeccabilmente)
        let thumb_path = get_or_create_thumbnail_path(meta);
        let picture = Picture::for_filename(&thumb_path);
        picture.set_size_request(240, 260);
        picture.set_content_fit(gtk4::ContentFit::Cover);
        picture.add_css_class("dms-card-thumbnail");
        card_box.append(&picture);

        // Flag atomico per distinguere il click dall'avvio di un'operazione di trascinamento (drag)
        let is_dragging = Rc::new(std::cell::Cell::new(false));

        // DragSource per consentire di trascinare il documento verso una cartella
        let drag_src = DragSource::new();
        drag_src.set_actions(gdk::DragAction::MOVE);
        let fpath_drag = meta.file_path.clone();
        drag_src.connect_prepare(move |_, _, _| Some(document_drag_content_provider(&fpath_drag)));

        let is_drag_start = is_dragging.clone();
        let pic_clone = picture.clone();
        let drag_src_clone = drag_src.clone();
        drag_src.connect_drag_begin(move |_, _| {
            is_drag_start.set(true);
            if let Some(paintable) = pic_clone.paintable() {
                drag_src_clone.set_icon(Some(&paintable), 40, 40);
            }
        });

        let is_drag_end = is_dragging.clone();
        drag_src.connect_drag_end(move |_, _, _| {
            let is_drag_reset = is_drag_end.clone();
            glib::timeout_add_local_once(std::time::Duration::from_millis(200), move || {
                is_drag_reset.set(false);
            });
        });

        let is_drag_cancel = is_dragging.clone();
        drag_src.connect_drag_cancel(move |_, _, _| {
            let is_drag_reset = is_drag_cancel.clone();
            glib::timeout_add_local_once(std::time::Duration::from_millis(200), move || {
                is_drag_reset.set(false);
            });
            false
        });
        card_box.add_controller(drag_src);

        // 2. Dettagli testuali con riga titolo + menu 3 puntini
        let info_box = GtkBox::builder()
            .orientation(Orientation::Vertical)
            .spacing(4)
            .margin_start(10)
            .margin_end(10)
            .margin_bottom(10)
            .build();

        let title_row = GtkBox::builder()
            .orientation(Orientation::Horizontal)
            .spacing(6)
            .valign(Align::Center)
            .build();

        let lbl_title = Label::builder()
            .label(&meta.title)
            .xalign(0.0)
            .hexpand(true)
            .ellipsize(gtk4::pango::EllipsizeMode::End)
            .css_classes(["dms-card-title", "heading"])
            .build();
        title_row.append(&lbl_title);

        // Pulsante Menu 3 puntini
        let btn_menu = Button::builder()
            .child(&create_icon(IconKind::MoreVertical, 14, None))
            .tooltip_text("Altre opzioni...")
            .css_classes(["dms-card-menu-btn"])
            .valign(Align::Center)
            .halign(Align::End)
            .build();

        let popover = gtk4::Popover::builder()
            .css_classes(["dms-popover", "dms-context-popover"])
            .build();

        let menu_box = GtkBox::builder()
            .orientation(Orientation::Vertical)
            .spacing(2)
            .margin_start(4)
            .margin_end(4)
            .margin_top(4)
            .margin_bottom(4)
            .build();

        let make_menu_item =
            |icon_kind: IconKind, label_text: &str, is_destructive: bool| -> Button {
                let row = GtkBox::builder()
                    .orientation(Orientation::Horizontal)
                    .spacing(10)
                    .valign(Align::Center)
                    .build();

                let icon_color = if is_destructive {
                    Some(gtk4::gdk::RGBA::new(1.0, 0.42, 0.42, 1.0))
                } else {
                    None
                };
                let icon = create_icon(icon_kind, 16, icon_color);
                let lbl = Label::builder()
                    .label(label_text)
                    .xalign(0.0)
                    .hexpand(true)
                    .build();

                row.append(&icon);
                row.append(&lbl);

                let mut classes = vec!["dms-menu-item-btn"];
                if is_destructive {
                    classes.push("destructive-action");
                }

                Button::builder().child(&row).css_classes(classes).build()
            };

        let btn_rename = make_menu_item(IconKind::Edit, "Rinomina", false);
        let btn_duplicate = make_menu_item(IconKind::Copy, "Duplica", false);
        let btn_move = make_menu_item(IconKind::Folder, "Sposta in...", false);
        let btn_delete = make_menu_item(IconKind::Trash, "Elimina", true);

        menu_box.append(&btn_rename);
        menu_box.append(&btn_duplicate);
        menu_box.append(&btn_move);

        let sep = gtk4::Separator::new(Orientation::Horizontal);
        sep.add_css_class("dms-menu-separator");
        menu_box.append(&sep);

        menu_box.append(&btn_delete);
        popover.set_child(Some(&menu_box));
        popover.set_parent(&btn_menu);

        let pop_ref = popover.clone();
        btn_menu.connect_clicked(move |_| {
            pop_ref.popup();
        });

        // Azione Rinomina
        let pop_for_rename = popover.clone();
        let meta_for_rename = meta.clone();
        let store_for_rename = store.clone();
        let ref_rename = refresh_cb.clone();
        btn_rename.connect_clicked(move |btn| {
            pop_for_rename.popdown();
            let parent_win = btn.root().and_then(|r| r.downcast::<Window>().ok());

            let dlg = Window::builder()
                .title("Rinomina Documento — UniNote")
                .modal(true)
                .default_width(420)
                .default_height(180)
                .css_classes(["uninote-dialog", "dms-dialog"])
                .build();

            if !libadwaita::StyleManager::default().is_dark() {
                dlg.add_css_class("light-theme");
            }

            if let Some(ref p) = parent_win {
                dlg.set_transient_for(Some(p));
            }

            let dlg_box = GtkBox::builder()
                .orientation(Orientation::Vertical)
                .spacing(14)
                .margin_start(20)
                .margin_end(20)
                .margin_top(20)
                .margin_bottom(20)
                .build();

            let lbl = Label::builder()
                .label("Nuovo nome del file:")
                .xalign(0.0)
                .css_classes(["heading"])
                .build();
            dlg_box.append(&lbl);

            let entry = Entry::builder()
                .text(&meta_for_rename.title)
                .css_classes(["dms-entry"])
                .build();
            dlg_box.append(&entry);

            let lbl_err = Label::builder()
                .label("")
                .xalign(0.0)
                .wrap(true)
                .css_classes(["dms-dialog-error"])
                .visible(false)
                .build();
            dlg_box.append(&lbl_err);

            let act_box = GtkBox::builder()
                .orientation(Orientation::Horizontal)
                .spacing(10)
                .halign(Align::End)
                .build();

            let btn_cancel = Button::builder()
                .label("Annulla")
                .css_classes(["dms-dialog-btn"])
                .build();

            let btn_ok = Button::builder()
                .label("Salva")
                .css_classes(["suggested-action", "dms-btn-primary"])
                .build();

            act_box.append(&btn_cancel);
            act_box.append(&btn_ok);
            dlg_box.append(&act_box);
            dlg.set_child(Some(&dlg_box));

            let dlg_cancel = dlg.clone();
            btn_cancel.connect_clicked(move |_| {
                dlg_cancel.close();
            });

            let dlg_ok = dlg.clone();
            let m_ren = meta_for_rename.clone();
            let st_ren = store_for_rename.clone();
            let ref_cb = ref_rename.clone();
            let err_ren = lbl_err.clone();
            btn_ok.connect_clicked(move |_| {
                let new_title = entry.text().to_string();
                let old_path = PathBuf::from(&m_ren.file_path);
                match rename_document_with_store(&old_path, &m_ren.title, &new_title, &st_ren) {
                    Err(err_msg) => {
                        err_ren.set_label(&err_msg);
                        err_ren.set_visible(true);
                    }
                    Ok(_) => {
                        dlg_ok.close();
                        ref_cb();
                    }
                }
            });

            dlg.present();
        });

        // Azione Duplica
        let pop_for_dup = popover.clone();
        let meta_for_dup = meta.clone();
        let store_for_dup = store.clone();
        let ref_dup = refresh_cb.clone();
        btn_duplicate.connect_clicked(move |btn| {
            pop_for_dup.popdown();
            let parent_win = btn.root().and_then(|r| r.downcast::<Window>().ok());
            let old_path = PathBuf::from(&meta_for_dup.file_path);
            match duplicate_document_with_store(
                &old_path,
                &meta_for_dup.title,
                meta_for_dup.format,
                meta_for_dup.page_count,
                &store_for_dup,
            ) {
                Ok(_) => ref_dup(),
                Err(err) => {
                    show_error_dialog(parent_win.as_ref(), "Errore duplicazione documento", &err);
                }
            }
        });

        // Azione Sposta in...
        let pop_for_move = popover.clone();
        let meta_for_move = meta.clone();
        let store_for_move = store.clone();
        let ref_move = refresh_cb.clone();
        btn_move.connect_clicked(move |btn| {
            pop_for_move.popdown();
            let parent_win = btn.root().and_then(|r| r.downcast::<Window>().ok());
            Self::open_move_dialog(
                &meta_for_move,
                &store_for_move,
                ref_move.clone(),
                parent_win.as_ref(),
            );
        });

        // Azione Elimina
        let pop_for_del = popover.clone();
        let meta_for_del = meta.clone();
        let store_for_del = store.clone();
        let ref_del = refresh_cb;
        btn_delete.connect_clicked(move |btn| {
            pop_for_del.popdown();
            let parent_win = btn.root().and_then(|r| r.downcast::<Window>().ok());
            let m_del = meta_for_del.clone();
            let st_del = store_for_del.clone();
            let ref_cb = ref_del.clone();
            let msg = format!(
                "Vuoi davvero eliminare definitivamente \"{}\"?",
                m_del.title
            );
            let parent_for_err = parent_win.clone();

            show_confirmation_dialog(
                parent_win.as_ref(),
                "Elimina Documento — UniNote",
                &msg,
                "Elimina",
                true,
                move || {
                    if let Err(err) = delete_document_with_store(&m_del.file_path, &st_del) {
                        show_error_dialog(
                            parent_for_err.as_ref(),
                            "Errore eliminazione documento",
                            &err,
                        );
                    }
                    ref_cb();
                },
            );
        });

        title_row.append(&btn_menu);
        info_box.append(&title_row);

        let meta_row = GtkBox::builder()
            .orientation(Orientation::Horizontal)
            .spacing(8)
            .valign(Align::Center)
            .build();

        let is_pdf = is_pdf_path(Path::new(&meta.file_path));
        let badge_text = if is_pdf {
            "PDF"
        } else {
            Self::format_badge_label(meta.format)
        };

        let badge_class = if is_pdf {
            "badge-pdf"
        } else {
            match meta.format {
                DocumentFormat::Notebook => "badge-notebook",
                DocumentFormat::Whiteboard => "badge-whiteboard",
            }
        };

        let lbl_badge = Label::builder()
            .label(badge_text)
            .css_classes(["dms-format-badge", badge_class])
            .build();
        meta_row.append(&lbl_badge);

        let pages_text = if is_pdf {
            "Documento PDF".to_string()
        } else {
            match meta.format {
                DocumentFormat::Notebook => format!("{} pag.", meta.page_count),
                DocumentFormat::Whiteboard => "Infinita".to_string(),
            }
        };

        let lbl_pages = Label::builder()
            .label(&pages_text)
            .css_classes(["dim-label"])
            .build();
        meta_row.append(&lbl_pages);

        info_box.append(&meta_row);
        card_box.append(&info_box);

        // Interattività al click per aprire il documento (sulla Picture e sul titolo, evitando btn_menu).
        // Si usa connect_released controllando che non sia avvenuto un trascinamento (drag) per non
        // aprire il documento mentre l'utente intende spostare la card con il drag and drop.
        let gesture = GestureClick::new();
        let target_path = PathBuf::from(&meta.file_path);
        let cb_clone = open_cb.clone();
        let pop_picture = popover.clone();
        gesture.connect_pressed(move |g, _, _, _| {
            if g.current_button() == gdk::BUTTON_SECONDARY {
                pop_picture.popup();
            }
        });
        let is_drag_rel = is_dragging.clone();
        gesture.connect_released(move |g, _, _, _| {
            if g.current_button() == gdk::BUTTON_PRIMARY && !is_drag_rel.get() {
                if let Some(ref cb) = *cb_clone.borrow() {
                    cb(target_path.clone());
                }
            }
        });
        picture.add_controller(gesture);

        let gesture_lbl = GestureClick::new();
        let target_path_lbl = PathBuf::from(&meta.file_path);
        let cb_lbl = open_cb.clone();
        let is_drag_lbl = is_dragging;
        let pop_lbl = popover.clone();
        gesture_lbl.connect_pressed(move |g, _, _, _| {
            if g.current_button() == gdk::BUTTON_SECONDARY {
                pop_lbl.popup();
            }
        });
        gesture_lbl.connect_released(move |g, _, _, _| {
            if g.current_button() == gdk::BUTTON_PRIMARY && !is_drag_lbl.get() {
                if let Some(ref cb) = *cb_lbl.borrow() {
                    cb(target_path_lbl.clone());
                }
            }
        });
        lbl_title.add_controller(gesture_lbl);

        let gesture_info = GestureClick::new();
        let pop_info = popover.clone();
        gesture_info.connect_pressed(move |g, _, _, _| {
            if g.current_button() == gdk::BUTTON_SECONDARY {
                pop_info.popup();
            }
        });
        info_box.add_controller(gesture_info);

        child.set_child(Some(&card_box));
        child
    }

    /// Restituisce il widget GTK radice della Dashboard per l'inclusione nella gerarchia Adwaita.
    pub fn widget(&self) -> &gtk4::Widget {
        self.container.upcast_ref()
    }

    /// Restituisce il widget FlowBox interno per testing e ispezione dei figli.
    pub fn flow_box(&self) -> &FlowBox {
        &self.flow_box
    }

    /// Connette il callback invocato quando l'utente seleziona un documento da aprire.
    pub fn connect_open_document<F>(&self, callback: F)
    where
        F: Fn(PathBuf) + 'static,
    {
        *self.on_open_document.borrow_mut() = Some(Box::new(callback));
    }

    /// Connette il callback invocato quando l'utente crea un nuovo documento.
    pub fn connect_create_document<F>(&self, callback: F)
    where
        F: Fn(String, DocumentFormat, PageBackground) + 'static,
    {
        *self.on_create_document.borrow_mut() = Some(Box::new(callback));
    }

    /// Connette il callback invocato quando l'utente clicca sul pulsante impostazioni.
    pub fn connect_open_settings<F>(&self, callback: F)
    where
        F: Fn() + 'static,
    {
        *self.on_open_settings.borrow_mut() = Some(Box::new(callback));
    }

    /// Connette il callback invocato quando l'utente importa un file PDF.
    pub fn connect_import_pdf<F>(&self, callback: F)
    where
        F: Fn(PathBuf) + 'static,
    {
        *self.on_import_pdf.borrow_mut() = Some(Box::new(callback));
    }

    /// Restituisce il riferimento condiviso allo store dei documenti recenti.
    pub fn store(&self) -> Rc<RefCell<DashboardRecentStore>> {
        self.store.clone()
    }

    /// Restituisce il percorso della cartella attualmente visualizzata.
    pub fn current_folder(&self) -> PathBuf {
        self.current_folder.borrow().clone()
    }

    /// Restituisce il percorso della cartella radice di UniNote.
    pub fn root_folder(&self) -> PathBuf {
        self.root_folder.clone()
    }

    /// Indica se la dashboard si trova attualmente nella cartella radice.
    pub fn is_at_root(&self) -> bool {
        *self.current_folder.borrow() == self.root_folder
    }

    /// Naviga verso una cartella di destinazione all'interno di UniNote.
    pub fn navigate_to(&self, folder: PathBuf) {
        if is_safe_subpath(&self.root_folder, &folder) || folder == self.root_folder {
            *self.current_folder.borrow_mut() = folder;
        } else {
            *self.current_folder.borrow_mut() = self.root_folder.clone();
        }
        self.refresh();
    }

    /// Torna alla cartella genitore (o alla radice).
    pub fn navigate_up(&self) {
        let cur = self.current_folder.borrow().clone();
        if cur != self.root_folder {
            if let Some(parent) = cur.parent() {
                if parent.starts_with(&self.root_folder) {
                    *self.current_folder.borrow_mut() = parent.to_path_buf();
                    self.refresh();
                    return;
                }
            }
            *self.current_folder.borrow_mut() = self.root_folder.clone();
            self.refresh();
        }
    }

    /// Ricostruisce l'intera interfaccia (sidebar, breadcrumb e flowbox) per lo stato corrente.
    pub fn refresh(&self) {
        let query = self.search_entry.text().to_string();
        Self::refresh_all(
            &self.store,
            &self.current_folder,
            &self.root_folder,
            &query,
            &self.folder_list_box,
            &self.breadcrumbs_bar,
            &self.btn_up,
            &self.flow_box,
            &self.empty_box,
            &self.on_open_document,
        );
    }
}
