use crate::model::{A4_HEIGHT_PT, A4_WIDTH_PT};
use serde::de::{self, Visitor};
use serde::{Deserialize, Deserializer, Serialize};
use std::fmt;

/// Spaziatura verticale tra le pagine A4 consecutive in punti tipografici.
pub const PAGE_GAP_PT: f64 = 30.0;
/// Margine superiore iniziale del documento prima della prima pagina.
pub const PAGE_TOP_MARGIN_PT: f64 = 30.0;

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Point2D {
    pub x: f64,
    pub y: f64,
}

impl Point2D {
    pub fn new(x: f64, y: f64) -> Self {
        Self { x, y }
    }

    pub fn distance_to(&self, other: &Point2D) -> f64 {
        let dx = self.x - other.x;
        let dy = self.y - other.y;
        (dx * dx + dy * dy).sqrt()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Rect2D {
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
}

impl Rect2D {
    pub fn new(x: f64, y: f64, width: f64, height: f64) -> Self {
        Self {
            x,
            y,
            width,
            height,
        }
    }

    /// Verifica l'appartenenza di un punto. Una larghezza/altezza `+∞`
    /// rappresenta un asse illimitato bidirezionale (contratto lavagna infinita):
    /// la coordinata relativa è sempre contenuta se non è `NaN`.
    pub fn contains(&self, pt: Point2D) -> bool {
        let x_ok = if self.width == f64::INFINITY {
            !pt.x.is_nan()
        } else {
            pt.x >= self.x && pt.x <= self.x + self.width
        };
        let y_ok = if self.height == f64::INFINITY {
            !pt.y.is_nan()
        } else {
            pt.y >= self.y && pt.y <= self.y + self.height
        };
        x_ok && y_ok
    }

    pub fn intersects(&self, other: &Rect2D) -> bool {
        let x_overlap = if self.width == f64::INFINITY || other.width == f64::INFINITY {
            other.width > 0.0 || self.width > 0.0
        } else {
            self.x < other.x + other.width && self.x + self.width > other.x
        };
        let y_overlap = if self.height == f64::INFINITY || other.height == f64::INFINITY {
            other.height > 0.0 || self.height > 0.0
        } else {
            self.y < other.y + other.height && self.y + self.height > other.y
        };
        x_overlap && y_overlap
    }

    pub fn expand(&self, margin: f64) -> Self {
        Self {
            x: self.x - margin,
            y: self.y - margin,
            width: self.width + margin * 2.0,
            height: self.height + margin * 2.0,
        }
    }
}

/// Gestore della trasformazione tra coordinate dello schermo (pixel del widget) e coordinate del documento (pt).
#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
pub struct Viewport {
    pub offset_x: f64,
    pub offset_y: f64,
    pub zoom: f64,
}

fn sanitize_offset(value: f64) -> f64 {
    if value.is_finite() {
        value
    } else {
        0.0
    }
}

fn sanitize_zoom(zoom: f64) -> f64 {
    if zoom.is_finite() {
        zoom.clamp(MIN_ZOOM, MAX_ZOOM)
    } else {
        1.0
    }
}

fn deserialize_optional_f64<'de, D>(deserializer: D) -> Result<Option<f64>, D::Error>
where
    D: Deserializer<'de>,
{
    struct OptionalF64Visitor;

    impl<'de> Visitor<'de> for OptionalF64Visitor {
        type Value = Option<f64>;

        fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
            formatter.write_str("un numero, una stringa float o null")
        }

        fn visit_f64<E: de::Error>(self, value: f64) -> Result<Self::Value, E> {
            Ok(Some(value))
        }

        fn visit_i64<E: de::Error>(self, value: i64) -> Result<Self::Value, E> {
            Ok(Some(value as f64))
        }

        fn visit_u64<E: de::Error>(self, value: u64) -> Result<Self::Value, E> {
            Ok(Some(value as f64))
        }

        fn visit_str<E: de::Error>(self, value: &str) -> Result<Self::Value, E> {
            match value.to_ascii_lowercase().as_str() {
                "inf" | "+inf" | "infinity" | "+infinity" => Ok(Some(f64::INFINITY)),
                "-inf" | "-infinity" => Ok(Some(f64::NEG_INFINITY)),
                "nan" => Ok(Some(f64::NAN)),
                _ => value
                    .parse::<f64>()
                    .map(Some)
                    .map_err(|_| E::custom(format!("valore viewport non valido: {value}"))),
            }
        }

        fn visit_unit<E: de::Error>(self) -> Result<Self::Value, E> {
            Ok(None)
        }

        fn visit_none<E: de::Error>(self) -> Result<Self::Value, E> {
            Ok(None)
        }
    }

    deserializer.deserialize_any(OptionalF64Visitor)
}

impl<'de> Deserialize<'de> for Viewport {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        #[derive(Deserialize)]
        struct ViewportWire {
            #[serde(default, deserialize_with = "deserialize_optional_f64")]
            offset_x: Option<f64>,
            #[serde(default, deserialize_with = "deserialize_optional_f64")]
            offset_y: Option<f64>,
            #[serde(default, deserialize_with = "deserialize_optional_f64")]
            zoom: Option<f64>,
        }

