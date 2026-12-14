//! Test di regressione per i finding Alti PDF-01, PDF-02 e PDF-10
//! dell'audit `app-pdf` (branch `fix/audit-2026-12`).
//!
//! Copertura:
//! - PDF-01: budget memoria raster per byte oltre al solo conteggio.
//! - PDF-02: aggiornamento scala senza espellere pagine estranee e senza
//!   rasterizzazioni ridondanti.
//! - PDF-10: bounding box della lavagna infinita che include le caselle di testo
//!   e il raggio dei tratti.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use uninote_app::pdf_cache::{PdfCacheConfig, PdfCacheManager, DEFAULT_MAX_RASTER_BYTES};
use uninote_app::pdf_export::export_to_pdf;
use uninote_core::model::{
    Document, Item, ItemKind, PageBackground, TextItem, TextLayer, A4_HEIGHT_PT, A4_WIDTH_PT,
};
use uninote_stroke::types::{PipelineMode, Rect, Stroke, StrokePoint, StrokeStyle};

static COUNTER: AtomicU64 = AtomicU64::new(0);

fn unique_temp_path(prefix: &str) -> PathBuf {
    let id = COUNTER.fetch_add(1, Ordering::SeqCst);
    let mut path = std::env::temp_dir();
    path.push(format!(
        "uninote_pdf_p1_{}_{}_{}.pdf",
        prefix,
        std::process::id(),
        id
    ));
    path
}

/// Crea un PDF multi-pagina con dimensioni personalizzate (utile per limitare
/// la memoria delle superfici a scala 10x nei test).
fn create_multi_page_pdf(path: &Path, pages: usize, width: f64, height: f64) {
    let mut doc = Document::new_empty("PDF-P1 Cache Fixture");
    doc.pages[0].width = width;
    doc.pages[0].height = height;
    for _ in 1..pages {
        let index = doc.pages.len();
        doc.add_page(PageBackground::Blank);
        doc.pages[index].width = width;
        doc.pages[index].height = height;
    }
    export_to_pdf(&doc, path).expect("Creazione PDF di test");
}

fn cache_config(max_surfaces: usize, max_bytes: usize) -> PdfCacheConfig {
    PdfCacheConfig {
        default_hidpi_scale: 2.0,
        max_raster_surfaces: max_surfaces,
        max_raster_bytes: max_bytes,
        max_vector_docs: 2,
    }
}

fn poppler_page_size(path: &Path) -> (f64, f64) {
    let doc = poppler::PopplerDocument::new_from_file(path.to_str().unwrap(), None)
        .expect("Poppler deve leggere il PDF esportato");
    doc.get_page(0).expect("Pagina 0 presente").get_size()
}

// ============================================================================
// PDF-01: budget memoria raster per byte
// ============================================================================

#[test]
fn test_pdf01_byte_budget_evicts_high_scale_pages() {
    let path = unique_temp_path("byte_budget");
    // 120x160 pt a 10x = 1200x1600 px ARgb32 = ~7,68 MB per superficie.
    create_multi_page_pdf(&path, 4, 120.0, 160.0);

    let budget = 10 * 1024 * 1024; // 10 MiB: una sola superficie a 10x.
    let mut cache = PdfCacheManager::new(cache_config(8, budget));

    let mut previous: Option<usize> = None;
    for page in 0..4 {
        let surface = cache
            .update_raster_scale(&path, page, 10.0)
            .expect("Rendering a 10x deve riuscire");
        assert_eq!(surface.width(), 1200);
        assert_eq!(surface.height(), 1600);

        let used = cache.estimated_raster_memory_bytes();
        assert!(
            used <= budget,
            "PDF-01: memoria raster {} deve restare entro il budget {}",
            used,
            budget
        );
        assert!(used > 0, "PDF-01: la pagina corrente deve essere in cache");
        assert!(
            cache.cached_surface_count() <= 1,
            "PDF-01: il budget deve limitare a una superficie a 10x"
        );

        if let Some(prev) = previous {
            assert!(
                cache.get_raster_if_cached(&path, prev).is_none(),
                "PDF-01: la pagina {} deve essere stata espulsa per byte",
                prev
            );
        }
        previous = Some(page);
    }

    let _ = fs::remove_file(path);
}

#[test]
fn test_pdf01_surface_larger_than_budget_is_not_cached() {
    let path = unique_temp_path("oversized_surface");
    create_multi_page_pdf(&path, 2, 120.0, 160.0);

    let mut cache = PdfCacheManager::new(cache_config(8, 1024));
    let surface = cache
        .get_or_render_raster(&path, 0)
        .expect("Il rendering deve riuscire anche senza cache");
    assert!(surface.width() > 0 && surface.height() > 0);
    assert_eq!(cache.cached_surface_count(), 0);
    assert_eq!(cache.estimated_raster_memory_bytes(), 0);

    let _ = fs::remove_file(path);
}

#[test]
fn test_pdf01_zero_surfaces_disables_raster_cache() {
    let path = unique_temp_path("zero_surfaces");
    create_multi_page_pdf(&path, 2, 300.0, 300.0);

    let mut cache = PdfCacheManager::new(cache_config(0, DEFAULT_MAX_RASTER_BYTES));
    let base = cache
        .get_or_render_raster(&path, 0)
        .expect("Il rendering deve riuscire con cache disabilitata");
    assert_eq!((base.width(), base.height()), (600, 600));
    assert_eq!(cache.cached_surface_count(), 0);
    assert_eq!(cache.estimated_raster_memory_bytes(), 0);

    let zoomed = cache
        .update_raster_scale(&path, 0, 4.0)
        .expect("Sharpness at rest deve riuscire anche senza cache");
    assert_eq!((zoomed.width(), zoomed.height()), (1200, 1200));
    assert_eq!(cache.cached_surface_count(), 0);
    assert_eq!(cache.estimated_raster_memory_bytes(), 0);

    let _ = fs::remove_file(path);
}

