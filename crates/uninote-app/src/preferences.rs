use crate::platform::default_paths;
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::io::Write;
use std::path::{Component, Path, PathBuf};
use uninote_core::model::DocumentFormat;
use uninote_core::platform::PathsProvider;

/// Deserializza un enum da stringa applicando `parse`; i variant sconosciuti
/// (es. file scritti da versioni future) ricadono sul valore predefinito.
fn deserialize_enum_or_default<'de, D, T>(
    deserializer: D,
    parse: impl FnOnce(&str) -> Option<T>,
    default: T,
) -> Result<T, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let raw = String::deserialize(deserializer)?;
    Ok(parse(&raw).unwrap_or(default))
}

/// Crea la directory genitore se assente con permessi riservati (0700 su Unix).
fn ensure_parent_dir(path: &Path) -> std::io::Result<()> {
    let Some(parent) = path.parent() else {
        return Ok(());
    };
    if parent.as_os_str().is_empty() || parent.exists() {
        return Ok(());
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        let mut builder = std::fs::DirBuilder::new();
        builder.recursive(true).mode(0o700);
        builder.create(parent)
    }
    #[cfg(not(unix))]
    {
        std::fs::create_dir_all(parent)
    }
}

/// Costruisce il percorso temporaneo affiancato al target preservando i byte
/// non UTF-8 del percorso originale (nessuna conversione via `display()`).
fn temp_sibling_path(path: &Path) -> PathBuf {
    let tmp_id = TMP_COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let mut tmp = path.as_os_str().to_os_string();
    tmp.push(format!(".tmp.{}.{}", std::process::id(), tmp_id));
    PathBuf::from(tmp)
}

/// Scrive `contents` in modo atomico e durevole: file temporaneo esclusivo 0600,
/// `sync_all`, rename atomico e `sync_all` della directory genitore; rimuove il
/// temporaneo su qualsiasi errore.
fn write_file_atomic(path: &Path, contents: &[u8]) -> std::io::Result<()> {
    if path.is_dir() {
        return Err(std::io::Error::other("target path is a directory"));
    }
    ensure_parent_dir(path)?;
    let tmp_path = temp_sibling_path(path);

    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let write_result = (|| -> std::io::Result<()> {
        let mut file = options.open(&tmp_path)?;
        file.write_all(contents)?;
        file.sync_all()?;
        Ok(())
    })();
    if let Err(err) = write_result {
        let _ = std::fs::remove_file(&tmp_path);
        return Err(err);
    }

    if let Err(err) = std::fs::rename(&tmp_path, path) {
        let _ = std::fs::remove_file(&tmp_path);
        return Err(err);
    }

    // Best-effort fsync della directory per rendere durevole il rename.
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            if let Ok(dir) = std::fs::File::open(parent) {
                let _ = dir.sync_all();
            }
        }
    }
    Ok(())
}

/// Modalità operativa dello strumento gomma (Tratto Intero o Per Segmento analitico).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Default)]
pub enum EraserMode {
    #[default]
    WholeStroke,
    Segment,
}

impl<'de> Deserialize<'de> for EraserMode {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        deserialize_enum_or_default(
            deserializer,
            |raw| match raw {
                "WholeStroke" => Some(Self::WholeStroke),
                "Segment" => Some(Self::Segment),
                _ => None,
            },
            Self::default(),
        )
    }
}

// ============================================================================
// 1. PEN DOCK PREFERENCES (AppPreferences)
// ============================================================================

/// Numero massimo di slot colore persistenti accettati dal dock penne.
pub const MAX_PEN_SLOTS: usize = 64;

fn default_slot_rgba() -> (f64, f64, f64, f64) {
    (0.0, 0.0, 0.0, 1.0)
}

/// Configurazione per un singolo slot colore nel dock laterale.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct PenSlotConfig {
    pub hex: String,
    pub rgba: (f64, f64, f64, f64),
    pub name: String,
}

impl Default for PenSlotConfig {
    fn default() -> Self {
        Self {
            hex: "#000000".to_string(),
            rgba: default_slot_rgba(),
            name: String::new(),
        }
    }
}

impl PenSlotConfig {
    pub fn new(
        hex: impl Into<String>,
        rgba: (f64, f64, f64, f64),
        name: impl Into<String>,
    ) -> Self {
        Self {
            hex: hex.into(),
            rgba,
            name: name.into(),
        }
    }
}

/// Preferenze dell'applicazione UniNote per dock laterale, calibri e palette.
///
/// `#[serde(default)]` garantisce retrocompatibilità con file parziali o di
/// versioni precedenti: i campi assenti vengono integrati con [`Default`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct AppPreferences {
    pub dock_y: f64,
    pub stroke_width: f64,
    pub slots: Vec<PenSlotConfig>,
    pub active_slot_index: usize,
    #[serde(default = "default_eraser_mode")]
    pub eraser_mode: EraserMode,
    #[serde(default = "default_eraser_radius")]
    pub eraser_radius: f64,
    #[serde(default = "default_laser_width")]
    pub laser_width: f64,
}

fn default_eraser_mode() -> EraserMode {
    EraserMode::WholeStroke
}

fn default_eraser_radius() -> f64 {
    16.0
}

fn default_laser_width() -> f64 {
    5.0
}

