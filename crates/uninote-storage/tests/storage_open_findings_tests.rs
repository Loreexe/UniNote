//! Test di regressione per i finding storage aperti S-06..S-21.

use rusqlite::{params, Connection, OpenFlags};
use std::path::Path;
use std::sync::mpsc;
use std::time::{Duration, Instant};
use tempfile::{tempdir, NamedTempFile};
use uninote_core::model::{ImageItem, Item, ItemKind, TextItem, TextLayer};
use uninote_core::{Document, Page, PageBackground};
use uninote_storage::{
    export_portable_copy, initialize_schema, DocumentStore, SaveStatus, StorageWorker,
    APPLICATION_ID, SCHEMA_VERSION,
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
                width: 2.0,
                timestamp_ns: 1_000,
            },
            StrokePoint {
                x: x + 10.0,
                y: y + 10.0,
                pressure: 0.6,
                width: 2.2,
                timestamp_ns: 2_000,
            },
        ],
        style: StrokeStyle::default(),
        raw_samples: Vec::new(),
        is_dot: false,
        mode: PipelineMode::CatmullRomSpline,
        cached_bbox: None,
        cached_bezier: Vec::new(),
    }
}

fn make_image(id: u64, z_index: u64, page_id: Uuid, hash: &str) -> Item {
    let image = ImageItem::with_id(
        Uuid::new_v4(),
        page_id,
        hash.to_string(),
        Rect::new(10.0, 10.0, 100.0, 100.0),
        z_index as i64,
        1.0,
        100,
        100,
    );
    Item::new_image(id, z_index, image)
}

fn wait_for_status<F>(rx: &mpsc::Receiver<SaveStatus>, mut predicate: F) -> Option<SaveStatus>
where
    F: FnMut(&SaveStatus) -> bool,
{
    let deadline = Instant::now() + Duration::from_secs(8);
    while Instant::now() < deadline {
        match rx.recv_timeout(Duration::from_millis(100)) {
            Ok(status) => {
                if predicate(&status) {
                    return Some(status);
                }
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {}
            Err(mpsc::RecvTimeoutError::Disconnected) => break,
        }
    }
    None
}

#[test]
fn s06_journal_mode_failure_is_propagated() {
    let temp_file = NamedTempFile::new().expect("temp file");
    let path = temp_file.path();

    {
        let _store = DocumentStore::open_or_create(path).expect("create store");
    }
    {
        let conn = Connection::open(path).expect("raw open");
        let mode: String = conn
            .query_row("PRAGMA journal_mode = DELETE;", [], |r| r.get(0))
            .expect("set delete mode");
        assert_eq!(mode.to_lowercase(), "delete");
    }

    let mut readonly =
        Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY).expect("open readonly");
    let result = initialize_schema(&mut readonly);
    assert!(
        result.is_err(),
        "initialize_schema deve propagare l'errore di attivazione WAL su DB read-only"
    );

    // Un DB in memoria resta esplicitamente supportato (journal_mode = memory).
    let mut memory = Connection::open_in_memory().expect("memory db");
    initialize_schema(&mut memory).expect("in-memory schema deve funzionare");
}

