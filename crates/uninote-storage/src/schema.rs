use rusqlite::{ffi, Connection, Error, ErrorCode, Result, TransactionBehavior};
use std::time::{Duration, Instant};

pub const APPLICATION_ID: u32 = 0x554E_494E; // "UNIN"
pub const SCHEMA_VERSION: u32 = 3;

const METADATA_COLUMNS: &[&str] = &["key", "value"];
const PAGES_BASE_COLUMNS: &[&str] = &[
    "id",
    "page_index",
    "width",
    "height",
    "background_type",
    "background_spacing",
];
const PAGES_COLUMNS: &[&str] = &[
    "id",
    "page_index",
    "width",
    "height",
    "background_type",
    "background_spacing",
    "background_extra",
];
const ITEMS_COLUMNS: &[&str] = &[
    "id",
    "page_id",
    "z_index",
    "item_type",
    "bounding_box",
    "data_json",
];
const ASSETS_COLUMNS: &[&str] = &["hash", "mime_type", "data", "created_at"];

fn schema_error(code: i32, message: impl Into<String>) -> Error {
    Error::SqliteFailure(ffi::Error::new(code), Some(message.into()))
}

fn table_exists(conn: &Connection, table: &str) -> Result<bool> {
    conn.prepare_cached("SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = ?1 LIMIT 1")?
        .exists([table])
}

fn index_exists(conn: &Connection, index: &str) -> Result<bool> {
    conn.prepare_cached("SELECT 1 FROM sqlite_master WHERE type = 'index' AND name = ?1 LIMIT 1")?
        .exists([index])
}

fn table_columns(conn: &Connection, table: &str) -> Result<Vec<String>> {
    // `table` proviene esclusivamente dalle costanti interne di questo modulo.
    let sql = format!("PRAGMA table_info({table})");
    let mut stmt = conn.prepare(&sql)?;
    let rows = stmt.query_map([], |row| row.get::<_, String>(1))?;
    rows.collect()
}

fn ensure_columns(conn: &Connection, table: &str, expected: &[&str]) -> Result<()> {
    let columns = table_columns(conn, table)?;
    for required in expected {
        if !columns.iter().any(|column| column == required) {
            return Err(schema_error(
                ffi::SQLITE_CORRUPT,
                format!(
                    "Schema UniNote corrotto: colonna '{required}' mancante nella tabella '{table}'"
                ),
            ));
        }
    }
    Ok(())
}

fn is_busy_error(error: &Error) -> bool {
    matches!(
        error,
        Error::SqliteFailure(code, _)
            if matches!(code.code, ErrorCode::DatabaseBusy | ErrorCode::DatabaseLocked)
    )
}

fn ensure_wal(conn: &Connection) -> Result<()> {
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let current_mode: String = match conn.query_row("PRAGMA journal_mode;", [], |r| r.get(0)) {
            Ok(mode) => mode,
            Err(error) if is_busy_error(&error) && Instant::now() < deadline => {
                std::thread::sleep(Duration::from_millis(10));
                continue;
            }
            Err(error) => return Err(error),
        };
        if current_mode.eq_ignore_ascii_case("wal") || current_mode.eq_ignore_ascii_case("memory") {
            return Ok(());
        }
        match conn.query_row("PRAGMA journal_mode = WAL;", [], |r| r.get::<_, String>(0)) {
            Ok(resulting_mode) => {
                if resulting_mode.eq_ignore_ascii_case("wal")
                    || resulting_mode.eq_ignore_ascii_case("memory")
                {
                    return Ok(());
                }
                if Instant::now() < deadline {
                    std::thread::sleep(Duration::from_millis(10));
                    continue;
                }
                return Err(schema_error(
                    ffi::SQLITE_IOERR,
                    format!(
                        "Impossibile attivare la modalità WAL: modalità risultante '{resulting_mode}'"
                    ),
                ));
            }
            Err(error) if is_busy_error(&error) && Instant::now() < deadline => {
                std::thread::sleep(Duration::from_millis(10));
            }
            Err(error) => return Err(error),
        }
    }
}

