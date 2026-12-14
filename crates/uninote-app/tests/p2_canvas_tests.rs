//! Test mirati P2 per i finding aperti dell'area app-canvas e voci scene in canvas.rs:
//! AC-07, AC-08, AC-09, AC-10, AC-11, AC-14, AC-15, AC-16, AC-17, AC-18, AC-19,
//! AC-20, AC-21, AC-22, AC-23, AC-24, AC-25, AC-26, AC-27, AC-28, AC-29, S12, S13.

use std::fs;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::mpsc;
use std::sync::OnceLock;
use std::thread;
use std::time::{Duration, Instant};

use gtk4::cairo::{self, Context, Format, ImageSurface};
use uninote_app::canvas::{
    ActiveTool, CanvasState, EraserMode, LaserPoint, LaserTrail, NoteCanvas,
};
use uninote_app::clipboard::{clear_clipboard, set_clipboard_data, ClipboardData};
use uninote_app::hud::DiagnosticHud;
use uninote_app::image_cache::get_global_image_cache;
use uninote_app::inline_text_editor::InlineTextEditor;
use uninote_app::selection::{HandleId, SelectionDragKind, SelectionHitTestResult};
use uninote_core::model::{DocumentFormat, ImageItem, Item, PageBackground, TextItem, TextLayer};
use uninote_core::{Document, ItemKind, Viewport};
use uninote_storage::{DocumentStore, SaveStatus};
use uninote_stroke::selection::SelectionMode;
use uninote_stroke::{
    DeviceKind, InputPhase, InputSample, PipelineMode, Rect, Stroke, StrokeBuilder, StrokeConfig,
    StrokePoint, StrokeStyle,
};
use uuid::Uuid;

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
            .name("gtk-p2-canvas-worker".into())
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