#[test]
fn s07_s08_corrupt_schema_rejected_without_header_mutation() {
    let temp_file = NamedTempFile::new().expect("temp file");
    let path = temp_file.path();
    {
        let conn = Connection::open(path).expect("raw open");
        conn.execute_batch(
            "PRAGMA user_version = 1;
             CREATE TABLE pages (id TEXT PRIMARY KEY, colonna_sbagliata TEXT);",
        )
        .expect("create corrupt v1");
    }
    let bytes_before = std::fs::read(path).expect("read before");
    let result = DocumentStore::open_or_create(path);
    assert!(
        result.is_err(),
        "schema corrotto deve fallire esplicitamente"
    );
    let message = result.err().unwrap().to_string();
    assert!(
        message.contains("Schema") || message.contains("colonna"),
        "errore esplicito atteso, ottenuto: {message}"
    );
    let bytes_after = std::fs::read(path).expect("read after");
    assert_eq!(
        bytes_before, bytes_after,
        "un errore di validazione schema non deve mutare header/file"
    );
    let conn = Connection::open(path).expect("raw reopen");
    let app_id: u32 = conn
        .query_row("PRAGMA application_id;", [], |r| r.get(0))
        .unwrap();
    let user_version: u32 = conn
        .query_row("PRAGMA user_version;", [], |r| r.get(0))
        .unwrap();
    assert_eq!(app_id, 0);
    assert_eq!(user_version, 1);

    // Schema V3 con metadata di colonne diverse: rifiuto esplicito.
    let bad_file = NamedTempFile::new().expect("bad file");
    {
        let conn = Connection::open(bad_file.path()).expect("raw open");
        conn.execute_batch(&format!(
            "PRAGMA application_id = {APPLICATION_ID};
             PRAGMA user_version = {SCHEMA_VERSION};
             CREATE TABLE metadata (key TEXT PRIMARY KEY, sbagliato TEXT);
             CREATE TABLE pages (id TEXT PRIMARY KEY, page_index INTEGER NOT NULL, width REAL NOT NULL, height REAL NOT NULL, background_type TEXT NOT NULL, background_spacing REAL NOT NULL, background_extra TEXT NOT NULL DEFAULT '');
             CREATE TABLE items (id INTEGER PRIMARY KEY, page_id TEXT NOT NULL, z_index INTEGER NOT NULL, item_type TEXT NOT NULL, bounding_box TEXT NOT NULL, data_json TEXT NOT NULL);
             CREATE TABLE assets (hash TEXT PRIMARY KEY, mime_type TEXT NOT NULL, data BLOB NOT NULL, created_at INTEGER NOT NULL);"
        ))
        .expect("create bad v3");
    }
    let result = DocumentStore::open_or_create(bad_file.path());
    assert!(result.is_err(), "metadata con colonne errate deve fallire");
}

#[test]
fn s08_v3_missing_assets_and_background_extra_are_repaired() {
    let temp_file = NamedTempFile::new().expect("temp file");
    let path = temp_file.path();
    {
        let conn = Connection::open(path).expect("raw open");
        conn.execute_batch(&format!(
            "PRAGMA application_id = {APPLICATION_ID};
             PRAGMA user_version = {SCHEMA_VERSION};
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
             );"
        ))
        .expect("create incomplete v3");
    }

    let store = DocumentStore::open_or_create(path).expect("schema V3 incompleto riparato");
    let has_assets: bool = store
        .connection()
        .query_row(
            "SELECT count(*) FROM sqlite_master WHERE type='table' AND name='assets';",
            [],
            |r| r.get::<_, i64>(0),
        )
        .map(|count| count == 1)
        .unwrap();
    assert!(has_assets);
    let mut stmt = store
        .connection()
        .prepare("PRAGMA table_info(pages);")
        .unwrap();
    let columns: Vec<String> = stmt
        .query_map([], |r| r.get::<_, String>(1))
        .unwrap()
        .collect::<Result<Vec<_>, _>>()
        .unwrap();
    assert!(columns.contains(&"background_extra".to_string()));
    assert!(store.verify_integrity().unwrap());
}

#[test]
fn s09_metadata_errors_propagate_and_ids_are_deterministic() {
    let store = DocumentStore::open_in_memory().expect("memory store");
    store
        .connection()
        .execute_batch(
            "INSERT INTO metadata (key, value) VALUES ('doc_id', 'non-un-uuid-valido');
             INSERT INTO metadata (key, value) VALUES ('title', 'Titolo');
             INSERT INTO metadata (key, value) VALUES ('version', '1');",
        )
        .unwrap();
    let first = store.load_document().expect("primo load");
    let second = store.load_document().expect("secondo load");
    assert_eq!(
        first.id, second.id,
        "doc_id non valido deve avere fallback deterministico stabile"
    );

    // Errore SQL sui metadata non deve essere inghiottito come default.
    let broken = DocumentStore::open_in_memory().expect("memory store");
    broken
        .connection()
        .execute_batch("DROP TABLE metadata;")
        .expect("drop metadata");
    assert!(broken.load_document().is_err());

    // Version non numerica: errore esplicito.
    let bad_version = DocumentStore::open_in_memory().expect("memory store");
    bad_version
        .connection()
        .execute(
            "INSERT INTO metadata (key, value) VALUES ('version', 'non-numerica')",
            [],
        )
        .unwrap();
    assert!(bad_version.load_document().is_err());
}