impl Default for AppPreferences {
    fn default() -> Self {
        Self {
            dock_y: 190.0,
            stroke_width: 2.8,
            active_slot_index: 0,
            slots: vec![
                PenSlotConfig::new("#6DD2FF", (0.427, 0.824, 1.0, 1.0), "Ciano Elettrico"),
                PenSlotConfig::new("#D9E4EB", (0.850, 0.894, 0.920, 1.0), "Bianco Caldo"),
                PenSlotConfig::new("#FFB4AB", (1.0, 0.706, 0.670, 1.0), "Corallo"),
                PenSlotConfig::new("#79D9A5", (0.475, 0.851, 0.647, 1.0), "Menta"),
                PenSlotConfig::new("#FFD875", (1.0, 0.847, 0.459, 1.0), "Oro Brillante"),
            ],
            eraser_mode: EraserMode::WholeStroke,
            eraser_radius: 16.0,
            laser_width: 5.0,
        }
    }
}

static TMP_COUNTER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);

impl AppPreferences {
    /// Restituisce il percorso standard del file di configurazione `$XDG_CONFIG_HOME/uninote/preferences.json`.
    pub fn config_path() -> PathBuf {
        default_paths().app_config_file("preferences.json")
    }

    /// Carica le preferenze dal file standard; se non trovato o in caso di errore, restituisce `Default`.
    pub fn load() -> Self {
        Self::load_from_path(&Self::config_path()).unwrap_or_default()
    }

    /// Aggiorna le preferenze sul file standard applicando `update` solo se il file
    /// esistente è valido oppure se il file non esiste ancora.
    pub fn update<F>(update: F) -> Result<(), Box<dyn std::error::Error>>
    where
        F: FnOnce(&mut Self),
    {
        Self::update_at_path(&Self::config_path(), update)
    }

    /// Aggiorna le preferenze su un percorso specifico senza mai sovrascrivere
    /// un file corrotto o illeggibile con i valori predefiniti.
    ///
    /// - File mancante: viene creato dai default applicando `update`.
    /// - File valido: viene ricaricato, aggiornato e salvato atomicamente.
    /// - File corrotto/illeggibile: nessuna scrittura, viene restituito l'errore.
    pub fn update_at_path<F>(path: &Path, update: F) -> Result<(), Box<dyn std::error::Error>>
    where
        F: FnOnce(&mut Self),
    {
        match path.try_exists() {
            Ok(false) => {
                let mut prefs = Self::default();
                update(&mut prefs);
                Ok(prefs.save_to_path(path)?)
            }
            Ok(true) => {
                let mut prefs = Self::load_from_path(path)?;
                update(&mut prefs);
                Ok(prefs.save_to_path(path)?)
            }
            Err(err) => Err(err.into()),
        }
    }

    /// Applica i limiti di sicurezza a tutti i campi numerici e agli slot colore.
    pub(crate) fn sanitize_in_place(&mut self) {
        let defaults = Self::default();
        self.dock_y = sanitize_finite(self.dock_y, defaults.dock_y, 72.0, 600.0);
        self.stroke_width = sanitize_finite(self.stroke_width, defaults.stroke_width, 0.5, 20.0);
        self.eraser_radius = sanitize_finite(self.eraser_radius, defaults.eraser_radius, 4.0, 64.0);
        self.laser_width = sanitize_finite(self.laser_width, defaults.laser_width, 1.5, 24.0);

        if self.slots.is_empty() {
            self.slots = defaults.slots;
        }
        if self.slots.len() > MAX_PEN_SLOTS {
            self.slots.truncate(MAX_PEN_SLOTS);
        }
        for slot in &mut self.slots {
            let (r, g, b, a) = slot.rgba;
            slot.rgba = (
                sanitize_finite(r, 0.0, 0.0, 1.0),
                sanitize_finite(g, 0.0, 0.0, 1.0),
                sanitize_finite(b, 0.0, 0.0, 1.0),
                sanitize_finite(a, 1.0, 0.0, 1.0),
            );
        }
        if self.active_slot_index >= self.slots.len() {
            self.active_slot_index = 0;
        }
    }

    /// Carica e deserializza le preferenze da un percorso specifico sanitizzando gli slot.
    pub fn load_from_path(path: &Path) -> Result<Self, Box<dyn std::error::Error>> {
        let content = std::fs::read_to_string(path)?;
        let mut prefs: Self = serde_json::from_str(&content)?;
        prefs.sanitize_in_place();
        Ok(prefs)
    }

    /// Rimuove uno slot penna all'indice specificato se sono presenti almeno 2 slot.
    /// Restituisce `true` se lo slot è stato rimosso, `false` se l'operazione non è consentita (es. solo 1 slot rimasto).
    pub fn remove_slot(&mut self, index: usize) -> bool {
        if self.slots.len() <= 1 || index >= self.slots.len() {
            return false;
        }
        self.slots.remove(index);
        if self.active_slot_index >= self.slots.len() {
            self.active_slot_index = self.slots.len() - 1;
        } else if self.active_slot_index > index {
            self.active_slot_index -= 1;
        }
        true
    }

    /// Salva le preferenze nel file standard `$XDG_CONFIG_HOME/uninote/preferences.json`.
    pub fn save(&self) -> Result<(), std::io::Error> {
        self.save_to_path(&Self::config_path())
    }

