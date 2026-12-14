//! Architettura a doppio livello di cache Cairo per il rendering e l'esportazione di documenti PDF.
//!
//! # Architettura a Doppio Livello (Dual-Tier Cairo Cache)
//!
//! - **Livello 1 (Fast Path Raster - 120Hz Blit)**:
//!   - Mantiene in memoria una superficie raster `cairo::ImageSurface` pre-renderizzata
//!     a risoluzione 2x HiDPI (ARgb32) per le pagine PDF visibili.
//!   - Durante il pan e il pinch-to-zoom continuo a 120Hz, `canvas.rs` esegue un semplice
//!     blit di memoria con filtro bilineare:
//!     `cr.set_source_surface(&surface, 0.0, 0.0); cr.paint();`
//!     Tempo di esecuzione misurato: < 200 µs (anziché 15-50 ms di un render vettoriale completo).
//!   - Gestione memoria: le superfici raster sono soggette a sfratto LRU (Least Recently Used)
//!     con doppio limite: numero di superfici (default: 8) e budget di byte (default: 256 MiB).
//!
//! - **Livello 2 (Metadati e backend PDF)**:
//!   - Mantiene una cache dei documenti aperti nel backend di piattaforma
//!     (`poppler::PopplerDocument` su Unix, Pdfium su Windows).
//!   - Al termine delle gesture (at rest), se il fattore di zoom è elevato (> 2x), il gestore
//!     rigenera la superficie raster alla risoluzione nativa per la massima nitidezza.
//!   - Durante l'esportazione PDF (`cairo::PdfSurface`), il backend disegna la pagina originale
//!     nel contesto (`render_for_printing` su Poppler, bitmap su Pdfium).

use crate::pdf_source::{
    canonical_source_path, default_pdf_source, file_stamp, FileStamp, PdfSource, MAX_RASTER_PIXELS,
};
use cairo::ImageSurface;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::Instant;

/// Identificativo univoco di una specifica pagina PDF in cache.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct PdfPageKey {
    /// Percorso canonico al file PDF sorgente.
    pub source_path: PathBuf,
    /// Indice a base zero della pagina.
    pub page_index: usize,
}

impl PdfPageKey {
    pub fn new(source_path: impl Into<PathBuf>, page_index: usize) -> Self {
        let source_path = canonical_source_path(&source_path.into());
        Self {
            source_path,
            page_index,
        }
    }
}

/// Voce della cache raster di Livello 1 (`ImageSurface`).
pub struct RasterCacheEntry {
    /// Superficie Cairo raster pre-renderizzata in memoria.
    pub surface: ImageSurface,
    /// Larghezza originaria in punti tipografici (pt).
    pub width_pt: f64,
    /// Altezza originaria in punti tipografici (pt).
    pub height_pt: f64,
    /// Fattore di sovracampionamento con cui è stata generata la superficie (es. 2.0 per 2x HiDPI).
    pub scale: f64,
    /// Timestamp dell'ultimo accesso per ordinamento LRU.
    pub last_accessed: Instant,
    /// Contatore sequenziale di accessi per ordinamento LRU deterministico.
    pub access_seq: u64,
    /// Impronta del file al momento della rasterizzazione (invalida la voce se cambia).
    pub file_stamp: Option<FileStamp>,
}

/// Errori restituibili dalle operazioni di caching e rendering PDF.
#[derive(Debug, Clone)]
pub enum PdfCacheError {
    /// File PDF non trovato o inaccessibile.
    FileNotFound(PathBuf),
    /// Errore emesso dal backend PDF (Poppler su Unix, Pdfium su Windows).
    BackendError(String),
    /// Indice di pagina richiesto non valido.
    PageNotFound {
        page_index: usize,
        total_pages: usize,
    },
    /// Errore interno della libreria Cairo (allocazione o stato surface).
    CairoError(String),
    /// Dimensioni della pagina non valide o pari a zero.
    InvalidDimensions { width: f64, height: f64 },
}

