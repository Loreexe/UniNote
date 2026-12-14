//! Accelerated application-level selection engine with 2D R-Tree spatial pre-filtering.

use uninote_core::model::{Item, ItemId, ItemKind, Page};
use uninote_stroke::selection::{
    is_stroke_selected_by_lasso, is_stroke_selected_by_rect, point_in_polygon,
};
use uninote_stroke::types::Rect;

use crate::display_list::{spatial_index_is_usable, with_spatial_candidates, PageItemLookup};

#[inline]
fn rect_is_finite(rect: &Rect) -> bool {
    rect.min_x.is_finite()
        && rect.min_y.is_finite()
        && rect.max_x.is_finite()
        && rect.max_y.is_finite()
}

/// Determina se un'immagine è selezionata da un rettangolo di selezione.
///
/// Regola geometrica: l'immagine è selezionata se il rettangolo di selezione la racchiude interamente
/// oppure se si intersecano/sovrappongono (la sovrapposizione include la sovrapposizione parziale
/// e il semplice contatto sui bordi).
pub fn is_image_selected_by_rect(image: &uninote_core::model::ImageItem, rect: &Rect) -> bool {
    is_rect_selected_by_rect(&image.bbox, rect)
}

/// Determina se un bounding box generico è selezionato da un rettangolo di selezione.
///
/// Semantica: sovrapposizione o inclusione (equivalenti a `intersects`). Gli input
/// non finiti non selezionano nulla.
pub fn is_rect_selected_by_rect(bbox: &Rect, rect: &Rect) -> bool {
    if !rect_is_finite(bbox) || !rect_is_finite(rect) {
        return false;
    }
    let norm_rect = rect.normalized();
    let norm_b = bbox.normalized();
    norm_rect.intersects_rect(&norm_b)
}

/// Poligono di lazo pre-validato con AABB precomputato.
struct LassoShape<'a> {
    polygon: &'a [(f64, f64)],
    min_x: f64,
    min_y: f64,
    max_x: f64,
    max_y: f64,
}

impl<'a> LassoShape<'a> {
    fn new(polygon: &'a [(f64, f64)]) -> Option<Self> {
        if polygon.len() < 3 {
            return None;
        }
        let mut min_x = f64::INFINITY;
        let mut min_y = f64::INFINITY;
        let mut max_x = f64::NEG_INFINITY;
        let mut max_y = f64::NEG_INFINITY;
        for &(px, py) in polygon {
            if !px.is_finite() || !py.is_finite() {
                return None;
            }
            if px < min_x {
                min_x = px;
            }
            if px > max_x {
                max_x = px;
            }
            if py < min_y {
                min_y = py;
            }
            if py > max_y {
                max_y = py;
            }
        }
        if !min_x.is_finite() || !min_y.is_finite() || !max_x.is_finite() || !max_y.is_finite() {
            return None;
        }
        Some(Self {
            polygon,
            min_x,
            min_y,
            max_x,
            max_y,
        })
    }

    #[inline]
    fn aabb(&self) -> Rect {
        Rect::new(self.min_x, self.min_y, self.max_x, self.max_y)
    }
}

#[inline]
fn orientation(a: (f64, f64), b: (f64, f64), c: (f64, f64)) -> f64 {
    (b.0 - a.0) * (c.1 - a.1) - (b.1 - a.1) * (c.0 - a.0)
}

#[inline]
fn on_segment(a: (f64, f64), b: (f64, f64), p: (f64, f64)) -> bool {
    p.0 >= a.0.min(b.0) && p.0 <= a.0.max(b.0) && p.1 >= a.1.min(b.1) && p.1 <= a.1.max(b.1)
}

/// Verifica l'intersezione tra due segmenti (inclusi estremi e casi collineari).
fn segments_intersect(a: (f64, f64), b: (f64, f64), c: (f64, f64), d: (f64, f64)) -> bool {
    let o1 = orientation(a, b, c);
    let o2 = orientation(a, b, d);
    let o3 = orientation(c, d, a);
    let o4 = orientation(c, d, b);

    if ((o1 > 0.0 && o2 < 0.0) || (o1 < 0.0 && o2 > 0.0))
        && ((o3 > 0.0 && o4 < 0.0) || (o3 < 0.0 && o4 > 0.0))
    {
        return true;
    }
    (o1 == 0.0 && on_segment(a, b, c))
        || (o2 == 0.0 && on_segment(a, b, d))
        || (o3 == 0.0 && on_segment(c, d, a))
        || (o4 == 0.0 && on_segment(c, d, b))
}

