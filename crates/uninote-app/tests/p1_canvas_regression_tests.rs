//! Test di regressione P1 per canvas e coordinate:
//! - AC-05: `draw_stroke` rispetta sempre `Stroke::mode` (non la modalità globale).
//! - AC-06: input/geometria su pagine eterogenee (A4 + slide 960x540 + pagina reale).
//! - S01: hit-test maniglie su selezioni piccole/zoom basso raggiunge il corpo/traslazione.

use std::rc::Rc;
use std::sync::mpsc;
use std::sync::OnceLock;
use std::thread;

use gtk4::cairo::{Context, Format, ImageSurface};
use uninote_app::canvas::{CanvasState, NoteCanvas};
use uninote_app::clipboard::{clear_clipboard, set_clipboard_data, ClipboardData};
use uninote_app::hud::DiagnosticHud;
use uninote_app::inline_text_editor::A4_MARGIN_PT;
use uninote_app::selection::SelectionHitTestResult;
use uninote_core::model::{DocumentFormat, ItemKind, PageBackground, TextLayer};
use uninote_core::{Document, Item, Viewport};
use uninote_stroke::selection::SelectionMode;
use uninote_stroke::types::{PipelineMode, Rect, Stroke, StrokePoint, StrokeStyle};

// ============================================================================
// GTK TEST HARNESS (per i test che costruiscono NoteCanvas)
// ============================================================================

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
            .name("gtk-p1-canvas-regression-worker".into())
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

fn create_test_canvas() -> NoteCanvas {
    let hud = Rc::new(DiagnosticHud::new());
    NoteCanvas::new(hud)
}

// ============================================================================
// HELPER GEOMETRICI
// ============================================================================

fn make_stroke(id: u64, mode: PipelineMode, coords: &[(f64, f64)]) -> Stroke {
    let style = StrokeStyle {
        color: (0.05, 0.05, 0.08, 1.0),
        base_width: 8.0,
        ..Default::default()
    };
    let points = coords
        .iter()
        .enumerate()
        .map(|(i, &(x, y))| StrokePoint {
            x,
            y,
            pressure: 0.5,
            width: 8.0,
            timestamp_ns: 1_000_000 * (i as u64),
        })
        .collect();
    Stroke::with_points_and_mode(id, style, mode, points)
}

fn stroke_item(id: u64, coords: &[(f64, f64)]) -> Item {
    let mut stroke = make_stroke(id, PipelineMode::CatmullRomSpline, coords);
    stroke.ensure_cache();
    Item {
        id,
        z_index: 1,
        kind: ItemKind::Stroke(stroke),
    }
}

/// Documento eterogeneo: pagina 0 A4, pagina 1 slide 960x540, pagina 2 Letter 612x792.
fn heterogeneous_document() -> Document {
    let mut doc = Document::new_notebook("Eterogeneo");
    doc.add_pdf_page("/tmp/slide.pdf", 0, 960.0, 540.0);
    doc.add_pdf_page("/tmp/letter.pdf", 1, 612.0, 792.0);
    doc
}

fn create_test_png(width: i32, height: i32) -> Vec<u8> {
    let surface = ImageSurface::create(Format::ARgb32, width, height).expect("ImageSurface");
    let cr = Context::new(&surface).expect("Cairo context");
    cr.set_source_rgb(0.2, 0.6, 0.9);
    cr.paint().expect("paint");
    drop(cr);
    let mut bytes = Vec::new();
    surface.write_to_png(&mut bytes).expect("write PNG");
    bytes
}

fn render_surface(stroke: &Stroke, passed_mode: PipelineMode) -> Vec<u8> {
    let mut surface = ImageSurface::create(Format::ARgb32, 200, 200).expect("ImageSurface");
    let cr = Context::new(&surface).expect("Cairo context");
    NoteCanvas::draw_stroke(&cr, stroke, passed_mode, false);
    drop(cr);
    surface.flush();
    let bytes = surface.data().expect("dati superficie").to_vec();
    bytes
}

// ============================================================================
// AC-05 — draw_stroke rispetta Stroke::mode
// ============================================================================

