use crate::types::{StrokePoint, StrokeStyle};

/// Calcola lo spessore del tratto dato un valore di pressione e lo stile corrente.
///
/// Robusto a input non finiti: pressione, base o fattori NaN/Inf non propagano valori
/// non numerici nel punto geometrico (SC-13).
pub fn compute_width(pressure: Option<f64>, style: &StrokeStyle) -> f64 {
    let base = if style.base_width.is_finite() {
        style.base_width.max(0.0)
    } else {
        0.0
    };
    let min_factor = if style.min_width_factor.is_finite() {
        style.min_width_factor
    } else {
        1.0
    };
    let max_factor = if style.max_width_factor.is_finite() {
        style.max_width_factor
    } else {
        1.0
    };
    match pressure {
        Some(p) if p.is_finite() => {
            // Curva esponenziale/potenza dolce per sensibilità naturale alla pressione
            let clamped_p = p.clamp(0.0, 1.0);
            let factor = min_factor + (max_factor - min_factor) * clamped_p.powf(1.15);
            (base * factor).max(0.0)
        }
        _ => {
            // Dispositivi privi di pressione (mouse, trackpad, stilo capacitivo passivo)
            base
        }
    }
}

/// Calcola la distanza euclidea tra due coordinate 2D.
pub fn distance(p1: (f64, f64), p2: (f64, f64)) -> f64 {
    (p2.0 - p1.0).hypot(p2.1 - p1.1)
}

/// Calcola la soglia dinamica di spostamento massimo per classificare un tratto
/// a più punti come punto isolato (dot/tap con micro-jitter), proporzionale allo spessore base.
#[inline]
pub fn dot_max_travel(base_width: f64) -> f64 {
    let base = if base_width.is_finite() && base_width > 0.0 {
        base_width
    } else {
        StrokeStyle::default().base_width
    };
    (base * 0.6).clamp(0.20, 1.8)
}

/// Verifica se una sequenza di punti rappresenta un punto isolato (dot/click rapido).
pub fn is_discrete_dot(points: &[StrokePoint], max_travel_px: f64) -> bool {
    if points.is_empty() {
        return false;
    }
    if points.len() == 1 {
        return true;
    }
    if !max_travel_px.is_finite() || max_travel_px < 0.0 {
        return false;
    }

    let first = &points[0];
    for p in &points[1..] {
        if distance((first.x, first.y), (p.x, p.y)) > max_travel_px {
            return false;
        }
    }
    true
}

/// Segmento di curva di Bézier cubica definito da punto iniziale, due punti di controllo e punto finale,
/// con spessori iniziale e finale associati.
#[derive(Debug, Clone, PartialEq)]
pub struct CubicBezierSegment {
    pub p0: (f64, f64),
    pub cp1: (f64, f64),
    pub cp2: (f64, f64),
    pub p1: (f64, f64),
    pub width0: f64,
    pub width1: f64,
}

impl CubicBezierSegment {
    /// Trasla il segmento di Bézier di un offset (dx, dy) in-place a zero ri-calcoli spline.
    /// Input non finiti vengono ignorati (SC-11).
    #[inline]
    pub fn translate(&mut self, dx: f64, dy: f64) {
        if !dx.is_finite() || !dy.is_finite() {
            return;
        }
        self.p0.0 += dx;
        self.p0.1 += dy;
        self.cp1.0 += dx;
        self.cp1.1 += dy;
        self.cp2.0 += dx;
        self.cp2.1 += dy;
        self.p1.0 += dx;
        self.p1.1 += dy;
    }

    /// Scala il segmento di Bézier rispetto a un'origine (origin_x, origin_y) con fattori (sx, sy).
    /// Lo spessore del tratto viene scalato isotropicamente con la media geometrica dei moduli
    /// dei fattori (invertibile anche per scale anisotrope).
    /// Input non finiti vengono ignorati (SC-11).
    #[inline]
    pub fn scale(&mut self, sx: f64, sy: f64, origin_x: f64, origin_y: f64) {
        if !sx.is_finite() || !sy.is_finite() || !origin_x.is_finite() || !origin_y.is_finite() {
            return;
        }
        let scale_pt = |p: (f64, f64)| {
            (
                origin_x + (p.0 - origin_x) * sx,
                origin_y + (p.1 - origin_y) * sy,
            )
        };
        self.p0 = scale_pt(self.p0);
        self.cp1 = scale_pt(self.cp1);
        self.cp2 = scale_pt(self.cp2);
        self.p1 = scale_pt(self.p1);

        let sw = (sx * sy).abs().sqrt();
        self.width0 *= sw;
        self.width1 *= sw;
    }

