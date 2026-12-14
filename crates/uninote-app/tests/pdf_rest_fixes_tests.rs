//! Test mirati per i finding PDF-03..PDF-08, PDF-12..PDF-19, PDF-23
//! dell'area app-pdf (branch `fix/audit-2026-12`).

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use cairo::{Context, Format, ImageSurface};
use uninote_app::pdf_cache::{PdfCacheConfig, PdfCacheError, PdfCacheManager};
use uninote_app::pdf_export::{append_pdf_pages, export_to_pdf, import_from_pdf};
use uninote_core::model::{
    Document, ImageItem, Item, PageBackground, TextItem, TextLayer, A4_HEIGHT_PT, A4_WIDTH_PT,
};
use uninote_stroke::geometry::CubicBezierSegment;
use uninote_stroke::types::{PipelineMode, Rect, Stroke, StrokePoint, StrokeStyle};
use uuid::Uuid;

static COUNTER: AtomicU64 = AtomicU64::new(0);

fn unique_temp_path(prefix: &str, ext: &str) -> PathBuf {
    let id = COUNTER.fetch_add(1, Ordering::SeqCst);
    let mut path = std::env::temp_dir();
    path.push(format!(
        "uninote_pdf_rest_{}_{}_{}.{}",
        prefix,
        std::process::id(),
        id,
        ext
    ));
    path
}

fn unique_temp_dir(prefix: &str) -> PathBuf {
    let id = COUNTER.fetch_add(1, Ordering::SeqCst);
    let mut path = std::env::temp_dir();
    path.push(format!(
        "uninote_pdf_rest_dir_{}_{}_{}",
        prefix,
        std::process::id(),
        id
    ));
    fs::create_dir_all(&path).expect("crea dir temporanea");
    path
}

fn create_pdf(path: &Path, pages: usize, width: f64, height: f64) {
    let mut doc = Document::new_empty("Fixture");
    doc.pages[0].width = width;
    doc.pages[0].height = height;
    for _ in 1..pages {
        let index = doc.pages.len();
        doc.add_page(PageBackground::Blank);
        doc.pages[index].width = width;
        doc.pages[index].height = height;
    }
    export_to_pdf(&doc, path).expect("creazione PDF fixture");
}

fn stroke_point(x: f64, y: f64, width: f64) -> StrokePoint {
    StrokePoint {
        x,
        y,
        pressure: 0.5,
        width,
        timestamp_ns: 0,
    }
}

fn make_stroke(
    id: u64,
    mode: PipelineMode,
    points: Vec<StrokePoint>,
    color: (f64, f64, f64, f64),
) -> Stroke {
    let style = StrokeStyle {
        color,
        base_width: 3.0,
        min_width_factor: 0.5,
        max_width_factor: 1.5,
    };
    Stroke::with_points_and_mode(id, style, mode, points)
}

fn render_pdf_page(pdf_path: &Path, page_index: usize, scale: f64) -> ImageSurface {
    let doc = poppler::PopplerDocument::new_from_file(pdf_path.to_str().unwrap(), None)
        .expect("Poppler apre PDF");
    let page = doc.get_page(page_index).expect("pagina presente");
    let (w, h) = page.get_size();
    let pw = (w * scale).ceil().max(1.0) as i32;
    let ph = (h * scale).ceil().max(1.0) as i32;
    let surface = ImageSurface::create(Format::ARgb32, pw, ph).expect("surface");
    {
        let cr = Context::new(&surface).expect("cr");
        cr.set_source_rgb(1.0, 1.0, 1.0);
        cr.paint().expect("paint");
        cr.scale(scale, scale);
        page.render(&cr);
    }
    surface.flush();
    surface
}

fn rgb_at(surface: &mut ImageSurface, x: i32, y: i32) -> (u8, u8, u8) {
    let stride = surface.stride() as usize;
    let data = surface.data().expect("data surface");
    let idx = y as usize * stride + x as usize * 4;
    (data[idx + 2], data[idx + 1], data[idx])
}

fn is_dark(rgb: (u8, u8, u8)) -> bool {
    rgb.0 < 110 && rgb.1 < 110 && rgb.2 < 110
}