        let wire = ViewportWire::deserialize(deserializer)?;
        Ok(Viewport::new(
            wire.offset_x.unwrap_or(0.0),
            wire.offset_y.unwrap_or(0.0),
            wire.zoom.unwrap_or(1.0),
        ))
    }
}

impl Default for Viewport {
    fn default() -> Self {
        Self {
            offset_x: 60.0,
            offset_y: PAGE_TOP_MARGIN_PT,
            zoom: 1.0,
        }
    }
}

pub const MIN_ZOOM: f64 = 0.25;
pub const MAX_ZOOM: f64 = 10.0;

impl Viewport {
    pub fn new(offset_x: f64, offset_y: f64, zoom: f64) -> Self {
        Self {
            offset_x: sanitize_offset(offset_x),
            offset_y: sanitize_offset(offset_y),
            zoom: sanitize_zoom(zoom),
        }
    }

    /// Converte una coordinata schermo (pixel del widget) in coordinata del documento (pt).
    pub fn screen_to_document(&self, screen_pt: (f64, f64)) -> (f64, f64) {
        let doc_x = (screen_pt.0 - self.offset_x) / self.zoom;
        let doc_y = (screen_pt.1 - self.offset_y) / self.zoom;
        (doc_x, doc_y)
    }

    /// Converte una coordinata documento (pt) in coordinata schermo (pixel del widget).
    pub fn document_to_screen(&self, doc_pt: (f64, f64)) -> (f64, f64) {
        let screen_x = doc_pt.0 * self.zoom + self.offset_x;
        let screen_y = doc_pt.1 * self.zoom + self.offset_y;
        (screen_x, screen_y)
    }

    /// Applica una traslazione di pan. Valori non finiti o somme non finite vengono ignorati.
    pub fn pan(&mut self, dx: f64, dy: f64) {
        if dx.is_finite() {
            let next = self.offset_x + dx;
            if next.is_finite() {
                self.offset_x = next;
            }
        }
        if dy.is_finite() {
            let next = self.offset_y + dy;
            if next.is_finite() {
                self.offset_y = next;
            }
        }
    }

    /// Esegue lo zoom centrato sul puntatore dello schermo.
    /// Mantiene invariate le coordinate documento presenti sotto (pivot_sx, pivot_sy).
    /// Input non finiti o moltiplicatori non positivi sono ignorati.
    pub fn zoom_at(&mut self, pivot_screen: (f64, f64), zoom_multiplier: f64) {
        if !pivot_screen.0.is_finite()
            || !pivot_screen.1.is_finite()
            || !zoom_multiplier.is_finite()
            || zoom_multiplier <= 0.0
        {
            return;
        }
        let current_zoom = sanitize_zoom(self.zoom);
        let doc_x = (pivot_screen.0 - sanitize_offset(self.offset_x)) / current_zoom;
        let doc_y = (pivot_screen.1 - sanitize_offset(self.offset_y)) / current_zoom;
        let new_zoom = (current_zoom * zoom_multiplier).clamp(MIN_ZOOM, MAX_ZOOM);
        if !new_zoom.is_finite() {
            return;
        }
        let new_offset_x = pivot_screen.0 - doc_x * new_zoom;
        let new_offset_y = pivot_screen.1 - doc_y * new_zoom;
        if new_offset_x.is_finite() && new_offset_y.is_finite() {
            self.offset_x = new_offset_x;
            self.offset_y = new_offset_y;
            self.zoom = new_zoom;
        }
    }