#[test]
fn s09_uuid_page_normalization_keeps_items() {
    let store = DocumentStore::open_in_memory().expect("memory store");
    let page_id = Uuid::new_v4();
    let page_id_lower = page_id.to_string();
    let page_id_upper = page_id_lower.to_uppercase();
    store
        .connection()
        .execute_batch("PRAGMA foreign_keys = OFF;")
        .unwrap();
    store
        .connection()
        .execute(
            "INSERT INTO pages (id, page_index, width, height, background_type, background_spacing, background_extra)
             VALUES (?1, 0, 595.28, 841.89, 'blank', 0.0, '')",
            [&page_id_upper],
        )
        .unwrap();
    let stroke = make_stroke(7, 20.0, 30.0);
    let stroke_json = serde_json::to_string(&stroke).unwrap();
    store
        .connection()
        .execute(
            "INSERT INTO items (id, page_id, z_index, item_type, bounding_box, data_json)
             VALUES (7, ?1, 0, 'stroke', '{}', ?2)",
            params![&page_id_lower, stroke_json],
        )
        .unwrap();

    let loaded = store.load_document().expect("load");
    assert_eq!(loaded.pages.len(), 1);
    assert_eq!(loaded.pages[0].id, page_id);
    assert_eq!(
        loaded.pages[0].items.len(),
        1,
        "item con page_id di casing diverso deve essere associato alla pagina"
    );
}

#[test]
fn s10_s11_assets_gc_validation_and_explicit_prune() {
    let mut store = DocumentStore::open_in_memory().expect("memory store");
    store
        .save_asset("keep_hash", "image/png", &[1, 2, 3])
        .unwrap();
    store
        .save_asset("orphan_hash", "image/png", &[4, 5, 6])
        .unwrap();

    let mut doc = Document::new_empty("Asset GC");
    let page_id = doc.pages[0].id;
    doc.pages[0]
        .items
        .push(make_image(1, 1, page_id, "keep_hash"));
    store.save_document(&doc).expect("save con immagine");
    assert!(store.load_asset("keep_hash").unwrap().is_some());
    assert!(store.load_asset("orphan_hash").unwrap().is_some());

    // Salvataggio identico: l'asset ancora referenziato resta intatto.
    store.save_document(&doc).expect("secondo save");
    assert!(store.load_asset("keep_hash").unwrap().is_some());

    // Rimozione dell'immagine: l'asset precedentemente referenziato viene rimosso.
    doc.pages[0].items.clear();
    store.save_document(&doc).expect("save senza immagine");
    assert!(
        store.load_asset("keep_hash").unwrap().is_none(),
        "asset orfano dopo rimozione item deve essere rimosso"
    );
    assert!(
        store.load_asset("orphan_hash").unwrap().is_some(),
        "asset pre-salvato mai referenziato non deve essere cancellato dal save documento"
    );
    let pruned = store.prune_unused_assets().expect("prune");
    assert_eq!(pruned, 1);
    assert!(store.load_asset("orphan_hash").unwrap().is_none());

    // Riferimento dangling rifiutato.
    let mut dangling = Document::new_empty("Dangling");
    let dangling_page = dangling.pages[0].id;
    dangling.pages[0]
        .items
        .push(make_image(1, 1, dangling_page, "missing_hash"));
    let err = store.save_document(&dangling).expect_err("asset mancante");
    assert!(
        err.to_string().contains("Asset") || err.to_string().contains("missing_hash"),
        "errore asset mancante esplicito atteso: {err}"
    );
    let loaded = store.load_document().expect("load dopo errore");
    assert_eq!(loaded.title, "Asset GC");
    assert!(loaded.pages[0].items.is_empty());
}