impl std::fmt::Display for PdfCacheError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::FileNotFound(p) => write!(f, "File PDF non trovato: {}", p.display()),
            Self::BackendError(e) => write!(f, "Errore backend PDF: {}", e),
            Self::PageNotFound {
                page_index,
                total_pages,
            } => {
                write!(
                    f,
                    "Pagina {} non trovata (totale: {})",
                    page_index, total_pages
                )
            }
            Self::CairoError(e) => write!(f, "Errore Cairo: {}", e),
            Self::InvalidDimensions { width, height } => {
                write!(f, "Dimensioni pagina non valide: {}x{}", width, height)
            }
        }
    }
}

impl std::error::Error for PdfCacheError {}

impl From<cairo::Error> for PdfCacheError {
    fn from(err: cairo::Error) -> Self {
        Self::CairoError(format!("{:?}", err))
    }
}

/// Parametri di configurazione del `PdfCacheManager`.
#[derive(Debug, Clone)]
pub struct PdfCacheConfig {
    /// Fattore di sovracampionamento HiDPI predefinito (default: 2.0).
    pub default_hidpi_scale: f64,
    /// Numero massimo di superfici raster mantenute contemporaneamente in cache LRU (default: 8).
    pub max_raster_surfaces: usize,
    /// Budget massimo in byte per le superfici raster in cache (default: 256 MiB).
    pub max_raster_bytes: usize,
    /// Numero massimo di documenti PDF mantenuti aperti dal backend (default: 4).
    pub max_vector_docs: usize,
}

/// Budget predefinito della cache raster (256 MiB): consente il 10x su A4 (~200 MiB)
/// mantenendo un tetto esplicito alla memoria.
pub const DEFAULT_MAX_RASTER_BYTES: usize = 256 * 1024 * 1024;

impl Default for PdfCacheConfig {
    fn default() -> Self {
        Self {
            default_hidpi_scale: 2.0,
            max_raster_surfaces: 8,
            max_raster_bytes: DEFAULT_MAX_RASTER_BYTES,
            max_vector_docs: 4,
        }
    }
}

/// Esito di un'operazione di prefetch pagine.
#[derive(Debug, Default)]
pub struct PrefetchReport {
    /// Pagine effettivamente rasterizzate e inserite in cache.
    pub rendered: Vec<usize>,
    /// Pagine saltate (duplicati, fuori range o capacità cache esaurita).
    pub skipped: Vec<usize>,
    /// Errori riscontrati per pagina.
    pub errors: Vec<(usize, PdfCacheError)>,
}

/// Gestore centrale a doppio livello per il caching di documenti PDF.
pub struct PdfCacheManager {
    config: PdfCacheConfig,
    /// Livello 1: Cache raster in memoria (chiave: percorso + indice pagina).
    raster_cache: HashMap<PdfPageKey, RasterCacheEntry>,
    /// Livello 2: backend PDF (Poppler su Unix, Pdfium su Windows).
    source: Box<dyn PdfSource>,
    /// Contatore sequenziale di accessi per LRU deterministico.
    access_counter: u64,
}

impl PdfCacheManager {
    /// Crea un nuovo `PdfCacheManager` con configurazione personalizzata.
    pub fn new(mut config: PdfCacheConfig) -> Self {
        // Normalizza la scala HiDPI predefinita: valori non finiti o fuori range
        // potrebbero richiedere allocazioni raster enormi.
        if !config.default_hidpi_scale.is_finite() || config.default_hidpi_scale <= 0.0 {
            config.default_hidpi_scale = 2.0;
        } else {
            config.default_hidpi_scale = config.default_hidpi_scale.clamp(1.0, 10.0);
        }
        let source = default_pdf_source(config.max_vector_docs);
        Self {
            config,
            raster_cache: HashMap::new(),
            source,
            access_counter: 0,
        }
    }

