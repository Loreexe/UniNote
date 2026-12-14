//! Motore di rendering matematico vettoriale per UniNote.
//!
//! Basato su `latex-rust` e i font matematici OpenType STIX Two Math incorporati.
//! Genera standard vettoriali SVG, superfici `cairo::ImageSurface` e texture `gdk::Texture` GTK4,
//! memorizzate in cache locali con eviction LRU per garantire latenza zero e assenza di
//! allocazioni nel loop di disegno Cairo a 120 FPS.

use gtk4::cairo::{self, Format, ImageSurface};
use gtk4::gdk::{self, prelude::*};
use gtk4::glib;
use latex_rust::{
    latex_to_svg, layout_with_em_size_pt, render_svg_with_metrics, Color, Dim, MathFont, MathStyle,
    SvgImage, SvgOptions,
};
use std::cell::RefCell;
use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::OnceLock;

/// Risultato tipografico e superficie raster di una formula compilata con STIX Two Math.
#[derive(Clone)]
pub struct MathRendered {
    pub surface: ImageSurface,
    /// Larghezza naturale in punti tipografici (pt).
    pub width_pt: f64,
    /// Altezza naturale in punti tipografici (pt).
    pub height_pt: f64,
    /// Offset dal bordo superiore alla linea di base matematica (baseline) in punti tipografici.
    pub baseline_pt: f64,
}

/// Metriche tipografiche di una formula, indipendenti da colore e rasterizzazione.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct MathMetrics {
    pub width_pt: f64,
    pub height_pt: f64,
    pub baseline_pt: f64,
}

/// Chiave storica della cache dei rendering matematici.
#[derive(Clone, Debug, Hash, PartialEq, Eq)]
pub struct MathCacheKey {
    pub latex: String,
    pub font_size_tenths: u32,
    pub color_rgba: [u8; 4],
    pub display: bool,
}

static MATH_FONT: OnceLock<Option<MathFont>> = OnceLock::new();
static CACHE_EPOCH: AtomicU64 = AtomicU64::new(0);

const RENDERED_CACHE_MAX_ENTRIES: usize = 1000;
const RENDERED_CACHE_MAX_BYTES: usize = 64 * 1024 * 1024;
const ERROR_CACHE_MAX_ENTRIES: usize = 256;
const METRICS_CACHE_MAX_ENTRIES: usize = 1000;
const SVG_CACHE_MAX_ENTRIES: usize = 600;
const TEXTURE_CACHE_MAX_ENTRIES: usize = 600;

/// Cache LRU semplice con chiave `str` in prestito per lookup senza allocazioni.
struct LruCache<V> {
    entries: HashMap<String, (V, u64)>,
    clock: u64,
    capacity: usize,
}

impl<V: Clone> LruCache<V> {
    fn new(capacity: usize) -> Self {
        Self {
            entries: HashMap::new(),
            clock: 0,
            capacity: capacity.max(1),
        }
    }

    fn get(&mut self, key: &str) -> Option<V> {
        self.clock = self.clock.wrapping_add(1);
        let now = self.clock;
        let entry = self.entries.get_mut(key)?;
        entry.1 = now;
        Some(entry.0.clone())
    }

    fn insert(&mut self, key: &str, value: V) {
        self.clock = self.clock.wrapping_add(1);
        let now = self.clock;
        if let Some(entry) = self.entries.get_mut(key) {
            *entry = (value, now);
            return;
        }
        if self.entries.len() >= self.capacity {
            if let Some(oldest) = self
                .entries
                .iter()
                .min_by_key(|(_, (_, stamp))| *stamp)
                .map(|(key, _)| key.clone())
            {
                self.entries.remove(&oldest);
            }
        }
        self.entries.insert(key.to_string(), (value, now));
    }

    fn clear(&mut self) {
        self.entries.clear();
        self.clock = 0;
    }
}

#[derive(Clone)]
struct RenderedVariant {
    font_size_tenths: u32,
    color_rgba: [u8; 4],
    display: bool,
    rendered: MathRendered,
    bytes: usize,
    last_used: u64,
}

struct RenderedCache {
    map: HashMap<String, Vec<RenderedVariant>>,
    clock: u64,
    total_entries: usize,
    total_bytes: usize,
}

