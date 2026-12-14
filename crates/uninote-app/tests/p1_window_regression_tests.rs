//! Test di regressione per i finding Alti del perimetro finestra:
//! A-03 (eliminazione nota auto-nominata) e A-04 (apertura documento).

use std::fs;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::mpsc;
use std::sync::OnceLock;
use std::thread;

use gtk4::gio::prelude::*;
use gtk4::prelude::*;

use uninote_app::canvas::{ActiveTool, NoteCanvas};
use uninote_app::hud::DiagnosticHud;
use uninote_app::window::{delete_auto_named_document, is_auto_named_document};
use uninote_core::model::{DocumentFormat, PageBackground};
use uninote_storage::DocumentStore;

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
            .name("gtk-p1-window-test-worker".into())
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

fn temp_file(prefix: &str, ext: &str) -> PathBuf {
    std::env::temp_dir().join(format!(
        "uninote_p1_{}_{}.{}",
        prefix,
        uuid::Uuid::new_v4(),
        ext
    ))
}

fn sidecar(path: &Path, suffix: &str) -> PathBuf {
    let mut value = path.as_os_str().to_os_string();
    value.push(suffix);
    PathBuf::from(value)
}

fn cleanup(path: &Path) {
    let _ = fs::remove_file(sidecar(path, "-wal"));
    let _ = fs::remove_file(sidecar(path, "-shm"));
    let _ = fs::remove_file(path);
}

#[test]
fn test_auto_named_detection_is_restrictive() {
    // Un titolo personalizzato che inizia con "Nuova nota" non è auto-nominato.
    assert!(!is_auto_named_document(
        "Nuova nota personalizzata",
        Some(Path::new("/tmp/Nuova nota personalizzata.uninote"))
    ));
    assert!(!is_auto_named_document("Nuova nota 1", None));
    assert!(!is_auto_named_document(
        "Nuova nota 1",
        Some(Path::new("/tmp/Documento diverso.uninote"))
    ));
    assert!(!is_auto_named_document(
        "Nuova nota 1",
        Some(Path::new("/tmp/Nuova nota 1.txt"))
    ));
    assert!(!is_auto_named_document(
        "Nuova nota 01",
        Some(Path::new("/tmp/Nuova nota 01.uninote"))
    ));
    assert!(!is_auto_named_document(
        "Nuova nota 0",
        Some(Path::new("/tmp/Nuova nota 0.uninote"))
    ));
    assert!(!is_auto_named_document(
        "Nuova nota 1 (copia)",
        Some(Path::new("/tmp/Nuova nota 1 (copia).uninote"))
    ));

    // Solo il nome generato dal sistema corrisponde.
    assert!(is_auto_named_document(
        "Nuova nota 1",
        Some(Path::new("/tmp/Nuova nota 1.uninote"))
    ));
    assert!(is_auto_named_document(
        "Nuova nota 12",
        Some(Path::new("/tmp/Nuova nota 12.uninote"))
    ));
}

#[test]
fn test_delete_auto_named_document_with_active_worker_does_not_recreate_file() {
    run_on_gtk_thread(|| {
        let path = temp_file("delete_active_worker", "uninote");
        cleanup(&path);

        let canvas = create_test_canvas();
        canvas.save_as(path.clone()).expect("save_as iniziale");
        canvas.add_page(PageBackground::Blank);
        assert!(
            canvas.state().borrow().storage_worker.is_some(),
            "il worker di autosave deve essere attivo prima dell'eliminazione"
        );
        assert!(path.exists());

        delete_auto_named_document(&canvas, &path).expect("eliminazione nota auto-nominata");

        assert!(!path.exists(), "il file principale deve essere rimosso");
        assert!(!sidecar(&path, "-wal").exists(), "sidecar -wal rimosso");
        assert!(!sidecar(&path, "-shm").exists(), "sidecar -shm rimosso");
        {
            let state = canvas.state();
            let st = state.borrow();
            assert!(st.file_path.is_none(), "file_path deve essere azzerato");
            assert!(
                st.storage_worker.is_none(),
                "il worker deve essere chiuso e non ripartire"
            );
        }

        // Ulteriori persist/chiusura non devono ricreare il file eliminato.
        canvas.persist_changes();
        canvas.flush_finalize();
        assert!(
            !path.exists(),
            "il documento sganciato non deve ricreare il file eliminato"
        );
        assert!(!sidecar(&path, "-wal").exists());
        assert!(!sidecar(&path, "-shm").exists());

        cleanup(&path);
    });
}

#[test]
fn test_open_file_missing_returns_error_and_creates_no_file() {
    run_on_gtk_thread(|| {
        let missing = temp_file("open_missing", "uninote");
        cleanup(&missing);
        assert!(!missing.exists());

        let canvas = create_test_canvas();
        canvas.create_document(
            "Documento precedente",
            DocumentFormat::Notebook,
            PageBackground::Blank,
        );

        let err = canvas
            .open_file(missing.clone())
            .expect_err("l'apertura di un file inesistente deve fallire");
        assert!(
            err.contains("non trovato") || err.contains("non accessibile"),
            "errore inatteso: {err}"
        );
        assert!(
            !missing.exists(),
            "open_file non deve creare un file vuoto su percorso inesistente"
        );
        assert_eq!(
            canvas.document_title(),
            "Documento precedente",
            "lo stato del documento precedente deve restare intatto"
        );
    });
}