    fn key_with_stamp(source_path: &Path, page_index: usize) -> (PdfPageKey, Option<FileStamp>) {
        let key = PdfPageKey::new(source_path, page_index);
        let stamp = file_stamp(&key.source_path);
        (key, stamp)
    }

    fn touch_entry(entry: &mut RasterCacheEntry, access_counter: &mut u64) {
        *access_counter = access_counter.saturating_add(1);
        entry.last_accessed = Instant::now();
        entry.access_seq = *access_counter;
    }

    /// Configurazione ottimale per display Wayland a 120Hz.
    pub fn default_120hz() -> Self {
        Self::new(PdfCacheConfig::default())
    }

    /// Riferimento alla configurazione attiva.
    pub fn config(&self) -> &PdfCacheConfig {
        &self.config
    }

    // =========================================================================
    // LIVELLO 1: Fast Path Raster (120Hz Blit)
    // =========================================================================

    /// [Fast Path 120Hz]: Restituisce la superficie raster pre-renderizzata a 2x HiDPI
    /// per la pagina specificata. Se non è presente in cache, viene rasterizzata
    /// istantaneamente e memorizzata con evizione LRU automatica.
    ///
    /// Il valore restituito è un clone leggero `cairo::ImageSurface` (reference increment < 5ns)
    /// pronto per essere blittato nel contesto di disegno GTK.
    pub fn get_or_render_raster(
        &mut self,
        source_path: &Path,
        page_index: usize,
    ) -> Result<ImageSurface, PdfCacheError> {
        let (key, stamp) = Self::key_with_stamp(source_path, page_index);

        if self.raster_cache.contains_key(&key) {
            let matches = self
                .raster_cache
                .get(&key)
                .map(|entry| entry.file_stamp == stamp)
                .unwrap_or(false);
            if matches {
                if let Some(entry) = self.raster_cache.get_mut(&key) {
                    Self::touch_entry(entry, &mut self.access_counter);
                    return Ok(entry.surface.clone());
                }
            } else {
                // File modificato/sovrascritto: invalida la superficie stantia.
                self.raster_cache.remove(&key);
            }
        }

        // Cache miss: renderizza la pagina e memorizza in Livello 1
        self.render_page_raster(source_path, page_index, self.config.default_hidpi_scale)
    }

    /// Verifica se una superficie raster è già presente in cache senza forzarne il rendering.
    pub fn get_raster_if_cached(
        &mut self,
        source_path: &Path,
        page_index: usize,
    ) -> Option<ImageSurface> {
        let (key, stamp) = Self::key_with_stamp(source_path, page_index);
        let matches = self
            .raster_cache
            .get(&key)
            .map(|entry| entry.file_stamp == stamp)
            .unwrap_or(false);
        if !matches {
            if self.raster_cache.contains_key(&key) {
                self.raster_cache.remove(&key);
            }
            return None;
        }
        if let Some(entry) = self.raster_cache.get_mut(&key) {
            Self::touch_entry(entry, &mut self.access_counter);
            Some(entry.surface.clone())
        } else {
            None
        }
    }