#[test]
fn s15_incremental_save_writes_only_changed_rows() {
    let mut store = DocumentStore::open_in_memory().expect("memory store");
    let mut doc = Document::new_empty("Incremental");
    let page2_id = doc.add_page(PageBackground::Blank);
    doc.pages[0].items.push(Item {
        id: 1,
        z_index: 1,
        kind: ItemKind::Stroke(make_stroke(1, 1.0, 1.0)),
    });
    doc.pages[1].items.push(Item {
        id: 2,
        z_index: 1,
        kind: ItemKind::Stroke(make_stroke(2, 2.0, 2.0)),
    });
    let _ = page2_id;
    store.save_document(&doc).expect("initial save");

    let before = store.connection().total_changes();
    store.save_document(&doc).expect("unchanged save");
    assert_eq!(
        store.connection().total_changes(),
        before,
        "salvataggio invariato non deve riscrivere righe"
    );

    doc.pages[1].items[0].z_index = 9;
    store.save_document(&doc).expect("one item changed");
    let delta = store.connection().total_changes() - before;
    assert_eq!(
        delta, 1,
        "solo l'item modificato deve essere riscritto, delta={delta}"
    );

    let loaded = store.load_document().expect("load");
    assert_eq!(loaded.pages.len(), 2);
    assert_eq!(loaded.pages[1].items[0].z_index, 9);
}

#[test]
fn s16_s18_composite_index_orphans_and_z_index_tie_breaker() {
    let temp_file = NamedTempFile::new().expect("temp file");
    let path = temp_file.path();
    let mut doc = Document::new_empty("Tie breaker");
    let page_id = doc.pages[0].id;
    for (id, z) in [(5u64, 7u64), (2, 7), (9, 7)] {
        doc.pages[0].items.push(Item {
            id,
            z_index: z,
            kind: ItemKind::Stroke(make_stroke(id, id as f64, 10.0)),
        });
    }
    doc.pages[0].items[0].id = 5;

    {
        let mut store = DocumentStore::open_or_create(path).expect("create store");
        store.save_document(&doc).expect("save");
        // Aggiunge raw un item orfano con JSON corrotto: non deve essere caricato.
        store
            .connection()
            .execute_batch("PRAGMA foreign_keys = OFF;")
            .unwrap();
        store
            .connection()
            .execute(
                "INSERT INTO items (id, page_id, z_index, item_type, bounding_box, data_json)
                 VALUES (999, '00000000-0000-0000-0000-000000000000', 1, 'stroke', '{}', 'ORFANO')",
                [],
            )
            .unwrap();

        let mut stmt = store
            .connection()
            .prepare(
                "EXPLAIN QUERY PLAN
                 SELECT page_id, id, z_index, item_type, data_json
                 FROM items WHERE page_id = ?1 ORDER BY z_index ASC",
            )
            .unwrap();
        let plan: Vec<String> = stmt
            .query_map(["some-page"], |r| r.get::<_, String>(3))
            .unwrap()
            .collect::<Result<Vec<_>, _>>()
            .unwrap();
        let plan_text = plan.join(" | ").to_lowercase();
        assert!(
            plan_text.contains("idx_items_page_z"),
            "la query deve usare l'indice composito: {plan_text}"
        );
        assert!(
            !plan_text.contains("temp b-tree"),
            "nessun sort temporaneo atteso: {plan_text}"
        );

        let loaded = store.load_document().expect("load");
        assert!(!loaded.pages[0].items.iter().any(|item| item.id == 999));
        let ids: Vec<u64> = loaded.pages[0].items.iter().map(|item| item.id).collect();
        assert_eq!(ids, vec![2, 5, 9], "tie-breaker determinante per id");
        assert_eq!(page_id, loaded.pages[0].id);
    }

    // Cicli successivi di save/load mantengono lo stesso ordine.
    for _ in 0..3 {
        let mut store = DocumentStore::open_or_create(path).expect("reopen");
        let loaded = store.load_document().expect("reload");
        let ids: Vec<u64> = loaded.pages[0].items.iter().map(|item| item.id).collect();
        assert_eq!(ids, vec![2, 5, 9]);
        store.save_document(&loaded).expect("resave");
    }
}

