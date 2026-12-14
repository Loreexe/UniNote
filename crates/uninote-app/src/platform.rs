//! Implementazioni desktop delle interfacce di piattaforma definite in `uninote-core`.
//!
//! - [`GlibPaths`]: directory XDG/glib con fallback portabile (Windows usa
//!   `%APPDATA%`, `%LOCALAPPDATA%` e `%USERPROFILE%\Documents` tramite glib).
//! - [`PangoTextMeasurer`]: metriche tipografiche Pango coerenti col rendering.
//! - [`PopplerPdfEngine`]: conteggio, dimensioni e rasterizzazione pagine PDF.

use std::cell::RefCell;
#[cfg(not(windows))]
use std::path::Path;
use std::path::PathBuf;

#[cfg(not(windows))]
use cairo::{Context, Format, ImageSurface};
use gtk4::pango;
#[cfg(not(windows))]
use poppler::{PopplerDocument, PopplerPage};
use uninote_core::platform::{PathsProvider, TextMeasurement, TextMeasurer};
#[cfg(not(windows))]
use uninote_core::platform::{PdfEngine, PdfError, RasterImage};

/// Implementazione di [`PathsProvider`] basata su glib/XDG.
#[derive(Debug, Clone, Copy, Default)]
pub struct GlibPaths;

impl PathsProvider for GlibPaths {
    fn config_dir(&self) -> PathBuf {
        glib::user_config_dir()
    }

    fn cache_dir(&self) -> PathBuf {
        glib::user_cache_dir()
    }

    fn documents_dir(&self) -> PathBuf {
        glib::user_special_dir(glib::UserDirectory::Documents)
            .unwrap_or_else(|| home_dir().join("Documents"))
    }

    fn temp_dir(&self) -> PathBuf {
        std::env::temp_dir()
    }
}

/// Provider predefinito usato dall'applicazione desktop.
pub fn default_paths() -> GlibPaths {
    GlibPaths
}

fn home_dir() -> PathBuf {
    let home = glib::home_dir();
    if !home.as_os_str().is_empty() {
        return home;
    }
    // Fallback stabile (mai la CWD corrente): directory temporanea dedicata.
    std::env::temp_dir().join("uninote-home")
}

struct PangoMeasureCache {
    layout: pango::Layout,
    description: pango::FontDescription,
    font_units: i32,
}

impl PangoMeasureCache {
    fn new() -> Self {
        // Usa la font map PangoCairo di default (condivisa) invece di crearne una
        // duplicata per thread; il contesto/layout/descrizione vengono riutilizzati.
        let font_map = pangocairo::FontMap::default();
        let context = pango::Context::new();
        context.set_font_map(Some(&font_map));
        let layout = pango::Layout::new(&context);
        layout.set_wrap(pango::WrapMode::WordChar);
        let mut description = pango::FontDescription::new();
        description.set_family("sans-serif");
        let font_units = (14.0 * pango::SCALE as f64).round() as i32;
        description.set_size(font_units);
        layout.set_font_description(Some(&description));
        Self {
            layout,
            description,
            font_units,
        }
    }
}

thread_local! {
    static PANGO_CACHE: RefCell<Option<PangoMeasureCache>> = const { RefCell::new(None) };
}

/// Implementazione di [`TextMeasurer`] basata su Pango/PangoCairo.
#[derive(Debug, Clone, Copy, Default)]
pub struct PangoTextMeasurer;

impl TextMeasurer for PangoTextMeasurer {
    fn measure(&self, text: &str, font_size_pt: f64, max_width_pt: f64) -> TextMeasurement {
        let font_size = if font_size_pt.is_finite() && font_size_pt > 0.0 {
            font_size_pt.clamp(4.0, 288.0)
        } else {
            14.0
        };
        let max_width = if max_width_pt.is_finite() && max_width_pt > 0.0 {
            max_width_pt.clamp(20.0, 100_000.0)
        } else {
            200.0
        };

        let scale = pango::SCALE as f64;
        let font_units = (font_size * scale).round() as i32;
        let max_width_units = (max_width * scale).round() as i32;

        PANGO_CACHE.with(|cell| {
            let mut cache = cell.borrow_mut();
            let cache = cache.get_or_insert_with(PangoMeasureCache::new);
            if cache.font_units != font_units {
                cache.description.set_size(font_units);
                cache.layout.set_font_description(Some(&cache.description));
                cache.font_units = font_units;
            }
            cache.layout.set_text(text);
            cache.layout.set_width(max_width_units);

            let (width_units, height_units) = cache.layout.size();
            let baseline_units = cache.layout.baseline();
            TextMeasurement::new(
                (width_units as f64 / scale).clamp(0.0, max_width),
                (height_units as f64 / scale).max(font_size),
                (baseline_units as f64 / scale).max(0.0),
            )
        })
    }
}

/// Implementazione di [`PdfEngine`] basata su Poppler GLib (piattaforme non Windows).
#[cfg(not(windows))]
#[derive(Debug, Clone, Copy, Default)]
pub struct PopplerPdfEngine;