    /// Salva le preferenze serializzate in formato JSON formattato su un percorso specifico in modo atomico.
    pub fn save_to_path(&self, path: &Path) -> Result<(), std::io::Error> {
        let mut sanitized = self.clone();
        sanitized.sanitize_in_place();
        let json = serde_json::to_string_pretty(&sanitized).map_err(std::io::Error::other)?;
        write_file_atomic(path, json.as_bytes())
    }
}

// ============================================================================
// 2. DASHBOARD & RECENT DOCUMENTS STORE (DashboardRecentStore)
// ============================================================================

/// Metadati di un documento recente per la Dashboard accademica.
///
/// `#[serde(default)]` e il fallback sul formato tollerano file parziali o
/// generati da versioni future senza perdere l'intera cronologia.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct RecentDocumentMeta {
    pub file_path: String,
    pub title: String,
    #[serde(deserialize_with = "deserialize_document_format_or_default")]
    pub format: DocumentFormat,
    pub last_modified_timestamp: u64,
    #[serde(default = "default_recent_page_count")]
    pub page_count: usize,
    pub thumbnail_path: Option<String>,
}

fn default_recent_page_count() -> usize {
    1
}

fn deserialize_document_format_or_default<'de, D>(
    deserializer: D,
) -> Result<DocumentFormat, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let value = serde_json::Value::deserialize(deserializer)?;
    Ok(match value.as_str() {
        Some("Whiteboard") => DocumentFormat::Whiteboard,
        _ => DocumentFormat::Notebook,
    })
}

impl Default for RecentDocumentMeta {
    fn default() -> Self {
        Self {
            file_path: String::new(),
            title: String::new(),
            format: DocumentFormat::Notebook,
            last_modified_timestamp: 0,
            page_count: default_recent_page_count(),
            thumbnail_path: None,
        }
    }
}

/// Normalizza lessicalmente `.` e `..` per percorsi non ancora esistenti.
fn normalize_path_lexically(path: &Path) -> PathBuf {
    let mut normalized = PathBuf::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                if !normalized.pop() {
                    normalized.push("..");
                }
            }
            other => normalized.push(other.as_os_str()),
        }
    }
    normalized
}

/// Chiave canonica per confrontare percorsi equivalenti (symlink, `..`, Unicode NFC).
fn canonical_recent_key(path_str: &str) -> String {
    let path = Path::new(path_str);
    let resolved: PathBuf = match std::fs::canonicalize(path) {
        Ok(canonical) => canonical,
        Err(_) => normalize_path_lexically(path),
    };
    let normalized = glib::normalize(
        resolved.to_string_lossy(),
        glib::NormalizeMode::DefaultCompose,
    );
    #[cfg(windows)]
    {
        normalized.to_lowercase()
    }
    #[cfg(not(windows))]
    {
        normalized.to_string()
    }
}

/// Testo normalizzato NFC + casefold per ricerche coerenti su Unicode.
fn normalized_search_text(text: &str) -> String {
    let nfc = glib::normalize(text, glib::NormalizeMode::DefaultCompose);
    glib::casefold(nfc.as_str()).to_string()
}

/// Gestore e archivio persistente dei documenti recenti della Dashboard.
///
/// `#[serde(default)]` permette di recuperare i campi mancanti da file parziali
/// o generati da versioni precedenti senza perdere la cronologia valida.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct DashboardRecentStore {
    pub default_notes_dir: String,
    pub recent_files: Vec<RecentDocumentMeta>,
}

impl Default for DashboardRecentStore {
    fn default() -> Self {
        let default_dir = default_paths()
            .default_notes_dir()
            .to_string_lossy()
            .to_string();

        Self {
            default_notes_dir: default_dir,
            recent_files: Vec::new(),
        }
    }
}

impl DashboardRecentStore {
    pub const MAX_RECENT_ITEMS: usize = 30;

    pub fn new() -> Self {
        Self::default()
    }

    /// Restituisce il percorso standard del file di configurazione `$XDG_CONFIG_HOME/uninote/recent_documents.json`.
    pub fn config_path() -> PathBuf {
        default_paths().app_config_file("recent_documents.json")
    }

    /// Carica o crea l'archivio con graceful fallback ai valori predefiniti.
    ///
    /// Dopo il caricamento applica sempre il limite [`Self::MAX_RECENT_ITEMS`],
    /// la deduplicazione per percorso canonico e la rimozione dei file mancanti.
    pub fn load_or_default(path: &Path) -> Self {
        if let Ok(content) = std::fs::read_to_string(path) {
            if let Ok(mut store) = serde_json::from_str::<Self>(&content) {
                store.sanitize_existing_files();
                return store;
            }
        }
        Self::default()
    }

    /// Carica l'archivio dal percorso predefinito.
    pub fn load() -> Self {
        Self::load_or_default(&Self::config_path())
    }

    /// Salva atomicamente l'archivio dei recenti nel percorso indicato.
    pub fn save_atomic(&self, path: &Path) -> Result<(), std::io::Error> {
        let json = serde_json::to_string_pretty(self).map_err(std::io::Error::other)?;
        write_file_atomic(path, json.as_bytes())
    }

    /// Salva l'archivio nel percorso standard.
    pub fn save(&self) -> Result<(), std::io::Error> {
        self.save_atomic(&Self::config_path())
    }

    /// Aggiunge o aggiorna un documento recente in cima all'elenco rispettando il limite di 30 elementi.
    pub fn add_recent(&mut self, meta: RecentDocumentMeta) {
        let key = canonical_recent_key(&meta.file_path);
        self.recent_files
            .retain(|r| canonical_recent_key(&r.file_path) != key);
        self.recent_files.insert(0, meta);
        if self.recent_files.len() > Self::MAX_RECENT_ITEMS {
            self.recent_files.truncate(Self::MAX_RECENT_ITEMS);
        }
    }