    /// [Sharpness at Rest]: Aggiorna la scala di rendering raster per una pagina specifica
    /// quando l'utente si ferma su un fattore di zoom elevato (es. 3.0x - 4.0x).
    pub fn update_raster_scale(
        &mut self,
        source_path: &Path,
        page_index: usize,
        target_scale: f64,
    ) -> Result<ImageSurface, PdfCacheError> {
        let clamped_scale = if target_scale.is_finite() {
            target_scale.clamp(1.0, 10.0)
        } else {
            1.0
        };
        let (key, stamp) = Self::key_with_stamp(source_path, page_index);

        // Limita la scala effettiva al massimo che entra nel budget di memoria: così ad alto
        // zoom una superficie troppo grande non viene ri-rasterizzata a ogni frame senza cache.
        self.ensure_page(&key.source_path, page_index)?;
        let (w_pt, h_pt) = self
            .source
            .page_size_pt(&key.source_path, page_index)
            .map_err(PdfCacheError::BackendError)?;
        let budget_scale = self.max_scale_for_budget(w_pt, h_pt);
        let effective_scale = if budget_scale > 0.0 {
            clamped_scale.min(budget_scale)
        } else {
            clamped_scale
        };
        let effective_scale = if effective_scale.is_finite() && effective_scale > 0.0 {
            effective_scale
        } else {
            clamped_scale
        };

        // Se in cache esiste già una superficie alla stessa scala o superiore,
        // riutilizzarla evita rasterizzazioni ridondanti (e mantiene la nitidezza).
        let stale = self
            .raster_cache
            .get(&key)
            .map(|entry| entry.file_stamp != stamp)
            .unwrap_or(false);
        if stale {
            self.raster_cache.remove(&key);
        }
        if let Some(entry) = self.raster_cache.get_mut(&key) {
            if entry.scale + 1e-9 >= effective_scale {
                Self::touch_entry(entry, &mut self.access_counter);
                return Ok(entry.surface.clone());
            }
        }

        self.render_page_raster(&key.source_path, page_index, effective_scale)
    }

    /// Massima scala rasterizzabile entrando nel budget byte della cache per una pagina
    /// di dimensioni `w_pt × h_pt` (ARgb32 = 4 byte/pixel, margine di sicurezza per stride/ceil).
    fn max_scale_for_budget(&self, w_pt: f64, h_pt: f64) -> f64 {
        if self.config.max_raster_bytes == 0 || !w_pt.is_finite() || !h_pt.is_finite() {
            return 0.0;
        }
        if w_pt <= 0.0 || h_pt <= 0.0 {
            return 0.0;
        }
        let bytes_at_1x = w_pt * h_pt * 4.0;
        if !bytes_at_1x.is_finite() || bytes_at_1x <= 0.0 {
            return 0.0;
        }
        let byte_limit = ((self.config.max_raster_bytes as f64) / bytes_at_1x).sqrt();
        let page_area = w_pt * h_pt;
        let pixel_limit = if page_area.is_finite() && page_area > 0.0 {
            ((MAX_RASTER_PIXELS as f64) / page_area).sqrt()
        } else {
            0.0
        };
        (byte_limit.min(pixel_limit) * 0.98).max(0.01)
    }

    /// Verifica che il file esista e che l'indice di pagina sia valido per il documento.
    fn ensure_page(&self, source_path: &Path, page_index: usize) -> Result<(), PdfCacheError> {
        if !source_path.is_file() {
            return Err(PdfCacheError::FileNotFound(source_path.to_path_buf()));
        }
        let total_pages = self
            .source
            .page_count(source_path)
            .map_err(PdfCacheError::BackendError)?;
        if page_index >= total_pages {
            return Err(PdfCacheError::PageNotFound {
                page_index,
                total_pages,
            });
        }
        Ok(())
    }

