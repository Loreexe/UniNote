//! Motore di rendering matematico vettoriale per UniNote.
//!
//! Basato su `latex-rust` e i font matematici OpenType STIX Two Math incorporati.
//! Genera standard vettoriali SVG, superfici `cairo::ImageSurface` e texture `gdk::Texture` GTK4,
//! memorizzate in una cache locale per garantire latenza zero e assenza di allocazioni
//! nel loop di disegno Cairo a 120 FPS.

use gtk4::cairo::{self, Format, ImageSurface};
use gtk4::gdk::{self, prelude::*};
use gtk4::glib;
use latex_rust::{
    latex_to_svg, layout_with_em_size_pt, render_svg_with_metrics, Color, Dim, MathFont, MathStyle,
    SvgOptions,
};
use std::cell::RefCell;
use std::collections::HashMap;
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

#[derive(Clone, Debug, Hash, PartialEq, Eq)]
pub struct MathCacheKey {
    pub latex: String,
    pub font_size_tenths: u32,
    pub color_rgba: [u8; 4],
    pub display: bool,
}

static MATH_FONT: OnceLock<Option<MathFont>> = OnceLock::new();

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

thread_local! {
    /// Cache in-memory dei risultati tipografici completi di baseline e raster.
    static MATH_RENDERED_CACHE: RefCell<HashMap<MathCacheKey, MathRendered>> = RefCell::new(HashMap::new());
    /// Cache in-memory delle texture matematiche GTK4 compilate.
    static TEXTURE_CACHE: RefCell<HashMap<String, gdk::Texture>> = RefCell::new(HashMap::new());
    /// Cache in-memory delle superfici raster Cairo ImageSurface compilate.
    static SURFACE_CACHE: RefCell<HashMap<String, ImageSurface>> = RefCell::new(HashMap::new());
    /// Cache in-memory del codice SVG vettoriale per esportazione PDF.
    static SVG_CACHE: RefCell<HashMap<String, String>> = RefCell::new(HashMap::new());
}

/// Compila un'espressione LaTeX in codice vettoriale SVG.
pub fn render_latex_to_svg(latex: &str) -> Result<String, String> {
    let clean = latex.trim();
    if clean.is_empty() {
        return Err("Formula LaTeX vuota".to_string());
    }

    if let Some(cached) = SVG_CACHE.with(|c| c.borrow().get(clean).cloned()) {
        return Ok(cached);
    }

    let font = get_math_font()
        .ok_or_else(|| "Font STIX Two Math non disponibile nel sistema".to_string())?;
    let options = SvgOptions::new();

    match latex_to_svg(clean, font, &options) {
        Ok(svg) => {
            SVG_CACHE.with(|c| {
                let mut map = c.borrow_mut();
                if map.len() > 600 {
                    map.clear();
                }
                map.insert(clean.to_string(), svg.clone());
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

    if let Some(tex) = TEXTURE_CACHE.with(|c| c.borrow().get(clean).cloned()) {
        return Some(tex);
    }

    let svg = match render_latex_to_svg(clean) {
        Ok(s) => s,
        Err(_) => return None,
    };

    let bytes = glib::Bytes::from(svg.as_bytes());
    match gdk::Texture::from_bytes(&bytes) {
        Ok(texture) => {
            TEXTURE_CACHE.with(|c| {
                let mut map = c.borrow_mut();
                if map.len() > 600 {
                    map.clear();
                }
                map.insert(clean.to_string(), texture.clone());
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
    let clamped_size = if font_size_pt.is_finite() {
        font_size_pt.clamp(4.0, 288.0)
    } else {
        14.0
    };
    let key = MathCacheKey {
        latex: clean.to_string(),
        font_size_tenths: (clamped_size * 10.0).round() as u32,
        color_rgba: [
            (color_rgba[0].clamp(0.0, 1.0) * 255.0).round() as u8,
            (color_rgba[1].clamp(0.0, 1.0) * 255.0).round() as u8,
            (color_rgba[2].clamp(0.0, 1.0) * 255.0).round() as u8,
            (color_rgba[3].clamp(0.0, 1.0) * 255.0).round() as u8,
        ],
        display,
    };

    if let Some(cached) = MATH_RENDERED_CACHE.with(|c| c.borrow().get(&key).cloned()) {
        return Ok(cached);
    }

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
    options.color = Color::rgb(key.color_rgba[0], key.color_rgba[1], key.color_rgba[2]);
    options.display = display;

    let tree = layout_with_em_size_pt(&ast, font, style, &options.font_size_pt)
        .map_err(|e| format!("Errore layout TeX: {e}"))?;

    let svg_image = render_svg_with_metrics(&tree, font, &options)
        .map_err(|e| format!("Errore generazione SVG: {e}"))?;

    let width_pt = svg_image
        .width_pt
        .as_ratio()
        .map(|(n, d)| n as f64 / d as f64)
        .unwrap_or(0.0);
    let height_pt = svg_image
        .height_pt
        .as_ratio()
        .map(|(n, d)| n as f64 / d as f64)
        .unwrap_or(0.0);
    let baseline_pt = svg_image
        .baseline_pt
        .as_ratio()
        .map(|(n, d)| n as f64 / d as f64)
        .unwrap_or(0.0);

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

    let surface = ImageSurface::create_for_data(data, Format::ARgb32, w, h, stride)
        .map_err(|e| format!("Errore creazione ImageSurface: {e}"))?;

    let rendered = MathRendered {
        surface,
        width_pt,
        height_pt,
        baseline_pt,
    };

    MATH_RENDERED_CACHE.with(|c| {
        let mut map = c.borrow_mut();
        if map.len() > 1000 {
            map.clear();
        }
        map.insert(key, rendered.clone());
    });

    Ok(rendered)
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

/// Svuota la cache delle texture matematiche (ad es. al cambio di documento o per liberare RAM).
pub fn clear_math_cache() {
    MATH_RENDERED_CACHE.with(|c| c.borrow_mut().clear());
    TEXTURE_CACHE.with(|c| c.borrow_mut().clear());
    SURFACE_CACHE.with(|c| c.borrow_mut().clear());
    SVG_CACHE.with(|c| c.borrow_mut().clear());
}