#[test]
fn test_ac05_draw_stroke_ignores_passed_mode_and_uses_stroke_mode() {
    let coords = [
        (30.0, 30.0),
        (170.0, 30.0),
        (170.0, 170.0),
        (30.0, 170.0),
        (30.0, 30.0),
    ];
    let baseline = make_stroke(1, PipelineMode::Baseline, &coords);
    let spline = make_stroke(2, PipelineMode::CatmullRomSpline, &coords);

    // Un tratto Baseline disegnato con modalità globale CatmullRom (o qualsiasi altra)
    // deve produrre esattamente lo stesso raster del passaggio Baseline.
    let baseline_with_catmull = render_surface(&baseline, PipelineMode::CatmullRomSpline);
    let baseline_with_baseline = render_surface(&baseline, PipelineMode::Baseline);
    assert_eq!(
        baseline_with_catmull, baseline_with_baseline,
        "draw_stroke deve ignorare il parametro mode per un tratto Baseline"
    );

    // Un tratto CatmullRom passato come Baseline deve comunque usare la sua modalità salvata.
    let spline_with_baseline = render_surface(&spline, PipelineMode::Baseline);
    let spline_with_spline = render_surface(&spline, PipelineMode::CatmullRomSpline);
    assert_eq!(
        spline_with_baseline, spline_with_spline,
        "draw_stroke deve ignorare il parametro mode per un tratto CatmullRom"
    );

    // Forma riconosciuta (poligono ad angoli retti) in Baseline: non deve essere
    // deformata come spline Catmull-Rom.
    assert_ne!(
        baseline_with_catmull, spline_with_baseline,
        "Baseline e Catmull-Rom devono produrre raster distinti"
    );
}

// ============================================================================
// AC-06 — Geometria pagine eterogenee nei percorsi canvas
// ============================================================================

#[test]
fn test_ac06_eraser_uses_document_page_geometry_on_heterogeneous_pages() {
    let mut doc = heterogeneous_document();
    let p1 = doc.page_rect(1).unwrap();
    let p2 = doc.page_rect(2).unwrap();

    let page1_item = stroke_item(
        10,
        &[(p1.x + 100.0, p1.y + 500.0), (p1.x + 140.0, p1.y + 500.0)],
    );
    let page2_item = stroke_item(
        20,
        &[(p2.x + 100.0, p2.y + 20.0), (p2.x + 140.0, p2.y + 20.0)],
    );
    doc.pages[1].add_item(page1_item);
    doc.pages[2].add_item(page2_item);

    let mut st = CanvasState::new();
    st.document = doc;

    // Il punto è all'inizio della pagina 2 (y= p2.y+20): il legacy A4 lo avrebbe
    // assegnato alla pagina 1.
    NoteCanvas::erase_strokes_at(&mut st, (p2.x + 110.0, p2.y + 20.0), 8.0);

    assert!(
        st.document.pages[2].items.is_empty(),
        "il tratto della pagina 2 deve essere rimosso"
    );
    assert_eq!(
        st.document.pages[1].items.len(),
        1,
        "il tratto della pagina 1 non deve essere toccato"
    );
}

#[test]
fn test_ac06_selection_gesture_targets_real_page_on_heterogeneous_document() {
    let mut doc = heterogeneous_document();
    let p2 = doc.page_rect(2).unwrap();
    let stroke = stroke_item(
        55,
        &[(p2.x + 60.0, p2.y + 60.0), (p2.x + 160.0, p2.y + 160.0)],
    );
    doc.pages[2].add_item(stroke);

    let mut st = CanvasState::new();
    st.document = doc;
    st.selection.mode = SelectionMode::Rectangle;
    // Rettangolo attorno al tratto della pagina 2; il centro cade all'inizio della
    // pagina 2, dove il legacy A4 sbaglierebbe pagina.
    st.selection.active_rect_start = Some((p2.x + 20.0, p2.y + 20.0));
    st.selection.active_rect_current = Some((p2.x + 200.0, p2.y + 200.0));

    NoteCanvas::finalize_selection_gesture(&mut st);

    assert_eq!(st.selection.page_index, Some(2));
    assert_eq!(st.selection.selected_ids, vec![55]);
}

#[test]
fn test_ac06_inline_editor_underlay_on_slide_page_uses_real_geometry() {
    run_on_gtk_thread(|| {
        let doc = heterogeneous_document();
        let page_ids: Vec<_> = doc.pages.iter().map(|p| p.id).collect();
        let p2 = doc.page_rect(2).unwrap();

        let canvas = create_test_canvas();
        {
            let state = canvas.state();
            let mut st = state.borrow_mut();
            st.document = doc;
        }

        // Attivazione all'inizio della pagina 2 (Letter 612x792): il legacy A4
        // selezionerebbe la pagina 1 e ancorerebbe alla geometria A4 sbagliata.
        canvas.activate_inline_editor((p2.x + 100.0, p2.y + 100.0), TextLayer::Underlay);
        {
            let state = canvas.state();
            let mut st = state.borrow_mut();
            assert!(st.editor.is_active());
            assert_eq!(st.editor.page_index, 2);
            assert_eq!(st.editor.page_id, page_ids[2]);
            assert!((st.editor.anchor_doc_x - (p2.x + A4_MARGIN_PT)).abs() < 1e-3);
            assert!((st.editor.anchor_doc_y - (p2.y + A4_MARGIN_PT)).abs() < 1e-3);
            let expected_width = p2.width - 2.0 * A4_MARGIN_PT;
            assert!(
                (st.editor.width - expected_width).abs() < 1e-3,
                "larghezza underlay attesa {expected_width}, got {}",
                st.editor.width
            );
            assert!(st.editor.insert_str("Pagina due"));
        }
        canvas.commit_and_close_inline_editor();

        let state = canvas.state();
        let st = state.borrow();
        assert!(st.document.pages[0].items.is_empty());
        assert!(st.document.pages[1].items.is_empty());
        assert!(st.document.pages[2].items.iter().any(|it| match &it.kind {
            ItemKind::Text(t) => t.raw_text == "Pagina due" && t.page_id == page_ids[2],
            _ => false,
        }));
    });
}