#[test]
fn s19_s20_s21_asset_conflict_pdf_validation_duplicates_and_unsigned_order() {
    let store = DocumentStore::open_in_memory().expect("memory store");
    store
        .save_asset("conflict_hash", "image/png", &[1, 2, 3])
        .expect("first asset");
    store
        .save_asset("conflict_hash", "image/png", &[1, 2, 3])
        .expect("identical duplicate ok");
    assert!(store
        .save_asset("conflict_hash", "image/png", &[9, 9, 9])
        .is_err());
    assert!(store
        .save_asset("conflict_hash", "image/jpeg", &[1, 2, 3])
        .is_err());
    assert!(store.save_asset("", "image/png", &[1]).is_err());

    let mut store = DocumentStore::open_in_memory().expect("memory store");
    let mut pdf_doc = Document::new_empty("PDF validation");
    pdf_doc.pages[0] = Page::new_pdf_page(0, "relative/docs/lecture.pdf", 0, 800.0, 600.0);
    store.save_document(&pdf_doc).expect("pdf relative save");
    let loaded = store.load_document().expect("pdf load");
    let expected = std::env::current_dir()
        .unwrap()
        .join("relative/docs/lecture.pdf")
        .to_string_lossy()
        .into_owned();
    match &loaded.pages[0].background {
        PageBackground::PdfPage { source_path, .. } => assert_eq!(source_path, &expected),
        other => panic!("atteso PdfPage, ottenuto {other:?}"),
    }

    let mut bad_pdf = Document::new_empty("Bad PDF");
    bad_pdf.pages[0] = Page::new_pdf_page(0, "bad\0path.pdf", 0, 800.0, 600.0);
    assert!(store.save_document(&bad_pdf).is_err());

    let mut dup_doc = Document::new_empty("Duplicate IDs");
    dup_doc.pages.push(Page::new_a4(1, PageBackground::Blank));
    dup_doc.pages[0].items.push(Item {
        id: 42,
        z_index: 0,
        kind: ItemKind::Stroke(make_stroke(42, 1.0, 1.0)),
    });
    dup_doc.pages[1].items.push(Item {
        id: 42,
        z_index: 0,
        kind: ItemKind::Stroke(make_stroke(42, 2.0, 2.0)),
    });
    let err = store
        .save_document(&dup_doc)
        .expect_err("ItemId duplicato tra pagine deve fallire esplicitamente");
    assert!(
        err.to_string().contains("duplicato") || err.to_string().contains("42"),
        "errore duplicato esplicito atteso: {err}"
    );
    let still = store.load_document().expect("documento precedente intatto");
    assert_eq!(still.title, "PDF validation");

    let mut high_z = Document::new_empty("Unsigned z");
    high_z.pages[0].items.push(Item {
        id: 1,
        z_index: u64::MAX,
        kind: ItemKind::Stroke(make_stroke(1, 1.0, 1.0)),
    });
    high_z.pages[0].items.push(Item {
        id: 2,
        z_index: 10,
        kind: ItemKind::Stroke(make_stroke(2, 2.0, 2.0)),
    });
    store.save_document(&high_z).expect("save high z");
    let loaded = store.load_document().expect("load high z");
    let zs: Vec<u64> = loaded.pages[0]
        .items
        .iter()
        .map(|item| item.z_index)
        .collect();
    assert_eq!(zs, vec![10, u64::MAX]);

    // TextItem page_id mismatch: validazione load/errori.
    let mut text_doc = Document::new_empty("Text");
    let text_page = text_doc.pages[0].id;
    let mut text = TextItem::new(
        Uuid::new_v4(),
        "ciao",
        Rect::new(0.0, 0.0, 50.0, 20.0),
        TextLayer::Normal,
    );
    let _ = text_page;
    text.page_id = Uuid::new_v4();
    text_doc.pages[0].items.push(Item {
        id: 3,
        z_index: 1,
        kind: ItemKind::Text(text),
    });
    assert!(store.save_document(&text_doc).is_err());
}

