//! Test di regressione per i finding Alti S-01..S-05 (batch P1-B1) e backup S-13/S-14.

use rusqlite::Connection;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc};
use std::time::Duration;
use tempfile::{tempdir, NamedTempFile};
use uninote_core::model::{TextItem, TextLayer};
use uninote_core::{Document, ImageItem, Item, ItemKind, PageBackground};
use uninote_storage::{
    export_portable_copy, DocumentStore, SaveStatus, StorageWorker, APPLICATION_ID, SCHEMA_VERSION,
};
use uninote_stroke::{PipelineMode, Rect, Stroke, StrokePoint, StrokeStyle};
use uuid::Uuid;

fn make_stroke(id: u64, x: f64, y: f64) -> Stroke {
    Stroke {
        id,
        points: vec![
            StrokePoint {
                x,
                y,
                pressure: 0.5,
                width: 2.5,
                timestamp_ns: 1_000_000,
            },
            StrokePoint {
                x: x + 10.0,
                y: y + 10.0,
                pressure: 0.6,
                width: 2.7,
                timestamp_ns: 2_000_000,
            },
        ],
        style: StrokeStyle {
            color: (0.1, 0.2, 0.8, 1.0),
            base_width: 3.0,
            min_width_factor: 0.3,
            max_width_factor: 2.0,
        },
        raw_samples: Vec::new(),
        is_dot: false,
        mode: PipelineMode::CatmullRomSpline,
        cached_bbox: None,
        cached_bezier: Vec::new(),
    }
}

fn save_valid_document(store: &mut DocumentStore, title: &str) {
    let doc = Document::new_empty(title);
    store.save_document(&doc).expect("salvataggio valido");
}

// ---------------------------------------------------------------------------
// S-01: application_id estraneo e user_version futura
// ---------------------------------------------------------------------------

#[test]
fn s01_foreign_database_rejected_without_mutation() {
    let temp_file = NamedTempFile::new().expect("file temporaneo");
    let path = temp_file.path();

    {
        let conn = Connection::open(path).expect("open sqlite estraneo");
        conn.execute_batch(
            "PRAGMA application_id = 0x12345678;
             PRAGMA user_version = 1;
             CREATE TABLE metadata (key TEXT PRIMARY KEY, value TEXT NOT NULL);
             CREATE TABLE pages (
                 id TEXT PRIMARY KEY,
                 page_index INTEGER NOT NULL,
                 width REAL NOT NULL,
                 height REAL NOT NULL,
                 background_type TEXT NOT NULL,
                 background_spacing REAL NOT NULL
             );
             CREATE TABLE items (
                 id INTEGER PRIMARY KEY,
                 page_id TEXT NOT NULL,
                 z_index INTEGER NOT NULL,
                 item_type TEXT NOT NULL,
                 bounding_box TEXT NOT NULL,
                 data_json TEXT NOT NULL
             );
             INSERT INTO metadata VALUES ('title', 'DATABASE ESTRANEO');
             INSERT INTO pages VALUES ('foreign-page', 0, 100.0, 100.0, 'blank', 0.0);",
        )
        .expect("crea schema estraneo");
    }

    let bytes_before = std::fs::read(path).expect("lettura bytes iniziali");
    let result = DocumentStore::open_or_create(path);
    assert!(result.is_err(), "DB estraneo deve essere rifiutato");
    let message = result.err().unwrap().to_string();
    assert!(
        message.contains("UniNote") || message.contains("application_id"),
        "errore esplicito atteso, ottenuto: {message}"
    );
    let bytes_after = std::fs::read(path).expect("lettura bytes finali");
    assert_eq!(
        bytes_before, bytes_after,
        "il file di un database estraneo non deve essere mutato"
    );
}