#[test]
fn test_open_file_corrupt_or_empty_returns_error_without_mutation() {
    run_on_gtk_thread(|| {
        // File corrotto (non SQLite).
        let corrupt = temp_file("open_corrupt", "uninote");
        let original_bytes = b"questo non e' un database sqlite valido";
        fs::write(&corrupt, original_bytes).expect("scrittura file corrotto");

        let canvas = create_test_canvas();
        canvas.create_document(
            "Documento precedente",
            DocumentFormat::Notebook,
            PageBackground::Blank,
        );
        {
            let state = canvas.state();
            let mut st = state.borrow_mut();
            st.selection.selected_ids.push(1);
            st.selection.bbox = Some(uninote_stroke::Rect::new(0.0, 0.0, 10.0, 10.0));
            st.active_tool = ActiveTool::Select;
            st.laser_trail.points.push(uninote_app::canvas::LaserPoint {
                x: 1.0,
                y: 2.0,
                timestamp_ns: 3,
            });
            st.eraser_pointer = Some((5.0, 6.0));
        }

        let err = canvas
            .open_file(corrupt.clone())
            .expect_err("un file corrotto deve restituire errore");
        assert!(!err.is_empty());
        assert_eq!(
            fs::read(&corrupt).expect("rilettura file corrotto"),
            original_bytes.to_vec(),
            "il file corrotto non deve essere sovrascritto da un database vuoto"
        );
        assert_eq!(
            canvas.document_title(),
            "Documento precedente",
            "nessuno switch di documento in caso di errore"
        );
        {
            let state = canvas.state();
            let st = state.borrow();
            assert!(st.file_path.is_none());
            assert!(
                !st.selection.selected_ids.is_empty(),
                "lo stato precedente resta intatto in caso di errore"
            );
        }
        let _ = fs::remove_file(&corrupt);

        // File esistente ma vuoto (0 byte).
        let empty = temp_file("open_empty", "uninote");
        fs::write(&empty, b"").expect("scrittura file vuoto");
        let err = canvas
            .open_file(empty.clone())
            .expect_err("un file vuoto deve restituire errore");
        assert!(
            err.contains("vuoto") || err.contains("corrotto"),
            "errore inatteso: {err}"
        );
        assert_eq!(
            fs::metadata(&empty).expect("metadata file vuoto").len(),
            0,
            "il file vuoto non deve essere inizializzato come database"
        );
        let _ = fs::remove_file(&empty);
    });
}

#[test]
fn test_open_file_success_clears_previous_selection_tool_laser() {
    run_on_gtk_thread(|| {
        let path = temp_file("open_state_reset", "uninote");
        cleanup(&path);
        {
            let writer = create_test_canvas();
            writer.save_as(path.clone()).expect("creazione documento");
            writer.add_page(PageBackground::Blank);
            writer.flush_finalize();
        }
        assert!(
            DocumentStore::open_or_create(&path)
                .expect("store")
                .load_document()
                .expect("load")
                .pages
                .len()
                == 2
        );

        let canvas = create_test_canvas();
        {
            let state = canvas.state();
            let mut st = state.borrow_mut();
            st.selection.selected_ids.push(42);
            st.selection.bbox = Some(uninote_stroke::Rect::new(0.0, 0.0, 20.0, 20.0));
            st.active_tool = ActiveTool::LaserPointer;
            st.laser_trail.points.push(uninote_app::canvas::LaserPoint {
                x: 9.0,
                y: 8.0,
                timestamp_ns: 7,
            });
            st.eraser_pointer = Some((3.0, 4.0));
        }

        canvas
            .open_file(path.clone())
            .expect("apertura documento valido");
        let state = canvas.state();
        let st = state.borrow();
        assert_eq!(st.file_path.as_deref(), Some(path.as_path()));
        assert!(st.storage_worker.is_some());
        assert!(
            st.selection.selected_ids.is_empty() && st.selection.bbox.is_none(),
            "la selezione precedente deve essere pulita"
        );
        assert_eq!(st.active_tool, ActiveTool::Pen);
        assert!(st.laser_trail.points.is_empty());
        assert!(st.eraser_pointer.is_none());
        drop(st);
        canvas.flush_finalize();
        cleanup(&path);
    });
}

#[test]
fn test_window_weak_reference_released_after_close() {
    run_on_gtk_thread(|| {
        let app = libadwaita::Application::builder()
            .application_id("org.uninote.P1ReleaseTest")
            .build();
        let _ = app.register(None::<&gtk4::gio::Cancellable>);
        let win = uninote_app::UniNoteWindow::new(&app);
        let weak_window = win.window().downgrade();
        let weak_canvas = Rc::downgrade(win.canvas());
        let weak_dashboard = Rc::downgrade(win.dashboard());
        win.window().set_visible(true);
        win.window().close();
        let ctx = gtk4::glib::MainContext::default();
        for _ in 0..20 {
            while ctx.pending() {
                let _ = ctx.iteration(false);
            }
        }
        if weak_window.upgrade().is_some() {
            win.window().destroy();
        }
        drop(win);
        let ctx = gtk4::glib::MainContext::default();
        for _ in 0..50 {
            while ctx.pending() {
                let _ = ctx.iteration(false);
            }
        }
        assert!(
            weak_window.upgrade().is_none(),
            "la finestra deve essere finalizzata dopo la chiusura (nessun ciclo di riferimento)"
        );
        assert!(
            weak_dashboard.upgrade().is_none(),
            "la dashboard deve essere rilasciata insieme alla finestra"
        );
        assert!(
            weak_canvas.upgrade().is_none(),
            "il canvas deve essere rilasciato insieme alla finestra"
        );
    });
}