    /// Renderizza internamente la pagina PDF alla scala specificata e la inserisce in cache.
    fn render_page_raster(
        &mut self,
        source_path: &Path,
        page_index: usize,
        scale: f64,
    ) -> Result<ImageSurface, PdfCacheError> {
        let key = PdfPageKey::new(source_path, page_index);
        let stamp = file_stamp(&key.source_path);
        self.ensure_page(&key.source_path, page_index)?;
        let (w_pt, h_pt) = self
            .source
            .page_size_pt(&key.source_path, page_index)
            .map_err(PdfCacheError::BackendError)?;
        if w_pt <= 0.0 || h_pt <= 0.0 || !w_pt.is_finite() || !h_pt.is_finite() {
            return Err(PdfCacheError::InvalidDimensions {
                width: w_pt,
                height: h_pt,
            });
        }
        if !scale.is_finite() || scale <= 0.0 {
            return Err(PdfCacheError::CairoError(
                "scala di rendering non valida".to_string(),
            ));
        }

        // Limita la scala al budget di pixel per superficie, evitando allocazioni enormi.
        let page_area = w_pt * h_pt;
        let pixel_limit = ((MAX_RASTER_PIXELS as f64) / page_area).sqrt();
        if pixel_limit.is_finite() && pixel_limit < 1.0 {
            return Err(PdfCacheError::InvalidDimensions {
                width: w_pt,
                height: h_pt,
            });
        }
        let effective_scale = if pixel_limit.is_finite() {
            scale.min(pixel_limit * 0.98)
        } else {
            scale
        };

        let (surface, w_pt, h_pt) = self
            .source
            .render_page_surface(&key.source_path, page_index, effective_scale)
            .map_err(PdfCacheError::BackendError)?;

        if w_pt <= 0.0 || h_pt <= 0.0 {
            return Err(PdfCacheError::InvalidDimensions {
                width: w_pt,
                height: h_pt,
            });
        }

        // Elimina eventuali voci stantie dello stesso file (versione precedente).
        self.raster_cache
            .retain(|k, e| k.source_path != key.source_path || e.file_stamp == stamp);

        let new_bytes = Self::raster_surface_bytes(&surface);

        // Cache disabilitata o singola superficie più grande del budget:
        // restituiamo la superficie al chiamante senza inserirla in cache,
        // così da non sforare mai il limite di memoria configurato.
        if self.config.max_raster_surfaces == 0 || new_bytes > self.config.max_raster_bytes {
            return Ok(surface);
        }

        // Rimuove l'eventuale voce con la stessa chiave prima di calcolare
        // l'eviction: un aggiornamento non deve espellere pagine estranee.
        self.raster_cache.remove(&key);

        // Evizione LRU finché count e budget byte non consentono la nuova voce.
        while !self.raster_cache.is_empty()
            && (self.raster_cache.len() + 1 > self.config.max_raster_surfaces
                || self
                    .estimated_raster_memory_bytes()
                    .saturating_add(new_bytes)
                    > self.config.max_raster_bytes)
        {
            self.evict_lru_raster();
        }

        self.access_counter += 1;
        let entry = RasterCacheEntry {
            surface: surface.clone(),
            width_pt: w_pt,
            height_pt: h_pt,
            scale: effective_scale,
            last_accessed: Instant::now(),
            access_seq: self.access_counter,
            file_stamp: stamp,
        };

        self.raster_cache.insert(key, entry);
        Ok(surface)
    }

    /// Dimensione in byte di una superficie raster ARgb32 basata sulle dimensioni reali.
    fn raster_surface_bytes(surface: &ImageSurface) -> usize {
        let width = surface.width().max(0) as usize;
        let height = surface.height().max(0) as usize;
        let stride = surface.stride().max(0) as usize;
        let row_bytes = if stride > 0 {
            stride
        } else {
            width.saturating_mul(4)
        };
        row_bytes.saturating_mul(height)
    }

    /// Sfratto LRU: rimuove la singola superficie meno recentemente utilizzata.
    fn evict_lru_raster(&mut self) {
        let oldest_key = self
            .raster_cache
            .iter()
            .min_by_key(|(_, entry)| entry.access_seq)
            .map(|(key, _)| key.clone());

        if let Some(key) = oldest_key {
            self.raster_cache.remove(&key);
        }
    }

    // =========================================================================
    // LIVELLO 2: Metadati e backend PDF
    // =========================================================================

    /// Restituisce le dimensioni native (pt) di una pagina PDF.
    pub fn get_page_size(
        &mut self,
        source_path: &Path,
        page_index: usize,
    ) -> Result<(f64, f64), PdfCacheError> {
        self.ensure_page(source_path, page_index)?;
        self.source
            .page_size_pt(source_path, page_index)
            .map_err(PdfCacheError::BackendError)
    }

