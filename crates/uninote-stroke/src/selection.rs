use crate::types::{Rect, Stroke};
use serde::{Deserialize, Serialize};

/// Modalità dello strumento di selezione.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum SelectionMode {
    /// Selezione a mano libera tramite contorno poligonale chiuso.
    Lasso,
    /// Selezione tramite rettangolo diagonale trascinato.
    Rectangle,
}

/// Soglia di selezione: almeno 4/5 (80%) dei punti campionati deve essere interno.
fn required_inside_count(n: usize) -> usize {
    n.saturating_mul(4).saturating_add(4) / 5
}

fn rect_is_finite(rect: &Rect) -> bool {
    rect.min_x.is_finite()
        && rect.min_y.is_finite()
        && rect.max_x.is_finite()
        && rect.max_y.is_finite()
}

fn stroke_points_finite(stroke: &Stroke) -> bool {
    stroke
        .points
        .iter()
        .all(|p| p.x.is_finite() && p.y.is_finite())
}

/// Valida il poligono (vertici finiti, non degenere) e ne calcola l'AABB.
/// Restituisce `None` per poligoni non validi, con meno di 3 vertici o tutti collineari/coincidenti.
fn polygon_bounds(polygon: &[(f64, f64)]) -> Option<Rect> {
    if polygon.len() < 3 {
        return None;
    }
    let mut min_x = f64::INFINITY;
    let mut min_y = f64::INFINITY;
    let mut max_x = f64::NEG_INFINITY;
    let mut max_y = f64::NEG_INFINITY;
    for &(x, y) in polygon {
        if !x.is_finite() || !y.is_finite() {
            return None;
        }
        min_x = min_x.min(x);
        min_y = min_y.min(y);
        max_x = max_x.max(x);
        max_y = max_y.max(y);
    }

    // Rifiuta poligoni degeneri (tutti coincidenti o collineari).
    let (x0, y0) = polygon[0];
    let mut ref_pt = None;
    for &(x, y) in &polygon[1..] {
        if x != x0 || y != y0 {
            ref_pt = Some((x, y));
            break;
        }
    }
    let (x1, y1) = ref_pt?;
    let dx = x1 - x0;
    let dy = y1 - y0;
    let all_collinear = polygon[1..]
        .iter()
        .all(|&(x, y)| ((x - x0) * dy - (y - y0) * dx) == 0.0);
    if all_collinear {
        return None;
    }

    Some(Rect::new(min_x, min_y, max_x, max_y))
}

#[inline]
fn point_on_segment(px: f64, py: f64, ax: f64, ay: f64, bx: f64, by: f64) -> bool {
    let abx = bx - ax;
    let aby = by - ay;
    let cross = (px - ax) * aby - (py - ay) * abx;
    let len = abx.hypot(aby);
    let eps = 1e-9;
    if cross.abs() > len * eps + 1e-12 {
        return false;
    }
    px >= ax.min(bx) - eps
        && px <= ax.max(bx) + eps
        && py >= ay.min(by) - eps
        && py <= ay.max(by) + eps
}

/// Variante interna senza validazione: il poligono e il punto sono già garantiti finiti.
/// Semantica bordo: inclusiva (punti su edge o vertice sono considerati interni).
fn point_in_polygon_unchecked(px: f64, py: f64, polygon: &[(f64, f64)]) -> bool {
    let mut inside = false;
    let n = polygon.len();
    let mut j = n - 1;

    for i in 0..n {
        let (ix, iy) = polygon[i];
        let (jx, jy) = polygon[j];

        if point_on_segment(px, py, jx, jy, ix, iy) {
            return true;
        }

        // Verifica se la coordinata Y del punto è compresa tra le quote Y dei due vertici
        if ((iy > py) != (jy > py)) && (px < (jx - ix) * (py - iy) / (jy - iy) + ix) {
            inside = !inside;
        }
        j = i;
    }

    inside
}

