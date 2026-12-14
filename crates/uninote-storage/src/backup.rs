use rusqlite::{backup::StepResult, ffi, Connection, Error, Result};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

static TEMP_COUNTER: AtomicU64 = AtomicU64::new(0);

const BUSY_RETRY_DELAY: Duration = Duration::from_millis(10);
const MAX_BUSY_RETRIES: u32 = 500;

fn backup_error(code: i32, message: impl Into<String>) -> Error {
    Error::SqliteFailure(ffi::Error::new(code), Some(message.into()))
}

fn normalize_path(path: &Path) -> PathBuf {
    if let Ok(canonical) = std::fs::canonicalize(path) {
        return canonical;
    }
    if let (Some(parent), Some(name)) = (path.parent(), path.file_name()) {
        let parent = if parent.as_os_str().is_empty() {
            Path::new(".")
        } else {
            parent
        };
        if let Ok(canonical_parent) = std::fs::canonicalize(parent) {
            return canonical_parent.join(name);
        }
    }
    path.to_path_buf()
}

fn source_database_path(conn: &Connection) -> Result<Option<PathBuf>> {
    let mut stmt = conn.prepare("PRAGMA database_list;")?;
    let mut rows = stmt.query([])?;
    while let Some(row) = rows.next()? {
        let name: String = row.get(1)?;
        if name == "main" {
            let file: Option<String> = row.get(2)?;
            return Ok(file.filter(|f| !f.is_empty()).map(PathBuf::from));
        }
    }
    Ok(None)
}

fn sidecar_paths(path: &Path) -> [PathBuf; 3] {
    let mut wal = path.as_os_str().to_os_string();
    wal.push("-wal");
    let mut shm = path.as_os_str().to_os_string();
    shm.push("-shm");
    let mut journal = path.as_os_str().to_os_string();
    journal.push("-journal");
    [
        PathBuf::from(wal),
        PathBuf::from(shm),
        PathBuf::from(journal),
    ]
}

fn remove_with_sidecars(path: &Path) {
    let _ = std::fs::remove_file(path);
    for sidecar in sidecar_paths(path) {
        let _ = std::fs::remove_file(sidecar);
    }
}

/// Esporta una copia portabile autoconsistente del database SQLite usando l'Online Backup API.
/// La copia viene scritta su un file temporaneo nella stessa directory, verificata con
/// `PRAGMA integrity_check` e sostituita atomicamente sul target tramite rename.
pub fn export_portable_copy(src_conn: &Connection, dst_path: &Path) -> Result<()> {
    if let Some(src_path) = source_database_path(src_conn)? {
        if normalize_path(&src_path) == normalize_path(dst_path) {
            return Err(backup_error(
                ffi::SQLITE_MISMATCH,
                "Il file di destinazione coincide con il database sorgente",
            ));
        }
    }

    let parent = dst_path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    if !parent.is_dir() {
        return Err(backup_error(
            ffi::SQLITE_CANTOPEN,
            format!(
                "Directory di destinazione inesistente: {}",
                parent.display()
            ),
        ));
    }
    let file_name = dst_path
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or_else(|| {
            backup_error(
                ffi::SQLITE_CANTOPEN,
                "Percorso di destinazione del backup non valido",
            )
        })?;

    let unique = TEMP_COUNTER.fetch_add(1, Ordering::Relaxed);
    let tmp_path = parent.join(format!(".{file_name}.tmp-{}-{unique}", std::process::id()));

    let result = (|| -> Result<()> {
        {
            let mut dst_conn = Connection::open(&tmp_path)?;
            dst_conn.busy_timeout(Duration::from_millis(5000))?;
            {
                let backup = rusqlite::backup::Backup::new(src_conn, &mut dst_conn)?;
                let mut busy_retries = 0u32;
                loop {
                    match backup.step(1000)? {
                        StepResult::Done => break,
                        // Nessun throttling artificiale sui batch: si prosegue subito.
                        StepResult::More => continue,
                        StepResult::Busy | StepResult::Locked => {
                            busy_retries += 1;
                            if busy_retries > MAX_BUSY_RETRIES {
                                return Err(backup_error(
                                    ffi::SQLITE_BUSY,
                                    "Backup interrotto: database sorgente o destinazione occupato",
                                ));
                            }
                            std::thread::sleep(BUSY_RETRY_DELAY);
                        }
                        _ => {
                            return Err(backup_error(
                                ffi::SQLITE_IOERR,
                                "Stato inatteso durante il backup SQLite",
                            ));
                        }
                    }
                }
            }

            let integrity: String =
                dst_conn.query_row("PRAGMA integrity_check;", [], |row| row.get(0))?;
            if integrity != "ok" {
                return Err(backup_error(
                    ffi::SQLITE_CORRUPT,
                    format!("Copia di backup non integra: {integrity}"),
                ));
            }
        }

        // Flush esplicito del file temporaneo prima della sostituzione atomica.
        {
            let tmp_file = std::fs::File::open(&tmp_path).map_err(|e| {
                backup_error(
                    ffi::SQLITE_IOERR,
                    format!("Apertura file temporaneo backup fallita: {e}"),
                )
            })?;
            tmp_file.sync_all().map_err(|e| {
                backup_error(
                    ffi::SQLITE_IOERR,
                    format!("Sync file temporaneo backup fallito: {e}"),
                )
            })?;
        }

        std::fs::rename(&tmp_path, dst_path).map_err(|e| {
            backup_error(
                ffi::SQLITE_IOERR,
                format!("Sostituzione atomica del backup fallita: {e}"),
            )
        })?;

        // Rimuove eventuali sidecar residui del vecchio database sostituito.
        for sidecar in sidecar_paths(dst_path) {
            let _ = std::fs::remove_file(sidecar);
        }
        Ok(())
    })();

    if result.is_err() {
        remove_with_sidecars(&tmp_path);
    }
    result
}