#[test]
fn s01_future_schema_version_rejected_without_mutation() {
    let temp_file = NamedTempFile::new().expect("file temporaneo");
    let path = temp_file.path();

    {
        let store = DocumentStore::open_or_create(path).expect("crea DB UniNote");
        store
            .connection()
            .execute_batch(&format!("PRAGMA user_version = {};", SCHEMA_VERSION + 1))
            .expect("imposta versione futura");
    }

    let bytes_before = std::fs::read(path).expect("lettura bytes iniziali");
    let result = DocumentStore::open_or_create(path);
    assert!(
        result.is_err(),
        "DB con user_version futura deve essere rifiutato"
    );
    let message = result.err().unwrap().to_string();
    assert!(
        message.contains("più recente") || message.contains("schema"),
        "errore esplicito atteso, ottenuto: {message}"
    );
    let bytes_after = std::fs::read(path).expect("lettura bytes finali");
    assert_eq!(
        bytes_before, bytes_after,
        "il file con versione futura non deve essere mutato"
    );
}

#[test]
fn s01_legacy_database_without_application_id_is_accepted_and_migrated() {
    let temp_file = NamedTempFile::new().expect("file temporaneo");
    let path = temp_file.path();

    {
        let conn = Connection::open(path).expect("open sqlite legacy");
        conn.execute_batch(
            "CREATE TABLE metadata (key TEXT PRIMARY KEY, value TEXT NOT NULL);
             CREATE TABLE pages (
                 id TEXT PRIMARY KEY,
                 page_index INTEGER NOT NULL,
                 width REAL NOT NULL,
                 height REAL NOT NULL,
                 background_type TEXT NOT NULL,
                 background_spacing REAL NOT NULL
             );
             INSERT INTO metadata VALUES ('title', 'Legacy senza application_id');",
        )
        .expect("crea schema legacy");
    }

    let store = DocumentStore::open_or_create(path).expect("apertura legacy consentita");
    let app_id: u32 = store
        .connection()
        .query_row("PRAGMA application_id;", [], |r| r.get(0))
        .expect("application_id");
    assert_eq!(app_id, APPLICATION_ID);
    let loaded = store.load_document().expect("load legacy");
    assert_eq!(loaded.title, "Legacy senza application_id");
}

// ---------------------------------------------------------------------------
// S-02: margin_left di PageBackground::Ruled
// ---------------------------------------------------------------------------

#[test]
fn s02_ruled_margin_left_roundtrip_and_resave() {
    let temp_file = NamedTempFile::new().expect("file temporaneo");
    let path = temp_file.path();

    let mut doc = Document::new_empty("Righe con margini");
    doc.pages[0].background = PageBackground::Ruled {
        line_spacing: 24.0,
        margin_left: 35.0,
    };
    doc.pages.push(uninote_core::Page::new_a4(
        1,
        PageBackground::Ruled {
            line_spacing: 22.68,
            margin_left: 56.7,
        },
    ));

    {
        let mut store = DocumentStore::open_or_create(path).expect("apertura");
        store.save_document(&doc).expect("primo salvataggio");
    }

    {
        let store = DocumentStore::open_or_create(path).expect("riapertura");
        let loaded = store.load_document().expect("caricamento");
        assert!(matches!(
            loaded.pages[0].background,
            PageBackground::Ruled {
                line_spacing: 24.0,
                margin_left: 35.0
            }
        ));
        assert!(matches!(
            loaded.pages[1].background,
            PageBackground::Ruled {
                line_spacing: 22.68,
                margin_left: 56.7
            }
        ));

        // Secondo salvataggio del documento ricaricato: i margini non devono degradare.
        let mut store = store;
        store.save_document(&loaded).expect("secondo salvataggio");
    }

    {
        let store = DocumentStore::open_or_create(path).expect("seconda riapertura");
        let loaded = store.load_document().expect("secondo caricamento");
        assert!(matches!(
            loaded.pages[0].background,
            PageBackground::Ruled {
                line_spacing: 24.0,
                margin_left: 35.0
            }
        ));
        assert!(matches!(
            loaded.pages[1].background,
            PageBackground::Ruled {
                line_spacing: 22.68,
                margin_left: 56.7
            }
        ));
    }
}

#[test]
fn s02_ruled_legacy_background_extra_falls_back_to_default_margin() {
    let store = DocumentStore::open_in_memory().expect("store in memoria");
    let page_id = Uuid::new_v4();
    store
        .connection()
        .execute(
            "INSERT INTO pages (id, page_index, width, height, background_type, background_spacing, background_extra)
             VALUES (?1, 0, 595.28, 841.89, 'ruled', 22.0, '')",
            [page_id.to_string()],
        )
        .expect("inserisce pagina legacy");

    let loaded = store.load_document().expect("load legacy ruled");
    match loaded.pages[0].background {
        PageBackground::Ruled {
            line_spacing,
            margin_left,
        } => {
            assert_eq!(line_spacing, 22.0);
            assert_eq!(margin_left, 40.0);
        }
        _ => panic!("atteso Ruled legacy"),
    }
}