/// Inizializza o aggiorna lo schema del database SQLite con migrazione V1/V2 -> V3.
///
/// La verifica di `application_id`, `user_version` e della struttura dello schema avviene in
/// sola lettura prima di qualsiasi scrittura sull'header o sul file, così da non mutare
/// database estranei, versioni future o schemi corrotti. `application_id` e `user_version`
/// vengono scritti solo dentro la transazione di inizializzazione/migrazione.
pub fn initialize_schema(conn: &mut Connection) -> Result<()> {
    conn.busy_timeout(std::time::Duration::from_millis(5000))?;
    conn.execute_batch(
        "PRAGMA synchronous = NORMAL;
         PRAGMA foreign_keys = ON;
         PRAGMA busy_timeout = 5000;",
    )?;

    // Lettura preliminare in sola lettura: nessuna scrittura prima delle validazioni.
    let current_app_id: u32 = conn.query_row("PRAGMA application_id;", [], |r| r.get(0))?;
    if current_app_id != 0 && current_app_id != APPLICATION_ID {
        return Err(schema_error(
            ffi::SQLITE_NOTADB,
            format!(
                "Il file non è un database UniNote: application_id {current_app_id:#010X} diverso da {APPLICATION_ID:#010X}"
            ),
        ));
    }

    let current_version: u32 = conn.query_row("PRAGMA user_version;", [], |r| r.get(0))?;
    if current_version > SCHEMA_VERSION {
        return Err(schema_error(
            ffi::SQLITE_NOTADB,
            format!(
                "Database creato da una versione più recente di UniNote: schema {current_version}, versione massima supportata {SCHEMA_VERSION}"
            ),
        ));
    }

    // Validazione in sola lettura dello schema effettivo (non ci si fida del solo header).
    let mut needs_repair = current_version < SCHEMA_VERSION || current_app_id != APPLICATION_ID;

    if current_version == SCHEMA_VERSION {
        for required_table in ["metadata", "pages", "items"] {
            if !table_exists(conn, required_table)? {
                return Err(schema_error(
                    ffi::SQLITE_CORRUPT,
                    format!(
                        "Schema UniNote corrotto: tabella obbligatoria '{required_table}' mancante"
                    ),
                ));
            }
        }
        ensure_columns(conn, "metadata", METADATA_COLUMNS)?;
        ensure_columns(conn, "pages", PAGES_BASE_COLUMNS)?;
        ensure_columns(conn, "items", ITEMS_COLUMNS)?;

        let pages_columns = table_columns(conn, "pages")?;
        if !pages_columns
            .iter()
            .any(|column| column == "background_extra")
        {
            needs_repair = true;
        }
        if table_exists(conn, "assets")? {
            ensure_columns(conn, "assets", ASSETS_COLUMNS)?;
        } else {
            needs_repair = true;
        }
        if !index_exists(conn, "idx_items_page")? || !index_exists(conn, "idx_items_page_z")? {
            needs_repair = true;
        }
    } else {
        // Database legacy (V0/V1/V2): valida le tabelle eventualmente già presenti prima di
        // toccare l'header; le tabelle mancanti saranno create nella transazione.
        if table_exists(conn, "metadata")? {
            ensure_columns(conn, "metadata", METADATA_COLUMNS)?;
        }
        if table_exists(conn, "pages")? {
            ensure_columns(conn, "pages", PAGES_BASE_COLUMNS)?;
        }
        if table_exists(conn, "items")? {
            ensure_columns(conn, "items", ITEMS_COLUMNS)?;
        }
        if table_exists(conn, "assets")? {
            ensure_columns(conn, "assets", ASSETS_COLUMNS)?;
        }
        needs_repair = true;
    }

    // WAL va impostato fuori dalla transazione (SQLite non consente il cambio dentro una tx).
    // Gli errori o un journal_mode diverso da WAL non vengono più ignorati.
    ensure_wal(conn)?;

    if !needs_repair {
        return Ok(());
    }

    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;

    // Scrive l'identità del database solo se mancante (DB nuovo o legacy), dentro la
    // transazione di inizializzazione/migrazione.
    if current_app_id != APPLICATION_ID {
        tx.execute_batch(&format!("PRAGMA application_id = {APPLICATION_ID};"))?;
    }

    tx.execute(
        "CREATE TABLE IF NOT EXISTS metadata (
            key TEXT PRIMARY KEY,
            value TEXT NOT NULL
        )",
        [],
    )?;

    tx.execute(
        "CREATE TABLE IF NOT EXISTS pages (
            id TEXT PRIMARY KEY,
            page_index INTEGER NOT NULL,
            width REAL NOT NULL,
            height REAL NOT NULL,
            background_type TEXT NOT NULL,
            background_spacing REAL NOT NULL,
            background_extra TEXT NOT NULL DEFAULT ''
        )",
        [],
    )?;

    let has_background_extra = table_columns(&tx, "pages")?
        .iter()
        .any(|column| column == "background_extra");
    if !has_background_extra {
        tx.execute(
            "ALTER TABLE pages ADD COLUMN background_extra TEXT NOT NULL DEFAULT ''",
            [],
        )?;
    }

    tx.execute(
        "CREATE TABLE IF NOT EXISTS items (
            id INTEGER PRIMARY KEY,
            page_id TEXT NOT NULL REFERENCES pages(id) ON DELETE CASCADE,
            z_index INTEGER NOT NULL,
            item_type TEXT NOT NULL,
            bounding_box TEXT NOT NULL,
            data_json TEXT NOT NULL
        )",
        [],
    )?;

    tx.execute(
        "CREATE INDEX IF NOT EXISTS idx_items_page ON items(page_id)",
        [],
    )?;
    tx.execute(
        "CREATE INDEX IF NOT EXISTS idx_items_page_z ON items(page_id, z_index)",
        [],
    )?;

    tx.execute(
        "CREATE TABLE IF NOT EXISTS assets (
            hash TEXT PRIMARY KEY,
            mime_type TEXT NOT NULL,
            data BLOB NOT NULL,
            created_at INTEGER NOT NULL
        )",
        [],
    )?;

    // Verifica finale dello schema dopo la creazione/riparazione.
    ensure_columns(&tx, "metadata", METADATA_COLUMNS)?;
    ensure_columns(&tx, "pages", PAGES_COLUMNS)?;
    ensure_columns(&tx, "items", ITEMS_COLUMNS)?;
    ensure_columns(&tx, "assets", ASSETS_COLUMNS)?;

    if current_version != SCHEMA_VERSION {
        tx.execute(&format!("PRAGMA user_version = {SCHEMA_VERSION};"), [])?;
    }

    tx.commit()?;
    Ok(())
}