    /// Rimuove dalla cronologia i file eliminati, deduplica per percorso canonico
    /// e applica il limite massimo di elementi.
    pub fn sanitize_existing_files(&mut self) {
        let mut seen = HashSet::new();
        let mut cleaned = Vec::with_capacity(self.recent_files.len().min(Self::MAX_RECENT_ITEMS));
        for doc in self.recent_files.drain(..) {
            if cleaned.len() >= Self::MAX_RECENT_ITEMS {
                break;
            }
            if !Path::new(&doc.file_path).exists() {
                continue;
            }
            let key = canonical_recent_key(&doc.file_path);
            if seen.insert(key) {
                cleaned.push(doc);
            }
        }
        self.recent_files = cleaned;
    }

    /// Alias per la sanitizzazione.
    pub fn sanitize_recents(&mut self) {
        self.sanitize_existing_files();
    }

    /// Filtra i documenti recenti in base a una stringa di ricerca (case-insensitive su titolo e percorso).
    pub fn filter_by_query(&self, query: &str) -> Vec<RecentDocumentMeta> {
        let query = normalized_search_text(query.trim());
        if query.is_empty() {
            return self.recent_files.clone();
        }
        self.recent_files
            .iter()
            .filter(|r| {
                normalized_search_text(&r.title).contains(&query)
                    || normalized_search_text(&r.file_path).contains(&query)
            })
            .cloned()
            .collect()
    }

    /// Assicura che la directory predefinita per gli appunti esista su disco, creandola se necessario.
    pub fn ensure_default_notes_dir(&self) -> std::io::Result<()> {
        let p = Path::new(&self.default_notes_dir);
        if !p.exists() {
            std::fs::create_dir_all(p)?;
        }
        Ok(())
    }

    /// Trova il prossimo nome e percorso disponibile per "Nuova nota n.uninote" nella directory predefinita.
    pub fn next_available_note_path(&self) -> (String, PathBuf) {
        next_available_note_path_in_dir(Path::new(&self.default_notes_dir))
    }

    /// Rimuove un file specifico dall'elenco dei recenti.
    pub fn remove_recent(&mut self, file_path: &str) {
        let key = canonical_recent_key(file_path);
        self.recent_files
            .retain(|r| canonical_recent_key(&r.file_path) != key);
    }

    fn update_existing_recent(&mut self, old_path: &str, new_path: &str, new_title: &str) -> bool {
        let old_key = canonical_recent_key(old_path);
        let new_key = canonical_recent_key(new_path);
        let Some(index) = self
            .recent_files
            .iter()
            .position(|r| r.file_path == old_path)
            .or_else(|| {
                self.recent_files
                    .iter()
                    .position(|r| canonical_recent_key(&r.file_path) == old_key)
            })
        else {
            return false;
        };

        let mut updated = self.recent_files.remove(index);
        updated.file_path = new_path.to_string();
        updated.title = new_title.to_string();
        updated.last_modified_timestamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        updated.thumbnail_path = None;

        self.recent_files
            .retain(|r| canonical_recent_key(&r.file_path) != new_key);
        self.recent_files.insert(0, updated);
        if self.recent_files.len() > Self::MAX_RECENT_ITEMS {
            self.recent_files.truncate(Self::MAX_RECENT_ITEMS);
        }
        true
    }

    /// Rinomina un documento recente sia nel percorso che nel titolo.
    pub fn rename_recent(&mut self, old_path: &str, new_path: &str, new_title: &str) {
        self.update_existing_recent(old_path, new_path, new_title);
    }

    /// Aggiorna o registra lo spostamento di un file recente verso una nuova destinazione cartella.
    pub fn move_or_rename_recent(&mut self, old_path: &str, new_path: &str, new_title: &str) {
        if self.update_existing_recent(old_path, new_path, new_title) {
            return;
        }

        let p = Path::new(new_path);
        let (format, page_count) = if p.is_file() {
            if let Ok(doc_store) = uninote_storage::DocumentStore::open_or_create(p) {
                if let Ok(doc) = doc_store.load_document() {
                    (doc.format, doc.pages.len())
                } else {
                    (DocumentFormat::Notebook, 1)
                }
            } else {
                (DocumentFormat::Notebook, 1)
            }
        } else {
            // Non aprire/creare un database SQLite su un percorso inesistente.
            (DocumentFormat::Notebook, 1)
        };
        self.add_recent(RecentDocumentMeta {
            file_path: new_path.to_string(),
            title: new_title.to_string(),
            format,
            last_modified_timestamp: std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_secs())
                .unwrap_or(0),
            page_count,
            thumbnail_path: None,
        });
    }

    /// Aggiorna i percorsi dei documenti memorizzati quando una cartella viene rinominata.
    pub fn update_folder_rename(&mut self, old_dir: &Path, new_dir: &Path) {
        for doc in &mut self.recent_files {
            let doc_p = PathBuf::from(&doc.file_path);
            if let Ok(rel) = doc_p.strip_prefix(old_dir) {
                doc.file_path = new_dir.join(rel).to_string_lossy().to_string();
                doc.thumbnail_path = None;
            }
            if let Some(thumb) = &doc.thumbnail_path {
                let thumb_p = PathBuf::from(thumb);
                if let Ok(rel) = thumb_p.strip_prefix(old_dir) {
                    doc.thumbnail_path = Some(new_dir.join(rel).to_string_lossy().to_string());
                }
            }
        }
    }

    /// Rimuove dall'archivio dei recenti tutti i documenti situati sotto la directory indicata.
    pub fn remove_recents_under(&mut self, dir: &Path) {
        self.recent_files.retain(|doc| {
            let doc_p = Path::new(&doc.file_path);
            !doc_p.starts_with(dir)
        });
    }
}

