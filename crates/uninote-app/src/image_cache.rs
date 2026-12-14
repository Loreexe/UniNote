//! Gestore di cache in memoria LRU per superfici raster Cairo (`ImageSurface`).
//!
//! Fornisce accesso ad altissima frequenza (120 Hz) alle immagini decodificate
//! associate agli `ImageItem`, memorizzate tramite digest SHA-256 e indicizzate per asset_hash.

use cairo::ImageSurface;
use gtk4::gdk;
use gtk4::gdk::prelude::TextureExt;
use gtk4::glib;
use std::cell::RefCell;
use std::collections::{BTreeMap, HashMap};
use std::io::Cursor;
use std::rc::Rc;
use std::time::{Duration, Instant};
use uninote_storage::DocumentStore;

/// Dimensione massima consentita per lato di un'immagine decodificata.
pub const MAX_IMAGE_DIMENSION: u32 = 8192;
/// Numero massimo di pixel totali di un'immagine decodificata (16 MP circa).
pub const MAX_IMAGE_PIXELS: u64 = 16_777_216;
/// Dimensione massima in byte del payload compresso di un asset immagine.
pub const MAX_IMAGE_BYTES: usize = 64 * 1024 * 1024;
/// Budget predefinito di memoria per le superfici decodificate in cache.
pub const DEFAULT_MAX_MEMORY_BYTES: usize = 128 * 1024 * 1024;
/// Durata della cache negativa per asset mancanti/corrotti.
pub const NEGATIVE_CACHE_TTL: Duration = Duration::from_secs(10);
const MAX_NEGATIVE_ENTRIES: usize = 256;
const PNG_MAGIC: &[u8; 8] = b"\x89PNG\r\n\x1a\n";

/// Voce singola memorizzata nella cache delle immagini.
pub struct ImageCacheEntry {
    /// Superficie raster Cairo pre-decodificata in memoria.
    pub surface: ImageSurface,
    /// Larghezza originale in pixel.
    pub width: u32,
    /// Altezza originale in pixel.
    pub height: u32,
    /// Timestamp dell'ultimo accesso per ordinamento LRU.
    pub last_accessed: Instant,
    /// Contatore sequenziale di accessi per LRU deterministico.
    pub access_seq: u64,
}

fn surface_bytes(surface: &ImageSurface) -> usize {
    let stride = surface.stride().max(0) as usize;
    let height = surface.height().max(0) as usize;
    stride.saturating_mul(height)
}

fn entry_bytes(entry: &ImageCacheEntry) -> usize {
    surface_bytes(&entry.surface)
}

fn validate_dimensions(width: u32, height: u32) -> Result<(), String> {
    if width == 0 || height == 0 {
        return Err("Dimensioni immagine non valide".to_string());
    }
    if width > MAX_IMAGE_DIMENSION || height > MAX_IMAGE_DIMENSION {
        return Err(format!(
            "Immagine troppo grande: {}x{} (max {} per lato)",
            width, height, MAX_IMAGE_DIMENSION
        ));
    }
    let pixels = u64::from(width).saturating_mul(u64::from(height));
    if pixels > MAX_IMAGE_PIXELS {
        return Err(format!(
            "Immagine troppo grande: {} pixel (max {})",
            pixels, MAX_IMAGE_PIXELS
        ));
    }
    Ok(())
}

/// Estrae le dimensioni dall'header IHDR PNG senza decodificare i pixel.
fn png_dimensions(bytes: &[u8]) -> Option<(u32, u32)> {
    if bytes.len() < 24 || &bytes[0..8] != PNG_MAGIC || &bytes[12..16] != b"IHDR" {
        return None;
    }
    let width = u32::from_be_bytes([bytes[16], bytes[17], bytes[18], bytes[19]]);
    let height = u32::from_be_bytes([bytes[20], bytes[21], bytes[22], bytes[23]]);
    Some((width, height))
}