impl RenderedCache {
    fn new() -> Self {
        Self {
            map: HashMap::new(),
            clock: 0,
            total_entries: 0,
            total_bytes: 0,
        }
    }

    fn get(
        &mut self,
        latex: &str,
        font_size_tenths: u32,
        color_rgba: [u8; 4],
        display: bool,
    ) -> Option<MathRendered> {
        let variants = self.map.get_mut(latex)?;
        for variant in variants.iter_mut() {
            if variant.font_size_tenths == font_size_tenths
                && variant.color_rgba == color_rgba
                && variant.display == display
            {
                self.clock = self.clock.wrapping_add(1);
                variant.last_used = self.clock;
                return Some(variant.rendered.clone());
            }
        }
        None
    }

    fn insert(
        &mut self,
        latex: &str,
        font_size_tenths: u32,
        color_rgba: [u8; 4],
        display: bool,
        rendered: MathRendered,
    ) {
        let bytes = surface_bytes(&rendered.surface);
        self.clock = self.clock.wrapping_add(1);
        let now = self.clock;
        let variant = RenderedVariant {
            font_size_tenths,
            color_rgba,
            display,
            rendered,
            bytes,
            last_used: now,
        };

        if let Some(variants) = self.map.get_mut(latex) {
            if let Some(existing) = variants.iter_mut().find(|v| {
                v.font_size_tenths == font_size_tenths
                    && v.color_rgba == color_rgba
                    && v.display == display
            }) {
                self.total_bytes = self.total_bytes.saturating_sub(existing.bytes);
                existing.rendered = variant.rendered;
                existing.bytes = variant.bytes;
                existing.last_used = now;
                self.total_bytes += variant.bytes;
                self.evict();
                return;
            }
            variants.push(variant);
        } else {
            self.map.insert(latex.to_string(), vec![variant]);
        }
        self.total_entries += 1;
        self.total_bytes += bytes;
        self.evict();
    }

    fn evict(&mut self) {
        while self.total_entries > RENDERED_CACHE_MAX_ENTRIES
            || self.total_bytes > RENDERED_CACHE_MAX_BYTES
        {
            let oldest = self
                .map
                .iter()
                .flat_map(|(key, variants)| {
                    variants
                        .iter()
                        .enumerate()
                        .map(move |(idx, variant)| (key.clone(), idx, variant.last_used))
                })
                .min_by_key(|(_, _, stamp)| *stamp);
            let Some((key, index, _)) = oldest else {
                break;
            };
            if let Some(variants) = self.map.get_mut(&key) {
                if index < variants.len() {
                    let removed = variants.swap_remove(index);
                    self.total_entries = self.total_entries.saturating_sub(1);
                    self.total_bytes = self.total_bytes.saturating_sub(removed.bytes);
                }
                if variants.is_empty() {
                    self.map.remove(&key);
                }
            }
            if self.total_entries == 0 {
                break;
            }
        }
    }

    fn clear(&mut self) {
        self.map.clear();
        self.clock = 0;
        self.total_entries = 0;
        self.total_bytes = 0;
    }
}

#[derive(Clone)]
struct ErrorVariant {
    font_size_tenths: u32,
    display: bool,
    error: String,
    last_used: u64,
}

struct ErrorCache {
    map: HashMap<String, Vec<ErrorVariant>>,
    clock: u64,
    total_entries: usize,
}

impl ErrorCache {
    fn new() -> Self {
        Self {
            map: HashMap::new(),
            clock: 0,
            total_entries: 0,
        }
    }

    fn get(&mut self, latex: &str, font_size_tenths: u32, display: bool) -> Option<String> {
        let variants = self.map.get_mut(latex)?;
        for variant in variants.iter_mut() {
            if variant.font_size_tenths == font_size_tenths && variant.display == display {
                self.clock = self.clock.wrapping_add(1);
                variant.last_used = self.clock;
                return Some(variant.error.clone());
            }
        }
        None
    }