/// Verifica se un rettangolo normalizzato e un lazo si intersecano o si sovrappongono.
fn lasso_selects_rect(shape: &LassoShape<'_>, norm_b: Rect) -> bool {
    if !rect_is_finite(&norm_b) {
        return false;
    }
    // Pre-filtro AABB poligono-bbox.
    if shape.max_x < norm_b.min_x
        || shape.min_x > norm_b.max_x
        || shape.max_y < norm_b.min_y
        || shape.min_y > norm_b.max_y
    {
        return false;
    }

    let polygon = shape.polygon;
    let center_x = (norm_b.min_x + norm_b.max_x) * 0.5;
    let center_y = (norm_b.min_y + norm_b.max_y) * 0.5;
    if point_in_polygon(center_x, center_y, polygon) {
        return true;
    }

    let corners = [
        (norm_b.min_x, norm_b.min_y),
        (norm_b.max_x, norm_b.min_y),
        (norm_b.max_x, norm_b.max_y),
        (norm_b.min_x, norm_b.max_y),
    ];
    for &(cx, cy) in &corners {
        if point_in_polygon(cx, cy, polygon) {
            return true;
        }
    }

    for &(px, py) in polygon {
        if px >= norm_b.min_x && px <= norm_b.max_x && py >= norm_b.min_y && py <= norm_b.max_y {
            return true;
        }
    }

    // Intersezione lato-rettangolo: copre il caso di lazo sottile che attraversa
    // il bbox senza includere centro/angoli/vertici.
    let edges = [
        (corners[0], corners[1]),
        (corners[1], corners[2]),
        (corners[2], corners[3]),
        (corners[3], corners[0]),
    ];
    let n = polygon.len();
    let mut prev = polygon[n - 1];
    for &cur in polygon {
        for &(e0, e1) in &edges {
            if segments_intersect(prev, cur, e0, e1) {
                return true;
            }
        }
        prev = cur;
    }

    false
}

/// Determina se un bounding box generico è selezionato da un poligono di lazo.
///
/// Regola geometrica: centro o almeno un vertice del bbox nel poligono, oppure
/// almeno un vertice del poligono nel bbox, oppure intersezione tra un lato del
/// poligono e un lato del bbox.
pub fn is_rect_selected_by_lasso(bbox: &Rect, polygon: &[(f64, f64)]) -> bool {
    let Some(shape) = LassoShape::new(polygon) else {
        return false;
    };
    lasso_selects_rect(&shape, bbox.normalized())
}

/// Determina se un'immagine è selezionata da un poligono di lazo.
///
/// Delega alla stessa regola geometrica usata per i bounding box generici.
pub fn is_image_selected_by_lasso(
    image: &uninote_core::model::ImageItem,
    polygon: &[(f64, f64)],
) -> bool {
    is_rect_selected_by_lasso(&image.bbox, polygon)
}

/// Esegue una selezione sugli elementi candidati (indice spaziale o fallback lineare),
/// accumulando direttamente l'unione dei bounding box senza allocazioni intermedie.
fn select_with<F>(page: &Page, query: Rect, mut select_bbox: F) -> (Vec<ItemId>, Option<Rect>)
where
    F: FnMut(&Item) -> Option<Rect>,
{
    let use_index = spatial_index_is_usable(page);
    with_spatial_candidates(page, query, use_index, |candidates| {
        let lookup = PageItemLookup::new(page);
        let mut selected_ids = Vec::new();
        let mut union_bbox: Option<Rect> = None;
        for spatial in candidates {
            let Some(item) = lookup.resolve(spatial) else {
                continue;
            };
            if let Some(bbox) = select_bbox(item) {
                selected_ids.push(item.id);
                let bbox = bbox.normalized();
                union_bbox = Some(match union_bbox {
                    Some(u) => u.union(&bbox),
                    None => bbox,
                });
            }
        }
        (selected_ids, union_bbox)
    })
}

/// Motore di selezione accelerato a livello applicativo con pre-filtraggio spaziale R-Tree.
pub struct AppSelectionEngine;

impl AppSelectionEngine {
    /// Selezione rettangolare accelerata tramite pre-filtraggio su `PageSpatialIndex`.
    pub fn select_rect(page: &Page, rect: &Rect) -> (Vec<ItemId>, Option<Rect>) {
        let norm_rect = rect.normalized();
        if norm_rect.width() < 2.0 && norm_rect.height() < 2.0 {
            return (Vec::new(), None);
        }

        select_with(page, norm_rect, |item| match &item.kind {
            ItemKind::Stroke(s) => {
                if is_stroke_selected_by_rect(s, &norm_rect) {
                    s.bounding_box()
                } else {
                    None
                }
            }
            ItemKind::Image(img) => {
                if is_image_selected_by_rect(img, &norm_rect) {
                    Some(img.bbox.normalized())
                } else {
                    None
                }
            }
            ItemKind::Text(text) => {
                if is_rect_selected_by_rect(&text.bbox, &norm_rect) {
                    Some(text.bbox.normalized())
                } else {
                    None
                }
            }
        })
    }