/// Algoritmo Ray-Casting (Even-Odd rule) per verificare se un punto 2D (px, py) cade all'interno di un poligono.
///
/// Un raggio orizzontale viene tracciato da (px, py) verso +infinito lungo l'asse X.
/// Ogni intersezione con un segmento del poligono inverte lo stato di appartenenza (dentro/fuori).
/// Semantica bordo: inclusiva (punti su un edge o su un vertice sono considerati interni).
/// Input non finiti o poligoni degeneri restituiscono `false` (SC-20).
pub fn point_in_polygon(px: f64, py: f64, polygon: &[(f64, f64)]) -> bool {
    if !px.is_finite() || !py.is_finite() {
        return false;
    }
    if polygon_bounds(polygon).is_none() {
        return false;
    }
    point_in_polygon_unchecked(px, py, polygon)
}

fn stroke_selected_by_lasso_prepared(
    stroke: &Stroke,
    polygon: &[(f64, f64)],
    bounds: &Rect,
) -> bool {
    if stroke.points.is_empty() || !stroke_points_finite(stroke) {
        return false;
    }
    let Some(bbox) = stroke.bounding_box() else {
        return false;
    };
    // Pre-filtro AABB: un tratto disgiunto dal lazo non può avere punti interni (SC-22).
    if bbox.max_x < bounds.min_x
        || bbox.min_x > bounds.max_x
        || bbox.max_y < bounds.min_y
        || bbox.min_y > bounds.max_y
    {
        return false;
    }

    let n = stroke.points.len();
    let required = required_inside_count(n);
    let mut inside_count = 0usize;
    for (idx, pt) in stroke.points.iter().enumerate() {
        if point_in_polygon_unchecked(pt.x, pt.y, polygon) {
            inside_count += 1;
            if inside_count >= required {
                return true;
            }
        }
        let remaining = n - idx - 1;
        if inside_count + remaining < required {
            return false;
        }
    }
    false
}

/// Determina se un tratto è selezionato dal poligono del lazo.
///
/// Regola geometrica: almeno l'80% (>= 0.80) dei punti campionati del tratto deve cadere all'interno del poligono.
/// Poligoni con vertici non finiti o degeneri e tratti con punti non finiti restituiscono `false` (SC-20).
pub fn is_stroke_selected_by_lasso(stroke: &Stroke, polygon: &[(f64, f64)]) -> bool {
    let Some(bounds) = polygon_bounds(polygon) else {
        return false;
    };
    stroke_selected_by_lasso_prepared(stroke, polygon, &bounds)
}

fn stroke_selected_by_rect_normalized(stroke: &Stroke, norm_rect: &Rect) -> bool {
    if stroke.points.is_empty() || !stroke_points_finite(stroke) {
        return false;
    }
    let Some(bbox) = stroke.bounding_box() else {
        return false;
    };
    if bbox.min_x >= norm_rect.min_x
        && bbox.max_x <= norm_rect.max_x
        && bbox.min_y >= norm_rect.min_y
        && bbox.max_y <= norm_rect.max_y
    {
        return true;
    }
    // Pre-filtro AABB disgiunto (SC-22).
    if bbox.max_x < norm_rect.min_x
        || bbox.min_x > norm_rect.max_x
        || bbox.max_y < norm_rect.min_y
        || bbox.min_y > norm_rect.max_y
    {
        return false;
    }

    let n = stroke.points.len();
    let required = required_inside_count(n);
    let mut inside_count = 0usize;
    for (idx, pt) in stroke.points.iter().enumerate() {
        if pt.x >= norm_rect.min_x
            && pt.x <= norm_rect.max_x
            && pt.y >= norm_rect.min_y
            && pt.y <= norm_rect.max_y
        {
            inside_count += 1;
            if inside_count >= required {
                return true;
            }
        }
        let remaining = n - idx - 1;
        if inside_count + remaining < required {
            return false;
        }
    }
    false
}

/// Determina se un tratto è selezionato da un rettangolo di selezione.
///
/// Regola geometrica: il tratto è selezionato se il suo bounding box è interamente racchiuso nel rettangolo,
/// oppure se almeno l'80% (>= 0.80) dei suoi punti campionati cade all'interno del rettangolo.
/// Rect o punti non finiti restituiscono `false` (SC-20).
pub fn is_stroke_selected_by_rect(stroke: &Stroke, rect: &Rect) -> bool {
    if !rect_is_finite(rect) {
        return false;
    }
    let norm_rect = rect.normalized();
    stroke_selected_by_rect_normalized(stroke, &norm_rect)
}