/// Gestore della cache in memoria per immagini decodificate.
pub struct ImageCacheManager {
    /// Mappa hash SHA-256 -> Voce cache.
    entries: HashMap<String, ImageCacheEntry>,
    /// Indice ordinato access_seq -> hash per eviction LRU O(1).
    order: BTreeMap<u64, String>,
    /// Numero massimo di immagini mantenute simultaneamente in RAM (default: 64).
    max_entries: usize,
    /// Budget massimo in byte delle superfici memorizzate.
    max_memory_bytes: usize,
    /// Byte attualmente occupati dalle superfici in cache.
    bytes_used: usize,
    /// Contatore progressivo per LRU.
    seq_counter: u64,
    /// Cache negativa: hash -> istante dell'ultimo tentativo fallito.
    negative: HashMap<String, Instant>,
    /// Contatore diagnostico dei tentativi di lettura dal DocumentStore.
    store_load_attempts: u64,
}

impl Default for ImageCacheManager {
    fn default() -> Self {
        Self::new(64)
    }
}

impl ImageCacheManager {
    /// Crea un nuovo gestore di cache con limite specificato di elementi.
    pub fn new(max_entries: usize) -> Self {
        Self::new_with_memory_budget(max_entries, DEFAULT_MAX_MEMORY_BYTES)
    }

    /// Crea un gestore con limite di voci e budget di memoria in byte.
    pub fn new_with_memory_budget(max_entries: usize, max_memory_bytes: usize) -> Self {
        Self {
            entries: HashMap::new(),
            order: BTreeMap::new(),
            max_entries: max_entries.max(4),
            max_memory_bytes: max_memory_bytes.max(1),
            bytes_used: 0,
            seq_counter: 0,
            negative: HashMap::new(),
            store_load_attempts: 0,
        }
    }

    /// Restituisce la superficie associata a un determinato hash se presente in cache.
    pub fn get(&mut self, hash: &str) -> Option<ImageSurface> {
        self.seq_counter = self.seq_counter.wrapping_add(1);
        let seq = self.seq_counter;
        let hash_owned = hash.to_string();
        if let Some(entry) = self.entries.get_mut(hash) {
            let old_seq = entry.access_seq;
            entry.last_accessed = Instant::now();
            entry.access_seq = seq;
            self.order.remove(&old_seq);
            self.order.insert(seq, hash_owned);
            Some(entry.surface.clone())
        } else {
            None
        }
    }

    /// Restituisce il riferimento immutabile alla voce della cache se presente.
    pub fn get_entry(&mut self, hash: &str) -> Option<&ImageCacheEntry> {
        self.seq_counter = self.seq_counter.wrapping_add(1);
        let seq = self.seq_counter;
        let hash_owned = hash.to_string();
        if let Some(entry) = self.entries.get_mut(hash) {
            let old_seq = entry.access_seq;
            entry.last_accessed = Instant::now();
            entry.access_seq = seq;
            self.order.remove(&old_seq);
            self.order.insert(seq, hash_owned);
            self.entries.get(hash)
        } else {
            None
        }
    }

    /// Restituisce le dimensioni (width, height) dell'immagine indicizzata se presente.
    pub fn get_dimensions(&mut self, hash: &str) -> Option<(u32, u32)> {
        self.get_entry(hash).map(|e| (e.width, e.height))
    }

    /// Verifica la presenza di un determinato hash in cache senza alterare l'ordine LRU.
    pub fn contains(&self, hash: &str) -> bool {
        self.entries.contains_key(hash)
    }

    /// Byte attualmente occupati dalle superfici memorizzate.
    pub fn bytes_used(&self) -> usize {
        self.bytes_used
    }

    /// Budget massimo di memoria configurato.
    pub fn max_memory_bytes(&self) -> usize {
        self.max_memory_bytes
    }

    /// Numero di tentativi di caricamento eseguiti verso il DocumentStore.
    pub fn store_load_count(&self) -> u64 {
        self.store_load_attempts
    }

    /// Indica se l'hash è presente nella cache negativa ed è ancora valido.
    pub fn is_negative_cached(&mut self, hash: &str) -> bool {
        if let Some(ts) = self.negative.get(hash).copied() {
            if ts.elapsed() < NEGATIVE_CACHE_TTL {
                return true;
            }
            self.negative.remove(hash);
        }
        false
    }