/// Trova il prossimo nome e percorso disponibile per "Nuova nota n.uninote" all'interno di una cartella specifica.
///
/// Scansiona la directory una sola volta (evitando una `stat` per ogni nome
/// candidato) e gestisce l'overflow del contatore con aritmetica `u64`.
pub fn next_available_note_path_in_dir(dir: &Path) -> (String, PathBuf) {
    let existing: HashSet<std::ffi::OsString> = match std::fs::read_dir(dir) {
        Ok(entries) => entries
            .filter_map(|entry| entry.ok())
            .map(|entry| entry.file_name())
            .collect(),
        Err(err) => {
            eprintln!(
                "UniNote: impossibile leggere la directory {}: {err}",
                dir.display()
            );
            HashSet::new()
        }
    };

    let mut idx: u64 = 1;
    loop {
        let title = format!("Nuova nota {idx}");
        let file_name = format!("{title}.uninote");
        let candidate = dir.join(&file_name);
        if !existing.contains(std::ffi::OsStr::new(&file_name)) {
            return (title, candidate);
        }
        match idx.checked_add(1) {
            Some(next) => idx = next,
            None => return (title, candidate),
        }
    }
}

/// Crea in modo esclusivo il primo file "Nuova nota n.uninote" libero nella
/// directory, eliminando la race TOCTOU tra controllo di esistenza e creazione.
pub fn create_available_note_path_in_dir(dir: &Path) -> std::io::Result<(String, PathBuf)> {
    let mut idx: u64 = 1;
    loop {
        let title = format!("Nuova nota {idx}");
        let candidate = dir.join(format!("{title}.uninote"));
        match std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&candidate)
        {
            Ok(_file) => return Ok((title, candidate)),
            Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => {
                idx = idx.checked_add(1).ok_or_else(|| {
                    std::io::Error::new(
                        std::io::ErrorKind::AlreadyExists,
                        "Nomi disponibili esauriti nella directory",
                    )
                })?;
            }
            Err(err) => return Err(err),
        }
    }
}

// ============================================================================
// 3. FULL SETTINGS MODEL (FullAppSettingsModel)
// ============================================================================

/// Curva di risposta alla pressione dello stilo MPP.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Default)]
pub enum PressureCurve {
    #[default]
    Linear,
    Soft,
    Hard,
}

impl<'de> Deserialize<'de> for PressureCurve {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        deserialize_enum_or_default(
            deserializer,
            |raw| match raw {
                "Linear" => Some(Self::Linear),
                "Soft" => Some(Self::Soft),
                "Hard" => Some(Self::Hard),
                _ => None,
            },
            Self::default(),
        )
    }
}

impl PressureCurve {
    /// Mappa la pressione grezza [0.0, 1.0] sulla risposta calibrata.
    ///
    /// Un valore `NaN` (letto da driver/GTK) viene normalizzato a `0.0` e non
    /// propagato a barra di avanzamento, Cairo o al modello del tratto.
    pub fn apply(&self, raw: f64) -> f64 {
        let p = if raw.is_nan() {
            0.0
        } else {
            raw.clamp(0.0, 1.0)
        };
        match self {
            Self::Linear => p,
            Self::Soft => p.sqrt(),
            Self::Hard => p.powi(2),
        }
    }
}

/// Preset di sensibilità dello stilo esposti nella vista base delle impostazioni.
///
/// I preset sono pensati per utenti non tecnici: ognuno configura internamente
/// la curva di pressione tecnica [`PressureCurve`] del digitizer MPP.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Default)]
pub enum StylusSensitivity {
    /// Morbida: risposta ad alta sensibilità, tratto leggero anche con pressioni basse.
    Soft,
    /// Media: risposta naturale e bilanciata (predefinito).
    #[default]
    Medium,
    /// Dura: tratto marcato, privilegia le pressioni più intense.
    Hard,
}

impl<'de> Deserialize<'de> for StylusSensitivity {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        deserialize_enum_or_default(
            deserializer,
            |raw| match raw {
                "Soft" => Some(Self::Soft),
                "Medium" => Some(Self::Medium),
                "Hard" => Some(Self::Hard),
                _ => None,
            },
            Self::default(),
        )
    }
}