    fn insert(&mut self, latex: &str, font_size_tenths: u32, display: bool, error: String) {
        self.clock = self.clock.wrapping_add(1);
        let now = self.clock;
        let variant = ErrorVariant {
            font_size_tenths,
            display,
            error,
            last_used: now,
        };
        if let Some(variants) = self.map.get_mut(latex) {
            if let Some(existing) = variants
                .iter_mut()
                .find(|v| v.font_size_tenths == font_size_tenths && v.display == display)
            {
                existing.error = variant.error;
                existing.last_used = now;
                return;
            }
            variants.push(variant);
        } else {
            self.map.insert(latex.to_string(), vec![variant]);
        }
        self.total_entries += 1;
        while self.total_entries > ERROR_CACHE_MAX_ENTRIES {
            let oldest = self
                .map
                .iter()
                .flat_map(|(key, variants)| {
                    variants
                        .iter()
                        .enumerate()
                        .map(move |(idx, variant)| (key.clone(), idx, variant.last_used))
                })
                .min_by_key(|(_, _, stamp)| *stamp);
            let Some((key, index, _)) = oldest else {
                break;
            };
            if let Some(variants) = self.map.get_mut(&key) {
                if index < variants.len() {
                    variants.swap_remove(index);
                    self.total_entries = self.total_entries.saturating_sub(1);
                }
                if variants.is_empty() {
                    self.map.remove(&key);
                }
            }
            if self.total_entries == 0 {
                break;
            }
        }
    }

    fn clear(&mut self) {
        self.map.clear();
        self.clock = 0;
        self.total_entries = 0;
    }
}

#[derive(Clone, Copy)]
struct MetricsVariant {
    font_size_tenths: u32,
    display: bool,
    metrics: MathMetrics,
    last_used: u64,
}

struct MetricsCache {
    map: HashMap<String, Vec<MetricsVariant>>,
    clock: u64,
    total_entries: usize,
}

impl MetricsCache {
    fn new() -> Self {
        Self {
            map: HashMap::new(),
            clock: 0,
            total_entries: 0,
        }
    }

    fn get(&mut self, latex: &str, font_size_tenths: u32, display: bool) -> Option<MathMetrics> {
        let variants = self.map.get_mut(latex)?;
        for variant in variants.iter_mut() {
            if variant.font_size_tenths == font_size_tenths && variant.display == display {
                self.clock = self.clock.wrapping_add(1);
                variant.last_used = self.clock;
                return Some(variant.metrics);
            }
        }
        None
    }

    fn insert(&mut self, latex: &str, font_size_tenths: u32, display: bool, metrics: MathMetrics) {
        self.clock = self.clock.wrapping_add(1);
        let now = self.clock;
        let variant = MetricsVariant {
            font_size_tenths,
            display,
            metrics,
            last_used: now,
        };
        if let Some(variants) = self.map.get_mut(latex) {
            if let Some(existing) = variants
                .iter_mut()
                .find(|v| v.font_size_tenths == font_size_tenths && v.display == display)
            {
                existing.metrics = metrics;
                existing.last_used = now;
                return;
            }
            variants.push(variant);
        } else {
            self.map.insert(latex.to_string(), vec![variant]);
        }
        self.total_entries += 1;
        while self.total_entries > METRICS_CACHE_MAX_ENTRIES {
            let oldest = self
                .map
                .iter()
                .flat_map(|(key, variants)| {
                    variants
                        .iter()
                        .enumerate()
                        .map(move |(idx, variant)| (key.clone(), idx, variant.last_used))
                })
                .min_by_key(|(_, _, stamp)| *stamp);
            let Some((key, index, _)) = oldest else {
                break;
            };
            if let Some(variants) = self.map.get_mut(&key) {
                if index < variants.len() {
                    variants.swap_remove(index);
                    self.total_entries = self.total_entries.saturating_sub(1);
                }
                if variants.is_empty() {
                    self.map.remove(&key);
                }
            }
            if self.total_entries == 0 {
                break;
            }
        }
    }

    fn clear(&mut self) {
        self.map.clear();
        self.clock = 0;
        self.total_entries = 0;
    }
}

struct MathCaches {
    epoch: u64,
    rendered: RenderedCache,
    errors: ErrorCache,
    metrics: MetricsCache,
    textures: LruCache<gdk::Texture>,
    svg: LruCache<String>,
}