fn count_dark_in_column(surface: &mut ImageSurface, x: i32, y0: i32, y1: i32) -> i32 {
    (y0..y1).filter(|&y| is_dark(rgb_at(surface, x, y))).count() as i32
}

// ============================================================================
// PDF-03: chiave canonica e invalidazione su modifica file
// ============================================================================

#[test]
fn test_pdf03_symlink_and_absolute_share_cache_entry() {
    let dir = unique_temp_dir("symlink");
    let real_path = dir.join("real.pdf");
    create_pdf(&real_path, 2, 120.0, 120.0);
    let link_path = dir.join("link.pdf");
    #[cfg(unix)]
    std::os::unix::fs::symlink(&real_path, &link_path).expect("symlink");

    let mut cache = PdfCacheManager::new(PdfCacheConfig::default());
    let s1 = cache.get_or_render_raster(&real_path, 0).unwrap();
    let s2 = cache.get_or_render_raster(&link_path, 0).unwrap();
    assert_eq!(s1.width(), s2.width());
    assert_eq!(
        cache.cached_surface_count(),
        1,
        "path reale e symlink devono condividere la stessa voce canonica"
    );

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn test_pdf03_overwritten_pdf_invalidates_raster_and_document_cache() {
    let path = unique_temp_path("overwrite", "pdf");
    create_pdf(&path, 1, 120.0, 120.0);

    let mut cache = PdfCacheManager::new(PdfCacheConfig {
        default_hidpi_scale: 2.0,
        max_raster_surfaces: 4,
        max_raster_bytes: uninote_app::pdf_cache::DEFAULT_MAX_RASTER_BYTES,
        max_vector_docs: 2,
    });
    let before = cache.get_or_render_raster(&path, 0).unwrap();
    assert_eq!((before.width(), before.height()), (240, 240));
    assert_eq!(cache.get_page_count(&path).unwrap(), 1);

    std::thread::sleep(std::time::Duration::from_millis(10));
    create_pdf(&path, 2, 200.0, 150.0);

    let after = cache.get_or_render_raster(&path, 0).unwrap();
    assert_eq!(
        (after.width(), after.height()),
        (400, 300),
        "dopo la sovrascrittura la cache raster deve restituire il nuovo contenuto"
    );
    assert_eq!(
        cache.get_page_count(&path).unwrap(),
        2,
        "anche la cache documenti Poppler deve invalidare il documento stantio"
    );
    assert!(
        cache.get_or_render_raster(&path, 2).is_err(),
        "la pagina 2 non esiste nel nuovo PDF"
    );

    let _ = fs::remove_file(path);
}

// ============================================================================
// PDF-04: validazione percorsi e metadati
// ============================================================================

#[test]
fn test_pdf04_nul_title_returns_error_without_panic() {
    let out = unique_temp_path("nul_title", "pdf");
    let mut doc = Document::new_empty("Titolo\x00manomesso");
    doc.title = "Titolo\x00manomesso".to_string();
    let res = export_to_pdf(&doc, &out);
    assert!(res.is_err(), "un titolo con NUL deve restituire Err");
    assert!(!out.exists(), "nessun file parziale deve restare su disco");
    let _ = fs::remove_file(out);
}

#[test]
fn test_pdf04_import_saves_canonical_absolute_path() {
    let dir = unique_temp_dir("canonical_import");
    let real_path = dir.join("source.pdf");
    create_pdf(&real_path, 1, 300.0, 200.0);
    let link_path = dir.join("link.pdf");
    #[cfg(unix)]
    std::os::unix::fs::symlink(&real_path, &link_path).expect("symlink");

    let doc = import_from_pdf(&link_path).expect("import");
    let canonical = fs::canonicalize(&real_path).unwrap();
    match &doc.pages[0].background {
        PageBackground::PdfPage { source_path, .. } => {
            assert_eq!(source_path, canonical.to_str().unwrap());
        }
        other => panic!("atteso PdfPage, trovato {other:?}"),
    }
    let _ = fs::remove_dir_all(&dir);
}

#[cfg(unix)]
#[test]
fn test_pdf04_non_utf8_output_path_rejected() {
    use std::ffi::OsString;
    use std::os::unix::ffi::OsStringExt;
    let dir = unique_temp_dir("non_utf8");
    let name = OsString::from_vec(b"bad_\xff_output.pdf".to_vec());
    let out = dir.join(name);
    let doc = Document::new_empty("UTF8");
    let res = export_to_pdf(&doc, &out);
    assert!(
        res.is_err(),
        "path non UTF-8 deve essere rifiutato senza lossy"
    );
    assert!(!out.exists());
    let _ = fs::remove_dir_all(&dir);
}

// ============================================================================
// PDF-05: limiti allocazione pixel e clamp config
// ============================================================================

#[test]
fn test_pdf05_default_hidpi_scale_is_clamped() {
    let path = unique_temp_path("scale_clamp", "pdf");
    create_pdf(&path, 1, 100.0, 100.0);

    let mut cache = PdfCacheManager::new(PdfCacheConfig {
        default_hidpi_scale: 1000.0,
        max_raster_surfaces: 4,
        max_raster_bytes: uninote_app::pdf_cache::DEFAULT_MAX_RASTER_BYTES,
        max_vector_docs: 2,
    });
    assert_eq!(cache.config().default_hidpi_scale, 10.0);
    let surf = cache.get_or_render_raster(&path, 0).unwrap();
    assert_eq!((surf.width(), surf.height()), (1000, 1000));

    let nan_cache = PdfCacheManager::new(PdfCacheConfig {
        default_hidpi_scale: f64::NAN,
        ..PdfCacheConfig::default()
    });
    assert_eq!(nan_cache.config().default_hidpi_scale, 2.0);

    let _ = fs::remove_file(path);
}

#[test]
fn test_pdf05_oversized_page_returns_clean_error() {
    let path = unique_temp_path("oversized", "pdf");
    create_pdf(&path, 1, 9000.0, 9000.0);
    let mut cache = PdfCacheManager::new(PdfCacheConfig::default());
    let res = cache.get_or_render_raster(&path, 0);
    assert!(
        res.is_err(),
        "una pagina che a 1x supera il limite pixel deve fallire senza allocare"
    );
    let _ = fs::remove_file(path);
}

// ============================================================================
// PDF-06: append atomico
// ============================================================================

#[test]
fn test_pdf06_append_corrupt_pdf_does_not_modify_document() {
    let corrupt = unique_temp_path("append_corrupt", "pdf");
    fs::write(&corrupt, b"garbage not a pdf").unwrap();
    let mut doc = Document::new_empty("Target");
    doc.add_page(PageBackground::Blank);
    let before = doc.pages.len();
    let res = append_pdf_pages(&mut doc, &corrupt);
    assert!(res.is_err());
    assert_eq!(doc.pages.len(), before);
    assert_eq!(doc.pages[0].index, 0);
    let _ = fs::remove_file(corrupt);
}

// ============================================================================
// PDF-07: FileNotFound tipizzato
// ============================================================================

#[test]
fn test_pdf07_missing_file_returns_file_not_found() {
    let missing = PathBuf::from("/tmp/uninote_definitely_missing_pdf_987654.pdf");
    let mut cache = PdfCacheManager::default_120hz();
    assert!(matches!(
        cache.get_or_render_raster(&missing, 0),
        Err(PdfCacheError::FileNotFound(_))
    ));
    assert!(matches!(
        cache.get_page_count(&missing),
        Err(PdfCacheError::FileNotFound(_))
    ));
    assert!(matches!(
        cache.get_page_size(&missing, 0),
        Err(PdfCacheError::FileNotFound(_))
    ));
}

// ============================================================================
// PDF-08: prefetch sicuro
// ============================================================================

#[test]
fn test_pdf08_prefetch_skips_invalid_and_never_evicts_cached_pages() {
    let path = unique_temp_path("prefetch", "pdf");
    create_pdf(&path, 4, 100.0, 150.0);

    let mut cache = PdfCacheManager::new(PdfCacheConfig {
        default_hidpi_scale: 2.0,
        max_raster_surfaces: 2,
        max_raster_bytes: uninote_app::pdf_cache::DEFAULT_MAX_RASTER_BYTES,
        max_vector_docs: 2,
    });
    let _ = cache.get_or_render_raster(&path, 0).unwrap();
    let _ = cache.get_or_render_raster(&path, 1).unwrap();
    assert_eq!(cache.cached_surface_count(), 2);

    let report = cache.prefetch_pages(&path, &[2, 0, 99, 0]);
    assert!(report.rendered.is_empty());
    assert!(report.skipped.contains(&2));
    assert!(report.skipped.contains(&99));
    assert!(report.errors.is_empty());
    assert_eq!(cache.cached_surface_count(), 2);
    assert!(
        cache.get_raster_if_cached(&path, 0).is_some(),
        "il prefetch non deve sfrattare pagine già visibili in cache"
    );
    assert!(cache.get_raster_if_cached(&path, 1).is_some());

    // Deduplicazione e caricamento entro capacità.
    cache.clear_raster_cache();
    let report2 = cache.prefetch_pages(&path, &[0, 1, 1, 2]);
    assert_eq!(report2.rendered, vec![0, 1]);
    assert!(report2.skipped.contains(&2));
    assert_eq!(cache.cached_surface_count(), 2);

    // File mancante: errore riportato, nessun panic.
    let missing = PathBuf::from("/tmp/uninote_missing_prefetch_xyz.pdf");
    let report3 = cache.prefetch_pages(&missing, &[0, 1]);
    assert_eq!(report3.errors.len(), 2);

    let _ = fs::remove_file(path);
}

// ============================================================================
// PDF-12: modalità Baseline e riuso cached_bezier
// ============================================================================

#[test]
fn test_pdf12_baseline_export_differs_from_catmull_and_is_straight() {
    let points = vec![
        stroke_point(80.0, 120.0, 4.0),
        stroke_point(160.0, 220.0, 4.0),
        stroke_point(240.0, 120.0, 4.0),
    ];

    let mut baseline_doc = Document::new_empty("Baseline");
    baseline_doc.pages[0].items.push(Item::new_stroke(
        1,
        1,
        make_stroke(
            1,
            PipelineMode::Baseline,
            points.clone(),
            (0.05, 0.05, 0.05, 1.0),
        ),
    ));
    let baseline_pdf = unique_temp_path("baseline", "pdf");
    export_to_pdf(&baseline_doc, &baseline_pdf).expect("export baseline");

    let mut catmull_doc = Document::new_empty("Catmull");
    catmull_doc.pages[0].items.push(Item::new_stroke(
        1,
        1,
        make_stroke(
            1,
            PipelineMode::CatmullRomSpline,
            points.clone(),
            (0.05, 0.05, 0.05, 1.0),
        ),
    ));
    let catmull_pdf = unique_temp_path("catmull", "pdf");
    export_to_pdf(&catmull_doc, &catmull_pdf).expect("export catmull");

    let mut base_surface = render_pdf_page(&baseline_pdf, 0, 1.0);
    let mut curve_surface = render_pdf_page(&catmull_pdf, 0, 1.0);

    // Sul segmento retto Baseline il punto medio della corda (120, 170) è inchiostrato.
    assert!(
        is_dark(rgb_at(&mut base_surface, 120, 140)),
        "il tratto Baseline deve passare per il punto medio retto (doc y=170, shift -30)"
    );

    let mut differing = 0usize;
    let w = base_surface.width();
    let h = base_surface.height();
    for y in 0..h {
        for x in 0..w {
            if rgb_at(&mut base_surface, x, y) != rgb_at(&mut curve_surface, x, y) {
                differing += 1;
            }
        }
    }
    assert!(
        differing > 20,
        "Baseline e Catmull-Rom devono produrre raster diversi (pixel diversi: {differing})"
    );

    let _ = fs::remove_file(baseline_pdf);
    let _ = fs::remove_file(catmull_pdf);
}

#[test]
fn test_pdf12_cached_bezier_is_reused() {
    let mut stroke = make_stroke(
        1,
        PipelineMode::CatmullRomSpline,
        vec![
            stroke_point(80.0, 120.0, 4.0),
            stroke_point(160.0, 220.0, 4.0),
            stroke_point(240.0, 120.0, 4.0),
        ],
        (0.05, 0.05, 0.05, 1.0),
    );
    // Forza una cache Bézier diversa dalla spline: linea orizzontale a y=120.
    stroke.cached_bezier = vec![CubicBezierSegment {
        p0: (80.0, 120.0),
        cp1: (130.0, 120.0),
        cp2: (190.0, 120.0),
        p1: (240.0, 120.0),
        width0: 4.0,
        width1: 4.0,
    }];
    // Coerente con la validazione di `Stroke::ensure_cache` (p0/p1 e larghezze).
    // Nota: qui non chiamiamo recompute_cache perché vogliamo verificare il riuso diretto.

    let mut doc = Document::new_empty("CachedBezier");
    doc.pages[0].items.push(Item::new_stroke(1, 1, stroke));
    let pdf = unique_temp_path("cached_bezier", "pdf");
    export_to_pdf(&doc, &pdf).expect("export cached bezier");
    let mut surface = render_pdf_page(&pdf, 0, 1.0);
    assert!(
        is_dark(rgb_at(&mut surface, 160, 90)),
        "l'export deve usare cached_bezier (linea orizzontale a doc y=120, schermo y=90)"
    );
    assert!(
        !is_dark(rgb_at(&mut surface, 160, 190)),
        "senza riuso della cache la curva passerebbe da doc y=220 (schermo y=190)"
    );
    let _ = fs::remove_file(pdf);
}

// ============================================================================
// PDF-13: spessore variabile da pressione
// ============================================================================

#[test]
fn test_pdf13_variable_width_is_preserved_in_export() {
    let mut doc = Document::new_empty("Widths");
    let stroke = make_stroke(
        1,
        PipelineMode::CatmullRomSpline,
        vec![
            stroke_point(100.0, 200.0, 2.0),
            stroke_point(400.0, 200.0, 24.0),
        ],
        (0.05, 0.05, 0.05, 1.0),
    );
    doc.pages[0].items.push(Item::new_stroke(1, 1, stroke));
    let pdf = unique_temp_path("widths", "pdf");
    export_to_pdf(&doc, &pdf).expect("export widths");
    let mut surface = render_pdf_page(&pdf, 0, 1.0);

    let thin = count_dark_in_column(&mut surface, 130, 150, 250);
    let thick = count_dark_in_column(&mut surface, 370, 150, 250);
    assert!(
        thick >= thin + 8,
        "lo spessore deve crescere da 2 a 24 pt: start={thin}px, end={thick}px"
    );
    let _ = fs::remove_file(pdf);
}

// ============================================================================
// PDF-14: z_index e due passate Underlay/Normal
// ============================================================================

#[test]
fn test_pdf14_normal_items_sorted_by_z_index() {
    let mut doc = Document::new_empty("ZOrder");
    // Inserimento volontariamente non ordinato: z=10 rosso, z=5 blu.
    doc.pages[0].items.push(Item::new_stroke(
        10,
        10,
        make_stroke(
            10,
            PipelineMode::Baseline,
            vec![
                stroke_point(50.0, 100.0, 20.0),
                stroke_point(150.0, 100.0, 20.0),
            ],
            (0.9, 0.1, 0.1, 1.0),
        ),
    ));
    doc.pages[0].items.push(Item::new_stroke(
        5,
        5,
        make_stroke(
            5,
            PipelineMode::Baseline,
            vec![
                stroke_point(100.0, 50.0, 20.0),
                stroke_point(100.0, 150.0, 20.0),
            ],
            (0.1, 0.2, 0.9, 1.0),
        ),
    ));
    let pdf = unique_temp_path("zorder", "pdf");
    export_to_pdf(&doc, &pdf).expect("export zorder");
    let mut surface = render_pdf_page(&pdf, 0, 1.0);
    // Notebook pagina 0: shift verticale -PAGE_TOP_MARGIN_PT (30 pt).
    let (r, g, b) = rgb_at(&mut surface, 100, 70);
    assert!(
        r > 180 && b < 120 && g < 120,
        "z=10 rosso deve coprire z=5 blu all'incrocio, pixel=({r},{g},{b})"
    );
    let _ = fs::remove_file(pdf);
}

#[test]
fn test_pdf14_underlay_drawn_below_normal_items_regardless_of_z_index() {
    let mut doc = Document::new_empty("Underlay");
    let page_id = doc.pages[0].id;

    // Normal (z=1): riquadro blu pieno tramite background_fill di un TextItem vuoto.
    let mut normal = TextItem::new(
        page_id,
        "",
        Rect::new(100.0, 100.0, 350.0, 300.0),
        TextLayer::Normal,
    );
    normal.z_index = 1;
    normal.text_color = [0.0, 0.0, 0.0, 0.0];
    normal.background_fill = Some([0.1, 0.2, 0.9, 1.0]);

    // Underlay (z=100): testo grande rosso, inserito DOPO il normal per verificare l'ordine.
    let mut underlay = TextItem::new(
        page_id,
        "████████████████",
        Rect::new(50.0, 50.0, 450.0, 350.0),
        TextLayer::Underlay,
    );
    underlay.z_index = 100;
    underlay.font_size = 90.0;
    underlay.text_color = [0.9, 0.1, 0.1, 1.0];

    doc.pages[0].items.push(Item::new_text(1, 1, normal));
    doc.pages[0].items.push(Item::new_text(2, 100, underlay));

    let pdf = unique_temp_path("underlay", "pdf");
    export_to_pdf(&doc, &pdf).expect("export underlay");
    let mut surface = render_pdf_page(&pdf, 0, 1.0);
    let (r, g, b) = rgb_at(&mut surface, 200, 200);
    assert!(
        b > 180 && r < 90,
        "il normale blu deve coprire l'underlay rosso, pixel=({r},{g},{b})"
    );
    let _ = fs::remove_file(pdf);
}

// ============================================================================
// PDF-16: export atomico, auto-sovrascrittura, cleanup
// ============================================================================

#[test]
fn test_pdf16_refuses_output_equal_to_source_pdf() {
    let source_pdf = unique_temp_path("self_overwrite", "pdf");
    create_pdf(&source_pdf, 2, 400.0, 300.0);

    let mut doc = Document::new_empty("Self Overwrite");
    doc.pages.clear();
    doc.add_pdf_page(source_pdf.to_str().unwrap(), 0, 400.0, 300.0);
    let res = export_to_pdf(&doc, &source_pdf);
    assert!(res.is_err(), "output == sorgente deve essere rifiutato");

    let opened = poppler::PopplerDocument::new_from_file(source_pdf.to_str().unwrap(), None)
        .expect("il PDF sorgente non deve essere troncato");
    assert_eq!(opened.get_n_pages(), 2);
    let _ = fs::remove_file(source_pdf);
}

#[test]
fn test_pdf16_mid_export_failure_leaves_no_partial_or_temp_file() {
    let dir = unique_temp_dir("mid_failure");
    let out = dir.join("output.pdf");
    let mut doc = Document::new_empty("Mid failure");
    doc.pages[0].items.push(Item::new_stroke(
        1,
        1,
        make_stroke(
            1,
            PipelineMode::Baseline,
            vec![
                stroke_point(50.0, 100.0, 4.0),
                stroke_point(200.0, 100.0, 4.0),
            ],
            (0.1, 0.1, 0.1, 1.0),
        ),
    ));
    doc.add_page(PageBackground::Blank);
    let page2_id = doc.pages[1].id;
    let img = ImageItem::with_id(
        Uuid::new_v4(),
        page2_id,
        "hash-mancante-errore-pagina-2".to_string(),
        Rect::new(50.0, 50.0, 150.0, 150.0),
        1,
        1.0,
        50,
        50,
    );
    doc.pages[1].items.push(Item::new_image(2, 1, img));

    let res = export_to_pdf(&doc, &out);
    assert!(
        res.is_err(),
        "l'errore sulla seconda pagina deve propagarsi"
    );
    assert!(!out.exists(), "nessun file parziale deve restare su disco");
    let leftover: Vec<_> = fs::read_dir(&dir)
        .unwrap()
        .filter_map(|e| e.ok())
        .map(|e| e.file_name())
        .collect();
    assert!(
        leftover.is_empty(),
        "nessun file temporaneo deve restare: {leftover:?}"
    );
    let _ = fs::remove_dir_all(dir);
}

// ============================================================================
// PDF-17: immagini mancanti e store non creato
// ============================================================================

#[test]
fn test_pdf17_missing_image_returns_error_and_does_not_create_store() {
    let dir = unique_temp_dir("missing_image");
    let out = dir.join("out.pdf");
    let missing_store = dir.join("missing.uninote");

    let mut doc = Document::new_empty("Missing Image");
    let page_id = doc.pages[0].id;
    let img = ImageItem::with_id(
        Uuid::new_v4(),
        page_id,
        "hash-che-non-esiste-nella-cache-o-store".to_string(),
        Rect::new(50.0, 50.0, 200.0, 200.0),
        1,
        1.0,
        50,
        50,
    );
    doc.pages[0].items.push(Item::new_image(1, 1, img));

    let res = uninote_app::pdf_export::export_to_pdf_with_store(
        &doc,
        &out,
        &uninote_app::pdf_export::PdfExportOptions::default(),
        Some(&missing_store),
    );
    assert!(
        res.is_err(),
        "asset mancante deve produrre un errore esplicito"
    );
    assert!(
        !missing_store.exists(),
        "lo store inesistente non deve essere creato come effetto collaterale"
    );
    assert!(!out.exists());
    let _ = fs::remove_dir_all(dir);
}

// ============================================================================
// PDF-18: raggio del dot coerente col canvas
// ============================================================================

#[test]
fn test_pdf18_tiny_dot_radius_matches_canvas() {
    let mut doc = Document::new_empty("Dot");
    let mut dot = make_stroke(
        1,
        PipelineMode::Baseline,
        vec![stroke_point(200.0, 200.0, 0.1)],
        (0.05, 0.05, 0.05, 1.0),
    );
    dot.is_dot = true;
    doc.pages[0].items.push(Item::new_stroke(1, 1, dot));

    let pdf = unique_temp_path("dot", "pdf");
    export_to_pdf(&doc, &pdf).expect("export dot");
    let mut surface = render_pdf_page(&pdf, 0, 4.0);
    // doc (200, 200), shift pagina -30 -> schermo y=170; a 4x: (800, 680).
    let cx = 800;
    let cy = 680;
    let mut dark = 0;
    for y in (cy - 20)..(cy + 20) {
        for x in (cx - 20)..(cx + 20) {
            if is_dark(rgb_at(&mut surface, x, y)) {
                dark += 1;
            }
        }
    }
    assert!(
        dark <= 9,
        "un dot da 0.1pt non deve essere gonfiato a raggio 0.5 (pixel scuri: {dark})"
    );
    let _ = fs::remove_file(pdf);
}

// ============================================================================
// PDF-15: sfondo PDF valido esportato e fallback su sorgente mancante
// ============================================================================

#[test]
fn test_pdf15_pdf_background_export_preserves_content() {
    let source_pdf = unique_temp_path("bg_source", "pdf");
    let mut src = Document::new_empty("Bg Source");
    src.pages[0].background = PageBackground::Blank;
    // Cerchio rosso ben visibile al centro della pagina.
    let dot = Stroke {
        id: 1,
        style: StrokeStyle {
            color: (0.9, 0.1, 0.1, 1.0),
            base_width: 80.0,
            min_width_factor: 1.0,
            max_width_factor: 1.0,
        },
        points: vec![stroke_point(A4_WIDTH_PT / 2.0, A4_HEIGHT_PT / 2.0, 80.0)],
        raw_samples: Vec::new(),
        is_dot: true,
        mode: PipelineMode::Baseline,
        cached_bbox: None,
        cached_bezier: Vec::new(),
    };
    src.pages[0].items.push(Item::new_stroke(1, 1, dot));
    export_to_pdf(&src, &source_pdf).expect("sorgente");

    let mut doc = Document::new_empty("Bg Host");
    doc.pages.clear();
    doc.add_pdf_page(source_pdf.to_str().unwrap(), 0, A4_WIDTH_PT, A4_HEIGHT_PT);
    let out = unique_temp_path("bg_out", "pdf");
    export_to_pdf(&doc, &out).expect("export con sfondo PDF");

    let mut surface = render_pdf_page(&out, 0, 1.0);
    let (r, g, b) = rgb_at(
        &mut surface,
        (A4_WIDTH_PT / 2.0) as i32,
        (A4_HEIGHT_PT / 2.0) as i32,
    );
    assert!(
        r > 150 && g < 120 && b < 120,
        "lo sfondo PDF deve essere vettoriale e visibile, pixel=({r},{g},{b})"
    );
    let _ = fs::remove_file(source_pdf);
    let _ = fs::remove_file(out);
}