impl StylusSensitivity {
    /// Etichette localizzate dei preset mostrati nella vista base.
    pub const LABELS: [&'static str; 3] = ["Morbida", "Media", "Dura"];

    /// Indice del preset nella vista base (0 = Morbida, 1 = Media, 2 = Dura).
    pub fn index(&self) -> u32 {
        match self {
            Self::Soft => 0,
            Self::Medium => 1,
            Self::Hard => 2,
        }
    }

    /// Ricostruisce il preset a partire dall'indice della vista base.
    pub fn from_index(index: u32) -> Self {
        match index {
            0 => Self::Soft,
            2 => Self::Hard,
            _ => Self::Medium,
        }
    }

    /// Curva di pressione tecnica configurata internamente dal preset.
    pub fn curve(&self) -> PressureCurve {
        match self {
            Self::Soft => PressureCurve::Soft,
            Self::Medium => PressureCurve::Linear,
            Self::Hard => PressureCurve::Hard,
        }
    }

    /// Preset base corrispondente a una curva di pressione tecnica.
    pub fn from_curve(curve: PressureCurve) -> Self {
        match curve {
            PressureCurve::Soft => Self::Soft,
            PressureCurve::Hard => Self::Hard,
            PressureCurve::Linear => Self::Medium,
        }
    }

    /// Applica la curva calibrata del preset alla pressione grezza [0.0, 1.0].
    pub fn apply(&self, raw: f64) -> f64 {
        self.curve().apply(raw)
    }
}

/// Modalità tema dell'interfaccia DMS / GTK4.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Default)]
pub enum ThemeMode {
    #[default]
    System,
    ForceDarkOled,
    ForceLight,
}

impl<'de> Deserialize<'de> for ThemeMode {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        deserialize_enum_or_default(
            deserializer,
            |raw| match raw {
                "System" => Some(Self::System),
                "ForceDarkOled" => Some(Self::ForceDarkOled),
                "ForceLight" => Some(Self::ForceLight),
                _ => None,
            },
            Self::default(),
        )
    }
}

/// Azione associata al pulsante barilotto dello stilo MPP.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Default)]
pub enum BarrelButtonAction {
    #[default]
    InstantEraser,
    LassoSelect,
    ColorPicker,
}

impl<'de> Deserialize<'de> for BarrelButtonAction {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        deserialize_enum_or_default(
            deserializer,
            |raw| match raw {
                "InstantEraser" => Some(Self::InstantEraser),
                "LassoSelect" => Some(Self::LassoSelect),
                "ColorPicker" => Some(Self::ColorPicker),
                _ => None,
            },
            Self::default(),
        )
    }
}

/// Modello completo delle preferenze strutturato secondo le 5 schede di `UniNoteSettingsWindow`.
///
/// `#[serde(default)]` garantisce retrocompatibilità: i campi assenti in file
/// parziali o di versioni precedenti vengono integrati con [`Default`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct FullAppSettingsModel {
    // Vista avanzata (parametri tecnici di calibrazione fine)
    #[serde(default)]
    pub advanced_options_enabled: bool,

    // Tab 1: Hardware MPP
    pub min_contact_pressure: f64,
    pub pressure_curve: PressureCurve,
    /// Preset di sensibilità accessibile nella vista base (Morbida/Media/Dura).
    #[serde(default)]
    pub stylus_sensitivity: StylusSensitivity,
    /// Soglia di distacco stilo dal vetro (cutoff lift-off in pressione grezza).
    #[serde(default = "default_stylus_lift_off_cutoff")]
    pub stylus_lift_off_cutoff: f64,
    pub anti_hover_blip_threshold: f64,
    /// Filtro anti-hover MPP attivo (scarta i campioni in aria a pressione sub-soglia).
    #[serde(default = "default_true")]
    pub anti_hover_enabled: bool,
    /// Protezione palmo attiva su touchscreen.
    #[serde(default = "default_true")]
    pub palm_rejection_enabled: bool,
    pub one_euro_filter_enabled: bool,
    pub one_euro_cutoff_hz: f64,
    /// Coefficiente di velocità beta del filtro One Euro.
    #[serde(default = "default_one_euro_beta")]
    pub one_euro_beta: f64,
    pub palm_proximity_timeout_ms: u64,
    pub palm_cooldown_ms: u64,
    pub hud_telemetry_enabled: bool,

    // Tab 2: Appearance & DMS
    pub theme_mode: ThemeMode,
    pub adapt_ink_rec709: bool,
    pub dark_sheet_ruling_contrast: f64,
    pub floating_bars_opacity: f64,

    // Tab 3: Tools & Shapes
    pub orthogonal_snap_tolerance_deg: f64,
    pub rdp_epsilon_factor: f64,
    #[serde(default = "default_eraser_mode")]
    pub eraser_mode: EraserMode,
    #[serde(default = "default_eraser_radius")]
    pub eraser_radius: f64,
    #[serde(default = "default_laser_width")]
    pub laser_width: f64,

    // Tab 4: Shortcuts & Buttons
    pub shortcuts: HashMap<String, String>,
    pub barrel_button_action: BarrelButtonAction,
}

/// Sanitizza un valore float: i non finiti ricadono su `default`, gli altri
/// vengono limitati nell'intervallo chiuso `[min, max]`.
fn sanitize_finite(value: f64, default: f64, min: f64, max: f64) -> f64 {
    if value.is_finite() {
        value.clamp(min, max)
    } else {
        default
    }
}

/// Valore booleano predefinito condiviso per i nuovi campi opzionali del modello.
fn default_true() -> bool {
    true
}

/// Coefficiente di velocità predefinito del filtro One Euro (1€).
fn default_one_euro_beta() -> f64 {
    0.04
}

/// Soglia di distacco stilo predefinita (cutoff lift-off in pressione grezza).
fn default_stylus_lift_off_cutoff() -> f64 {
    0.045
}