impl MathCaches {
    fn new() -> Self {
        Self {
            epoch: CACHE_EPOCH.load(Ordering::Relaxed),
            rendered: RenderedCache::new(),
            errors: ErrorCache::new(),
            metrics: MetricsCache::new(),
            textures: LruCache::new(TEXTURE_CACHE_MAX_ENTRIES),
            svg: LruCache::new(SVG_CACHE_MAX_ENTRIES),
        }
    }

    fn clear(&mut self) {
        self.rendered.clear();
        self.errors.clear();
        self.metrics.clear();
        self.textures.clear();
        self.svg.clear();
    }
}

thread_local! {
    /// Cache per thread di rendering, metriche, errori, texture e SVG matematici.
    static MATH_CACHES: RefCell<MathCaches> = RefCell::new(MathCaches::new());
}

/// Sincronizza la cache thread-local con l'epoch globale, svuotandola se un altro
/// thread ha invocato [`clear_math_cache`].
fn sync_cache_epoch() {
    let global = CACHE_EPOCH.load(Ordering::Relaxed);
    MATH_CACHES.with(|cell| {
        let mut caches = cell.borrow_mut();
        if caches.epoch != global {
            caches.clear();
            caches.epoch = global;
        }
    });
}

/// Restituisce un riferimento al font matematico STIX Two Math inizializzato globalmente.
fn get_math_font() -> Option<&'static MathFont> {
    MATH_FONT
        .get_or_init(|| match MathFont::stix_two_math() {
            Ok(font) => Some(font),
            Err(err) => {
                eprintln!("UniNote: impossibile caricare il font STIX Two Math: {err:?}");
                None
            }
        })
        .as_ref()
}

fn clamp_font_size(font_size_pt: f64) -> f64 {
    if font_size_pt.is_finite() {
        font_size_pt.clamp(4.0, 288.0)
    } else {
        14.0
    }
}

fn quantize_color(color_rgba: [f64; 4]) -> [u8; 4] {
    let quantize = |value: f64| -> u8 {
        if value.is_finite() {
            (value.clamp(0.0, 1.0) * 255.0).round() as u8
        } else {
            0
        }
    };
    [
        quantize(color_rgba[0]),
        quantize(color_rgba[1]),
        quantize(color_rgba[2]),
        quantize(color_rgba[3]),
    ]
}

fn surface_bytes(surface: &ImageSurface) -> usize {
    let stride = surface.stride().max(0) as usize;
    let height = surface.height().max(0) as usize;
    stride.saturating_mul(height)
}

fn metrics_from_svg(svg_image: &SvgImage) -> MathMetrics {
    let ratio = |dim: &Dim| {
        dim.as_ratio()
            .map(|(n, d)| n as f64 / d as f64)
            .unwrap_or(0.0)
    };
    MathMetrics {
        width_pt: ratio(&svg_image.width_pt),
        height_pt: ratio(&svg_image.height_pt),
        baseline_pt: ratio(&svg_image.baseline_pt),
    }
}

/// Esegue parse, layout e generazione SVG con metriche per una formula.
fn build_svg_image(
    clean: &str,
    clamped_size: f64,
    color_rgb: [u8; 3],
    display: bool,
) -> Result<SvgImage, String> {
    let font = get_math_font()
        .ok_or_else(|| "Font STIX Two Math non disponibile nel sistema".to_string())?;

    let ast = latex_rust::parse(clean).map_err(|e| format!("Errore sintassi formula: {e}"))?;

    let style = if display {
        MathStyle::Display
    } else {
        MathStyle::Text
    };

    // Fattore armonico di scala: 1.08x per inline (armonizza x-height con sans-serif), 1.15x per display
    let scale_factor = if display { 1.15 } else { 1.08 };
    let effective_font_size = clamped_size * scale_factor;

    let mut options = SvgOptions::new();
    options.font_size_pt = Dim::ratio((effective_font_size * 100.0).round() as i64, 100);
    options.color = Color::rgb(color_rgb[0], color_rgb[1], color_rgb[2]);
    options.display = display;

    let tree = layout_with_em_size_pt(&ast, font, style, &options.font_size_pt)
        .map_err(|e| format!("Errore layout TeX: {e}"))?;

    render_svg_with_metrics(&tree, font, &options)
        .map_err(|e| format!("Errore generazione SVG: {e}"))
}