    /// Selezione lazo accelerata tramite pre-filtraggio AABB su `PageSpatialIndex`.
    pub fn select_lasso(page: &Page, poly: &[(f64, f64)]) -> (Vec<ItemId>, Option<Rect>) {
        let Some(shape) = LassoShape::new(poly) else {
            return (Vec::new(), None);
        };
        select_with(page, shape.aabb(), |item| match &item.kind {
            ItemKind::Stroke(s) => {
                if is_stroke_selected_by_lasso(s, poly) {
                    s.bounding_box()
                } else {
                    None
                }
            }
            ItemKind::Image(img) => {
                if lasso_selects_rect(&shape, img.bbox.normalized()) {
                    Some(img.bbox.normalized())
                } else {
                    None
                }
            }
            ItemKind::Text(text) => {
                if lasso_selects_rect(&shape, text.bbox.normalized()) {
                    Some(text.bbox.normalized())
                } else {
                    None
                }
            }
        })
    }
}

/// Identificatore delle 8 maniglie perimetrali del bounding box di selezione.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum HandleId {
    TopLeft,
    TopMiddle,
    TopRight,
    RightMiddle,
    BottomRight,
    BottomMiddle,
    BottomLeft,
    LeftMiddle,
}

impl HandleId {
    /// Restituisce tutte le 8 maniglie in ordine perimetrale orario a partire da TopLeft.
    pub const ALL: [HandleId; 8] = [
        HandleId::TopLeft,
        HandleId::TopMiddle,
        HandleId::TopRight,
        HandleId::RightMiddle,
        HandleId::BottomRight,
        HandleId::BottomMiddle,
        HandleId::BottomLeft,
        HandleId::LeftMiddle,
    ];

    /// Indica se la maniglia è un vertice d'angolo o un punto mediano di bordo.
    #[inline]
    pub fn is_corner(&self) -> bool {
        matches!(
            self,
            HandleId::TopLeft | HandleId::TopRight | HandleId::BottomRight | HandleId::BottomLeft
        )
    }

    /// Restituisce la maniglia o il bordo opposto da utilizzare come perno fisso (anchor).
    #[inline]
    pub fn opposite(&self) -> HandleId {
        match self {
            HandleId::TopLeft => HandleId::BottomRight,
            HandleId::TopRight => HandleId::BottomLeft,
            HandleId::BottomRight => HandleId::TopLeft,
            HandleId::BottomLeft => HandleId::TopRight,
            HandleId::TopMiddle => HandleId::BottomMiddle,
            HandleId::BottomMiddle => HandleId::TopMiddle,
            HandleId::LeftMiddle => HandleId::RightMiddle,
            HandleId::RightMiddle => HandleId::LeftMiddle,
        }
    }

    /// Calcola la coordinata del punto perno fisso (anchor) in coordinate documento dato l'AABB.
    ///
    /// Il bounding box viene normalizzato; per bbox non finite restituisce un perno neutro
    /// finito `(0.0, 0.0)`.
    pub fn anchor_point(&self, bbox: &Rect) -> (f64, f64) {
        let Some(bbox) = finite_normalized_rect(bbox) else {
            return (0.0, 0.0);
        };
        let mid_x = (bbox.min_x + bbox.max_x) / 2.0;
        let mid_y = (bbox.min_y + bbox.max_y) / 2.0;
        match self {
            HandleId::TopLeft => (bbox.max_x, bbox.max_y),
            HandleId::TopRight => (bbox.min_x, bbox.max_y),
            HandleId::BottomRight => (bbox.min_x, bbox.min_y),
            HandleId::BottomLeft => (bbox.max_x, bbox.min_y),
            HandleId::TopMiddle => (mid_x, bbox.max_y),
            HandleId::BottomMiddle => (mid_x, bbox.min_y),
            HandleId::LeftMiddle => (bbox.max_x, mid_y),
            HandleId::RightMiddle => (bbox.min_x, mid_y),
        }
    }

    /// Calcola la posizione della maniglia in coordinate documento dato l'AABB.
    ///
    /// Il bounding box viene normalizzato; per bbox non finite restituisce `(0.0, 0.0)`.
    pub fn position(&self, bbox: &Rect) -> (f64, f64) {
        let Some(bbox) = finite_normalized_rect(bbox) else {
            return (0.0, 0.0);
        };
        let mid_x = (bbox.min_x + bbox.max_x) / 2.0;
        let mid_y = (bbox.min_y + bbox.max_y) / 2.0;
        match self {
            HandleId::TopLeft => (bbox.min_x, bbox.min_y),
            HandleId::TopMiddle => (mid_x, bbox.min_y),
            HandleId::TopRight => (bbox.max_x, bbox.min_y),
            HandleId::RightMiddle => (bbox.max_x, mid_y),
            HandleId::BottomRight => (bbox.max_x, bbox.max_y),
            HandleId::BottomMiddle => (mid_x, bbox.max_y),
            HandleId::BottomLeft => (bbox.min_x, bbox.max_y),
            HandleId::LeftMiddle => (bbox.min_x, mid_y),
        }
    }
}

/// Normalizza un rettangolo solo se tutte le coordinate sono finite.
#[inline]
fn finite_normalized_rect(bbox: &Rect) -> Option<Rect> {
    if rect_is_finite(bbox) {
        Some(bbox.normalized())
    } else {
        None
    }
}

/// Tipologia di operazione di trascinamento interattivo sulla selezione.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SelectionDragKind {
    #[default]
    None,
    Translate,
    ScaleHandle(HandleId),
}

