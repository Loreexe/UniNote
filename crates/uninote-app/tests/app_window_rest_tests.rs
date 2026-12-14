//! Test mirati per i finding app-window Medi/Bassi/Ottimizzazioni:
//! M-01/M-13 clipboard, M-03 focus, M-09 debounce, M-10 dock, M-12 sanitizzazione,
//! M-14 HUD, P-01/P-02 platform.

use std::path::PathBuf;
use std::sync::mpsc;
use std::sync::OnceLock;
use std::thread;
use std::time::{Duration, Instant};

use gtk4::cairo::{Context, PdfSurface};
use uninote_app::clipboard::{
    advance_paste_count, clear_clipboard, deserialize_clipboard, get_clipboard_data,
    serialize_clipboard, set_clipboard_data, validate_clipboard_data, ClipboardData,
    MAX_CLIPBOARD_ITEMS, MAX_CLIPBOARD_JSON_BYTES, MAX_PASTE_COUNT,
};
use uninote_app::hud::DiagnosticHud;
use uninote_app::platform::{default_paths, PangoTextMeasurer, PopplerPdfEngine};
use uninote_app::window::{
    canvas_shortcuts_enabled, clamp_dock_y, sanitize_hex_color, sanitize_rgba,
    sanitize_stroke_width,
};
use uninote_core::model::{DocumentFormat, Item, ItemKind};
use uninote_core::platform::{PathsProvider, PdfEngine, PdfError, TextMeasurer};
use uninote_stroke::types::{Stroke, StrokePoint, StrokeStyle};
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
            .name("gtk-app-window-rest-test-worker".into())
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

fn base_clipboard_data() -> ClipboardData {
    ClipboardData {
        source_format: DocumentFormat::Notebook,
        source_doc_id: None,
        source_page_index: Some(0),
        source_page_size: Some((595.28, 841.89)),
        original_bbox: Rect::new(0.0, 0.0, 20.0, 20.0),
        original_center: (10.0, 10.0),
        items: Vec::new(),
        paste_count: 0,
        source_viewport_offset: None,
    }
}

fn stroke_item(x: f64, y: f64) -> Item {
    let points = vec![
        StrokePoint {
            x,
            y,
            pressure: 0.5,
            width: 2.0,
            timestamp_ns: 1,
        },
        StrokePoint {
            x: x + 5.0,
            y: y + 5.0,
            pressure: 0.6,
            width: 2.0,
            timestamp_ns: 2,
        },
    ];
    let stroke = Stroke::with_points(1, StrokeStyle::default(), points);
    Item {
        id: 1,
        z_index: 0,
        kind: ItemKind::Stroke(stroke),
    }
}

#[test]
fn clipboard_validation_rejects_overflow_nonfinite_and_oversized_payloads() {
    let base = base_clipboard_data();
    assert!(validate_clipboard_data(&base).is_ok());

    // M-01: paste_count overflow / enorme.
    let mut overflow = base.clone();
    overflow.paste_count = usize::MAX;
    assert!(validate_clipboard_data(&overflow).is_err());
    assert!(serialize_clipboard(&overflow).is_err());

    // M-01: coordinate non finite dentro gli item.
    let mut nan_item = base.clone();
    nan_item.items = vec![stroke_item(f64::NAN, 10.0)];
    assert!(validate_clipboard_data(&nan_item).is_err());
    assert!(serialize_clipboard(&nan_item).is_err());

    // M-01: troppi item.
    let mut too_many = base.clone();
    let one = stroke_item(1.0, 1.0);
    too_many.items = vec![one; MAX_CLIPBOARD_ITEMS + 1];
    assert!(validate_clipboard_data(&too_many).is_err());

    // M-01: payload JSON oltre il limite dimensione.
    let huge = " ".repeat(MAX_CLIPBOARD_JSON_BYTES + 1);
    assert!(deserialize_clipboard(&huge).is_err());

    // paste_count estremo via JSON viene rifiutato.
    let extreme_json = r#"{"source_format":"Notebook","source_page_index":null,"source_page_size":null,"original_bbox":{"min_x":0.0,"min_y":0.0,"max_x":1.0,"max_y":1.0},"original_center":[0.0,0.0],"items":[],"paste_count":18446744073709551615}"#;
    assert!(deserialize_clipboard(extreme_json).is_err());
}

#[test]
fn clipboard_paste_count_saturates_and_invalid_data_clears_cache() {
    let mut data = base_clipboard_data();
    data.paste_count = MAX_PASTE_COUNT;
    set_clipboard_data(data);
    let prev = advance_paste_count();
    assert_eq!(prev, MAX_PASTE_COUNT);
    let stored = get_clipboard_data().expect("payload valido in cache");
    assert_eq!(stored.paste_count, MAX_PASTE_COUNT);

    // Payload non valido (NaN): niente serializzazione silenziosa e cache svuotata.
    let mut invalid = base_clipboard_data();
    invalid.original_center = (f64::NAN, 1.0);
    set_clipboard_data(invalid);
    assert!(get_clipboard_data().is_none());
    clear_clipboard();
}

#[test]
fn clipboard_serialize_rejects_nan_instead_of_emitting_null() {
    let mut data = base_clipboard_data();
    data.items = vec![stroke_item(1.0, 2.0)];
    let valid_json = serialize_clipboard(&data).expect("payload valido");
    assert!(
        !valid_json.contains("\"original_center\":[null"),
        "nessun null silenzioso nelle coordinate: {valid_json}"
    );
    let roundtrip = deserialize_clipboard(&valid_json).expect("roundtrip valido");
    assert_eq!(roundtrip.items.len(), 1);

    let mut nan_data = base_clipboard_data();
    nan_data.original_center = (f64::NAN, 1.0);
    assert!(serialize_clipboard(&nan_data).is_err());
}