    /// Reimposta lo zoom a 100% (1.0), centrando orizzontalmente il foglio A4 nella finestra.
    pub fn reset_zoom_and_center(&mut self, window_width: f64) {
        self.zoom = 1.0;
        let page_w = A4_WIDTH_PT;
        let computed = ((window_width - page_w) / 2.0).max(20.0);
        self.offset_x = if computed.is_finite() { computed } else { 20.0 };
    }

    /// Centra e scala il viewport per inquadrare un bounding box (es. "Centra Contenuto" per Lavagna).
    pub fn center_on_rect(&mut self, rect: Rect2D, win_w: f64, win_h: f64) {
        if !rect.x.is_finite()
            || !rect.y.is_finite()
            || !rect.width.is_finite()
            || !rect.height.is_finite()
            || rect.width <= 0.0
            || rect.height <= 0.0
            || !win_w.is_finite()
            || !win_h.is_finite()
            || win_w <= 0.0
            || win_h <= 0.0
        {
            self.offset_x = if win_w.is_finite() && win_w > 0.0 {
                win_w / 2.0
            } else {
                0.0
            };
            self.offset_y = if win_h.is_finite() && win_h > 0.0 {
                win_h / 2.0
            } else {
                0.0
            };
            self.zoom = 1.0;
            return;
        }

        let padding = 60.0;
        let avail_w = (win_w - padding * 2.0).max(100.0);
        let avail_h = (win_h - padding * 2.0).max(100.0);
        let scale_x = avail_w / rect.width;
        let scale_y = avail_h / rect.height;
        self.zoom = scale_x.min(scale_y).clamp(0.25, 3.0);

        let center_x = rect.x + rect.width / 2.0;
        let center_y = rect.y + rect.height / 2.0;
        let offset_x = win_w / 2.0 - center_x * self.zoom;
        let offset_y = win_h / 2.0 - center_y * self.zoom;
        if offset_x.is_finite() && offset_y.is_finite() {
            self.offset_x = offset_x;
            self.offset_y = offset_y;
        } else {
            self.offset_x = win_w / 2.0;
            self.offset_y = win_h / 2.0;
            self.zoom = 1.0;
        }
    }

    /// Calcola il rettangolo globale della pagina dato il suo indice sequenziale
    /// assumendo un quaderno A4 uniforme.
    ///
    /// LEGACY (C-03): non conosce le dimensioni reali delle pagine. Per documenti
    /// con pagine eterogenee (es. PDF 960×540) usare [`Self::page_rect_in_document`]
    /// oppure direttamente [`crate::model::Document::page_rect`].
    pub fn page_rect(page_index: usize) -> Rect2D {
        let top = PAGE_TOP_MARGIN_PT + (page_index as f64) * (A4_HEIGHT_PT + PAGE_GAP_PT);
        Rect2D::new(0.0, top, A4_WIDTH_PT, A4_HEIGHT_PT)
    }

    /// Variante document-aware di [`Self::page_rect`]: calcola il rettangolo reale
    /// della pagina rispettando altezze e larghezze eterogenee.
    pub fn page_rect_in_document(
        document: &crate::model::Document,
        page_index: usize,
    ) -> Option<Rect2D> {
        document.page_rect(page_index)
    }

    /// Individua l'indice della pagina associata a una data coordinata Y del documento
    /// assumendo un quaderno A4 uniforme.
    ///
    /// LEGACY (C-03): non conosce le altezze reali delle pagine. Per documenti
    /// eterogenei usare [`Self::find_page_index_at_y_in_document`] oppure
    /// direttamente [`crate::model::Document::find_page_index_at_y`].
    pub fn find_page_index_at_y(doc_y: f64, total_pages: usize) -> Option<usize> {
        if total_pages == 0 || doc_y.is_nan() {
            return None;
        }
        if total_pages == 1 {
            return Some(0);
        }

        let stride = A4_HEIGHT_PT + PAGE_GAP_PT;
        let adjusted_y = (doc_y - PAGE_TOP_MARGIN_PT).max(0.0);
        if adjusted_y.is_infinite() {
            return Some(total_pages - 1);
        }
        let index = (adjusted_y / stride).floor() as usize;
        Some(index.min(total_pages - 1))
    }

    /// Variante document-aware di [`Self::find_page_index_at_y`]: usa le altezze
    /// reali delle pagine del documento.
    pub fn find_page_index_at_y_in_document(
        document: &crate::model::Document,
        doc_y: f64,
    ) -> Option<usize> {
        document.find_page_index_at_y(doc_y)
    }
}