// ---------------------------------------------------------------------------
// S-03: snapshot consistente di load_document con writer concorrente
// ---------------------------------------------------------------------------

#[test]
fn s03_concurrent_writer_reader_never_sees_torn_document() {
    let temp_file = NamedTempFile::new().expect("file temporaneo");
    let path = temp_file.path().to_path_buf();

    let mut doc_a = Document::new_empty("Rev-A");
    doc_a.pages[0].items.push(Item {
        id: 1,
        z_index: 0,
        kind: ItemKind::Stroke(make_stroke(1, 10.0, 10.0)),
    });

    let mut doc_b = Document::new_empty("Rev-B");
    for i in 0..3u64 {
        doc_b.pages[0].items.push(Item {
            id: i + 1,
            z_index: i,
            kind: ItemKind::Stroke(make_stroke(i + 1, 20.0 * (i as f64 + 1.0), 20.0)),
        });
    }

    {
        let mut writer = DocumentStore::open_or_create(&path).expect("store writer");
        writer.save_document(&doc_a).expect("salvataggio iniziale");
    }

    let done = Arc::new(AtomicBool::new(false));
    let writer_done = Arc::clone(&done);
    let writer_path = path.clone();
    let writer_doc_a = doc_a.clone();
    let writer_doc_b = doc_b.clone();
    let writer = std::thread::spawn(move || {
        let mut store = DocumentStore::open_or_create(&writer_path).expect("store writer thread");
        for iteration in 0..200 {
            let doc = if iteration % 2 == 0 {
                &writer_doc_b
            } else {
                &writer_doc_a
            };
            store.save_document(doc).expect("salvataggio concorrente");
        }
        writer_done.store(true, Ordering::SeqCst);
    });

    let reader = DocumentStore::open_or_create(&path).expect("store reader");
    let mut reads = 0usize;
    while !done.load(Ordering::SeqCst) || reads < 50 {
        let loaded = reader.load_document().expect("load concorrente");
        match loaded.title.as_str() {
            "Rev-A" => {
                assert_eq!(loaded.pages.len(), 1);
                assert_eq!(loaded.pages[0].id, doc_a.pages[0].id);
                assert_eq!(
                    loaded.pages[0].items.len(),
                    1,
                    "snapshot incoerente: Rev-A con numero item errato"
                );
            }
            "Rev-B" => {
                assert_eq!(loaded.pages.len(), 1);
                assert_eq!(loaded.pages[0].id, doc_b.pages[0].id);
                assert_eq!(
                    loaded.pages[0].items.len(),
                    3,
                    "snapshot incoerente: Rev-B con numero item errato"
                );
            }
            other => panic!("titolo inatteso: {other}"),
        }
        reads += 1;
    }
    writer.join().expect("join writer");
}

// ---------------------------------------------------------------------------
// S-04: rifiuto di float non finiti senza commit
// ---------------------------------------------------------------------------