    /// Restituisce il conteggio totale delle pagine del documento PDF.
    pub fn get_page_count(&mut self, source_path: &Path) -> Result<usize, PdfCacheError> {
        let canonical = canonical_source_path(source_path);
        if !canonical.is_file() {
            return Err(PdfCacheError::FileNotFound(source_path.to_path_buf()));
        }
        self.source
            .page_count(&canonical)
            .map_err(PdfCacheError::BackendError)
    }

    /// Pre-carica in cache (warm-up) una lista di pagine (es. pagina corrente ± 2 adiacenti).
    ///
    /// Non espelle mai pagine già in cache: se la capacità residua è esaurita salta la pagina.
    /// Restituisce l'esito dettagliato (pagine caricate, saltate ed errori).
    pub fn prefetch_pages(&mut self, source_path: &Path, page_indices: &[usize]) -> PrefetchReport {
        let mut report = PrefetchReport::default();
        if page_indices.is_empty() {
            return report;
        }
        let total_pages = match self.get_page_count(source_path) {
            Ok(n) => n,
            Err(err) => {
                for &idx in page_indices {
                    report.errors.push((idx, err.clone()));
                }
                return report;
            }
        };

        let mut seen = Vec::with_capacity(page_indices.len());
        for &idx in page_indices {
            if seen.contains(&idx) {
                continue;
            }
            seen.push(idx);
            if idx >= total_pages {
                report.skipped.push(idx);
                continue;
            }

            let (key, stamp) = Self::key_with_stamp(source_path, idx);
            let stale = self
                .raster_cache
                .get(&key)
                .map(|entry| entry.file_stamp != stamp)
                .unwrap_or(false);
            if stale {
                self.raster_cache.remove(&key);
            } else if let Some(entry) = self.raster_cache.get_mut(&key) {
                Self::touch_entry(entry, &mut self.access_counter);
                continue;
            }

            if self.config.max_raster_surfaces == 0
                || self.raster_cache.len() >= self.config.max_raster_surfaces
                || self.config.max_raster_bytes == 0
            {
                report.skipped.push(idx);
                continue;
            }

            // Stima il costo della nuova superficie: se non entra nel budget residuo,
            // salta il prefetch invece di sfrattare pagine visibili.
            let (w_pt, h_pt) = match self.source.page_size_pt(&key.source_path, idx) {
                Ok(size) => size,
                Err(err) => {
                    report.errors.push((idx, PdfCacheError::BackendError(err)));
                    continue;
                }
            };
            if !w_pt.is_finite() || !h_pt.is_finite() || w_pt <= 0.0 || h_pt <= 0.0 {
                report.errors.push((
                    idx,
                    PdfCacheError::InvalidDimensions {
                        width: w_pt,
                        height: h_pt,
                    },
                ));
                continue;
            }
            let scale = self.config.default_hidpi_scale;
            let px_w = (w_pt * scale).ceil().max(1.0);
            let px_h = (h_pt * scale).ceil().max(1.0);
            if px_w > i32::MAX as f64 || px_h > i32::MAX as f64 {
                report.skipped.push(idx);
                continue;
            }
            let pixels = (px_w as u64).saturating_mul(px_h as u64);
            let estimated_bytes = pixels.saturating_mul(4).min(usize::MAX as u64) as usize;
            let remaining = self
                .config
                .max_raster_bytes
                .saturating_sub(self.estimated_raster_memory_bytes());
            if pixels > MAX_RASTER_PIXELS || estimated_bytes > remaining {
                report.skipped.push(idx);
                continue;
            }

            match self.render_page_raster(source_path, idx, scale) {
                Ok(_) => report.rendered.push(idx),
                Err(err) => report.errors.push((idx, err)),
            }
        }
        report
    }

    /// Svuota completamente la cache raster per liberare memoria RAM.
    pub fn clear_raster_cache(&mut self) {
        self.raster_cache.clear();
    }