/// Calcola le metriche tipografiche di una formula senza rasterizzarla.
///
/// Usa una cache dedicata indipendente dal colore, così il reflow e la misura
/// non producono rasterizzazioni inutilizzate (es. in tema scuro).
pub fn measure_latex(latex: &str, font_size_pt: f64, display: bool) -> Result<MathMetrics, String> {
    let clean = latex.trim();
    if clean.is_empty() {
        return Err("Formula LaTeX vuota".to_string());
    }

    let clamped_size = clamp_font_size(font_size_pt);
    let size_tenths = (clamped_size * 10.0).round() as u32;

    sync_cache_epoch();
    if let Some(metrics) =
        MATH_CACHES.with(|cell| cell.borrow_mut().metrics.get(clean, size_tenths, display))
    {
        return Ok(metrics);
    }
    if let Some(error) =
        MATH_CACHES.with(|cell| cell.borrow_mut().errors.get(clean, size_tenths, display))
    {
        return Err(error);
    }

    match build_svg_image(clean, clamped_size, [0, 0, 0], display).map(|img| metrics_from_svg(&img))
    {
        Ok(metrics) => {
            MATH_CACHES.with(|cell| {
                cell.borrow_mut()
                    .metrics
                    .insert(clean, size_tenths, display, metrics);
            });
            Ok(metrics)
        }
        Err(error) => {
            MATH_CACHES.with(|cell| {
                cell.borrow_mut()
                    .errors
                    .insert(clean, size_tenths, display, error.clone());
            });
            Err(error)
        }
    }
}

/// Compila un'espressione LaTeX in codice vettoriale SVG.
pub fn render_latex_to_svg(latex: &str) -> Result<String, String> {
    let clean = latex.trim();
    if clean.is_empty() {
        return Err("Formula LaTeX vuota".to_string());
    }

    sync_cache_epoch();
    if let Some(cached) = MATH_CACHES.with(|cell| cell.borrow_mut().svg.get(clean)) {
        return Ok(cached);
    }

    let font = get_math_font()
        .ok_or_else(|| "Font STIX Two Math non disponibile nel sistema".to_string())?;
    let options = SvgOptions::new();

    match latex_to_svg(clean, font, &options) {
        Ok(svg) => {
            MATH_CACHES.with(|cell| {
                cell.borrow_mut().svg.insert(clean, svg.clone());
            });
            Ok(svg)
        }
        Err(err) => Err(format!("Errore sintassi formula LaTeX: {err:?}")),
    }
}

/// Compila un'espressione LaTeX in una texture hardware-accelerata GTK4.
///
/// Restituisce `Some(gdk::Texture)` se la compilazione e la rasterizzazione hanno successo,
/// oppure `None` in caso di formula vuota o errore di parsing.
pub fn render_latex_to_texture(latex: &str) -> Option<gdk::Texture> {
    let clean = latex.trim();
    if clean.is_empty() {
        return None;
    }

    sync_cache_epoch();
    if let Some(tex) = MATH_CACHES.with(|cell| cell.borrow_mut().textures.get(clean)) {
        return Some(tex);
    }

    let svg = match render_latex_to_svg(clean) {
        Ok(s) => s,
        Err(_) => return None,
    };

    let bytes = glib::Bytes::from(svg.as_bytes());
    match gdk::Texture::from_bytes(&bytes) {
        Ok(texture) => {
            MATH_CACHES.with(|cell| {
                cell.borrow_mut().textures.insert(clean, texture.clone());
            });
            Some(texture)
        }
        Err(err) => {
            eprintln!("UniNote: errore creazione texture GTK4 da SVG LaTeX: {err}");
            None
        }
    }
}