#[cfg(not(windows))]
impl PdfEngine for PopplerPdfEngine {
    fn page_count(&self, source: &Path) -> Result<usize, PdfError> {
        let document = open_document(source)?;
        Ok(document.get_n_pages())
    }

    fn page_size_pt(&self, source: &Path, page_index: usize) -> Result<(f64, f64), PdfError> {
        let document = open_document(source)?;
        let page = open_page(&document, page_index)?;
        let (width_pt, height_pt) = page.get_size();
        if !width_pt.is_finite() || !height_pt.is_finite() || width_pt <= 0.0 || height_pt <= 0.0 {
            return Err(PdfError::Render(format!(
                "dimensioni pagina non valide: {width_pt}x{height_pt} pt"
            )));
        }
        Ok((width_pt, height_pt))
    }

    fn render_page_rgba(
        &self,
        source: &Path,
        page_index: usize,
        scale: f64,
    ) -> Result<RasterImage, PdfError> {
        if !scale.is_finite() || scale <= 0.0 {
            return Err(PdfError::Render(
                "scala di rendering non valida".to_string(),
            ));
        }

        let document = open_document(source)?;
        let page = open_page(&document, page_index)?;
        let (width_pt, height_pt) = page.get_size();
        if !width_pt.is_finite() || !height_pt.is_finite() || width_pt <= 0.0 || height_pt <= 0.0 {
            return Err(PdfError::Render(format!(
                "dimensioni pagina non valide: {width_pt}x{height_pt} pt"
            )));
        }

        const MAX_RENDER_PIXELS: u64 = 64_000_000;
        let width_f = (width_pt * scale).ceil();
        let height_f = (height_pt * scale).ceil();
        if !width_f.is_finite()
            || !height_f.is_finite()
            || width_f < 1.0
            || height_f < 1.0
            || width_f > i32::MAX as f64
            || height_f > i32::MAX as f64
        {
            return Err(PdfError::Render(format!(
                "dimensioni raster non valide: {width_f}x{height_f}"
            )));
        }
        let width_px = width_f as i32;
        let height_px = height_f as i32;
        let pixels = (width_px as u64)
            .checked_mul(height_px as u64)
            .ok_or_else(|| PdfError::Render("overflow dimensioni raster".to_string()))?;
        if pixels > MAX_RENDER_PIXELS {
            return Err(PdfError::Render(format!(
                "budget pixel superato: {pixels} > {MAX_RENDER_PIXELS} ({width_px}x{height_px})"
            )));
        }
        let byte_len = pixels
            .checked_mul(4)
            .and_then(|v| usize::try_from(v).ok())
            .ok_or_else(|| PdfError::Render("overflow byte raster".to_string()))?;

        let mut surface = ImageSurface::create(Format::ARgb32, width_px, height_px)
            .map_err(|err| PdfError::Render(format!("superficie Cairo: {err}")))?;

        {
            let context = Context::new(&surface)
                .map_err(|err| PdfError::Render(format!("contesto Cairo: {err}")))?;
            // Sfondo bianco opaco: il PDF può avere pagine trasparenti.
            context.set_source_rgb(1.0, 1.0, 1.0);
            context
                .paint()
                .map_err(|err| PdfError::Render(format!("paint sfondo: {err}")))?;
            context.scale(scale, scale);
            page.render(&context);
        }

        surface.flush();
        let stride = surface.stride() as usize;
        let data = surface
            .data()
            .map_err(|err| PdfError::Render(format!("lettura pixels: {err}")))?;

        let width = width_px as usize;
        let height = height_px as usize;
        let mut rgba = Vec::with_capacity(byte_len);
        for row_start in (0..height).map(|row| row * stride) {
            let row_end = row_start
                .checked_add(stride)
                .ok_or_else(|| PdfError::Render("overflow riga raster".to_string()))?;
            let row = data
                .get(row_start..row_end)
                .ok_or_else(|| PdfError::Render("buffere pixel troncato".to_string()))?;
            for pixel in row.as_chunks::<4>().0.iter().take(width) {
                // Cairo ARgb32 è memorizzato in endianness nativa: 0xAARRGGBB.
                #[cfg(target_endian = "little")]
                let rgba_px = [pixel[2], pixel[1], pixel[0], pixel[3]];
                #[cfg(target_endian = "big")]
                let rgba_px = [pixel[1], pixel[2], pixel[3], pixel[0]];
                rgba.extend_from_slice(&rgba_px);
            }
        }

        RasterImage::from_rgba(width_px as u32, height_px as u32, rgba)
    }
}

#[cfg(not(windows))]
fn open_document(source: &Path) -> Result<PopplerDocument, PdfError> {
    if !source.exists() {
        return Err(PdfError::Io(format!(
            "file non trovato: {}",
            source.display()
        )));
    }
    PopplerDocument::new_from_file(source, None)
        .map_err(|err| PdfError::InvalidDocument(format!("{err:?}")))
}

#[cfg(not(windows))]
fn open_page(document: &PopplerDocument, page_index: usize) -> Result<PopplerPage, PdfError> {
    document
        .get_page(page_index)
        .ok_or(PdfError::PageOutOfRange {
            index: page_index,
            page_count: document.get_n_pages(),
        })
}