/// Esito dell'hit-test sul bounding box e sulle sue maniglie.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SelectionHitTestResult {
    /// Contatto su una delle 8 maniglie di ridimensionamento perimetrali.
    Handle(HandleId),
    /// Contatto sul corpo interno del bounding box o sul grip centrale (traslazione).
    Body,
    /// Clic esterno: deselezione e avvio nuovo gesto lazo/rettangolo.
    None,
}

/// Calcola i fattori di scala (scale_x, scale_y) e il perno (origin_x, origin_y) rispetto al perno opposto.
///
/// Corner scaling: blocco rapporto d'aspetto (default) tramite proiezione ortogonale su diagonale o libero 2D.
/// Edge scaling: 1D lungo la normale (Sx=1 oppure Sy=1).
/// Clamp factor >= 0.05 e dimensione minima >= 5.0 pt lungo gli assi scalati con protezione anti-singolarità.
pub fn compute_scale_factors(
    handle: HandleId,
    bbox: &Rect,
    cur_doc_pt: (f64, f64),
    lock_aspect: bool,
) -> ((f64, f64), (f64, f64)) {
    let Some(bbox) = finite_normalized_rect(bbox) else {
        return ((0.0, 0.0), (1.0, 1.0));
    };

    let (ox, oy) = handle.anchor_point(&bbox);
    if !ox.is_finite() || !oy.is_finite() {
        return ((0.0, 0.0), (1.0, 1.0));
    }
    if !cur_doc_pt.0.is_finite() || !cur_doc_pt.1.is_finite() {
        return ((ox, oy), (1.0, 1.0));
    }

    let (p0_x, p0_y) = handle.position(&bbox);
    let v0_x = p0_x - ox;
    let v0_y = p0_y - oy;
    let v_x = cur_doc_pt.0 - ox;
    let v_y = cur_doc_pt.1 - oy;

    // Dimensioni reali della bbox (già normalizzata). Gli assi con dimensione
    // trascurabile vengono considerati degeneri: non si applica `MIN_DIMENSION / eps`
    // né si propaga un fattore enorme all'altro asse con `lock_aspect`.
    const DEGENERATE_EPS: f64 = 1e-4;
    let w0 = bbox.max_x - bbox.min_x;
    let h0 = bbox.max_y - bbox.min_y;
    let w_degenerate = w0 <= DEGENERATE_EPS;
    let h_degenerate = h0 <= DEGENERATE_EPS;

    let (mut sx, mut sy) = match handle {
        HandleId::LeftMiddle => {
            let factor = if w_degenerate {
                1.0
            } else {
                (bbox.max_x - cur_doc_pt.0) / w0
            };
            (factor, 1.0)
        }
        HandleId::RightMiddle => {
            let factor = if w_degenerate {
                1.0
            } else {
                (cur_doc_pt.0 - bbox.min_x) / w0
            };
            (factor, 1.0)
        }
        HandleId::TopMiddle => {
            let factor = if h_degenerate {
                1.0
            } else {
                (bbox.max_y - cur_doc_pt.1) / h0
            };
            (1.0, factor)
        }
        HandleId::BottomMiddle => {
            let factor = if h_degenerate {
                1.0
            } else {
                (cur_doc_pt.1 - bbox.min_y) / h0
            };
            (1.0, factor)
        }
        HandleId::TopLeft | HandleId::TopRight | HandleId::BottomRight | HandleId::BottomLeft => {
            if lock_aspect {
                let dot = v_x * v0_x + v_y * v0_y;
                let len_sq = v0_x * v0_x + v0_y * v0_y;
                let uniform_scale = if len_sq > 1e-6 { dot / len_sq } else { 1.0 };
                (uniform_scale, uniform_scale)
            } else {
                let factor_x = if v0_x.abs() > DEGENERATE_EPS {
                    v_x / v0_x
                } else {
                    1.0
                };
                let factor_y = if v0_y.abs() > DEGENERATE_EPS {
                    v_y / v0_y
                } else {
                    1.0
                };
                (factor_x, factor_y)
            }
        }
    };

    if !sx.is_finite() {
        sx = 1.0;
    }
    if !sy.is_finite() {
        sy = 1.0;
    }

    const MIN_SCALE: f64 = 0.05;
    const MIN_DIMENSION: f64 = 5.0;

    match handle {
        HandleId::LeftMiddle | HandleId::RightMiddle => {
            sx = sx.max(MIN_SCALE);
            if !w_degenerate && w0 * sx < MIN_DIMENSION {
                sx = MIN_DIMENSION / w0;
            }
            sy = 1.0;
        }
        HandleId::TopMiddle | HandleId::BottomMiddle => {
            sx = 1.0;
            sy = sy.max(MIN_SCALE);
            if !h_degenerate && h0 * sy < MIN_DIMENSION {
                sy = MIN_DIMENSION / h0;
            }
        }
        HandleId::TopLeft | HandleId::TopRight | HandleId::BottomRight | HandleId::BottomLeft => {
            sx = sx.max(MIN_SCALE);
            sy = sy.max(MIN_SCALE);
            if !w_degenerate && w0 * sx < MIN_DIMENSION {
                sx = MIN_DIMENSION / w0;
            }
            if !h_degenerate && h0 * sy < MIN_DIMENSION {
                sy = MIN_DIMENSION / h0;
            }
            if lock_aspect {
                let max_s = sx.max(sy);
                sx = max_s;
                sy = max_s;
            }
        }
    }

    ((ox, oy), (sx, sy))
}