/// Compila una formula LaTeX con font STIX Two Math, restituendo la superficie raster
/// e le metriche fisiche complete di baseline.
pub fn render_latex_styled(
    latex: &str,
    font_size_pt: f64,
    color_rgba: [f64; 4],
    display: bool,
) -> Result<MathRendered, String> {
    let clean = latex.trim();
    if clean.is_empty() {
        return Err("Formula LaTeX vuota".to_string());
    }

    // Protezione DoS: clamp tipografico sicuro [4.0, 288.0] pt (da glifo minimo a 4 pollici)
    let clamped_size = clamp_font_size(font_size_pt);
    let size_tenths = (clamped_size * 10.0).round() as u32;
    let key_color = quantize_color(color_rgba);

    sync_cache_epoch();
    if let Some(cached) = MATH_CACHES.with(|cell| {
        cell.borrow_mut()
            .rendered
            .get(clean, size_tenths, key_color, display)
    }) {
        return Ok(cached);
    }
    if let Some(error) =
        MATH_CACHES.with(|cell| cell.borrow_mut().errors.get(clean, size_tenths, display))
    {
        return Err(error);
    }

    let raster_result = build_svg_image(
        clean,
        clamped_size,
        [key_color[0], key_color[1], key_color[2]],
        display,
    )
    .and_then(|svg_image| {
        let metrics = metrics_from_svg(&svg_image);
        if metrics.width_pt <= 0.0 || metrics.height_pt <= 0.0 {
            return Err("Dimensioni raster non valide".to_string());
        }

        let bytes = glib::Bytes::from(svg_image.svg.as_bytes());
        let tex = gdk::Texture::from_bytes(&bytes)
            .map_err(|e| format!("Errore rasterizzazione texture: {e}"))?;

        let w = tex.width();
        let h = tex.height();
        if w <= 0 || h <= 0 {
            return Err("Dimensioni raster non valide".to_string());
        }

        let stride = Format::ARgb32
            .stride_for_width(w as u32)
            .map_err(|_| "Stride non valido".to_string())?;
        let mut data = vec![0u8; (stride * h) as usize];
        tex.download(&mut data, stride as usize);

        // latex-rust genera solo colori RGB opachi: applichiamo l'alpha del
        // chiamante sulla superficie premoltiplicata ARGB32.
        let alpha = key_color[3];
        if alpha < 255 {
            let factor = alpha as u16;
            for pixel in data.as_chunks_mut::<4>().0 {
                for channel in pixel.iter_mut() {
                    *channel = ((*channel as u16 * factor + 127) / 255) as u8;
                }
            }
        }

        let surface = ImageSurface::create_for_data(data, Format::ARgb32, w, h, stride)
            .map_err(|e| format!("Errore creazione ImageSurface: {e}"))?;

        Ok(MathRendered {
            surface,
            width_pt: metrics.width_pt,
            height_pt: metrics.height_pt,
            baseline_pt: metrics.baseline_pt,
        })
    });

    match raster_result {
        Ok(rendered) => {
            MATH_CACHES.with(|cell| {
                cell.borrow_mut().rendered.insert(
                    clean,
                    size_tenths,
                    key_color,
                    display,
                    rendered.clone(),
                );
            });
            Ok(rendered)
        }
        Err(error) => {
            MATH_CACHES.with(|cell| {
                cell.borrow_mut()
                    .errors
                    .insert(clean, size_tenths, display, error.clone());
            });
            Err(error)
        }
    }
}

/// Compila un'espressione LaTeX in una superficie raster `cairo::ImageSurface` con caching LRU.
pub fn render_latex_to_surface(latex: &str) -> Option<ImageSurface> {
    render_latex_styled(latex, 16.0, [0.0, 0.0, 0.0, 1.0], false)
        .ok()
        .map(|r| r.surface)
}

/// Disegna una formula LaTeX su un contesto Cairo alle coordinate `(x, y)`.
///
/// Restituisce la dimensione `(larghezza, altezza)` della formula renderizzata.
pub fn draw_latex(cr: &cairo::Context, latex: &str, x: f64, y: f64) -> Option<(f64, f64)> {
    let rendered = render_latex_styled(latex, 16.0, [0.0, 0.0, 0.0, 1.0], false).ok()?;
    let surf_w = rendered.surface.width() as f64;
    let surf_h = rendered.surface.height() as f64;
    if surf_w <= 0.0 || surf_h <= 0.0 {
        return None;
    }

    let _ = cr.save();
    cr.translate(x, y);
    cr.scale(rendered.width_pt / surf_w, rendered.height_pt / surf_h);
    let _ = cr.set_source_surface(&rendered.surface, 0.0, 0.0);
    let pattern = cr.source();
    pattern.set_filter(cairo::Filter::Bilinear);
    let _ = cr.paint();
    let _ = cr.restore();

    Some((rendered.width_pt, rendered.height_pt))
}

