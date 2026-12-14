//! Test di regressione per A-07: clipboard esterna non-JSON, generazione async e init idempotente.

use std::rc::Rc;
use std::sync::mpsc;
use std::sync::OnceLock;
use std::thread;

use uninote_app::canvas::NoteCanvas;
use uninote_app::clipboard::{
    apply_external_clipboard_text, clear_clipboard, current_clipboard_generation,
    get_clipboard_data, init_system_clipboard_sync, serialize_clipboard, set_clipboard_data,
    ClipboardData,
};
use uninote_app::hud::DiagnosticHud;
use uninote_core::model::{DocumentFormat, Item, ItemKind};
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
            .name("gtk-p1-clipboard-test-worker".into())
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

fn sample_data(item_id: u64, page_index: usize) -> ClipboardData {
    let points = vec![
        StrokePoint {
            x: 10.0,
            y: 10.0,
            pressure: 0.5,
            width: 2.0,
            timestamp_ns: 1000,
        },
        StrokePoint {
            x: 30.0,
            y: 30.0,
            pressure: 0.6,
            width: 2.5,
            timestamp_ns: 2000,
        },
    ];
    let stroke = Stroke::with_points(item_id, StrokeStyle::default(), points);
    let bbox = storm_bbox(&stroke);
    ClipboardData {
        source_format: DocumentFormat::Notebook,
        source_doc_id: None,
        source_page_index: Some(page_index),
        source_page_size: Some((595.28, 841.89)),
        original_bbox: bbox,
        original_center: (20.0, 20.0),
        items: vec![Item {
            id: item_id,
            z_index: 1,
            kind: ItemKind::Stroke(stroke),
        }],
        paste_count: 0,
        source_viewport_offset: None,
    }
}

fn storm_bbox(stroke: &Stroke) -> Rect {
    stroke
        .cached_bbox
        .unwrap_or_else(|| Rect::new(10.0, 10.0, 20.0, 20.0))
}

fn create_test_canvas() -> NoteCanvas {
    let hud = Rc::new(DiagnosticHud::new());
    NoteCanvas::new(hud)
}

#[test]
fn test_external_plain_text_clears_uni_note_cache_and_paste_does_not_reuse_strokes() {
    run_on_gtk_thread(|| {
        clear_clipboard();
        set_clipboard_data(sample_data(101, 0));
        assert!(get_clipboard_data().is_some());

        let generation = current_clipboard_generation();
        assert!(
            !apply_external_clipboard_text(Some("testo semplice esterno"), generation),
            "un testo esterno non-JSON non deve essere applicato"
        );
        assert!(
            get_clipboard_data().is_none(),
            "la cache UniNote deve essere svuotata dopo testo esterno non-JSON"
        );

        let canvas = create_test_canvas();
        let before = canvas.state().borrow().document.pages[0].items.len();
        assert!(
            !canvas.paste_from_clipboard(),
            "paste non deve riutilizzare vecchi tratti UniNote"
        );
        assert_eq!(
            canvas.state().borrow().document.pages[0].items.len(),
            before,
            "nessun tratto incollato dopo la sostituzione esterna"
        );
    });
}

#[test]
fn test_invalid_json_clears_cache_and_valid_current_generation_applies() {
    run_on_gtk_thread(|| {
        clear_clipboard();
        set_clipboard_data(sample_data(102, 0));
        let generation = current_clipboard_generation();
        let json = serialize_clipboard(&sample_data(103, 1)).expect("serialize");

        assert!(!apply_external_clipboard_text(
            Some("{non-json"),
            generation
        ));
        assert!(get_clipboard_data().is_none());

        set_clipboard_data(sample_data(104, 0));
        let generation = current_clipboard_generation();
        assert!(apply_external_clipboard_text(Some(&json), generation));
        let data = get_clipboard_data().expect("payload valido applicato");
        assert_eq!(data.items[0].id, 103);
        assert_eq!(data.source_page_index, Some(1));
        clear_clipboard();
    });
}

#[test]
fn test_out_of_order_external_read_is_discarded_by_generation() {
    run_on_gtk_thread(|| {
        clear_clipboard();
        let data_a = sample_data(201, 0);
        let stale_json = serialize_clipboard(&data_a).expect("serialize A");
        set_clipboard_data(data_a);
        let stale_generation = current_clipboard_generation();

        // Una copia locale più recente incrementa la generazione.
        set_clipboard_data(sample_data(202, 0));
        assert!(
            !apply_external_clipboard_text(Some(&stale_json), stale_generation),
            "una callback con generazione obsoleta deve essere scartata"
        );
        let current = get_clipboard_data().expect("dati locali recenti intatti");
        assert_eq!(
            current.items[0].id, 202,
            "i dati recenti non devono essere sovrascritti da una lettura vecchia"
        );

        // Una nuova modifica esterna invalida la generazione precedente.
        let generation = current_clipboard_generation();
        set_clipboard_data(sample_data(203, 0));
        assert!(!apply_external_clipboard_text(
            Some(&stale_json),
            generation
        ));
        assert_eq!(
            get_clipboard_data().expect("dati correnti").items[0].id,
            203
        );
        clear_clipboard();
    });
}

#[test]
fn test_init_system_clipboard_sync_is_idempotent() {
    run_on_gtk_thread(|| {
        init_system_clipboard_sync();
        init_system_clipboard_sync();
        init_system_clipboard_sync();
        clear_clipboard();
    });
}