    /// Ruota il segmento di Bézier di un angolo (in radianti) rispetto a un centro (origin_x, origin_y).
    /// Input non finiti vengono ignorati (SC-11).
    #[inline]
    pub fn rotate(&mut self, angle_rad: f64, origin_x: f64, origin_y: f64) {
        if !angle_rad.is_finite() || !origin_x.is_finite() || !origin_y.is_finite() {
            return;
        }
        let cos_a = angle_rad.cos();
        let sin_a = angle_rad.sin();
        let rotate_pt = |p: (f64, f64)| {
            let dx = p.0 - origin_x;
            let dy = p.1 - origin_y;
            (
                origin_x + dx * cos_a - dy * sin_a,
                origin_y + dx * sin_a + dy * cos_a,
            )
        };
        self.p0 = rotate_pt(self.p0);
        self.cp1 = rotate_pt(self.cp1);
        self.cp2 = rotate_pt(self.cp2);
        self.p1 = rotate_pt(self.p1);
    }

    /// Valuta la coordinata 2D (x, y) lungo la curva per il parametro t in [0.0, 1.0].
    pub fn evaluate(&self, t: f64) -> (f64, f64) {
        let t = t.clamp(0.0, 1.0);
        let u = 1.0 - t;
        let tt = t * t;
        let uu = u * u;
        let uuu = uu * u;
        let ttt = tt * t;

        let x = uuu * self.p0.0
            + 3.0 * uu * t * self.cp1.0
            + 3.0 * u * tt * self.cp2.0
            + ttt * self.p1.0;

        let y = uuu * self.p0.1
            + 3.0 * uu * t * self.cp1.1
            + 3.0 * u * tt * self.cp2.1
            + ttt * self.p1.1;

        (x, y)
    }

    /// Valuta lo spessore interpolato linearmente lungo la curva per il parametro t in [0.0, 1.0].
    pub fn evaluate_width(&self, t: f64) -> f64 {
        let t = t.clamp(0.0, 1.0);
        self.width0 + t * (self.width1 - self.width0)
    }

    /// Stima conservativa (limite superiore) della lunghezza d'arco del segmento di Bézier cubico
    /// tramite la lunghezza del poligono di controllo, senza sottostime su curve molto piegate.
    pub fn approximate_length(&self) -> f64 {
        let chord = distance(self.p0, self.p1);
        let net = distance(self.p0, self.cp1)
            + distance(self.cp1, self.cp2)
            + distance(self.cp2, self.p1);
        net.max(chord)
    }

    /// Verifica se tutte le coordinate e gli spessori del segmento sono valori numerici finiti (non NaN né Inf).
    #[inline]
    pub fn is_finite(&self) -> bool {
        self.p0.0.is_finite()
            && self.p0.1.is_finite()
            && self.cp1.0.is_finite()
            && self.cp1.1.is_finite()
            && self.cp2.0.is_finite()
            && self.cp2.1.is_finite()
            && self.p1.0.is_finite()
            && self.p1.1.is_finite()
            && self.width0.is_finite()
            && self.width1.is_finite()
    }
}