impl Default for FullAppSettingsModel {
    fn default() -> Self {
        let mut shortcuts = HashMap::new();
        for (id, _, _, def) in Self::SHORTCUT_SPECS {
            shortcuts.insert(id.to_string(), def.to_string());
        }

        Self {
            advanced_options_enabled: false,

            min_contact_pressure: 0.05,
            pressure_curve: PressureCurve::Linear,
            stylus_sensitivity: StylusSensitivity::Medium,
            stylus_lift_off_cutoff: 0.045,
            anti_hover_blip_threshold: 0.065,
            anti_hover_enabled: true,
            palm_rejection_enabled: true,
            one_euro_filter_enabled: true,
            one_euro_cutoff_hz: 1.0,
            one_euro_beta: 0.04,
            palm_proximity_timeout_ms: 300,
            palm_cooldown_ms: 200,
            hud_telemetry_enabled: false,

            theme_mode: ThemeMode::System,
            adapt_ink_rec709: true,
            dark_sheet_ruling_contrast: 0.18,
            floating_bars_opacity: 0.95,

            orthogonal_snap_tolerance_deg: 8.0,
            rdp_epsilon_factor: 0.04,
            eraser_mode: EraserMode::WholeStroke,
            eraser_radius: 16.0,
            laser_width: 5.0,

            shortcuts,
            barrel_button_action: BarrelButtonAction::InstantEraser,
        }
    }
}