    /// Inserisce una superficie già creata associandola al digest hash.
    pub fn insert(
        &mut self,
        hash: impl Into<String>,
        surface: ImageSurface,
        width: u32,
        height: u32,
    ) {
        let hash = hash.into();
        self.negative.remove(&hash);
        let new_bytes = surface_bytes(&surface);
        if new_bytes > self.max_memory_bytes {
            // L'immagine non entra nel budget: non deve svuotare la cache esistente.
            return;
        }
        if let Some(old) = self.entries.remove(&hash) {
            self.bytes_used = self.bytes_used.saturating_sub(entry_bytes(&old));
            self.order.remove(&old.access_seq);
        }
        while !self.entries.is_empty()
            && (self.entries.len() >= self.max_entries
                || self.bytes_used.saturating_add(new_bytes) > self.max_memory_bytes)
        {
            if !self.evict_lru_internal() {
                break;
            }
        }
        self.seq_counter = self.seq_counter.wrapping_add(1);
        let seq = self.seq_counter;
        let entry = ImageCacheEntry {
            surface,
            width,
            height,
            last_accessed: Instant::now(),
            access_seq: seq,
        };
        self.bytes_used = self.bytes_used.saturating_add(new_bytes);
        self.order.insert(seq, hash.clone());
        self.entries.insert(hash, entry);
    }

    /// Decodifica byte PNG e inserisce la superficie risultante nella cache.
    pub fn insert_from_png_bytes(
        &mut self,
        hash: impl Into<String>,
        png_bytes: &[u8],
    ) -> Result<ImageSurface, String> {
        let hash_str = hash.into();
        if png_bytes.len() > MAX_IMAGE_BYTES {
            return Err(format!(
                "Asset immagine troppo grande: {} byte (max {})",
                png_bytes.len(),
                MAX_IMAGE_BYTES
            ));
        }
        if let Some((w, h)) = png_dimensions(png_bytes) {
            validate_dimensions(w, h)?;
        }
        let mut cursor = Cursor::new(png_bytes);
        let surface = ImageSurface::create_from_png(&mut cursor)
            .map_err(|e| format!("Errore decodifica PNG Cairo: {:?}", e))?;
        let w = surface.width() as u32;
        let h = surface.height() as u32;
        validate_dimensions(w, h)?;
        let surface_clone = surface.clone();
        self.insert(hash_str, surface, w, h);
        Ok(surface_clone)
    }

    /// Decodifica byte immagine multi-formato (PNG nativo, JPEG, WebP, BMP, TIFF) e inserisce in cache.
    pub fn insert_from_bytes(
        &mut self,
        hash: impl Into<String>,
        raw_bytes: &[u8],
    ) -> Result<ImageSurface, String> {
        let hash_str = hash.into();
        if raw_bytes.len() > MAX_IMAGE_BYTES {
            return Err(format!(
                "Asset immagine troppo grande: {} byte (max {})",
                raw_bytes.len(),
                MAX_IMAGE_BYTES
            ));
        }
        if let Some((w, h)) = png_dimensions(raw_bytes) {
            validate_dimensions(w, h)?;
            // PNG valido con header nei limiti: decodifica diretta.
            let mut cursor = Cursor::new(raw_bytes);
            let surface = ImageSurface::create_from_png(&mut cursor)
                .map_err(|e| format!("Errore decodifica PNG Cairo: {:?}", e))?;
            let sw = surface.width() as u32;
            let sh = surface.height() as u32;
            validate_dimensions(sw, sh)?;
            let surface_clone = surface.clone();
            self.insert(hash_str, surface, sw, sh);
            return Ok(surface_clone);
        }

        // Fallback multi-formato tramite GDK Texture
        let glib_bytes = glib::Bytes::from(raw_bytes);
        let texture = gdk::Texture::from_bytes(&glib_bytes)
            .map_err(|_| "Formato immagine non supportato o byte non decodificabili".to_string())?;
        let tw = texture.width() as u32;
        let th = texture.height() as u32;
        validate_dimensions(tw, th)?;
        let png_bytes = texture.save_to_png_bytes();
        if png_bytes.is_empty() {
            return Err("Formato immagine non supportato o byte non decodificabili".to_string());
        }
        let mut cursor = Cursor::new(&png_bytes);
        let surface = ImageSurface::create_from_png(&mut cursor)
            .map_err(|e| format!("Errore decodifica immagine GDK: {:?}", e))?;
        let w = surface.width() as u32;
        let h = surface.height() as u32;
        validate_dimensions(w, h)?;
        let surface_clone = surface.clone();
        self.insert(hash_str, surface, w, h);
        Ok(surface_clone)
    }