#[test]
fn test_ac06_insert_image_on_slide_page_uses_real_page_bounds() {
    run_on_gtk_thread(|| {
        let mut doc = Document::new_notebook("Slide");
        let p1_id = doc.add_pdf_page("/tmp/slide.pdf", 0, 960.0, 540.0);
        let p1 = doc.page_rect(1).unwrap();

        let canvas = create_test_canvas();
        {
            let state = canvas.state();
            let mut st = state.borrow_mut();
            st.document = doc;
            // Centro area (max 800x600 -> 400,300) in coordinate documento sul punto
            // (850, p1.y+270): oltre la larghezza A4 (595.28) ma dentro la slide (960).
            let target = (850.0, p1.y + 270.0);
            st.viewport = Viewport::new(400.0 - target.0, 300.0 - target.1, 1.0);
        }

        let png = create_test_png(100, 100);
        let item_id = canvas
            .insert_image_bytes(&png, Some("image/png"))
            .expect("inserimento immagine");

        let state = canvas.state();
        let st = state.borrow();
        assert!(
            st.document.pages[0].items.is_empty(),
            "la pagina 0 non deve ricevere l'immagine"
        );
        let page = &st.document.pages[1];
        assert_eq!(page.id, p1_id);
        assert_eq!(page.items.len(), 1);
        let item = &page.items[0];
        assert_eq!(item.id, item_id);
        match &item.kind {
            ItemKind::Image(img) => {
                assert_eq!(img.page_id, p1_id);
                let bbox = img.bbox.normalized();
                assert!(bbox.max_x <= p1.x + p1.width - 10.0 + 1e-3);
                assert!(bbox.min_y >= p1.y + 10.0 - 1e-3);
                assert!(bbox.max_y <= p1.y + p1.height - 10.0 + 1e-3);
                assert!(
                    bbox.min_x > 595.28,
                    "l'immagine deve essere centrata sul punto x=850 della slide, bbox={bbox:?}"
                );
            }
            _ => panic!("atteso ItemKind::Image"),
        }
    });
}

#[test]
fn test_ac06_paste_targets_real_page_on_heterogeneous_document() {
    run_on_gtk_thread(|| {
        clear_clipboard();
        let doc = heterogeneous_document();
        let p2 = doc.page_rect(2).unwrap();

        let canvas = create_test_canvas();
        {
            let state = canvas.state();
            let mut st = state.borrow_mut();
            st.document = doc;
            // Centro viewport in coordinate documento all'inizio della pagina 2.
            let target = (p2.x + 150.0, p2.y + 40.0);
            st.viewport = Viewport::new(400.0 - target.0, 300.0 - target.1, 1.0);
        }

        let clip_stroke = make_stroke(
            777,
            PipelineMode::CatmullRomSpline,
            &[(10.0, 10.0), (60.0, 60.0)],
        );
        set_clipboard_data(ClipboardData {
            source_format: DocumentFormat::Notebook,
            source_doc_id: None,
            source_page_index: Some(0),
            source_page_size: Some((595.28, 841.89)),
            original_bbox: Rect::new(10.0, 10.0, 60.0, 60.0),
            original_center: (35.0, 35.0),
            items: vec![Item {
                id: 777,
                z_index: 1,
                kind: ItemKind::Stroke(clip_stroke),
            }],
            paste_count: 0,
            source_viewport_offset: None,
        });

        assert!(canvas.paste_from_clipboard(), "paste deve riuscire");
        clear_clipboard();

        let state = canvas.state();
        let st = state.borrow();
        assert!(st.document.pages[0].items.is_empty());
        assert!(
            st.document.pages[1].items.is_empty(),
            "il legacy A4 avrebbe incollato sulla pagina 1"
        );
        assert_eq!(st.document.pages[2].items.len(), 1);
        assert_eq!(st.selection.page_index, Some(2));
        assert_eq!(st.selection.selected_ids.len(), 1);
    });
}