#[test]
fn s04_non_finite_items_fail_save_and_preserve_previous_commit() {
    let temp_file = NamedTempFile::new().expect("file temporaneo");
    let path = temp_file.path();
    let mut store = DocumentStore::open_or_create(path).expect("apertura");
    save_valid_document(&mut store, "Baseline");
    let baseline_id = Uuid::new_v4();
    let mut baseline = Document::new_empty("Baseline");
    baseline.id = baseline_id;
    baseline.pages[0].items.push(Item {
        id: 7,
        z_index: 0,
        kind: ItemKind::Stroke(make_stroke(7, 5.0, 5.0)),
    });
    store.save_document(&baseline).expect("baseline");

    // Stroke con NaN
    let mut nan_stroke_doc = Document::new_empty("NaNStroke");
    let mut stroke = make_stroke(1, 10.0, 10.0);
    stroke.points[0].x = f64::NAN;
    nan_stroke_doc.pages[0].items.push(Item {
        id: 1,
        z_index: 0,
        kind: ItemKind::Stroke(stroke),
    });
    assert!(store.save_document(&nan_stroke_doc).is_err());

    // Stroke con Inf
    let mut inf_stroke_doc = Document::new_empty("InfStroke");
    let mut stroke = make_stroke(2, 10.0, 10.0);
    stroke.style.base_width = f64::INFINITY;
    inf_stroke_doc.pages[0].items.push(Item {
        id: 2,
        z_index: 0,
        kind: ItemKind::Stroke(stroke),
    });
    assert!(store.save_document(&inf_stroke_doc).is_err());

    // ImageItem con bbox/opacità non finita
    let mut image_doc = Document::new_empty("NaNImage");
    let page_id = image_doc.pages[0].id;
    let mut image = ImageItem::new(page_id, "hash", Rect::new(0.0, 0.0, 100.0, 100.0), 100, 100);
    image.opacity = f64::NAN;
    image_doc.pages[0].items.push(Item {
        id: 3,
        z_index: 0,
        kind: ItemKind::Image(image),
    });
    assert!(store.save_document(&image_doc).is_err());

    // TextItem con font_size Inf
    let mut text_doc = Document::new_empty("InfText");
    let page_id = text_doc.pages[0].id;
    let mut text = TextItem::new(
        page_id,
        "testo",
        Rect::new(0.0, 0.0, 100.0, 40.0),
        TextLayer::Normal,
    );
    text.font_size = f64::INFINITY;
    text_doc.pages[0].items.push(Item {
        id: 4,
        z_index: 0,
        kind: ItemKind::Text(text),
    });
    assert!(store.save_document(&text_doc).is_err());

    // PdfPage con original_width NaN (impostato direttamente per non dipendere dalla
    // sanitizzazione del costruttore di core)
    let mut pdf_doc = Document::new_empty("NaNPdf");
    pdf_doc.pages[0] = uninote_core::Page::new_pdf_page(0, "/tmp/x.pdf", 0, 595.0, 540.0);
    if let PageBackground::PdfPage { original_width, .. } = &mut pdf_doc.pages[0].background {
        *original_width = f64::NAN;
    }
    assert!(store.save_document(&pdf_doc).is_err());

    // Ruled con margin_left non finito
    let mut ruled_doc = Document::new_empty("InfRuled");
    ruled_doc.pages[0].background = PageBackground::Ruled {
        line_spacing: 24.0,
        margin_left: f64::INFINITY,
    };
    assert!(store.save_document(&ruled_doc).is_err());

    // Il documento precedente deve essere rimasto intatto.
    let loaded = store.load_document().expect("load baseline");
    assert_eq!(loaded.title, "Baseline");
    assert_eq!(loaded.id, baseline_id);
    assert_eq!(loaded.pages[0].items.len(), 1);
}

// ---------------------------------------------------------------------------
// S-05: StorageWorker::spawn fallibile in apertura
// ---------------------------------------------------------------------------

#[test]
fn s05_worker_spawn_returns_error_on_invalid_database_or_path() {
    let temp_file = NamedTempFile::new().expect("file temporaneo");
    std::fs::write(temp_file.path(), b"CORRUPTED_NON_SQLITE_HEADER_DATA").expect("scrive corrotto");
    let result = StorageWorker::spawn(temp_file.path().to_path_buf(), |_| {});
    assert!(
        result.is_err(),
        "spawn su file corrotto deve restituire Err"
    );

    let dir = tempdir().expect("tempdir");
    let missing_path = dir.path().join("directory-inesistente").join("doc.uninote");
    let result = StorageWorker::spawn(missing_path, |_| {});
    assert!(
        result.is_err(),
        "spawn su path non valido deve restituire Err"
    );
}