/// Svuota la cache matematica.
///
/// Le cache sono per-thread; questa funzione svuota subito il thread corrente e
/// invalida tramite epoch globale le cache degli altri thread, che si svuotano
/// automaticamente al prossimo accesso.
pub fn clear_math_cache() {
    let epoch = CACHE_EPOCH.fetch_add(1, Ordering::Relaxed).wrapping_add(1);
    MATH_CACHES.with(|cell| {
        let mut caches = cell.borrow_mut();
        caches.clear();
        caches.epoch = epoch;
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lru_cache_evicts_oldest_and_retains_recent_on_overflow() {
        let mut cache = LruCache::new(2);
        cache.insert("a", String::from("A"));
        cache.insert("b", String::from("B"));
        assert_eq!(cache.get("a").as_deref(), Some("A"));
        cache.insert("c", String::from("C"));
        assert_eq!(
            cache.get("b"),
            None,
            "la voce meno recente deve essere eliminata"
        );
        assert_eq!(cache.get("a").as_deref(), Some("A"));
        assert_eq!(cache.get("c").as_deref(), Some("C"));
    }

    #[test]
    fn error_cache_caps_with_lru_not_clear_all() {
        let mut cache = ErrorCache::new();
        for i in 0..(ERROR_CACHE_MAX_ENTRIES + 20) {
            cache.insert(&format!("err{i}"), 140, false, format!("errore {i}"));
        }
        assert!(cache.total_entries <= ERROR_CACHE_MAX_ENTRIES);
        let last = format!("err{}", ERROR_CACHE_MAX_ENTRIES + 19);
        assert!(cache.get(&last, 140, false).is_some());
        assert!(cache.get("err0", 140, false).is_none());
    }

    #[test]
    fn metrics_cache_caps_with_lru() {
        let mut cache = MetricsCache::new();
        for i in 0..(METRICS_CACHE_MAX_ENTRIES + 10) {
            cache.insert(
                &format!("m{i}"),
                140,
                false,
                MathMetrics {
                    width_pt: i as f64,
                    height_pt: 1.0,
                    baseline_pt: 1.0,
                },
            );
        }
        assert!(cache.total_entries <= METRICS_CACHE_MAX_ENTRIES);
        let last = format!("m{}", METRICS_CACHE_MAX_ENTRIES + 9);
        assert!(cache.get(&last, 140, false).is_some());
        assert!(cache.get("m0", 140, false).is_none());
    }

    #[test]
    fn rendered_cache_evicts_by_lru_and_reuses_matching_variant() {
        let mut cache = RenderedCache::new();
        let surface = ImageSurface::create(Format::ARgb32, 2, 2).expect("surface");
        let rendered = MathRendered {
            surface,
            width_pt: 1.0,
            height_pt: 1.0,
            baseline_pt: 1.0,
        };
        cache.insert("x", 160, [0, 0, 0, 255], false, rendered);
        assert!(cache.get("x", 160, [0, 0, 0, 255], false).is_some());
        assert!(cache.get("x", 160, [255, 0, 0, 255], false).is_none());
        for i in 0..=RENDERED_CACHE_MAX_ENTRIES {
            let surface = ImageSurface::create(Format::ARgb32, 2, 2).expect("surface");
            let rendered = MathRendered {
                surface,
                width_pt: 1.0,
                height_pt: 1.0,
                baseline_pt: 1.0,
            };
            cache.insert(&format!("formula{i}"), 160, [0, 0, 0, 255], false, rendered);
        }
        assert!(cache.total_entries <= RENDERED_CACHE_MAX_ENTRIES);
        assert!(cache.get("x", 160, [0, 0, 0, 255], false).is_none());
        let recent = format!("formula{RENDERED_CACHE_MAX_ENTRIES}");
        assert!(cache.get(&recent, 160, [0, 0, 0, 255], false).is_some());
    }
}