/// Altezza di ripiego (in punti) usata quando il reflow del testo non produce
/// un'altezza valida e il bounding box originale non ne fornisce una utilizzabile.
const FALLBACK_TEXT_HEIGHT_PT: f64 = 28.0;

/// Indica se la maniglia ridimensiona la larghezza di una casella di testo.
///
/// Sono abilitate le due maniglie laterali (`LeftMiddle`, `RightMiddle`) e i
/// quattro vertici d'angolo. Le maniglie mediane superiore e inferiore sono
/// escluse: per il testo l'altezza deriva sempre dal reflow e non è
/// trascinabile direttamente con il mouse/stilo.
#[inline]
pub fn handle_resizes_text_width(handle: HandleId) -> bool {
    matches!(
        handle,
        HandleId::LeftMiddle
            | HandleId::RightMiddle
            | HandleId::TopLeft
            | HandleId::TopRight
            | HandleId::BottomRight
            | HandleId::BottomLeft
    )
}

/// Calcola il nuovo bounding box di una casella di testo ridimensionata con reflow dinamico.
///
/// Semantica orizzontale (il bordo indicato resta fisso):
/// - `RightMiddle`: bordo sinistro fisso; larghezza = `(cur.x - bbox.min_x).max(min_width)`;
/// - `LeftMiddle`: bordo destro fisso; larghezza = `(bbox.max_x - cur.x).max(min_width)`;
/// - vertici: il bordo opposto resta fisso orizzontalmente (`TopLeft`/`BottomLeft` ->
///   bordo destro; `TopRight`/`BottomRight` -> bordo sinistro) e la larghezza è la
///   distanza orizzontale dal bordo fisso, clampata a `min_width`.
///
/// L'altezza non è mai derivata dal trascinamento verticale: viene sempre ricalcolata
/// con `measure_height(width)` (reflow del testo, nessuna deformazione di matrice).
/// Per tutte le maniglie il bordo superiore (`min_y`) resta fisso e la casella cresce
/// verso il basso, così il testo non "salta" verticalmente durante il ridimensionamento.
///
/// Se `measure_height` restituisce un valore non finito o non positivo si ripiega
/// sull'altezza originale del bounding box, oppure su 28pt se anche quella non è valida.
/// Ritorna `None` per `TopMiddle`/`BottomMiddle` (altezza non trascinabile), per input
/// non finiti e per geometrie degeneri (larghezza risultante non positiva).
pub fn compute_text_reflow_bbox(
    handle: HandleId,
    bbox: &Rect,
    cur_doc_pt: (f64, f64),
    min_width: f64,
    measure_height: impl Fn(f64) -> f64,
) -> Option<Rect> {
    let (cur_x, cur_y) = cur_doc_pt;
    if !cur_x.is_finite() || !cur_y.is_finite() || !min_width.is_finite() {
        return None;
    }
    if !bbox.min_x.is_finite()
        || !bbox.min_y.is_finite()
        || !bbox.max_x.is_finite()
        || !bbox.max_y.is_finite()
    {
        return None;
    }

    // Normalizza l'input (il bbox in arrivo può essere invertito) e clampa la larghezza minima.
    let b = bbox.normalized();
    let min_w = min_width.max(0.0);

    let (min_x, max_x) = match handle {
        HandleId::RightMiddle => {
            let width = (cur_x - b.min_x).max(min_w);
            (b.min_x, b.min_x + width)
        }
        HandleId::LeftMiddle | HandleId::TopLeft | HandleId::BottomLeft => {
            let width = (b.max_x - cur_x).max(min_w);
            (b.max_x - width, b.max_x)
        }
        HandleId::TopRight | HandleId::BottomRight => {
            let width = (cur_x - b.min_x).max(min_w);
            (b.min_x, b.min_x + width)
        }
        HandleId::TopMiddle | HandleId::BottomMiddle => return None,
    };

    let width = max_x - min_x;
    if !width.is_finite() || width <= 0.0 {
        return None;
    }

    // Reflow: altezza sempre funzione della larghezza finale (mai del drag verticale).
    let mut height = measure_height(width);
    if !height.is_finite() || height <= 0.0 {
        height = b.height();
    }
    if !height.is_finite() || height <= 0.0 {
        height = FALLBACK_TEXT_HEIGHT_PT;
    }

    let out = Rect::new(min_x, b.min_y, max_x, b.min_y + height).normalized();
    if !out.min_x.is_finite()
        || !out.min_y.is_finite()
        || !out.max_x.is_finite()
        || !out.max_y.is_finite()
    {
        return None;
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_handle_all_count_and_corners() {
        assert_eq!(HandleId::ALL.len(), 8);
        assert!(HandleId::TopLeft.is_corner());
        assert!(HandleId::TopRight.is_corner());
        assert!(HandleId::BottomRight.is_corner());
        assert!(HandleId::BottomLeft.is_corner());
        assert!(!HandleId::TopMiddle.is_corner());
        assert!(!HandleId::BottomMiddle.is_corner());
        assert!(!HandleId::LeftMiddle.is_corner());
        assert!(!HandleId::RightMiddle.is_corner());
    }

    #[test]
    fn test_handle_opposite_symmetry() {
        for handle in HandleId::ALL {
            assert_eq!(handle.opposite().opposite(), handle);
        }
    }

    #[test]
    fn test_handle_anchor_and_position() {
        let bbox = Rect::new(10.0, 20.0, 110.0, 220.0);
        // w = 100, h = 200, mid_x = 60, mid_y = 120
        assert_eq!(HandleId::TopLeft.position(&bbox), (10.0, 20.0));
        assert_eq!(HandleId::TopLeft.anchor_point(&bbox), (110.0, 220.0));

        assert_eq!(HandleId::BottomRight.position(&bbox), (110.0, 220.0));
        assert_eq!(HandleId::BottomRight.anchor_point(&bbox), (10.0, 20.0));

        assert_eq!(HandleId::TopMiddle.position(&bbox), (60.0, 20.0));
        assert_eq!(HandleId::TopMiddle.anchor_point(&bbox), (60.0, 220.0));

        assert_eq!(HandleId::RightMiddle.position(&bbox), (110.0, 120.0));
        assert_eq!(HandleId::RightMiddle.anchor_point(&bbox), (10.0, 120.0));
    }

    /// Bounding box di riferimento per i test di reflow: larghezza 200pt, altezza 100pt.
    fn sample_bbox() -> Rect {
        Rect::new(100.0, 100.0, 300.0, 200.0)
    }

    /// Misura finta con altezza inversamente proporzionale alla larghezza:
    /// utile per verificare che il reflow ricalcoli sempre l'altezza.
    fn fake_measure(width: f64) -> f64 {
        1000.0 / width.max(1.0)
    }

    #[test]
    fn test_handle_resizes_text_width_flags() {
        for handle in HandleId::ALL {
            let expected = matches!(
                handle,
                HandleId::LeftMiddle
                    | HandleId::RightMiddle
                    | HandleId::TopLeft
                    | HandleId::TopRight
                    | HandleId::BottomRight
                    | HandleId::BottomLeft
            );
            assert_eq!(
                handle_resizes_text_width(handle),
                expected,
                "esito inatteso per {handle:?}"
            );
        }
        assert!(!handle_resizes_text_width(HandleId::TopMiddle));
        assert!(!handle_resizes_text_width(HandleId::BottomMiddle));
        assert_eq!(
            HandleId::ALL
                .iter()
                .filter(|h| handle_resizes_text_width(**h))
                .count(),
            6
        );
    }

    #[test]
    fn test_reflow_clamps_to_min_width() {
        let bbox = sample_bbox();
        let min_width = 60.0;
        // Per ogni maniglia abilitata il drag porta la larghezza sotto il minimo.
        let cases = [
            (HandleId::RightMiddle, (0.0, 150.0)),
            (HandleId::LeftMiddle, (500.0, 150.0)),
            (HandleId::TopLeft, (1000.0, 120.0)),
            (HandleId::TopRight, (-1000.0, 120.0)),
            (HandleId::BottomLeft, (1000.0, 180.0)),
            (HandleId::BottomRight, (-1000.0, 180.0)),
        ];
        for (handle, cur) in cases {
            let out = compute_text_reflow_bbox(handle, &bbox, cur, min_width, fake_measure)
                .expect("reflow atteso per maniglia orizzontale");
            assert!(
                (out.width() - min_width).abs() < 1e-9,
                "{handle:?}: larghezza {} != {min_width}",
                out.width()
            );
            assert!(out.height() > 0.0, "{handle:?}: altezza non positiva");
            assert_eq!(out.min_y, bbox.min_y, "{handle:?}: bordo superiore mobile");
            assert_eq!(out.normalized(), out, "{handle:?}: rect non normalizzato");
        }
    }

    #[test]
    fn test_reflow_anchor_per_handle() {
        let bbox = sample_bbox();
        let cur = (220.0, 150.0);
        let min_width = 60.0;

        // RightMiddle: bordo sinistro fisso.
        let right_mid =
            compute_text_reflow_bbox(HandleId::RightMiddle, &bbox, cur, min_width, fake_measure)
                .expect("RightMiddle");
        assert_eq!(right_mid.min_x, bbox.min_x);
        assert_eq!(right_mid.max_x, 220.0);
        assert_eq!(right_mid.min_y, bbox.min_y);
        assert!((right_mid.height() - fake_measure(120.0)).abs() < 1e-9);

        // LeftMiddle: bordo destro fisso.
        let left_mid =
            compute_text_reflow_bbox(HandleId::LeftMiddle, &bbox, cur, min_width, fake_measure)
                .expect("LeftMiddle");
        assert_eq!(left_mid.max_x, bbox.max_x);
        assert_eq!(left_mid.min_x, 220.0);
        assert_eq!(left_mid.min_y, bbox.min_y);
        assert!((left_mid.height() - fake_measure(80.0)).abs() < 1e-9);

        // Vertici di sinistra: bordo destro fisso.
        for handle in [HandleId::TopLeft, HandleId::BottomLeft] {
            let out = compute_text_reflow_bbox(handle, &bbox, cur, min_width, fake_measure)
                .expect("vertice sinistro");
            assert_eq!(out.max_x, bbox.max_x, "{handle:?}: bordo destro mobile");
            assert_eq!(out.min_x, bbox.max_x - 80.0, "{handle:?}");
            assert_eq!(out.min_y, bbox.min_y, "{handle:?}: bordo superiore mobile");
            assert!(
                (out.height() - fake_measure(80.0)).abs() < 1e-9,
                "{handle:?}"
            );
            assert_eq!(out.normalized(), out, "{handle:?}: rect non normalizzato");
        }

        // Vertici di destra: bordo sinistro fisso.
        for handle in [HandleId::TopRight, HandleId::BottomRight] {
            let out = compute_text_reflow_bbox(handle, &bbox, cur, min_width, fake_measure)
                .expect("vertice destro");
            assert_eq!(out.min_x, bbox.min_x, "{handle:?}: bordo sinistro mobile");
            assert_eq!(out.max_x, bbox.min_x + 120.0, "{handle:?}");
            assert_eq!(out.min_y, bbox.min_y, "{handle:?}: bordo superiore mobile");
            assert!(
                (out.height() - fake_measure(120.0)).abs() < 1e-9,
                "{handle:?}"
            );
            assert_eq!(out.normalized(), out, "{handle:?}: rect non normalizzato");
        }
    }

    #[test]
    fn test_reflow_height_grows_as_width_shrinks() {
        let bbox = sample_bbox();
        let wide = compute_text_reflow_bbox(
            HandleId::RightMiddle,
            &bbox,
            (300.0, 150.0),
            60.0,
            fake_measure,
        )
        .expect("drag largo");
        let narrow = compute_text_reflow_bbox(
            HandleId::RightMiddle,
            &bbox,
            (160.0, 150.0),
            60.0,
            fake_measure,
        )
        .expect("drag stretto");

        assert_eq!(wide.width(), 200.0);
        assert_eq!(narrow.width(), 60.0);
        assert!((wide.height() - 5.0).abs() < 1e-9);
        assert!((narrow.height() - 1000.0 / 60.0).abs() < 1e-9);
        assert!(
            narrow.height() > wide.height(),
            "altezza {} non maggiore di {}",
            narrow.height(),
            wide.height()
        );
    }

    #[test]
    fn test_reflow_inverted_drag_does_not_panic_and_clamps() {
        let bbox = sample_bbox();
        let min_width = 60.0;

        // RightMiddle trascinato oltre il bordo sinistro.
        let out = compute_text_reflow_bbox(
            HandleId::RightMiddle,
            &bbox,
            (-500.0, 150.0),
            min_width,
            fake_measure,
        )
        .expect("drag invertito RightMiddle");
        assert_eq!(out.min_x, bbox.min_x);
        assert!((out.width() - min_width).abs() < 1e-9);

        // LeftMiddle trascinato oltre il bordo destro.
        let out = compute_text_reflow_bbox(
            HandleId::LeftMiddle,
            &bbox,
            (900.0, 150.0),
            min_width,
            fake_measure,
        )
        .expect("drag invertito LeftMiddle");
        assert_eq!(out.max_x, bbox.max_x);
        assert!((out.width() - min_width).abs() < 1e-9);

        // TopLeft trascinato oltre il bordo destro: il bordo destro resta fisso.
        let out = compute_text_reflow_bbox(
            HandleId::TopLeft,
            &bbox,
            (900.0, 120.0),
            min_width,
            fake_measure,
        )
        .expect("drag invertito TopLeft");
        assert_eq!(out.max_x, bbox.max_x);
        assert!((out.width() - min_width).abs() < 1e-9);

        // BottomRight trascinato oltre il bordo sinistro: il bordo sinistro resta fisso.
        let out = compute_text_reflow_bbox(
            HandleId::BottomRight,
            &bbox,
            (-500.0, 180.0),
            min_width,
            fake_measure,
        )
        .expect("drag invertito BottomRight");
        assert_eq!(out.min_x, bbox.min_x);
        assert!((out.width() - min_width).abs() < 1e-9);
    }

    #[test]
    fn test_reflow_none_for_vertical_handles() {
        let bbox = sample_bbox();
        assert!(compute_text_reflow_bbox(
            HandleId::TopMiddle,
            &bbox,
            (200.0, 50.0),
            60.0,
            fake_measure
        )
        .is_none());
        assert!(compute_text_reflow_bbox(
            HandleId::BottomMiddle,
            &bbox,
            (200.0, 300.0),
            60.0,
            fake_measure
        )
        .is_none());
    }

    #[test]
    fn test_reflow_none_for_non_finite_inputs() {
        let bbox = sample_bbox();
        for cur in [
            (f64::NAN, 150.0),
            (150.0, f64::NAN),
            (f64::INFINITY, 150.0),
            (150.0, f64::NEG_INFINITY),
        ] {
            assert!(
                compute_text_reflow_bbox(HandleId::RightMiddle, &bbox, cur, 60.0, fake_measure)
                    .is_none(),
                "cur non finito {cur:?} non ha prodotto None"
            );
        }

        for bad_bbox in [
            Rect::new(f64::NAN, 100.0, 300.0, 200.0),
            Rect::new(100.0, f64::NAN, 300.0, 200.0),
            Rect::new(100.0, 100.0, f64::INFINITY, 200.0),
            Rect::new(100.0, 100.0, 300.0, f64::NEG_INFINITY),
        ] {
            assert!(
                compute_text_reflow_bbox(
                    HandleId::TopLeft,
                    &bad_bbox,
                    (150.0, 150.0),
                    60.0,
                    fake_measure
                )
                .is_none(),
                "bbox non finito non ha prodotto None"
            );
        }

        for bad_min_width in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
            assert!(
                compute_text_reflow_bbox(
                    HandleId::LeftMiddle,
                    &bbox,
                    (150.0, 150.0),
                    bad_min_width,
                    fake_measure
                )
                .is_none(),
                "min_width non finito {bad_min_width} non ha prodotto None"
            );
        }
    }

    #[test]
    fn test_reflow_height_fallback_for_invalid_measure() {
        let bbox = sample_bbox(); // altezza originale 100pt
        let nan_measure = |_w: f64| f64::NAN;
        let infinite_measure = |_w: f64| f64::INFINITY;
        let negative_measure = |_w: f64| -5.0;

        for out in [
            compute_text_reflow_bbox(
                HandleId::RightMiddle,
                &bbox,
                (200.0, 150.0),
                60.0,
                nan_measure,
            ),
            compute_text_reflow_bbox(
                HandleId::RightMiddle,
                &bbox,
                (200.0, 150.0),
                60.0,
                infinite_measure,
            ),
            compute_text_reflow_bbox(
                HandleId::RightMiddle,
                &bbox,
                (200.0, 150.0),
                60.0,
                negative_measure,
            ),
        ] {
            let out = out.expect("fallback atteso");
            assert!((out.height() - 100.0).abs() < 1e-9);
            assert!(out.height() > 0.0);
        }

        // Bounding box degenere (altezza nulla): fallback a 28pt.
        let degenerate = Rect::new(100.0, 100.0, 300.0, 100.0);
        let out = compute_text_reflow_bbox(
            HandleId::RightMiddle,
            &degenerate,
            (200.0, 100.0),
            60.0,
            nan_measure,
        )
        .expect("fallback 28pt atteso");
        assert!((out.height() - FALLBACK_TEXT_HEIGHT_PT).abs() < 1e-9);
        assert!((out.height() - 28.0).abs() < 1e-9);
    }

    #[test]
    fn test_reflow_idempotent() {
        let bbox = sample_bbox();
        let cur = (175.0, 175.0);
        let min_width = 60.0;
        for handle in HandleId::ALL {
            if !handle_resizes_text_width(handle) {
                continue;
            }
            let first = compute_text_reflow_bbox(handle, &bbox, cur, min_width, fake_measure)
                .expect("primo reflow");
            let second = compute_text_reflow_bbox(handle, &first, cur, min_width, fake_measure)
                .expect("secondo reflow");
            assert_eq!(first, second, "{handle:?}: reflow non idempotente");
        }
    }

    #[test]
    fn test_reflow_normalizes_inverted_bbox() {
        // Input invertito: il bbox in arrivo può avere max < min.
        let inverted = Rect::new(300.0, 200.0, 100.0, 100.0);
        let out = compute_text_reflow_bbox(
            HandleId::RightMiddle,
            &inverted,
            (160.0, 150.0),
            60.0,
            fake_measure,
        )
        .expect("bbox invertito");
        assert_eq!(out.min_x, 100.0);
        assert_eq!(out.max_x, 160.0);
        assert_eq!(out.min_y, 100.0);
        assert!(out.max_y > out.min_y);
        assert_eq!(out.normalized(), out);
    }

    #[test]
    fn test_reflow_rejects_degenerate_width() {
        let bbox = sample_bbox();
        // Larghezza risultante nulla con min_width non positivo: geometria degenere.
        assert!(compute_text_reflow_bbox(
            HandleId::RightMiddle,
            &bbox,
            (bbox.min_x, 150.0),
            0.0,
            fake_measure
        )
        .is_none());
    }
}