#[test]
fn window_sanitizers_clamp_preferences_and_markup() {
    assert_eq!(
        sanitize_hex_color("#ff00aa", (0.0, 0.0, 0.0, 1.0)),
        "#FF00AA"
    );
    assert_eq!(
        sanitize_hex_color(
            "<span foreground='red'>pwned</span>",
            (0.427, 0.824, 1.0, 1.0)
        ),
        "#6DD2FF"
    );
    assert_eq!(
        sanitize_hex_color("not_a_color", (0.0, 0.0, 0.0, 1.0)),
        "#000000"
    );

    assert_eq!(sanitize_stroke_width(f64::NAN), 2.8);
    assert_eq!(sanitize_stroke_width(-5.0), 0.25);
    assert_eq!(sanitize_stroke_width(100.0), 12.0);
    assert_eq!(
        sanitize_rgba((f64::NAN, 2.0, -1.0, f64::NAN)),
        (0.0, 1.0, 0.0, 1.0)
    );

    assert!(!canvas_shortcuts_enabled(false, false, false));
    assert!(!canvas_shortcuts_enabled(true, true, false));
    assert!(!canvas_shortcuts_enabled(true, false, true));
    assert!(canvas_shortcuts_enabled(true, false, false));
}

#[test]
fn dock_clamp_stays_visible_on_short_windows_and_bad_inputs() {
    // Finestra bassa + dock alto: il minimo resta 72 (mai fuori vista/panico).
    assert_eq!(clamp_dock_y(500.0, 300.0, 220.0), 72.0);
    // Clamp superiore basato sull'altezza reale della finestra.
    let y = clamp_dock_y(900.0, 600.0, 200.0);
    assert_eq!(y, 340.0);
    assert!((72.0..=340.0).contains(&y));
    // Finestra non ancora misurata (0) usa fallback, input non finiti -> 72.
    assert_eq!(clamp_dock_y(f64::NAN, 0.0, 0.0), 72.0);
    assert_eq!(clamp_dock_y(700.0, 0.0, 100.0), 700.0);
    assert_eq!(clamp_dock_y(900.0, 0.0, 100.0), 700.0);
}

#[test]
fn hud_first_frame_after_long_gap_does_not_collapse_fps() {
    run_on_gtk_thread(|| {
        let hud = DiagnosticHud::new();
        hud.set_visible(false);
        assert!(!hud.is_visible());
        hud.set_visible(true);
        assert!(hud.is_visible());
        let initial_fps = hud.update_metrics(|m| m.fps);
        assert!((initial_fps - 60.0).abs() < 1e-6);

        // Simula una lunga invisibilità tra due frame.
        thread::sleep(Duration::from_millis(550));
        hud.record_frame_tick();
        let after_gap = hud.update_metrics(|m| m.fps);
        assert!(
            (after_gap - initial_fps).abs() < 1e-6,
            "il gap lungo non deve abbassare l'FPS (era {initial_fps}, ora {after_gap})"
        );

        hud.set_visible(false);
        assert!(!hud.is_visible());
        hud.set_visible(true);
        assert!(hud.is_visible());
    });
}

fn unique_pdf_path() -> PathBuf {
    std::env::temp_dir().join(format!(
        "uninote_app_window_rest_{}_{}.pdf",
        std::process::id(),
        uuid::Uuid::new_v4()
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
fn poppler_render_has_pixel_budget_and_validates_page_size() {
    let path = unique_pdf_path();
    write_red_pdf(&path);
    let engine = PopplerPdfEngine;

    let (w, h) = engine.page_size_pt(&path, 0).expect("dimensioni valide");
    assert!(w.is_finite() && w > 0.0);
    assert!(h.is_finite() && h > 0.0);

    // Scala enorme: deve fallire con errore controllato, senza allocare/OOM.
    let started = Instant::now();
    let err = engine
        .render_page_rgba(&path, 0, 1_000_000.0)
        .expect_err("budget pixel must reject huge scale");
    assert!(
        matches!(err, PdfError::Render(_)),
        "errore inatteso: {err:?}"
    );
    assert!(started.elapsed() < Duration::from_secs(2));

    // Overflow/saturazione dimensioni.
    assert!(matches!(
        engine.render_page_rgba(&path, 0, f64::INFINITY),
        Err(PdfError::Render(_))
    ));

    let _ = std::fs::remove_file(&path);
}

#[test]
fn pango_measure_is_reusable_and_documents_dir_is_absolute() {
    let measurer = PangoTextMeasurer;
    let a = measurer.measure("ciao mondo", 16.0, 200.0);
    let b = measurer.measure("ciao mondo", 16.0, 200.0);
    assert!((a.width_pt - b.width_pt).abs() < 1e-6);
    assert!((a.height_pt - b.height_pt).abs() < 1e-6);

    let c = measurer.measure("testo più lungo che va a capo", 11.0, 90.0);
    let d = measurer.measure("testo più lungo che va a capo", 11.0, 90.0);
    assert!((c.width_pt - d.width_pt).abs() < 1e-6);
    assert!((c.height_pt - d.height_pt).abs() < 1e-6);
    assert!(c.width_pt > 0.0 && c.height_pt >= 11.0);

    let paths = default_paths();
    assert!(paths.documents_dir().is_absolute());
    assert!(!paths.default_notes_dir().as_os_str().is_empty());
}