fn run_isolated_gtk<F, R>(f: F) -> R
where
    F: FnOnce() -> R + Send + 'static,
    R: Send + 'static,
{
    run_on_gtk_thread(move || {
        let home = std::env::temp_dir().join(format!("uninote_p2_canvas_home_{}", Uuid::new_v4()));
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

fn temp_file(prefix: &str, ext: &str) -> PathBuf {
    std::env::temp_dir().join(format!(
        "uninote_p2_canvas_{}_{}.{}",
        prefix,
        Uuid::new_v4(),
        ext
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
    let surface = ImageSurface::create(Format::ARgb32, width, height).expect("ImageSurface");
    let cr = Context::new(&surface).expect("Cairo context");
    cr.set_source_rgb(0.2, 0.6, 0.9);
    cr.paint().expect("paint");
    drop(cr);
    let mut bytes = Vec::new();
    surface.write_to_png(&mut bytes).expect("write PNG");
    bytes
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

fn make_stroke(id: u64, coords: &[(f64, f64)]) -> Stroke {
    let style = StrokeStyle {
        color: (0.05, 0.05, 0.08, 1.0),
        base_width: 6.0,
        ..Default::default()
    };
    let points = coords
        .iter()
        .enumerate()
        .map(|(i, &(x, y))| StrokePoint {
            x,
            y,
            pressure: 0.5,
            width: 6.0,
            timestamp_ns: 1_000_000 * (i as u64 + 1),
        })
        .collect();
    Stroke::with_points_and_mode(id, style, PipelineMode::CatmullRomSpline, points)
}

fn stroke_item(id: u64, z: u64, coords: &[(f64, f64)]) -> Item {
    Item::new_stroke(id, z, make_stroke(id, coords))
}

fn text_item(id: u64, z: u64, page_id: Uuid, raw: &str, bbox: Rect, layer: TextLayer) -> Item {
    let mut text = TextItem::new(page_id, raw, bbox, layer);
    text.z_index = z as i64;
    Item::new_text(id, z, text)
}

fn image_item(id: u64, z: u64, page_id: Uuid, hash: &str, bbox: Rect) -> Item {
    let img = ImageItem::with_id(
        Uuid::new_v4(),
        page_id,
        hash.to_string(),
        bbox,
        z as i64,
        1.0,
        100,
        100,
    );
    Item::new_image(id, z, img)
}

fn make_builder(id: u64) -> StrokeBuilder {
    let style = StrokeStyle {
        color: (0.1, 0.1, 0.1, 1.0),
        base_width: 5.0,
        ..Default::default()
    };
    let mut builder = StrokeBuilder::with_config(
        id,
        style,
        PipelineMode::CatmullRomSpline,
        StrokeConfig::default(),
    );
    builder.process_sample(InputSample::new(
        (100.0, 100.0),
        Some(0.5),
        1_000_000,
        DeviceKind::Stylus,
        InputPhase::Down,
    ));
    builder.process_sample(InputSample::new(
        (200.0, 104.0),
        Some(0.5),
        2_000_000,
        DeviceKind::Stylus,
        InputPhase::Move,
    ));
    builder
}

// ============================================================================
// AC-07 — insert image / paste bypass set_active_tool
// ============================================================================

#[test]
fn test_ac07_insert_image_finalizes_editor_and_clears_transient_tools() {
    run_on_gtk_thread(|| {
        let canvas = create_test_canvas();
        canvas.activate_inline_editor((120.0, 240.0), TextLayer::Normal);
        {
            let state = canvas.state();
            let mut st = state.borrow_mut();
            assert!(st.editor.insert_str("testo commit"));
            st.active_tool = ActiveTool::Eraser;
            st.eraser_pointer = Some((30.0, 30.0));
            st.laser_trail.points.push(LaserPoint {
                x: 1.0,
                y: 2.0,
                timestamp_ns: 1,
            });
            st.selection.is_dragging = true;
            st.selection.drag_kind = SelectionDragKind::Translate;
            st.selection.drag_offset = (5.0, 5.0);
        }

        let png = create_test_png(80, 60);
        let image_id = canvas
            .insert_image_bytes(&png, Some("image/png"))
            .expect("inserimento immagine");

        let state = canvas.state();
        let st = state.borrow();
        assert!(
            !st.editor.is_active(),
            "l'editor inline deve essere committato"
        );
        assert!(st.document.pages[0].items.iter().any(|it| matches!(
            &it.kind,
            ItemKind::Text(t) if t.raw_text == "testo commit"
        )));
        assert_eq!(st.active_tool, ActiveTool::Select);
        assert!(st.eraser_pointer.is_none());
        assert!(st.laser_trail.points.is_empty());
        assert_eq!(st.selection.drag_kind, SelectionDragKind::None);
        assert!(!st.selection.is_dragging);
        assert!(st.selection.text_resize.is_none());
        assert_eq!(st.selection.selected_ids, vec![image_id]);
    });
}

#[test]
fn test_ac07_paste_clears_eraser_laser_and_old_drag_state() {
    run_on_gtk_thread(|| {
        clear_clipboard();
        let canvas = create_test_canvas();
        canvas.activate_inline_editor((120.0, 240.0), TextLayer::Normal);
        {
            let state = canvas.state();
            let mut st = state.borrow_mut();
            assert!(st.editor.insert_str("testo incollato"));
            st.active_tool = ActiveTool::Eraser;
            st.eraser_pointer = Some((20.0, 20.0));
            st.laser_trail.points.push(LaserPoint {
                x: 3.0,
                y: 4.0,
                timestamp_ns: 1,
            });
            st.selection.is_dragging = true;
            st.selection.drag_kind = SelectionDragKind::Translate;
            st.selection.drag_offset = (10.0, 10.0);
        }

        let clip_stroke = make_stroke(777, &[(10.0, 10.0), (60.0, 60.0)]);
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
        assert!(!st.editor.is_active());
        assert!(st.document.pages[0].items.iter().any(|it| matches!(
            &it.kind,
            ItemKind::Text(t) if t.raw_text == "testo incollato"
        )));
        assert_eq!(st.active_tool, ActiveTool::Select);
        assert!(st.eraser_pointer.is_none());
        assert!(st.laser_trail.points.is_empty());
        assert!(!st.selection.is_dragging);
        assert_eq!(st.selection.drag_kind, SelectionDragKind::None);
        assert!(!st.selection.selected_ids.is_empty());
    });
}

// ============================================================================
// AC-08 — mouse pan cumulative offset
// ============================================================================

#[test]
fn test_ac08_mouse_pan_is_not_quadratic() {
    let mut st = CanvasState::new();
    st.viewport.offset_x = 50.0;
    st.viewport.offset_y = 60.0;
    st.mouse_pan_start = Some((10.0, 20.0));
    st.mouse_pan_viewport_start = Some((50.0, 60.0));

    assert!(st.apply_mouse_pan_drag(10.0, 5.0));
    assert!((st.viewport.offset_x - 60.0).abs() < 1e-9);
    assert!((st.viewport.offset_y - 65.0).abs() < 1e-9);

    assert!(st.apply_mouse_pan_drag(20.0, 15.0));
    assert!(
        (st.viewport.offset_x - 70.0).abs() < 1e-9,
        "pan cumulativo deve essere 20px totali, non 30"
    );
    assert!((st.viewport.offset_y - 75.0).abs() < 1e-9);
}

// ============================================================================
// AC-09 — z-index nuovi testi e tratti
// ============================================================================

#[test]
fn test_ac09_new_normal_text_gets_max_z_plus_one() {
    let mut st = CanvasState::new();
    let page_id = st.document.pages[0].id;
    st.document.pages[0]
        .items
        .push(stroke_item(1, 5, &[(10.0, 10.0), (50.0, 50.0)]));
    st.editor = InlineTextEditor::activate_text_box(0, page_id, (120.0, 240.0));
    assert!(st.editor.insert_str("Sopra"));
    assert!(st.commit_inline_editor());

    let text = st.document.pages[0]
        .items
        .iter()
        .find_map(|it| match &it.kind {
            ItemKind::Text(t) if t.raw_text == "Sopra" => Some((it, t)),
            _ => None,
        })
        .expect("testo aggiunto");
    assert_eq!(text.0.z_index, 6);
    assert_eq!(text.1.z_index, 6);
}

#[test]
fn test_ac09_new_stroke_after_deletion_uses_max_z_plus_one() {
    let mut st = CanvasState::new();
    let page_id = st.document.pages[0].id;
    st.document.pages[0]
        .items
        .push(stroke_item(5, 20, &[(0.0, 0.0), (10.0, 10.0)]));
    st.document.pages[0]
        .items
        .push(stroke_item(6, 30, &[(20.0, 0.0), (30.0, 10.0)]));
    st.document.pages[0].rebuild_spatial_index();
    st.next_stroke_id = 100;
    st.active_builder = Some(make_builder(100));
    st.active_builder_tool = Some(ActiveTool::Pen);
    st.finish_active_builder_with_tool(ActiveTool::Pen);

    let added = st.document.pages[0]
        .items
        .iter()
        .find(|it| it.id != 5 && it.id != 6)
        .expect("nuovo tratto");
    assert_eq!(
        added.z_index, 31,
        "lo z deve essere max_z + 1, non items.len() + 1"
    );
    assert_eq!(st.document.pages[0].id, page_id);
    assert!(st.history.can_undo());
}

// ============================================================================
// AC-10 — background in history
// ============================================================================

#[test]
fn test_ac10_set_background_is_undoable_and_redoable() {
    run_on_gtk_thread(|| {
        let canvas = create_test_canvas();
        let initial = canvas.state().borrow().document.pages[0].background.clone();
        assert!(matches!(initial, PageBackground::Grid { .. }));

        canvas.set_current_page_background(PageBackground::Blank);
        {
            let state = canvas.state();
            let st = state.borrow();
            assert_eq!(st.document.pages[0].background, PageBackground::Blank);
            assert!(st.history.can_undo());
            assert_eq!(st.history.current_revision, 1);
        }

        assert!(canvas.undo());
        assert_eq!(
            canvas.state().borrow().document.pages[0].background,
            initial
        );
        assert!(canvas.redo());
        assert_eq!(
            canvas.state().borrow().document.pages[0].background,
            PageBackground::Blank
        );
    });
}

// ============================================================================
// AC-11 — append_pdf in history/persist e guardia whiteboard
// ============================================================================

#[test]
fn test_ac11_append_pdf_history_persist_and_whiteboard_guard() {
    run_isolated_gtk(|| {
        let pdf_path = temp_file("append", "pdf");
        create_test_pdf(&pdf_path);
        let db_path = temp_file("append_doc", "uninote");
        let canvas = create_test_canvas();
        canvas.save_as(db_path.clone()).expect("save_as iniziale");

        let count = canvas
            .append_pdf(&pdf_path)
            .expect("append_pdf deve riuscire su Notebook");
        assert_eq!(count, 1);
        {
            let state = canvas.state();
            let st = state.borrow();
            assert_eq!(st.document.pages.len(), 2);
            assert!(matches!(
                st.document.pages[1].background,
                PageBackground::PdfPage { .. }
            ));
            assert!(st.history.can_undo());
            assert_eq!(st.history.current_revision, 1);
            assert!(matches!(st.save_status, SaveStatus::Saving(_)));
        }
        canvas.flush_finalize();
        {
            let store = DocumentStore::open_or_create(&db_path).expect("store");
            let doc = store.load_document().expect("load");
            assert_eq!(doc.pages.len(), 2, "append_pdf deve persistere su file");
        }
        assert!(canvas.undo());
        assert_eq!(canvas.state().borrow().document.pages.len(), 1);
        assert!(canvas.redo());
        assert_eq!(canvas.state().borrow().document.pages.len(), 2);

        canvas.create_document(
            "Whiteboard",
            DocumentFormat::Whiteboard,
            PageBackground::Blank,
        );
        let err = canvas
            .append_pdf(&pdf_path)
            .expect_err("append_pdf deve rifiutare la lavagna infinita");
        assert!(err.to_string().contains("lavagna"));
        assert_eq!(canvas.state().borrow().document.pages.len(), 1);

        cleanup_sqlite(&db_path);
        let _ = fs::remove_file(&pdf_path);
    });
}

// ============================================================================
// AC-14 — cambio strumento finalizza builder con strumento di partenza
// ============================================================================

#[test]
fn test_ac14_tool_change_finalizes_builder_with_origin_tool() {
    run_on_gtk_thread(|| {
        let canvas = create_test_canvas();
        {
            let state = canvas.state();
            let mut st = state.borrow_mut();
            st.active_tool = ActiveTool::Line;
            st.active_builder = Some(make_builder(10));
            st.active_builder_tool = Some(ActiveTool::Line);
            st.next_stroke_id = 11;
        }
        // Cambio strumento a Pen: il builder deve essere finalizzato con Line (snap
        // ortogonale applicato) e non restare appeso per il ramo Pen.
        canvas.set_active_tool(ActiveTool::Pen);
        {
            let state = canvas.state();
            let st = state.borrow();
            assert!(st.active_builder.is_none());
            assert!(st.active_builder_tool.is_none());
            assert_eq!(st.active_tool, ActiveTool::Pen);
            assert_eq!(st.document.pages[0].items.len(), 1);
            let ItemKind::Stroke(stroke) = &st.document.pages[0].items[0].kind else {
                panic!("atteso tratto");
            };
            let y0 = stroke.points[0].y;
            assert!(
                stroke.points.iter().all(|p| (p.y - y0).abs() < 1e-3),
                "lo snap Line deve usare lo strumento di partenza"
            );
        }

        // Direzione inversa: down con Pen, cambio a Line -> nessuno snap del nuovo tool.
        let canvas2 = create_test_canvas();
        {
            let state = canvas2.state();
            let mut st = state.borrow_mut();
            st.active_tool = ActiveTool::Pen;
            st.active_builder = Some(make_builder(20));
            st.active_builder_tool = Some(ActiveTool::Pen);
            st.next_stroke_id = 21;
        }
        canvas2.set_active_tool(ActiveTool::Line);
        {
            let state = canvas2.state();
            let st = state.borrow();
            assert!(st.active_builder.is_none());
            let ItemKind::Stroke(stroke) = &st.document.pages[0].items[0].kind else {
                panic!("atteso tratto");
            };
            assert!(
                (stroke.points[0].y - stroke.points.last().unwrap().y).abs() > 1.0,
                "un tratto Pen non deve essere deformato dallo snap del nuovo tool Line"
            );
        }
    });
}

// ============================================================================
// AC-15 / AC-16 — coalescing persistenza e aggiornamento SaveStatus
// ============================================================================

#[test]
fn test_ac15_ac16_worker_save_status_transitions_and_coalescing() {
    run_isolated_gtk(|| {
        let db_path = temp_file("worker_status", "uninote");
        let canvas = create_test_canvas();
        canvas.save_as(db_path.clone()).expect("save_as iniziale");
        canvas.set_current_page_background(PageBackground::Blank);
        {
            let state = canvas.state();
            let st = state.borrow();
            assert_eq!(st.save_in_flight_revision, Some(1));
            assert!(!st.save_dirty);
            assert_eq!(st.save_status, SaveStatus::Saving(1));
        }

        // Seconda modifica mentre la prima è in volo: coalescing, nessun nuovo invio.
        canvas.set_current_page_background(PageBackground::Ruled {
            line_spacing: 22.68,
            margin_left: 40.0,
        });
        {
            let state = canvas.state();
            let st = state.borrow();
            assert_eq!(st.save_in_flight_revision, Some(1));
            assert!(
                st.save_dirty,
                "la modifica successiva deve essere marcata dirty"
            );
            assert_eq!(st.save_status, SaveStatus::Saving(2));
        }

        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            let _ = gtk4::glib::MainContext::default().iteration(false);
            let saved = {
                let state = canvas.state();
                let st = state.borrow();
                matches!(st.save_status, SaveStatus::Saved(rev) if rev >= 2)
            };
            if saved {
                break;
            }
            assert!(
                Instant::now() < deadline,
                "SaveStatus non è transitato a Saved entro il timeout"
            );
            thread::sleep(Duration::from_millis(5));
        }
        {
            let state = canvas.state();
            let st = state.borrow();
            assert!(!st.save_dirty);
            assert_eq!(st.save_in_flight_revision, None);
            assert!(matches!(st.save_status, SaveStatus::Saved(2)));
            assert_eq!(st.history.saved_revision, 2);
        }
        {
            let store = DocumentStore::open_or_create(&db_path).expect("store");
            let doc = store.load_document().expect("load");
            assert!(matches!(
                doc.pages[0].background,
                PageBackground::Ruled { .. }
            ));
        }

        // Senza worker: persist_changes segna Unsaved, non Saving eterno.
        canvas.create_document(
            "Senza worker",
            DocumentFormat::Notebook,
            PageBackground::Grid { grid_size: 14.17 },
        );
        canvas.set_current_page_background(PageBackground::Blank);
        assert_eq!(canvas.state().borrow().save_status, SaveStatus::Unsaved);

        // Gestione errore dal worker (via callback di stato).
        {
            let state = canvas.state();
            let mut st = state.borrow_mut();
            st.storage_generation = 42;
            st.save_in_flight_revision = Some(9);
            st.apply_worker_status(SaveStatus::Error("disk full".into()), 42);
            assert_eq!(st.save_status, SaveStatus::Error("disk full".into()));
            assert_eq!(st.save_in_flight_revision, None);
            // Generazione obsoleta ignorata.
            st.apply_worker_status(SaveStatus::Saved(9), 41);
            assert!(matches!(st.save_status, SaveStatus::Error(_)));
        }

        cleanup_sqlite(&db_path);
    });
}

// ============================================================================
// AC-17 — Underlay non selezionabile da rect/lasso
// ============================================================================

#[test]
fn test_ac17_underlay_excluded_from_rect_and_lasso_selection() {
    for mode in [SelectionMode::Rectangle, SelectionMode::Lasso] {
        let mut doc = Document::new_notebook("Underlay");
        let page_id = doc.pages[0].id;
        doc.pages[0].items.push(text_item(
            10,
            0,
            page_id,
            "Underlay full width",
            Rect::new(0.0, 40.0, 595.28, 881.0),
            TextLayer::Underlay,
        ));
        doc.pages[0]
            .items
            .push(stroke_item(20, 1, &[(100.0, 120.0), (200.0, 120.0)]));
        doc.pages[0].rebuild_spatial_index();

        let mut st = CanvasState::new();
        st.document = doc;
        st.selection.mode = mode;
        match mode {
            SelectionMode::Rectangle => {
                st.selection.active_rect_start = Some((90.0, 110.0));
                st.selection.active_rect_current = Some((210.0, 130.0));
            }
            SelectionMode::Lasso => {
                st.selection.active_lasso =
                    vec![(90.0, 110.0), (210.0, 110.0), (210.0, 130.0), (90.0, 130.0)];
            }
        }
        NoteCanvas::finalize_selection_gesture(&mut st);

        assert_eq!(
            st.selection.selected_ids,
            vec![20],
            "l'underlay non deve entrare nella selezione ink ({mode:?})"
        );
        let bbox = st.selection.bbox.expect("bbox dello stroke");
        assert!(bbox.max_x <= 200.0 + 5.0);
        assert!(bbox.max_y <= 125.0);
    }
}

// ============================================================================
// AC-18 — maniglie verticali su testo singolo
// ============================================================================

#[test]
fn test_ac18_single_text_vertical_handles_do_not_scale_matrix() {
    for handle in [HandleId::TopMiddle, HandleId::BottomMiddle] {
        let mut doc = Document::new_notebook("Testo");
        let page_id = doc.pages[0].id;
        let bbox = Rect::new(100.0, 100.0, 300.0, 200.0);
        doc.pages[0].items.push(text_item(
            7,
            1,
            page_id,
            "Testo singolo",
            bbox,
            TextLayer::Normal,
        ));
        doc.pages[0].rebuild_spatial_index();
        let mut st = CanvasState::new();
        st.document = doc;
        st.selection.page_index = Some(0);
        st.selection.selected_ids = vec![7];
        st.selection.bbox = Some(bbox);
        let original_font_size = match &st.document.pages[0].items[0].kind {
            ItemKind::Text(t) => t.font_size,
            _ => unreachable!(),
        };

        // Hit-test/down sulla maniglia verticale: ignorato.
        let handle_pt = handle.position(&bbox);
        NoteCanvas::handle_selection_down(&mut st, handle_pt, false);
        assert!(
            !st.selection.is_dragging,
            "down su maniglia verticale testo deve essere ignorato ({handle:?})"
        );

        // Anche in caso di stato drag forzato la motion non applica scala matrice.
        st.selection.is_dragging = true;
        st.selection.drag_kind = SelectionDragKind::ScaleHandle(handle);
        st.selection.scale_anchor = handle.anchor_point(&bbox);
        st.selection.scale_factors = (1.0, 1.0);
        st.selection.drag_start_doc = Some(handle_pt);
        assert!(NoteCanvas::handle_selection_motion(
            &mut st,
            (200.0, 50.0),
            false
        ));
        assert_eq!(st.selection.scale_factors, (1.0, 1.0));
        assert!(st.selection.text_resize.is_none());
        assert_eq!(st.selection.bbox, Some(bbox));
        NoteCanvas::handle_selection_up(&mut st);

        let ItemKind::Text(text) = &st.document.pages[0].items[0].kind else {
            panic!("atteso testo");
        };
        assert_eq!(text.bbox, bbox);
        assert_eq!(text.font_size, original_font_size);
    }
}

// ============================================================================
// AC-19 — palm rejection non sopprime l'end di un gesto già accettato
// ============================================================================

#[test]
fn test_ac19_pen_proximity_does_not_strand_accepted_touch_gesture() {
    let mut st = CanvasState::new();
    let t0 = 5_000_000_000u64;
    assert!(!st.handle_capture_touch_event(true, false, 7, t0));
    assert_eq!(st.palm_engine.active_touch_slots_count(), 1);

    st.palm_engine.on_pen_proximity(true, t0 + 10_000_000);
    assert!(!st.handle_capture_touch_event(false, false, 7, t0 + 20_000_000));
    assert!(
        !st.handle_capture_touch_event(false, true, 7, t0 + 30_000_000),
        "TouchEnd di uno slot accettato deve passare anche con penna in prossimità"
    );
    assert_eq!(st.palm_engine.active_touch_slots_count(), 0);

    // Un nuovo down mentre la penna è attiva viene invece soppresso integralmente.
    assert!(st.handle_capture_touch_event(true, false, 9, t0 + 40_000_000));
    assert!(st.handle_capture_touch_event(false, false, 9, t0 + 50_000_000));
    assert!(st.handle_capture_touch_event(false, true, 9, t0 + 60_000_000));
    assert_eq!(st.palm_engine.active_touch_slots_count(), 0);
    assert!(st.touch_suppressed_slots.is_empty());
}

// ============================================================================
// AC-20 — long press filtrato per strumento/penna/pan
// ============================================================================

#[test]
fn test_ac20_long_press_only_allowed_for_select_without_active_conflicts() {
    let mut st = CanvasState::new();
    st.active_tool = ActiveTool::Pen;
    assert!(!st.should_trigger_long_press());

    st.active_tool = ActiveTool::Select;
    assert!(st.should_trigger_long_press());

    st.mouse_pan_start = Some((0.0, 0.0));
    assert!(!st.should_trigger_long_press());
    st.mouse_pan_start = None;

    st.palm_engine.on_pen_proximity(true, 1_000_000);
    assert!(!st.should_trigger_long_press());
}

// ============================================================================
// AC-21 — attivazione editor fuori pagina / nel gap
// ============================================================================

#[test]
fn test_ac21_text_editor_rejects_gap_and_outside_page() {
    run_on_gtk_thread(|| {
        let canvas = create_test_canvas();
        let page_rect = canvas
            .state()
            .borrow()
            .document
            .page_rect(0)
            .expect("page rect");

        let gap_y = page_rect.y + page_rect.height + uninote_core::PAGE_GAP_PT / 2.0;
        canvas.activate_inline_editor((page_rect.x + 100.0, gap_y), TextLayer::Normal);
        assert!(
            !canvas.state().borrow().editor.is_active(),
            "clic nel gap non deve creare casella invisibile"
        );
        canvas.activate_inline_editor(
            (page_rect.x - 20.0, page_rect.y + 100.0),
            TextLayer::Underlay,
        );
        assert!(!canvas.state().borrow().editor.is_active());

        canvas.activate_inline_editor(
            (page_rect.x + 100.0, page_rect.y + 100.0),
            TextLayer::Normal,
        );
        assert!(canvas.state().borrow().editor.is_active());
        canvas.commit_and_close_inline_editor();
    });
}

// ============================================================================
// AC-22 — ordinamento topmost testo e filtro strumenti doppio clic
// ============================================================================

#[test]
fn test_ac22_topmost_text_order_and_double_click_tool_filter() {
    for tool in [
        ActiveTool::Pen,
        ActiveTool::Highlighter,
        ActiveTool::Line,
        ActiveTool::Shapes,
        ActiveTool::Eraser,
        ActiveTool::LaserPointer,
    ] {
        assert!(!NoteCanvas::double_click_activates_text(tool));
    }
    for tool in [
        ActiveTool::Select,
        ActiveTool::Text,
        ActiveTool::MathUnderlay,
    ] {
        assert!(NoteCanvas::double_click_activates_text(tool));
    }

    run_on_gtk_thread(|| {
        let canvas = create_test_canvas();
        {
            let state = canvas.state();
            let mut st = state.borrow_mut();
            let page_id = st.document.pages[0].id;
            // Inserimento volontariamente non coerente con lo z: il topmost è id 2 (z 9).
            st.document.pages[0].items.push(text_item(
                1,
                5,
                page_id,
                "Sotto",
                Rect::new(100.0, 100.0, 300.0, 160.0),
                TextLayer::Normal,
            ));
            st.document.pages[0].items.push(text_item(
                2,
                9,
                page_id,
                "Sopra",
                Rect::new(100.0, 100.0, 300.0, 160.0),
                TextLayer::Normal,
            ));
            st.document.pages[0].rebuild_spatial_index();
        }
        canvas.activate_inline_editor((150.0, 120.0), TextLayer::Normal);
        {
            let state = canvas.state();
            let st = state.borrow();
            assert!(st.editor.is_active());
            assert_eq!(
                st.editor.target_item_id,
                Some(2),
                "deve aprire il testo con z-index più alto, non l'ultimo in ordine di inserimento"
            );
        }
        canvas.commit_and_close_inline_editor();
    });
}

// ============================================================================
// AC-23 — blink caret riavviato al tasto
// ============================================================================

#[test]
fn test_ac23_restart_caret_blink_resets_visibility_and_source() {
    run_on_gtk_thread(|| {
        let canvas = create_test_canvas();
        canvas.activate_inline_editor((120.0, 240.0), TextLayer::Normal);
        {
            let state = canvas.state();
            let mut st = state.borrow_mut();
            assert!(st.editor.caret_visible);
            assert!(st.editor.blink_source_id.is_some());
            st.editor.caret_visible = false;
            st.restart_caret_blink(canvas.widget());
            assert!(st.editor.caret_visible, "il caret deve riaccendersi subito");
            assert!(st.editor.blink_source_id.is_some());
        }
        canvas.commit_and_close_inline_editor();
    });
}

// ============================================================================
// AC-24 — commit no-op non alloca ItemId
// ============================================================================

#[test]
fn test_ac24_noop_commit_does_not_allocate_item_id() {
    let mut st = CanvasState::new();
    let page_id = st.document.pages[0].id;
    let bbox = Rect::new(100.0, 100.0, 300.0, 180.0);
    let id = st.alloc_item_id();
    st.document.pages[0]
        .items
        .push(text_item(id, 1, page_id, "abc", bbox, TextLayer::Normal));
    st.document.pages[0].rebuild_spatial_index();
    let next_before = st.next_stroke_id;
    let history_next_before = st.history.next_item_id();

    st.editor = InlineTextEditor::activate_existing(
        0,
        page_id,
        id,
        "abc",
        bbox,
        TextLayer::Normal,
        16.0,
        [0.0, 0.0, 0.0, 1.0],
        None,
    );
    assert!(!st.commit_inline_editor());
    assert_eq!(st.next_stroke_id, next_before);
    assert_eq!(st.history.next_item_id(), history_next_before);
}

// ============================================================================
// AC-25 — draw_image non riapre SQLite per frame (cache negativa)
// ============================================================================

#[test]
fn test_ac25_draw_image_negative_cache_avoids_reopen() {
    let db_path = temp_file("img_negative_cache", "uninote");
    let store = DocumentStore::open_or_create(&db_path).expect("store");
    let hash = format!("missing-hash-{}", Uuid::new_v4());
    let page_id = Uuid::new_v4();
    let image = ImageItem::with_id(
        Uuid::new_v4(),
        page_id,
        hash.clone(),
        Rect::new(10.0, 10.0, 110.0, 110.0),
        1,
        1.0,
        100,
        100,
    );

    let mut st = CanvasState::new();
    st.file_path = Some(db_path.clone());

    let surface = ImageSurface::create(Format::ARgb32, 200, 200).expect("surface");
    let cr = Context::new(&surface).expect("context");

    NoteCanvas::draw_image(&cr, &image, &st);
    assert!(
        st.failed_image_assets.borrow().contains(&hash),
        "l'asset mancante deve entrare in cache negativa"
    );

    // Anche se l'asset compare nello store, la cache negativa evita la riapertura
    // finché non viene invalidata esplicitamente.
    let png = create_test_png(20, 20);
    store
        .save_asset(&hash, "image/png", &png)
        .expect("save asset");
    // Invalida la cache negativa globale (IMG-01) per verificare che sia il
    // canvas a evitare la riapertura dello store per frame.
    get_global_image_cache().borrow_mut().invalidate(&hash);
    NoteCanvas::draw_image(&cr, &image, &st);
    assert!(
        get_global_image_cache().borrow_mut().get(&hash).is_none(),
        "la cache negativa del canvas deve impedire il caricamento ripetuto"
    );

    st.failed_image_assets.borrow_mut().remove(&hash);
    NoteCanvas::draw_image(&cr, &image, &st);
    assert!(
        get_global_image_cache().borrow_mut().get(&hash).is_some(),
        "dopo l'invalidazione della cache negativa l'asset deve caricarsi"
    );

    drop(cr);
    drop(surface);
    drop(store);
    cleanup_sqlite(&db_path);
}

// ============================================================================
// AC-26 — cache stroke al load e scratch laser / punti scaduti
// ============================================================================

#[test]
fn test_ac26_load_document_populates_stroke_cache_and_laser_scratch() {
    run_on_gtk_thread(|| {
        let canvas = create_test_canvas();
        let mut doc = Document::new_notebook("Cache");
        let mut stroke = make_stroke(1, &[(10.0, 10.0), (50.0, 20.0), (90.0, 10.0)]);
        stroke.cached_bezier.clear();
        stroke.cached_bbox = None;
        doc.pages[0].items.push(Item::new_stroke(1, 1, stroke));
        canvas.load_document(doc);
        let state = canvas.state();
        let st = state.borrow();
        let ItemKind::Stroke(stroke) = &st.document.pages[0].items[0].kind else {
            panic!("atteso stroke");
        };
        assert!(!stroke.bezier_segments().is_empty());
    });

    let trail = LaserTrail {
        is_active: true,
        points: vec![
            LaserPoint {
                x: 1.0,
                y: 1.0,
                timestamp_ns: 1,
            },
            LaserPoint {
                x: 2.0,
                y: 2.0,
                timestamp_ns: 2_000_000_000,
            },
            LaserPoint {
                x: 3.0,
                y: 3.0,
                timestamp_ns: 2_200_000_000,
            },
            LaserPoint {
                x: 4.0,
                y: 4.0,
                timestamp_ns: 2_400_000_000,
            },
        ],
    };
    let surface = ImageSurface::create(Format::ARgb32, 100, 100).expect("surface");
    let cr = Context::new(&surface).expect("context");
    let mut scratch = Vec::new();
    NoteCanvas::draw_laser_trail_with_scratch(&cr, &trail, 2_500_000_000, 1.0, 5.0, &mut scratch);
    assert_eq!(
        scratch.len(),
        2,
        "i punti scaduti vanno saltati e il buffer riusato (2 segmenti vivi)"
    );
    let cap = scratch.capacity();
    NoteCanvas::draw_laser_trail_with_scratch(&cr, &trail, 2_600_000_000, 1.0, 5.0, &mut scratch);
    assert_eq!(
        scratch.capacity(),
        cap,
        "nessuna riallocazione al frame successivo"
    );
}

// ============================================================================
// AC-27 — gomma su pagina non ordinata e alloc ID frammenti
// ============================================================================

#[test]
fn test_ac27_eraser_unsorted_page_and_segment_id_allocation() {
    let mut doc = Document::new_notebook("Gomma");
    let page_id = doc.pages[0].id;
    // Ordine volontariamente non ordinato per (z_index, id).
    doc.pages[0]
        .items
        .push(stroke_item(50, 2, &[(20.0, 100.0), (180.0, 100.0)]));
    doc.pages[0]
        .items
        .push(stroke_item(5, 5, &[(100.0, 20.0), (100.0, 180.0)]));
    doc.pages[0].rebuild_spatial_index();

    let mut st = CanvasState::new();
    st.document = doc;
    st.eraser_mode = EraserMode::Segment;
    st.next_stroke_id = 100;
    st.history.set_next_item_id(100);
    st.history.begin_batch();
    NoteCanvas::erase_strokes_at(&mut st, (100.0, 100.0), 12.0);
    st.history.end_batch();

    let ids: Vec<u64> = st.document.pages[0].items.iter().map(|it| it.id).collect();
    assert!(
        ids.len() >= 4,
        "entrambi i tratti devono essere frammentati: {ids:?}"
    );
    let unique: std::collections::HashSet<u64> = ids.iter().copied().collect();
    assert_eq!(
        unique.len(),
        ids.len(),
        "gli ID dei frammenti devono essere unici"
    );
    assert!(ids.iter().all(|&id| id >= 100));
    assert!(st.next_stroke_id > *ids.iter().max().unwrap());
    assert_eq!(st.document.pages[0].id, page_id);

    // Undo atomico del batch di gomma ripristina i due tratti originali.
    assert!(st.undo());
    assert_eq!(st.document.pages[0].items.len(), 2);
    assert!(st.document.pages[0].items.iter().any(|it| it.id == 50));
    assert!(st.document.pages[0].items.iter().any(|it| it.id == 5));

    // WholeStroke su pagina non ordinata rimuove solo il tratto colpito.
    st.eraser_mode = EraserMode::WholeStroke;
    NoteCanvas::erase_strokes_at(&mut st, (20.0, 100.0), 10.0);
    assert_eq!(st.document.pages[0].items.len(), 1);
    assert_eq!(st.document.pages[0].items[0].id, 5);
}

// ============================================================================
// AC-28 — cache PDF svuotata al cambio documento
// ============================================================================

#[test]
fn test_ac28_pdf_cache_cleared_on_document_change() {
    run_isolated_gtk(|| {
        let pdf_path = temp_file("pdf_cache_clear", "pdf");
        create_test_pdf(&pdf_path);
        let canvas = create_test_canvas();
        {
            let state = canvas.state();
            let st = state.borrow();
            let surface = st
                .pdf_cache
                .borrow_mut()
                .get_or_render_raster(&pdf_path, 0)
                .expect("raster PDF");
            assert!(surface.width() > 0);
            assert!(st.pdf_cache.borrow().cached_surface_count() > 0);
        }
        canvas.load_document(Document::new_notebook("Nuovo"));
        assert_eq!(
            canvas
                .state()
                .borrow()
                .pdf_cache
                .borrow()
                .cached_surface_count(),
            0,
            "PDF-09: la cache raster/documenti va svuotata al cambio documento"
        );
        let _ = fs::remove_file(&pdf_path);
    });
}

// ============================================================================
// AC-29 — set_eraser_mode non sporca HUD se attivo Penna
// ============================================================================

#[test]
fn test_ac29_set_eraser_mode_updates_hud_only_when_eraser_active() {
    run_on_gtk_thread(|| {
        let hud = Rc::new(DiagnosticHud::new());
        let canvas = NoteCanvas::new(hud.clone());
        assert_eq!(canvas.active_tool(), ActiveTool::Pen);
        canvas.set_eraser_mode(EraserMode::Segment);
        let tool = hud.update_metrics(|m| m.current_tool.clone());
        assert_eq!(
            tool, "Penna",
            "HUD non deve mostrare Gomma con Penna attiva"
        );

        canvas.set_active_tool(ActiveTool::Eraser);
        canvas.set_eraser_mode(EraserMode::WholeStroke);
        let tool = hud.update_metrics(|m| m.current_tool.clone());
        assert!(
            tool.contains("Gomma"),
            "con strumento Eraser l'HUD deve mostrare Gomma: {tool}"
        );
    });
}

// ============================================================================
// S12 — hit_test usa il bbox live di drag/scala
// ============================================================================

#[test]
fn test_s12_hit_test_uses_live_translate_and_scale_bbox() {
    let vp = Viewport::new(0.0, 0.0, 1.0);
    let mut sel = CanvasState::new().selection.clone();
    sel.bbox = Some(Rect::new(0.0, 0.0, 100.0, 100.0));
    sel.is_dragging = true;
    sel.drag_kind = SelectionDragKind::Translate;
    sel.drag_offset = (200.0, 50.0);
    assert_eq!(
        sel.hit_test((250.0, 100.0), &vp),
        SelectionHitTestResult::Body
    );
    assert_eq!(
        sel.hit_test((50.0, 50.0), &vp),
        SelectionHitTestResult::None
    );
    assert!(sel.hit_test_handle_or_bbox((250.0, 100.0), 12.0));
    assert!(!sel.hit_test_handle_or_bbox((50.0, 50.0), 12.0));

    let mut sel = CanvasState::new().selection.clone();
    sel.bbox = Some(Rect::new(0.0, 0.0, 100.0, 100.0));
    sel.is_dragging = true;
    sel.drag_kind = SelectionDragKind::ScaleHandle(HandleId::BottomRight);
    sel.scale_anchor = (0.0, 0.0);
    sel.scale_factors = (2.0, 2.0);
    assert_eq!(
        sel.hit_test((200.0, 200.0), &vp),
        SelectionHitTestResult::Handle(HandleId::BottomRight)
    );
    assert_eq!(
        sel.hit_test((100.0, 100.0), &vp),
        SelectionHitTestResult::Body,
        "il vecchio angolo (100,100) non è più una maniglia nel bbox live"
    );
    assert!(sel.hit_test_handle_or_bbox((180.0, 180.0), 12.0));
    assert!(!sel.hit_test_handle_or_bbox((-20.0, -20.0), 12.0));
}

// ============================================================================
// S13 — click diretto immagine rispetta z-index/topmost
// ============================================================================

#[test]
fn test_s13_direct_image_click_uses_topmost_z_order() {
    let mut doc = Document::new_notebook("Immagini");
    let page_id = doc.pages[0].id;
    // id 10 z 5 inserita PRIMA; id 20 z 2 inserita DOPO (iter().rev() sbaglierebbe).
    doc.pages[0].items.push(image_item(
        10,
        5,
        page_id,
        "hash-a",
        Rect::new(100.0, 100.0, 200.0, 200.0),
    ));
    doc.pages[0].items.push(image_item(
        20,
        2,
        page_id,
        "hash-b",
        Rect::new(100.0, 100.0, 200.0, 200.0),
    ));
    doc.pages[0].rebuild_spatial_index();

    let mut st = CanvasState::new();
    st.document = doc;
    st.active_tool = ActiveTool::Select;
    NoteCanvas::handle_selection_down(&mut st, (150.0, 150.0), false);
    assert_eq!(
        st.selection.selected_ids,
        vec![10],
        "deve selezionare l'immagine con (z_index,id) massimo"
    );
    NoteCanvas::handle_selection_up(&mut st);

    // Con un tratto sopra l'immagine il click non deve selezionare l'immagine sottostante.
    st.document.pages[0]
        .items
        .push(stroke_item(30, 9, &[(120.0, 120.0), (180.0, 180.0)]));
    st.document.pages[0].rebuild_spatial_index();
    st.selection.clear();
    NoteCanvas::handle_selection_down(&mut st, (150.0, 150.0), false);
    assert!(
        !st.selection.selected_ids.contains(&10),
        "l'immagine coperta da un tratto non deve essere selezionata al volo"
    );
}

// ============================================================================
// AC-30 — open_file su percorso inesistente non crea file
// ============================================================================

#[test]
fn test_ac30_open_file_missing_path_fails_without_creating_file() {
    run_on_gtk_thread(|| {
        let canvas = create_test_canvas();
        let missing = temp_file("does_not_exist", "uninote");
        let err = canvas
            .open_file(missing.clone())
            .expect_err("open_file su path inesistente deve fallire");
        assert!(!err.is_empty());
        assert!(!missing.exists(), "non deve creare un file spurio");
    });
}