// ============================================================================
// PDF-02: update_raster_scale con cache piena
// ============================================================================

#[test]
fn test_pdf02_update_scale_full_cache_does_not_evict_other_pages() {
    let path = unique_temp_path("update_full_cache");
    create_multi_page_pdf(&path, 3, 300.0, 300.0);

    let mut cache = PdfCacheManager::new(cache_config(2, DEFAULT_MAX_RASTER_BYTES));
    let base = cache.get_or_render_raster(&path, 0).unwrap();
    assert_eq!((base.width(), base.height()), (600, 600));
    cache.get_or_render_raster(&path, 1).unwrap();
    assert_eq!(cache.cached_surface_count(), 2);

    // Cache piena: aggiornare la pagina 0 non deve espellere la pagina 1.
    let updated = cache.update_raster_scale(&path, 0, 4.0).unwrap();
    assert_eq!((updated.width(), updated.height()), (1200, 1200));
    assert_eq!(cache.cached_surface_count(), 2);
    assert!(
        cache.get_raster_if_cached(&path, 1).is_some(),
        "PDF-02: la pagina 1 non deve essere espulsa da un aggiornamento della pagina 0"
    );
    assert_eq!(
        cache.get_raster_if_cached(&path, 0).unwrap().width(),
        1200,
        "PDF-02: la pagina 0 deve essere aggiornata alla nuova scala"
    );

    // Seconda richiesta alla stessa scala: nessuna nuova rasterizzazione e
    // nessuna espulsione della pagina 1.
    let same = cache.update_raster_scale(&path, 0, 4.0).unwrap();
    assert_eq!((same.width(), same.height()), (1200, 1200));
    assert_eq!(cache.cached_surface_count(), 2);
    assert!(cache.get_raster_if_cached(&path, 1).is_some());

    let _ = fs::remove_file(path);
}

// ============================================================================
// PDF-10: bounding box lavagna con TextItem
// ============================================================================

#[test]
fn test_pdf10_whiteboard_only_text_far_coordinates_is_contained() {
    let path = unique_temp_path("text_only_far");
    let mut doc = Document::new_whiteboard(PageBackground::Blank);
    let page_id = doc.pages[0].id;

    // Bounding box più grande di A4 e a coordinate lontane: il vecchio
    // fallback (0,0) avrebbe tagliato completamente il testo.
    let text = TextItem::new(
        page_id,
        "Testo lontano dalla origine",
        Rect::new(5000.0, 6000.0, 6600.0, 6900.0),
        TextLayer::Normal,
    );
    doc.pages[0].items.push(Item::new_text(1, 1, text));

    export_to_pdf(&doc, &path).expect("Export della lavagna con solo testo");

    let (w, h) = poppler_page_size(&path);
    assert!(
        w >= 1600.0 + 80.0 - 1.0,
        "PDF-10: la pagina deve contenere il testo (larghezza attesa >= 1680, got {w})"
    );
    assert!(
        h >= 900.0 + 80.0 - 1.0,
        "PDF-10: la pagina deve contenere il testo (altezza attesa >= 980, got {h})"
    );

    let _ = fs::remove_file(path);
}

#[test]
fn test_pdf10_whiteboard_text_beyond_strokes_is_contained() {
    let path = unique_temp_path("text_beyond_strokes");
    let mut doc = Document::new_whiteboard(PageBackground::Blank);
    let page_id = doc.pages[0].id;

    let stroke = Stroke {
        id: 1,
        points: vec![
            StrokePoint {
                x: 0.0,
                y: 0.0,
                pressure: 0.5,
                width: 2.0,
                timestamp_ns: 0,
            },
            StrokePoint {
                x: 100.0,
                y: 100.0,
                pressure: 0.5,
                width: 2.0,
                timestamp_ns: 10,
            },
        ],
        style: StrokeStyle::default(),
        raw_samples: Vec::new(),
        is_dot: false,
        mode: PipelineMode::Baseline,
        cached_bbox: None,
        cached_bezier: Vec::new(),
    };
    doc.pages[0].items.push(Item {
        id: 1,
        z_index: 1,
        kind: ItemKind::Stroke(stroke),
    });

    // Testo oltre l'estensione dei tratti: il bbox deve includerlo.
    let text = TextItem::new(
        page_id,
        "Testo oltre i tratti",
        Rect::new(300.0, 0.0, 900.0, 400.0),
        TextLayer::Normal,
    );
    doc.pages[0].items.push(Item::new_text(2, 2, text));

    export_to_pdf(&doc, &path).expect("Export lavagna con testo oltre i tratti");

    let (w, h) = poppler_page_size(&path);
    assert!(
        w > A4_WIDTH_PT + 100.0,
        "PDF-10: la larghezza deve superare A4 e includere il testo fino a x=900 (got {w})"
    );
    assert!(
        h >= 400.0,
        "PDF-10: la pagina deve contenere l'altezza del testo (got {h})"
    );
    assert!(h <= A4_HEIGHT_PT + 1.0);

    let _ = fs::remove_file(path);
}
