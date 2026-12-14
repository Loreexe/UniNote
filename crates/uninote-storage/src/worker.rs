use crate::backup;
use crate::database::DocumentStore;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::path::PathBuf;
use std::sync::mpsc::{sync_channel, Receiver, SendError, Sender, SyncSender};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use uninote_core::Document;

const REQUEST_QUEUE_CAPACITY: usize = 64;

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
    /// Notifica interna: preleva l'ultima revisione pendente (coalescing).
    RevisionReady,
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

struct RevisionQueue {
    latest: Option<(Document, u64)>,
    superseded: Vec<u64>,
    max_revision: Option<u64>,
    queued: bool,
}

impl RevisionQueue {
    fn new() -> Self {
        Self {
            latest: None,
            superseded: Vec::new(),
            max_revision: None,
            queued: false,
        }
    }
}

fn lock_queue(queue: &Arc<Mutex<RevisionQueue>>) -> std::sync::MutexGuard<'_, RevisionQueue> {
    queue
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn process_latest_revision(
    store: &mut DocumentStore,
    callback: &StatusCallback,
    queue: &Arc<Mutex<RevisionQueue>>,
) {
    loop {
        let batch = {
            let mut guard = lock_queue(queue);
            if let Some((doc, revision)) = guard.latest.take() {
                let skipped = std::mem::take(&mut guard.superseded);
                Some((doc, revision, skipped))
            } else {
                guard.queued = false;
                None
            }
        };
        let Some((doc, revision, skipped)) = batch else {
            return;
        };

        call_status(callback, SaveStatus::Saving(revision));
        match store.save_document(&doc) {
            Ok(()) => {
                // Le revisioni intermedie coalesciate sono incluse nell'ultimo snapshot:
                // notifica comunque il loro avanzamento per non lasciare stati appesi.
                for skipped_revision in skipped {
                    call_status(callback, SaveStatus::Saved(skipped_revision));
                }
                call_status(callback, SaveStatus::Saved(revision));
            }
            Err(e) => {
                call_status(
                    callback,
                    SaveStatus::Error(format!("Errore salvataggio: {e}")),
                );
            }
        }
    }
}

/// Gestore del thread di background per salvataggi asincroni senza latenza nel percorso penna.
pub struct StorageWorker {
    sender: SyncSender<StorageRequest>,
    worker_thread: Option<JoinHandle<()>>,
    status_cb: StatusCallback,
    revision_queue: Arc<Mutex<RevisionQueue>>,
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
        let revision_queue = Arc::new(Mutex::new(RevisionQueue::new()));
        let thread_queue = Arc::clone(&revision_queue);
        let (tx, rx) = sync_channel::<StorageRequest>(REQUEST_QUEUE_CAPACITY);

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
                    StorageRequest::RevisionReady => {
                        process_latest_revision(&mut store, &thread_cb, &thread_queue);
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
                        process_latest_revision(&mut store, &thread_cb, &thread_queue);
                        break;
                    }
                }
            }
            // In caso di chiusura del canale, persisti comunque l'ultima revisione pendente.
            process_latest_revision(&mut store, &thread_cb, &thread_queue);
        });

        Ok(Self {
            sender: tx,
            worker_thread: Some(thread_handle),
            status_cb,
            revision_queue,
        })
    }

    fn notify_unavailable(&self) {
        call_status(
            &self.status_cb,
            SaveStatus::Error("Worker di persistenza non più disponibile".to_string()),
        );
    }

    pub fn save_revision(&self, doc: Document, revision: u64) {
        let should_send_token = {
            let mut queue = lock_queue(&self.revision_queue);
            if queue
                .max_revision
                .is_some_and(|max_revision| revision <= max_revision)
            {
                // Revisione non monotona (produttori concorrenti fuori ordine): scartata.
                false
            } else {
                if let Some((_, superseded_revision)) = queue.latest.take() {
                    queue.superseded.push(superseded_revision);
                }
                queue.max_revision = Some(revision);
                queue.latest = Some((doc, revision));
                if queue.queued {
                    false
                } else {
                    queue.queued = true;
                    true
                }
            }
        };
        if should_send_token && self.sender.send(StorageRequest::RevisionReady).is_err() {
            lock_queue(&self.revision_queue).queued = false;
            self.notify_unavailable();
        }
    }

    pub fn export_backup(&self, target_path: PathBuf) -> Receiver<Result<(), String>> {
        let (tx, rx) = ::std::sync::mpsc::channel();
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
        let (tx, rx) = ::std::sync::mpsc::channel();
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