#[test]
fn s05_worker_on_valid_file_still_saves() {
    let temp_file = NamedTempFile::new().expect("file temporaneo");
    let path = temp_file.path().to_path_buf();
    let (status_tx, status_rx) = mpsc::channel();
    let worker = StorageWorker::spawn(path.clone(), move |status| {
        let _ = status_tx.send(status);
    })
    .expect("spawn valido");

    let doc = Document::new_empty("Worker valido");
    worker.save_revision(doc.clone(), 1);

    let mut saved = false;
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    while std::time::Instant::now() < deadline {
        match status_rx.recv_timeout(Duration::from_millis(100)) {
            Ok(SaveStatus::Saved(1)) => {
                saved = true;
                break;
            }
            Ok(_) => {}
            Err(mpsc::RecvTimeoutError::Timeout) => {}
            Err(_) => break,
        }
    }
    assert!(saved, "il worker deve notificare Saved(1)");
    drop(worker);

    let store = DocumentStore::open_or_create(&path).expect("riapertura");
    let loaded = store.load_document().expect("load");
    assert_eq!(loaded.title, "Worker valido");
}

// ---------------------------------------------------------------------------
// S-13/S-14: backup atomico, validazione target, nessun throttling
// ---------------------------------------------------------------------------

fn assert_no_temp_backup_files(dir: &Path) {
    for entry in std::fs::read_dir(dir).expect("read_dir") {
        let name = entry
            .expect("entry")
            .file_name()
            .to_string_lossy()
            .into_owned();
        assert!(
            !name.starts_with('.') || !name.contains(".tmp-"),
            "residuo file temporaneo di backup: {name}"
        );
    }
}

#[test]
fn s13_backup_replaces_existing_target_and_rejects_same_source() {
    let dir = tempdir().expect("tempdir");
    let src_path = dir.path().join("src.uninote");
    let dst_path = dir.path().join("backup.uninote");

    {
        let mut dst_store = DocumentStore::open_or_create(&dst_path).expect("crea target vecchio");
        save_valid_document(&mut dst_store, "Vecchio contenuto");
    }
    {
        let mut src_store = DocumentStore::open_or_create(&src_path).expect("crea sorgente");
        save_valid_document(&mut src_store, "Nuovo contenuto");

        // Target coincidente con la sorgente: rifiutato senza danneggiare il DB.
        assert!(
            export_portable_copy(src_store.connection(), &src_path).is_err(),
            "backup sul file sorgente deve fallire"
        );

        export_portable_copy(src_store.connection(), &dst_path)
            .expect("backup su target esistente");
        assert!(src_store.verify_integrity().expect("integrità sorgente"));
    }

    {
        let backup = DocumentStore::open_or_create(&dst_path).expect("apre backup");
        assert!(backup.verify_integrity().expect("integrità backup"));
        let loaded = backup.load_document().expect("load backup");
        assert_eq!(loaded.title, "Nuovo contenuto");
    }
    assert_no_temp_backup_files(dir.path());
}

#[test]
fn s13_backup_rejects_missing_parent_directory() {
    let dir = tempdir().expect("tempdir");
    let src_path = dir.path().join("src.uninote");
    let mut src_store = DocumentStore::open_or_create(&src_path).expect("crea sorgente");
    save_valid_document(&mut src_store, "Sorgente");

    let missing_target = dir.path().join("cartella-mancante").join("backup.uninote");
    assert!(
        export_portable_copy(src_store.connection(), &missing_target).is_err(),
        "backup con directory padre mancante deve fallire"
    );
    assert_no_temp_backup_files(dir.path());
}

#[test]
fn s04_rejects_nan_page_dimensions_and_accepts_infinite_whiteboard() {
    let mut store = DocumentStore::open_in_memory().expect("store in memoria");
    let mut doc = Document::new_empty("Dimensioni non valide");
    doc.pages[0].width = f64::NAN;
    let err = store
        .save_document(&doc)
        .expect_err("page.width NaN deve essere rifiutato");
    assert!(
        err.to_string().to_lowercase().contains("nan") || err.to_string().contains("page.width"),
        "errore esplicito atteso, ottenuto: {err}"
    );
    let remaining = store.load_document().expect("load dopo rollback");
    assert_eq!(remaining.pages.len(), 1);

    // La lavagna infinita usa width/height = INFINITY: deve restare persistibile.
    let whiteboard = Document::new_whiteboard(PageBackground::Blank);
    store
        .save_document(&whiteboard)
        .expect("whiteboard con dimensioni infinite deve essere salvabile");
    let loaded = store.load_document().expect("load whiteboard");
    assert!(loaded.pages[0].width.is_infinite());
    assert!(loaded.pages[0].height.is_infinite());
}