impl FullAppSettingsModel {
    /// Specifiche standard delle scorciatoie da tastiera (id, nome breve, descrizione, acceleratore predefinito).
    pub const SHORTCUT_SPECS: &'static [(
        &'static str,
        &'static str,
        &'static str,
        &'static str,
    )] = &[
        (
            "undo",
            "Annulla Tratto / Spostamento",
            "Annulla l'ultimo tratto o spostamento effettuato",
            "<Primary>z",
        ),
        (
            "redo",
            "Ripeti Tratto",
            "Ripete l'ultima operazione annullata",
            "<Primary>y",
        ),
        (
            "save",
            "Salva Quaderno",
            "Salva le modifiche nel file corrente",
            "<Primary>s",
        ),
        (
            "open",
            "Apri File...",
            "Apre un documento esistente da disco",
            "<Primary>o",
        ),
        (
            "new",
            "Nuovo Documento",
            "Crea un nuovo quaderno A4 o lavagna",
            "<Primary>n",
        ),
        (
            "home",
            "Hub / Dashboard Documenti",
            "Mostra la dashboard dei quaderni",
            "<Primary>h",
        ),
        (
            "telemetry",
            "Overlay Telemetria Diagnostica",
            "Attiva o disattiva l'HUD diagnostico a schermo",
            "F12",
        ),
        (
            "zoom_reset",
            "Reimposta Zoom al 100%",
            "Riporta il livello di zoom al 100% (scala 1:1)",
            "<Primary>0",
        ),
        (
            "copy",
            "Copia Selezione",
            "Copia gli elementi selezionati negli appunti",
            "<Primary>c",
        ),
        (
            "cut",
            "Taglia Selezione",
            "Taglia gli elementi selezionati negli appunti",
            "<Primary>x",
        ),
        (
            "paste",
            "Incolla Selezione",
            "Incolla gli elementi dagli appunti",
            "<Primary>v",
        ),
    ];

    /// Restituisce la scorciatoia configurata per l'ID azione specificato o il default.
    ///
    /// Una stringa vuota esplicitamente salvata rappresenta una scorciatoia
    /// disattivata dall'utente (non ricade sul default).
    pub fn get_shortcut(&self, id: &str) -> String {
        if let Some(value) = self.shortcuts.get(id) {
            return value.trim().to_string();
        }
        Self::SHORTCUT_SPECS
            .iter()
            .find(|(k, _, _, _)| *k == id)
            .map(|(_, _, _, def)| def.to_string())
            .unwrap_or_default()
    }

    /// Imposta e memorizza la combinazione di tasti per l'ID azione specificato.
    ///
    /// Una stringa vuota o composta da soli spazi disattiva la scorciatoia.
    pub fn set_shortcut(&mut self, id: &str, accel: &str) {
        self.shortcuts
            .insert(id.to_string(), accel.trim().to_string());
    }

    /// Restituisce l'ID di un'altra azione già associata alla stessa combinazione,
    /// per rilevare conflitti prima di salvare. Le scorciatoie vuote sono ignorate.
    pub fn shortcut_conflict(&self, id: &str, accel: &str) -> Option<String> {
        let normalized = accel.trim().to_lowercase();
        if normalized.is_empty() {
            return None;
        }
        Self::SHORTCUT_SPECS.iter().find_map(|(other_id, _, _, _)| {
            if *other_id == id {
                return None;
            }
            let other = self.get_shortcut(other_id);
            if other.trim().to_lowercase() == normalized {
                Some((*other_id).to_string())
            } else {
                None
            }
        })
    }

    /// Reimposta la combinazione di tasti per una singola azione al suo valore predefinito.
    pub fn reset_shortcut(&mut self, id: &str) {
        if let Some((_, _, _, def)) = Self::SHORTCUT_SPECS.iter().find(|(k, _, _, _)| *k == id) {
            self.shortcuts.insert(id.to_string(), def.to_string());
        }
    }

    /// Reimposta tutte le scorciatoie da tastiera ai valori predefiniti della suite.
    pub fn reset_all_shortcuts(&mut self) {
        for (id, _, _, def) in Self::SHORTCUT_SPECS {
            self.shortcuts.insert(id.to_string(), def.to_string());
        }
    }

    /// Restituisce il percorso standard del file di configurazione `$XDG_CONFIG_HOME/uninote/settings.json`.
    pub fn config_path() -> PathBuf {
        default_paths().app_config_file("settings.json")
    }

    /// Sanitizza tutti i campi numerici e garantisce la presenza di tutte le scorciatoie standard.
    ///
    /// I valori non finiti (`NaN`, `±Infinity`) vengono riportati al default del campo
    /// prima del clamp, così che il modello non contenga mai float non serializzabili in JSON.
    pub fn sanitize(&mut self) {
        self.min_contact_pressure = sanitize_finite(self.min_contact_pressure, 0.05, 0.01, 0.50);
        self.anti_hover_blip_threshold =
            sanitize_finite(self.anti_hover_blip_threshold, 0.065, 0.02, 0.20);
        self.one_euro_cutoff_hz = sanitize_finite(self.one_euro_cutoff_hz, 1.0, 0.1, 10.0);
        self.palm_proximity_timeout_ms = self.palm_proximity_timeout_ms.clamp(50, 2000);
        self.palm_cooldown_ms = self.palm_cooldown_ms.clamp(50, 1000);
        self.dark_sheet_ruling_contrast =
            sanitize_finite(self.dark_sheet_ruling_contrast, 0.18, 0.05, 0.50);
        self.floating_bars_opacity = sanitize_finite(self.floating_bars_opacity, 0.95, 0.50, 1.0);
        self.orthogonal_snap_tolerance_deg =
            sanitize_finite(self.orthogonal_snap_tolerance_deg, 8.0, 2.0, 25.0);
        self.rdp_epsilon_factor = sanitize_finite(self.rdp_epsilon_factor, 0.04, 0.01, 0.15);

        // Campi introdotti dalla vista avanzata: NaN e infiniti vengono riportati ai default.
        self.one_euro_beta = sanitize_finite(self.one_euro_beta, 0.04, 0.0, 1.0);
        self.stylus_lift_off_cutoff =
            sanitize_finite(self.stylus_lift_off_cutoff, 0.045, 0.01, 0.20);

        // Strumenti gomma e puntatore laser: default e range coerenti con la UI.
        self.eraser_radius = sanitize_finite(self.eraser_radius, 16.0, 4.0, 64.0);
        self.laser_width = sanitize_finite(self.laser_width, default_laser_width(), 1.5, 24.0);

        // Il preset base è la rappresentazione accessibile della curva tecnica: i due
        // valori devono restare coerenti anche per i file salvati da versioni precedenti.
        self.stylus_sensitivity = StylusSensitivity::from_curve(self.pressure_curve);

        // Invariante isteresi: la soglia di distacco non può superare quella di contatto.
        if self.stylus_lift_off_cutoff > self.min_contact_pressure {
            self.stylus_lift_off_cutoff = self.min_contact_pressure;
        }

        for (id, _, _, def) in Self::SHORTCUT_SPECS {
            self.shortcuts
                .entry(id.to_string())
                .or_insert_with(|| def.to_string());
        }
    }

    /// Imposta il preset di sensibilità base allineando internamente la curva di pressione.
    pub fn set_stylus_sensitivity(&mut self, sensitivity: StylusSensitivity) {
        self.stylus_sensitivity = sensitivity;
        self.pressure_curve = sensitivity.curve();
    }

    /// Imposta la curva di pressione tecnica allineando il preset di sensibilità base.
    pub fn set_pressure_curve(&mut self, curve: PressureCurve) {
        self.pressure_curve = curve;
        self.stylus_sensitivity = StylusSensitivity::from_curve(curve);
    }

    /// Allinea i campi strumento duplicati a [`AppPreferences`], che è la fonte
    /// operativa applicata dal canvas all'avvio.
    pub fn sync_tool_fields_from_preferences(&mut self, prefs: &AppPreferences) {
        self.eraser_mode = prefs.eraser_mode;
        self.eraser_radius = prefs.eraser_radius;
        self.laser_width = prefs.laser_width;
    }

    /// Salva le impostazioni atomicamente usando un file temporaneo indicizzato dal PID e da un contatore.
    pub fn save_atomic(&self, path: &Path) -> Result<(), std::io::Error> {
        // Serializza una copia sanitizzata: valori non finiti diventerebbero `null`
        // in JSON e renderebbero il file illeggibile al riavvio successivo.
        let mut sanitized = self.clone();
        sanitized.sanitize();
        let json = serde_json::to_string_pretty(&sanitized).map_err(std::io::Error::other)?;
        write_file_atomic(path, json.as_bytes())
    }

    /// Carica le impostazioni dal percorso specificato con fallback automatico ai valori predefiniti.
    pub fn load_or_default(path: &Path) -> Self {
        if let Ok(content) = std::fs::read_to_string(path) {
            if let Ok(mut settings) = serde_json::from_str::<Self>(&content) {
                settings.sanitize();
                return settings;
            }
        }
        Self::default()
    }

    /// Carica le impostazioni dal percorso standard.
    pub fn load() -> Self {
        Self::load_or_default(&Self::config_path())
    }

    /// Salva le impostazioni nel percorso standard.
    pub fn save(&self) -> Result<(), std::io::Error> {
        self.save_atomic(&Self::config_path())
    }
}