#[test]
fn test_ac06_navigation_and_background_use_real_page_rects() {
    run_on_gtk_thread(|| {
        let doc = heterogeneous_document();
        let p2 = doc.page_rect(2).unwrap();
        let canvas = create_test_canvas();
        {
            let state = canvas.state();
            let mut st = state.borrow_mut();
            st.document = doc;
            st.viewport.zoom = 1.0;
        }

        canvas.scroll_to_page(2);
        {
            let state = canvas.state();
            let st = state.borrow();
            assert!(
                (st.viewport.offset_y - (-p2.y + 40.0)).abs() < 1e-6,
                "scroll_to_page deve usare page_rect reale: got {}",
                st.viewport.offset_y
            );
        }

        // Centro viewport (screen y=0 perché l'area non è realizzata) sulla pagina 2.
        let center_doc_y = p2.y + p2.height / 2.0;
        {
            let state = canvas.state();
            let mut st = state.borrow_mut();
            st.viewport.offset_y = -center_doc_y * st.viewport.zoom;
        }
        assert_eq!(canvas.current_page_index(), 2);

        canvas.set_current_page_background(PageBackground::Blank);
        let state = canvas.state();
        let st = state.borrow();
        assert_eq!(
            st.document.pages[0].background,
            PageBackground::Grid { grid_size: 14.17 }
        );
        assert_eq!(
            st.document.pages[1].background,
            PageBackground::PdfPage {
                source_path: "/tmp/slide.pdf".into(),
                page_index: 0,
                original_width: 960.0,
                original_height: 540.0,
            }
        );
        assert_eq!(st.document.pages[2].background, PageBackground::Blank);
    });
}

// ============================================================================
// S01 — Hit-test maniglie su selezioni piccole / zoom basso
// ============================================================================

#[test]
fn test_s01_small_20px_bbox_center_hits_body_and_translates() {
    let sel = CanvasState::new();
    let mut sel = sel.selection;
    sel.bbox = Some(Rect::new(100.0, 100.0, 120.0, 120.0));
    let vp = Viewport::new(0.0, 0.0, 1.0);

    // Centro esatto del box 20x20 px: deve essere raggiungibile come Body.
    assert_eq!(
        sel.hit_test((110.0, 110.0), &vp),
        SelectionHitTestResult::Body
    );
    // Anche un punto interno vicino al centro.
    assert_eq!(
        sel.hit_test((108.0, 108.0), &vp),
        SelectionHitTestResult::Body
    );
    // Gli angoli restano comunque agganciabili.
    assert_eq!(
        sel.hit_test((100.0, 100.0), &vp),
        SelectionHitTestResult::Handle(uninote_app::selection::HandleId::TopLeft)
    );

    let mut st = CanvasState::new();
    st.selection = sel;
    NoteCanvas::handle_selection_down(&mut st, (110.0, 110.0), false);
    assert!(
        matches!(
            st.selection.drag_kind,
            uninote_app::selection::SelectionDragKind::Translate
        ),
        "il click al centro di una selezione 20x20 deve avviare la traslazione"
    );
    NoteCanvas::handle_selection_up(&mut st);
}

#[test]
fn test_s01_100pt_bbox_at_min_zoom_center_hits_body() {
    let mut st = CanvasState::new();
    st.selection.bbox = Some(Rect::new(100.0, 100.0, 200.0, 200.0));
    let vp = Viewport::new(0.0, 0.0, 0.25);

    // 100 pt * 0.25 = 25 px a schermo: centro (150,150) -> Body/traslazione.
    assert_eq!(
        st.selection.hit_test((150.0, 150.0), &vp),
        SelectionHitTestResult::Body
    );
    // Punto intermedio interno, non sul centro esatto.
    assert_eq!(
        st.selection.hit_test((140.0, 140.0), &vp),
        SelectionHitTestResult::Body
    );

    st.viewport = vp;
    NoteCanvas::handle_selection_down(&mut st, (150.0, 150.0), false);
    assert!(
        matches!(
            st.selection.drag_kind,
            uninote_app::selection::SelectionDragKind::Translate
        ),
        "il click al centro di 100pt a zoom 0.25 deve avviare la traslazione"
    );
    NoteCanvas::handle_selection_up(&mut st);
}

#[test]
fn test_s01_hit_test_invalid_zoom_returns_none() {
    let mut sel = CanvasState::new().selection;
    sel.bbox = Some(Rect::new(0.0, 0.0, 100.0, 100.0));
    for zoom in [0.0, -1.0, f64::NAN, f64::INFINITY] {
        let vp = Viewport {
            offset_x: 0.0,
            offset_y: 0.0,
            zoom,
        };
        assert_eq!(
            sel.hit_test((50.0, 50.0), &vp),
            SelectionHitTestResult::None
        );
    }
}