#[test]
fn s11_s12_worker_asset_order_coalescing_drop_and_panic_safety() {
    let temp_file = NamedTempFile::new().expect("temp file");
    let path = temp_file.path().to_path_buf();
    let (status_tx, status_rx) = mpsc::channel();
    let worker = StorageWorker::spawn(path.clone(), move |status| {
        let _ = status_tx.send(status);
    })
    .expect("spawn worker");

    // Revisione con asset mancante: errore, nessun documento dangling salvato.
    let mut dangling = Document::new_empty("Dangling worker");
    let page_id = dangling.pages[0].id;
    dangling.pages[0]
        .items
        .push(make_image(1, 1, page_id, "worker_asset_hash"));
    worker.save_revision(dangling, 1);
    let status = wait_for_status(&status_rx, |status| matches!(status, SaveStatus::Error(_)));
    assert!(
        status.is_some(),
        "atteso SaveStatus::Error per asset mancante"
    );

    // Asset prima della revisione: salvataggio coerente.
    let (asset_tx, asset_rx) = mpsc::channel();
    worker.save_asset(
        "worker_asset_hash",
        "image/png",
        vec![1, 2, 3, 4],
        Some(asset_tx),
    );
    asset_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("asset response")
        .expect("asset save ok");

    let mut valid = Document::new_empty("Worker valido");
    let valid_page = valid.pages[0].id;
    valid.pages[0]
        .items
        .push(make_image(1, 1, valid_page, "worker_asset_hash"));
    worker.save_revision(valid, 2);
    let saved = wait_for_status(
        &status_rx,
        |status| matches!(status, SaveStatus::Saved(rev) if *rev == 2),
    );
    assert!(saved.is_some(), "atteso Saved(2)");
    let loaded_asset = worker
        .load_asset("worker_asset_hash")
        .recv_timeout(Duration::from_secs(5))
        .expect("load asset response")
        .expect("load asset ok");
    assert_eq!(loaded_asset, Some(vec![1, 2, 3, 4]));

    // Revisioni fuori ordine: la più vecchia non deve sovrascrivere la più nuova.
    let newer = Document::new_empty("Rev newest");
    let older = Document::new_empty("Rev stale");
    worker.save_revision(newer, 10);
    worker.save_revision(older, 4);
    let saved = wait_for_status(
        &status_rx,
        |status| matches!(status, SaveStatus::Saved(rev) if *rev == 10),
    );
    assert!(saved.is_some());

    // Drop deve persistere l'ultima revisione accodata senza drenare duplicati.
    for rev in 11..=40u64 {
        worker.save_revision(Document::new_empty(format!("Rev {rev}")), rev);
    }
    drop(worker);

    let store = DocumentStore::open_or_create(&path).expect("reopen after drop");
    let loaded = store.load_document().expect("load final");
    assert_eq!(loaded.title, "Rev 40");
    assert!(loaded.pages[0].items.is_empty());
    assert!(store.load_asset("worker_asset_hash").unwrap().is_none());

    // Callback in panic non deve uccidere il worker.
    let panic_file = NamedTempFile::new().expect("panic file");
    let panic_worker = StorageWorker::spawn(panic_file.path().to_path_buf(), |_| {
        panic!("callback panic")
    })
    .expect("spawn panic worker");
    panic_worker.save_asset("panic_asset", "image/png", vec![7, 8], None);
    let rx = panic_worker.load_asset("panic_asset");
    let loaded = rx
        .recv_timeout(Duration::from_secs(5))
        .expect("worker vivo dopo panic callback")
        .expect("load ok");
    assert_eq!(loaded, Some(vec![7, 8]));
    drop(panic_worker);
}

#[test]
fn s13_backup_replaces_corrupt_target_and_removes_stale_sidecars() {
    let dir = tempdir().expect("tempdir");
    let src_path = dir.path().join("src.uninote");
    let dst_path = dir.path().join("dst.uninote");

    {
        let mut store = DocumentStore::open_or_create(&src_path).expect("src store");
        let doc = Document::new_empty("Backup sorgente");
        store.save_document(&doc).expect("save src");
        std::fs::write(&dst_path, b"target preesistente non sqlite").expect("write dst");
        for sidecar in [
            Path::new(&format!("{}-wal", dst_path.display())).to_path_buf(),
            Path::new(&format!("{}-shm", dst_path.display())).to_path_buf(),
        ] {
            std::fs::write(&sidecar, b"stale").expect("write sidecar");
        }
        export_portable_copy(store.connection(), &dst_path).expect("backup");
    }

    for suffix in ["-wal", "-shm", "-journal"] {
        let sidecar = format!("{}{}", dst_path.display(), suffix);
        assert!(
            !Path::new(&sidecar).exists(),
            "sidecar residuo del target: {sidecar}"
        );
    }
    let backup = DocumentStore::open_or_create(&dst_path).expect("open backup");
    assert!(backup.verify_integrity().expect("integrity"));
    let loaded = backup.load_document().expect("load backup");
    assert_eq!(loaded.title, "Backup sorgente");
}