/// Calcola il vettore tangente Catmull-Rom per il vertice `k`, applicando un clamp
/// simmetrico condiviso tra i segmenti adiacenti (minimo tra i limiti chord/3).
/// Questo garantisce continuità C1 vettoriale esatta tra segmenti consecutivi (SC-14).
fn vertex_tangent(points: &[StrokePoint], k: usize) -> (f64, f64) {
    let n = points.len();
    let p = (points[k].x, points[k].y);
    let (vx, vy) = if k == 0 {
        let p1 = (points[1].x, points[1].y);
        ((p1.0 - p.0) / 3.0, (p1.1 - p.1) / 3.0)
    } else if k + 1 == n {
        let pm1 = (points[k - 1].x, points[k - 1].y);
        ((p.0 - pm1.0) / 3.0, (p.1 - pm1.1) / 3.0)
    } else {
        let pprev = (points[k - 1].x, points[k - 1].y);
        let pnext = (points[k + 1].x, points[k + 1].y);
        ((pnext.0 - pprev.0) / 6.0, (pnext.1 - pprev.1) / 6.0)
    };

    let mut max_handle = f64::INFINITY;
    if k > 0 {
        let prev = (points[k - 1].x, points[k - 1].y);
        max_handle = max_handle.min(distance(prev, p) / 3.0);
    }
    if k + 1 < n {
        let next = (points[k + 1].x, points[k + 1].y);
        max_handle = max_handle.min(distance(p, next) / 3.0);
    }

    let len = vx.hypot(vy);
    if len > max_handle && len > 1e-6 {
        let scale = max_handle / len;
        (vx * scale, vy * scale)
    } else {
        (vx, vy)
    }
}

/// Costruisce il singolo segmento Bézier `i` (tra `points[i]` e `points[i + 1]`)
/// usando le tangenti condivise per vertice.
pub(crate) fn catmull_rom_segment(points: &[StrokePoint], i: usize) -> CubicBezierSegment {
    let p_i = (points[i].x, points[i].y);
    let p_ip1 = (points[i + 1].x, points[i + 1].y);
    let t_i = vertex_tangent(points, i);
    let t_ip1 = vertex_tangent(points, i + 1);
    CubicBezierSegment {
        p0: p_i,
        cp1: (p_i.0 + t_i.0, p_i.1 + t_i.1),
        cp2: (p_ip1.0 - t_ip1.0, p_ip1.1 - t_ip1.1),
        p1: p_ip1,
        width0: points[i].width,
        width1: points[i + 1].width,
    }
}

/// Converte una sequenza di punti del tratto in una serie di segmenti di Bézier cubici
/// continui di classe C1 tramite interpolazione spline di Catmull-Rom con controllo rigoroso degli overshoot.
pub fn catmull_rom_to_bezier(points: &[StrokePoint]) -> Vec<CubicBezierSegment> {
    let n = points.len();
    if n < 2 {
        return Vec::new();
    }

    let mut segments = Vec::with_capacity(n - 1);
    for i in 0..(n - 1) {
        segments.push(catmull_rom_segment(points, i));
    }
    segments
}

/// Campiona la spline Catmull-Rom a intervalli regolari (massimo `max_step_px` pixel)
/// restituendo coordinate (x, y) e larghezza interpolata.
pub fn sample_catmull_rom_spline(points: &[StrokePoint], max_step_px: f64) -> Vec<(f64, f64, f64)> {
    let segments = catmull_rom_to_bezier(points);
    if segments.is_empty() {
        return points.iter().map(|p| (p.x, p.y, p.width)).collect();
    }

    let max_step = if max_step_px.is_finite() {
        max_step_px.max(0.5)
    } else {
        0.5
    };

    // Precalcola il numero di passi per segmento senza limite fisso a 32 (SC-18).
    let mut steps_per_segment = Vec::with_capacity(segments.len());
    let mut total_samples = 0usize;
    for (idx, seg) in segments.iter().enumerate() {
        let len = seg.approximate_length();
        let steps = if len.is_finite() && len > 0.0 {
            let raw = (len / max_step).ceil();
            if raw.is_finite() && raw >= 1.0 {
                raw.min(1_000_000.0) as usize
            } else {
                1
            }
        } else {
            1
        };
        steps_per_segment.push(steps);
        total_samples += steps + usize::from(idx == 0);
    }

    let mut sampled = Vec::with_capacity(total_samples);
    for (idx, (seg, &steps)) in segments.iter().zip(steps_per_segment.iter()).enumerate() {
        // Per il primo segmento includiamo anche t = 0
        let start_step = usize::from(idx != 0);
        for s in start_step..=steps {
            let t = (s as f64) / (steps as f64);
            let (x, y) = seg.evaluate(t);
            let w = seg.evaluate_width(t);
            sampled.push((x, y, w));
        }
    }

    sampled
}
