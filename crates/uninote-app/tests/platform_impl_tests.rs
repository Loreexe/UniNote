//! Test delle implementazioni desktop dei trait di piattaforma.
//!
//! Verificano directory applicative, metriche Pango e backend PDF Poppler su un PDF
//! generato al volo con Cairo. Non richiedono display né hardware.

use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};

use gtk4::cairo::{Context, PdfSurface};
use uninote_app::platform::{default_paths, PangoTextMeasurer, PopplerPdfEngine};
use uninote_core::platform::{PathsProvider, PdfEngine, PdfError, TextMeasurer};

#[test]
fn glib_paths_expose_app_directories() {
    let paths = default_paths();

    assert_eq!(
        paths.app_config_dir().file_name().and_then(|n| n.to_str()),
        Some("uninote")
    );
    assert_eq!(
        paths
            .app_config_file("preferences.json")
            .file_name()
            .and_then(|n| n.to_str()),
        Some("preferences.json")
    );
    assert_eq!(
        paths.app_cache_dir().file_name().and_then(|n| n.to_str()),
        Some("uninote")
    );
    assert_eq!(
        paths
            .default_notes_dir()
            .file_name()
            .and_then(|n| n.to_str()),
        Some("UniNote")
    );
    assert!(!paths.temp_dir().as_os_str().is_empty());
}

#[test]
fn pango_measurer_returns_positive_metrics() {
    let measurer = PangoTextMeasurer;
    let metrics = measurer.measure("ciao mondo", 16.0, 200.0);

    assert!(metrics.width_pt > 0.0, "larghezza non positiva");
    assert!(metrics.height_pt >= 16.0, "altezza non plausibile");
    assert!(metrics.baseline_pt > 0.0, "baseline non positiva");
    assert!(metrics.baseline_pt <= metrics.height_pt + 1e-6);
}

#[test]
fn pango_measurer_wraps_long_text() {
    let measurer = PangoTextMeasurer;
    let text = "Una riga lunga di appunti universitari con parole ripetute per il test. ".repeat(4);

    let wide = measurer.measure(&text, 14.0, 600.0);
    let narrow = measurer.measure(&text, 14.0, 120.0);

    assert!(
        narrow.height_pt > wide.height_pt,
        "il testo lungo deve occupare più righe con larghezza ridotta: wide={} narrow={}",
        wide.height_pt,
        narrow.height_pt
    );
}

fn unique_pdf_path() -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    std::env::temp_dir().join(format!(
        "uninote_platform_pdf_{}_{}.pdf",
        std::process::id(),
        nanos
    ))
}

fn write_red_pdf(path: &std::path::Path) {
    let surface = PdfSurface::new(100.0, 50.0, path).expect("creazione superficie PDF");
    {
        let context = Context::new(&surface).expect("contesto Cairo PDF");
        context.set_source_rgb(1.0, 0.0, 0.0);
        context.paint().expect("riempimento pagina");
    }
    surface.finish();
}

#[test]
fn poppler_engine_reads_generated_pdf() {
    let path = unique_pdf_path();
    write_red_pdf(&path);

    let engine = PopplerPdfEngine;
    assert_eq!(engine.page_count(&path).expect("conteggio pagine"), 1);

    let (width_pt, height_pt) = engine.page_size_pt(&path, 0).expect("dimensioni pagina");
    assert!((width_pt - 100.0).abs() < 1.0, "larghezza {width_pt}");
    assert!((height_pt - 50.0).abs() < 1.0, "altezza {height_pt}");

    let raster = engine
        .render_page_rgba(&path, 0, 2.0)
        .expect("rasterizzazione pagina");
    assert_eq!(raster.width, 200);
    assert_eq!(raster.height, 100);
    assert_eq!(raster.rgba.len(), 200 * 100 * 4);

    let center = ((50 * 200) + 100) * 4;
    assert!(raster.rgba[center] > 200, "canale R atteso alto");
    assert!(raster.rgba[center + 1] < 60, "canale G atteso basso");
    assert!(raster.rgba[center + 2] < 60, "canale B atteso basso");
    assert_eq!(raster.rgba[center + 3], 255, "alpha opaco");

    let _ = std::fs::remove_file(&path);
}

#[test]
fn poppler_engine_reports_errors() {
    let engine = PopplerPdfEngine;

    let missing = unique_pdf_path();
    assert!(matches!(engine.page_count(&missing), Err(PdfError::Io(_))));

    let path = unique_pdf_path();
    write_red_pdf(&path);

    assert!(matches!(
        engine.page_size_pt(&path, 9),
        Err(PdfError::PageOutOfRange { index: 9, .. })
    ));
    assert!(matches!(
        engine.render_page_rgba(&path, 0, f64::NAN),
        Err(PdfError::Render(_))
    ));
    assert!(matches!(
        engine.render_page_rgba(&path, 0, -1.0),
        Err(PdfError::Render(_))
    ));

    let _ = std::fs::remove_file(&path);
}
