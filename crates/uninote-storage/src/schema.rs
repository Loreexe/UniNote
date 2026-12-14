use rusqlite::{ffi, Connection, Error, Result, TransactionBehavior};

pub const APPLICATION_ID: u32 = 0x554E_494E; // "UNIN"
pub const SCHEMA_VERSION: u32 = 3;

fn schema_error(code: i32, message: impl Into<String>) -> Error {
    Error::SqliteFailure(ffi::Error::new(code), Some(message.into()))
}

/// Inizializza o aggiorna lo schema del database SQLite con migrazione V1/V2 -> V3.
///
/// La verifica di `application_id` e `user_version` avviene in sola lettura prima di
/// qualsiasi scrittura sull'header o sul file, così da non mutare database estranei o
/// creati da versioni future di UniNote.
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

    let current_mode: String = conn
        .query_row("PRAGMA journal_mode;", [], |r| r.get(0))
        .unwrap_or_default();
    if !current_mode.eq_ignore_ascii_case("wal") {
        let _ = conn.execute_batch("PRAGMA journal_mode = WAL;");
    }

    // Fast-path in sola lettura quando il database è già UniNote e alla versione corrente.
    if current_version == SCHEMA_VERSION && current_app_id == APPLICATION_ID {
        return Ok(());
    }

    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;

    // Scrive l'identità del database solo se mancante (DB nuovo o legacy), dentro la
    // transazione di inizializzazione/migrazione.
    if current_app_id != APPLICATION_ID {
        tx.execute_batch(&format!("PRAGMA application_id = {APPLICATION_ID};"))?;
    }

    if current_version < SCHEMA_VERSION {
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

        // Verifica dinamica e migrazione trasparente per database V1 preesistenti
        let has_background_extra: bool = {
            let mut stmt = tx.prepare("PRAGMA table_info(pages)")?;
            let mut rows = stmt.query([])?;
            let mut found = false;
            while let Some(row) = rows.next()? {
                let col_name: String = row.get(1)?;
                if col_name == "background_extra" {
                    found = true;
                    break;
                }
            }
            found
        };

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
            "CREATE TABLE IF NOT EXISTS assets (
                hash TEXT PRIMARY KEY,
                mime_type TEXT NOT NULL,
                data BLOB NOT NULL,
                created_at INTEGER NOT NULL
            )",
            [],
        )?;

        tx.execute(&format!("PRAGMA user_version = {SCHEMA_VERSION};"), [])?;
    }

    tx.commit()?;
    Ok(())
}