    /// Carica un asset dal database SQLite se mancante in memoria e lo inserisce nella cache.
    pub fn get_or_load_from_store(
        &mut self,
        hash: &str,
        store: &DocumentStore,
    ) -> Option<ImageSurface> {
        if let Some(surf) = self.get(hash) {
            return Some(surf);
        }
        if self.is_negative_cached(hash) {
            return None;
        }
        self.store_load_attempts = self.store_load_attempts.saturating_add(1);
        let loaded = match store.load_asset(hash) {
            Ok(Some(bytes)) => self.insert_from_bytes(hash.to_string(), &bytes),
            _ => Err("Asset non trovato nello store".to_string()),
        };
        match loaded {
            Ok(surf) => Some(surf),
            Err(_) => {
                self.mark_negative(hash);
                None
            }
        }
    }

    /// Registra un esito fallito nella cache negativa limitata.
    pub fn mark_negative(&mut self, hash: &str) {
        self.negative
            .retain(|_, ts| ts.elapsed() < NEGATIVE_CACHE_TTL);
        if self.negative.len() >= MAX_NEGATIVE_ENTRIES && !self.negative.contains_key(hash) {
            self.negative.clear();
        }
        self.negative.insert(hash.to_string(), Instant::now());
    }

    /// Invalida sia la cache positiva sia quella negativa per un hash.
    pub fn invalidate(&mut self, hash: &str) {
        self.negative.remove(hash);
        if let Some(old) = self.entries.remove(hash) {
            self.bytes_used = self.bytes_used.saturating_sub(entry_bytes(&old));
            self.order.remove(&old.access_seq);
        }
    }

    /// Rimuove la voce usata meno di recente (LRU) per liberare memoria.
    pub fn evict_lru(&mut self) {
        let _ = self.evict_lru_internal();
    }

    fn evict_lru_internal(&mut self) -> bool {
        while let Some((_seq, key)) = self.order.pop_first() {
            if let Some(entry) = self.entries.remove(&key) {
                self.bytes_used = self.bytes_used.saturating_sub(entry_bytes(&entry));
                return true;
            }
        }
        if let Some(oldest_key) = self
            .entries
            .iter()
            .min_by_key(|(_, entry)| entry.access_seq)
            .map(|(k, _)| k.clone())
        {
            if let Some(entry) = self.entries.remove(&oldest_key) {
                self.bytes_used = self.bytes_used.saturating_sub(entry_bytes(&entry));
                self.order.remove(&entry.access_seq);
                return true;
            }
        }
        false
    }

    /// Svuota completamente la cache in memoria (positiva e negativa).
    pub fn clear(&mut self) {
        self.entries.clear();
        self.order.clear();
        self.bytes_used = 0;
        self.negative.clear();
    }

    /// Numero di immagini attualmente memorizzate in cache.
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// Indica se la cache è vuota.
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }
}

thread_local! {
    /// Istanza globale della cache immagini confinata al thread UI corrente.
    static GLOBAL_IMAGE_CACHE: Rc<RefCell<ImageCacheManager>> = Rc::new(RefCell::new(ImageCacheManager::default()));
}

/// Restituisce il gestore globale thread-local della cache immagini per il thread UI corrente.
pub fn get_global_image_cache() -> Rc<RefCell<ImageCacheManager>> {
    GLOBAL_IMAGE_CACHE.with(|cache| cache.clone())
}