    /// Rilascia tutte le risorse in cache (superfici raster e documenti del backend).
    pub fn clear_all(&mut self) {
        self.raster_cache.clear();
        self.source.clear();
    }

    /// Restituisce la memoria stimata occupata dalle superfici raster in byte,
    /// calcolata sulle dimensioni reali delle superfici Cairo.
    pub fn estimated_raster_memory_bytes(&self) -> usize {
        self.raster_cache
            .values()
            .map(|entry| Self::raster_surface_bytes(&entry.surface))
            .fold(0usize, usize::saturating_add)
    }

    /// Restituisce il numero di superfici attualmente residenti in cache raster.
    pub fn cached_surface_count(&self) -> usize {
        self.raster_cache.len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use cairo::Format;
    use std::cell::Cell;
    use std::rc::Rc;
    use std::sync::atomic::{AtomicU64, Ordering};

    static MOCK_FILE_COUNTER: AtomicU64 = AtomicU64::new(0);

    fn mock_pdf_file() -> PathBuf {
        let id = MOCK_FILE_COUNTER.fetch_add(1, Ordering::SeqCst);
        let mut path = std::env::temp_dir();
        path.push(format!(
            "uninote_mock_pdf_cache_{}_{}.pdf",
            std::process::id(),
            id
        ));
        std::fs::write(&path, b"mock pdf").expect("crea file mock");
        path
    }

    /// Backend PDF finto usato per verificare il numero di rasterizzazioni
    /// senza dipendere da file o da Poppler nelle prove unitarie.
    struct MockPdfSource {
        renders: Rc<Cell<usize>>,
    }

    impl PdfSource for MockPdfSource {
        fn page_count(&self, _source: &Path) -> Result<usize, String> {
            Ok(10)
        }

        fn page_size_pt(&self, _source: &Path, _page_index: usize) -> Result<(f64, f64), String> {
            Ok((100.0, 100.0))
        }

        fn render_page_surface(
            &self,
            _source: &Path,
            _page_index: usize,
            scale: f64,
        ) -> Result<(ImageSurface, f64, f64), String> {
            self.renders.set(self.renders.get() + 1);
            let px = (100.0 * scale).ceil().max(1.0) as i32;
            let surface = ImageSurface::create(Format::ARgb32, px, px)
                .map_err(|err| format!("superficie Cairo: {err}"))?;
            Ok((surface, 100.0, 100.0))
        }

        fn draw_page_for_printing(
            &self,
            _source: &Path,
            _page_index: usize,
            _cr: &cairo::Context,
        ) -> Result<(), String> {
            Ok(())
        }

        fn clear(&self) {}
    }

    fn manager_with_mock(config: PdfCacheConfig) -> (PdfCacheManager, Rc<Cell<usize>>) {
        let renders = Rc::new(Cell::new(0));
        let mut manager = PdfCacheManager::new(config);
        manager.source = Box::new(MockPdfSource {
            renders: Rc::clone(&renders),
        });
        (manager, renders)
    }

    #[test]
    fn test_pdf_page_key_equality() {
        let k1 = PdfPageKey::new("/tmp/test.pdf", 0);
        let k2 = PdfPageKey::new("/tmp/test.pdf", 0);
        let k3 = PdfPageKey::new("/tmp/test.pdf", 1);
        let k4 = PdfPageKey::new("/tmp/other.pdf", 0);

        assert_eq!(k1, k2);
        assert_ne!(k1, k3);
        assert_ne!(k1, k4);
    }

    #[test]
    fn test_pdf_cache_config_default() {
        let config = PdfCacheConfig::default();
        assert_eq!(config.default_hidpi_scale, 2.0);
        assert_eq!(config.max_raster_surfaces, 8);
        assert_eq!(config.max_raster_bytes, DEFAULT_MAX_RASTER_BYTES);
        assert_eq!(config.max_vector_docs, 4);
    }

    #[test]
    fn test_update_raster_scale_riusa_superficie_esistente() {
        let (mut manager, renders) = manager_with_mock(PdfCacheConfig::default());
        let path_buf = mock_pdf_file();
        let path = path_buf.as_path();

        let base = manager.get_or_render_raster(path, 0).unwrap();
        assert_eq!((base.width(), base.height()), (200, 200));
        assert_eq!(renders.get(), 1);

        // Stessa scala: nessuna nuova rasterizzazione.
        let same = manager.update_raster_scale(path, 0, 2.0).unwrap();
        assert_eq!((same.width(), same.height()), (200, 200));
        assert_eq!(renders.get(), 1);

        // Scala inferiore: si riusa la superficie a risoluzione maggiore.
        let lower = manager.update_raster_scale(path, 0, 1.0).unwrap();
        assert_eq!((lower.width(), lower.height()), (200, 200));
        assert_eq!(renders.get(), 1);
        let _ = std::fs::remove_file(path_buf);
    }

    #[test]
    fn test_update_raster_scale_non_espelle_altre_pagine() {
        let config = PdfCacheConfig {
            default_hidpi_scale: 2.0,
            max_raster_surfaces: 2,
            max_raster_bytes: DEFAULT_MAX_RASTER_BYTES,
            max_vector_docs: 1,
        };
        let (mut manager, renders) = manager_with_mock(config);
        let path_buf = mock_pdf_file();
        let path = path_buf.as_path();

        manager.get_or_render_raster(path, 0).unwrap();
        manager.get_or_render_raster(path, 1).unwrap();
        assert_eq!(manager.cached_surface_count(), 2);
        assert_eq!(renders.get(), 2);

        // Aggiornamento con cache piena: deve sostituire la pagina 0 senza
        // espellere la pagina 1 (comportamento LRU corretto).
        let updated = manager.update_raster_scale(path, 0, 3.0).unwrap();
        assert_eq!((updated.width(), updated.height()), (300, 300));
        assert_eq!(manager.cached_surface_count(), 2);
        assert_eq!(renders.get(), 3);
        assert!(manager.get_raster_if_cached(path, 1).is_some());

        // Seconda richiesta alla stessa scala: nessuna rasterizzazione.
        let same = manager.update_raster_scale(path, 0, 3.0).unwrap();
        assert_eq!((same.width(), same.height()), (300, 300));
        assert_eq!(manager.cached_surface_count(), 2);
        assert_eq!(renders.get(), 3);
        assert!(manager.get_raster_if_cached(path, 1).is_some());
        let _ = std::fs::remove_file(path_buf);
    }

    #[test]
    fn test_cache_raster_disabilitata_con_zero_superfici() {
        let config = PdfCacheConfig {
            default_hidpi_scale: 2.0,
            max_raster_surfaces: 0,
            max_raster_bytes: DEFAULT_MAX_RASTER_BYTES,
            max_vector_docs: 1,
        };
        let (mut manager, _renders) = manager_with_mock(config);
        let path_buf = mock_pdf_file();
        let path = path_buf.as_path();

        let surface = manager.get_or_render_raster(path, 0).unwrap();
        assert_eq!((surface.width(), surface.height()), (200, 200));
        assert_eq!(manager.cached_surface_count(), 0);
        assert_eq!(manager.estimated_raster_memory_bytes(), 0);

        let zoomed = manager.update_raster_scale(path, 0, 4.0).unwrap();
        assert_eq!((zoomed.width(), zoomed.height()), (400, 400));
        assert_eq!(manager.cached_surface_count(), 0);
        assert_eq!(manager.estimated_raster_memory_bytes(), 0);
        let _ = std::fs::remove_file(path_buf);
    }

    #[test]
    fn test_cache_manager_initial_state() {
        let mgr = PdfCacheManager::default_120hz();
        assert_eq!(mgr.cached_surface_count(), 0);
        assert_eq!(mgr.estimated_raster_memory_bytes(), 0);
    }
}