/// Tratto ausiliario per consentire il passaggio trasparente di Stroke, &Stroke o &&Stroke a SelectionEngine.
pub trait AsStrokeRef {
    fn as_stroke(&self) -> &Stroke;
}

impl AsStrokeRef for Stroke {
    fn as_stroke(&self) -> &Stroke {
        self
    }
}

impl<T: AsStrokeRef> AsStrokeRef for &T {
    fn as_stroke(&self) -> &Stroke {
        (*self).as_stroke()
    }
}

/// Motore geometrico di selezione per tratti vettoriali liberi e bounding box.
pub struct SelectionEngine;

impl SelectionEngine {
    /// Seleziona gli identificatori (`id`) dei tratti che soddisfano la soglia del lazo (>= 80% punti interni).
    pub fn select_lasso<T, I>(strokes: I, lasso_points: &[(f64, f64)]) -> Vec<u64>
    where
        T: AsStrokeRef,
        I: IntoIterator<Item = T>,
    {
        let Some(bounds) = polygon_bounds(lasso_points) else {
            return Vec::new();
        };

        let iter = strokes.into_iter();
        let (lower, _) = iter.size_hint();
        let mut selected = Vec::with_capacity(lower.min(4096));
        for item in iter {
            let stroke = item.as_stroke();
            if stroke_selected_by_lasso_prepared(stroke, lasso_points, &bounds) {
                selected.push(stroke.id);
            }
        }
        selected
    }

    /// Alias di convenienza per `select_lasso`.
    pub fn select_by_lasso<T, I>(strokes: I, lasso_points: &[(f64, f64)]) -> Vec<u64>
    where
        T: AsStrokeRef,
        I: IntoIterator<Item = T>,
    {
        Self::select_lasso(strokes, lasso_points)
    }

    /// Seleziona gli identificatori (`id`) dei tratti che soddisfano il criterio del rettangolo
    /// (bounding box interamente racchiuso oppure >= 80% punti interni).
    pub fn select_rect<T, I>(strokes: I, rect: Rect) -> Vec<u64>
    where
        T: AsStrokeRef,
        I: IntoIterator<Item = T>,
    {
        if !rect_is_finite(&rect) {
            return Vec::new();
        }
        // Normalizzazione unica per tutti i tratti (SC-22).
        let norm_rect = rect.normalized();
        let iter = strokes.into_iter();
        let (lower, _) = iter.size_hint();
        let mut selected = Vec::with_capacity(lower.min(4096));
        for item in iter {
            let stroke = item.as_stroke();
            if stroke_selected_by_rect_normalized(stroke, &norm_rect) {
                selected.push(stroke.id);
            }
        }
        selected
    }

    /// Alias di convenienza per `select_rect`.
    pub fn select_by_rect<T, I>(strokes: I, rect: Rect) -> Vec<u64>
    where
        T: AsStrokeRef,
        I: IntoIterator<Item = T>,
    {
        Self::select_rect(strokes, rect)
    }

    /// Calcola l'AABB unificato (bounding box complessivo) dell'insieme di tratti specificato.
    pub fn compute_selection_bounding_box<T, I>(strokes: I) -> Option<Rect>
    where
        T: AsStrokeRef,
        I: IntoIterator<Item = T>,
    {
        let mut union_box: Option<Rect> = None;
        for item in strokes {
            let stroke = item.as_stroke();
            if let Some(bbox) = stroke.bounding_box() {
                union_box = match union_box {
                    Some(u) => Some(u.union(&bbox)),
                    None => Some(bbox),
                };
            }
        }
        union_box
    }

    /// Alias di convenienza per `compute_selection_bounding_box`.
    pub fn compute_bounding_box<T, I>(strokes: I) -> Option<Rect>
    where
        T: AsStrokeRef,
        I: IntoIterator<Item = T>,
    {
        Self::compute_selection_bounding_box(strokes)
    }
}
