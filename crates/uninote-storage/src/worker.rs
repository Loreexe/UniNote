use crate::backup;
use crate::database::DocumentStore;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::path::PathBuf;
use std::sync::mpsc::{channel, Receiver, SendError, Sender};
use std::sync::Arc;
use std::thread::{self, JoinHandle};
use uninote_core::Document;

/// Stato del salvataggio del documento.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SaveStatus {
    /// Tutte le modifiche fino alla revisione indicata sono persistite su disco.
    Saved(u64),
    /// Salvataggio asincrono in corso per la revisione indicata.
    Saving(u64),
    /// Modifiche presenti in memoria non ancora persistite.
    Unsaved,
    /// Errore durante l'operazione di persistenza.
    Error(String),
}

type StatusCallback = Arc<dyn Fn(SaveStatus) + Send + Sync>;

fn call_status(callback: &StatusCallback, status: SaveStatus) {
    // Un panic del callback utente non deve terminare il thread di persistenza.
    if catch_unwind(AssertUnwindSafe(|| callback(status))).is_err() {
        eprintln!("[UniNote StorageWorker] callback di stato andato in panic");
    }
}

/// Richieste inviate al worker di persistenza su thread dedicato.
pub enum StorageRequest {
    /// Salva la revisione del documento.
    SaveRevision { doc: Document, revision: u64 },
    /// Esporta una copia portabile mediante SQLite Backup API.
    ExportBackup {
        target_path: PathBuf,
        responder: Sender<Result<(), String>>,
    },
    /// Salva un asset binario con deduplicazione.
    SaveAsset {
        hash: String,
        mime_type: String,
        data: Vec<u8>,
        responder: Option<Sender<Result<(), String>>>,
    },
    /// Carica i byte di un asset a partire dall'hash.
    LoadAsset {
        hash: String,
        responder: Sender<Result<Option<Vec<u8>>, String>>,
    },
    /// Arresta il thread worker.
    Shutdown,
}

/// Gestore del thread di background per salvataggi asincroni senza latenza nel percorso penna.
pub struct StorageWorker {
    sender: Sender<StorageRequest>,
    worker_thread: Option<JoinHandle<()>>,
    status_cb: StatusCallback,
}

impl StorageWorker {
    pub fn spawn<F>(file_path: PathBuf, on_status_change: F) -> Result<Self, rusqlite::Error>
    where
        F: Fn(SaveStatus) + Send + Sync + 'static,
    {
        // Apre il database prima di avviare il thread: un errore di apertura viene
        // restituito davvero al chiamante invece di lasciare un worker morto in silenzio.
        let mut store = DocumentStore::open_or_create(&file_path)?;
        let status_cb: StatusCallback = Arc::new(on_status_change);
        let thread_cb = Arc::clone(&status_cb);
        let (tx, rx) = channel::<StorageRequest>();

        let thread_handle = thread::spawn(move || {
            while let Ok(req) = rx.recv() {
                match req {
                    StorageRequest::SaveRevision { doc, revision } => {
                        call_status(&thread_cb, SaveStatus::Saving(revision));
                        match store.save_document(&doc) {
                            Ok(()) => {
                                call_status(&thread_cb, SaveStatus::Saved(revision));
                            }
                            Err(e) => {
                                call_status(
                                    &thread_cb,
                                    SaveStatus::Error(format!("Errore salvataggio: {e}")),
                                );
                            }
                        }
                    }
                    StorageRequest::ExportBackup {
                        target_path,
                        responder,
                    } => {
                        let res = backup::export_portable_copy(store.connection(), &target_path)
                            .map_err(|e| e.to_string());
                        let _ = responder.send(res);
                    }
                    StorageRequest::SaveAsset {
                        hash,
                        mime_type,
                        data,
                        responder,
                    } => {
                        let res = store
                            .save_asset(&hash, &mime_type, &data)
                            .map_err(|e| e.to_string());
                        if let Some(resp) = responder {
                            let _ = resp.send(res);
                        }
                    }
                    StorageRequest::LoadAsset { hash, responder } => {
                        let res = store.load_asset(&hash).map_err(|e| e.to_string());
                        let _ = responder.send(res);
                    }
                    StorageRequest::Shutdown => {
                        break;
                    }
                }
            }
        });

        Ok(Self {
            sender: tx,
            worker_thread: Some(thread_handle),
            status_cb,
        })
    }

    fn notify_unavailable(&self) {
        call_status(
            &self.status_cb,
            SaveStatus::Error("Worker di persistenza non più disponibile".to_string()),
        );
    }

    pub fn save_revision(&self, doc: Document, revision: u64) {
        if self
            .sender
            .send(StorageRequest::SaveRevision { doc, revision })
            .is_err()
        {
            self.notify_unavailable();
        }
    }

    pub fn export_backup(&self, target_path: PathBuf) -> Receiver<Result<(), String>> {
        let (tx, rx) = channel();
        match self.sender.send(StorageRequest::ExportBackup {
            target_path,
            responder: tx,
        }) {
            Ok(()) => {}
            Err(SendError(StorageRequest::ExportBackup { responder, .. })) => {
                let _ =
                    responder.send(Err("Worker di persistenza non più disponibile".to_string()));
                self.notify_unavailable();
            }
            Err(_) => self.notify_unavailable(),
        }
        rx
    }

    pub fn save_asset(
        &self,
        hash: impl Into<String>,
        mime_type: impl Into<String>,
        data: Vec<u8>,
        responder: Option<Sender<Result<(), String>>>,
    ) {
        match self.sender.send(StorageRequest::SaveAsset {
            hash: hash.into(),
            mime_type: mime_type.into(),
            data,
            responder,
        }) {
            Ok(()) => {}
            Err(SendError(StorageRequest::SaveAsset { responder, .. })) => {
                if let Some(resp) = responder {
                    let _ = resp.send(Err("Worker di persistenza non più disponibile".to_string()));
                }
                self.notify_unavailable();
            }
            Err(_) => self.notify_unavailable(),
        }
    }

    pub fn load_asset(&self, hash: impl Into<String>) -> Receiver<Result<Option<Vec<u8>>, String>> {
        let (tx, rx) = channel();
        match self.sender.send(StorageRequest::LoadAsset {
            hash: hash.into(),
            responder: tx,
        }) {
            Ok(()) => {}
            Err(SendError(StorageRequest::LoadAsset { responder, .. })) => {
                let _ =
                    responder.send(Err("Worker di persistenza non più disponibile".to_string()));
                self.notify_unavailable();
            }
            Err(_) => self.notify_unavailable(),
        }
        rx
    }
}

impl Drop for StorageWorker {
    fn drop(&mut self) {
        let _ = self.sender.send(StorageRequest::Shutdown);
        if let Some(handle) = self.worker_thread.take() {
            let _ = handle.join();
        }
    }
}
