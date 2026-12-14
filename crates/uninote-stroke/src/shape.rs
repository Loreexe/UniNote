use crate::types::{DeviceKind, InputPhase, InputSample, PipelineMode, Stroke, StrokePoint};
use std::f64::consts::PI;

/// Punto 2D per calcoli geometrici interni.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Point2D {
    x: f64,
    y: f64,
}

impl Point2D {
    fn new(x: f64, y: f64) -> Self {
        Self { x, y }
    }

    fn dist(self, other: Point2D) -> f64 {
        ((self.x - other.x).powi(2) + (self.y - other.y).powi(2)).sqrt()
    }
}

/// Calcola la distanza perpendicolare da un punto a un segmento di retta [a, b].
fn dist_to_segment(p: Point2D, a: Point2D, b: Point2D) -> f64 {
    let dx = b.x - a.x;
    let dy = b.y - a.y;
    let len_sq = dx * dx + dy * dy;
    if len_sq < 1e-8 {
        return p.dist(a);
    }
    let t = (((p.x - a.x) * dx + (p.y - a.y) * dy) / len_sq).clamp(0.0, 1.0);
    let proj = Point2D::new(a.x + t * dx, a.y + t * dy);
    p.dist(proj)
}

/// Calcola la distanza perpendicolare da un punto alla retta infinita passante per a e b.
/// Usa coordinate traslate per evitare cancellazioni numeriche su coordinate molto grandi.
fn dist_to_line(p: Point2D, a: Point2D, b: Point2D) -> f64 {
    let dx = b.x - a.x;
    let dy = b.y - a.y;
    let len = (dx * dx + dy * dy).sqrt();
    if len < 1e-8 {
        return p.dist(a);
    }
    let px = p.x - a.x;
    let py = p.y - a.y;
    ((dy * px - dx * py).abs()) / len
}

/// Calcola l'angolo interno in radianti (intervallo [0, PI]) tra i segmenti (p_prev -> p_curr) e (p_next -> p_curr).
fn corner_angle(p_prev: Point2D, p_curr: Point2D, p_next: Point2D) -> f64 {
    let v1x = p_prev.x - p_curr.x;
    let v1y = p_prev.y - p_curr.y;
    let v2x = p_next.x - p_curr.x;
    let v2y = p_next.y - p_curr.y;
    let len1 = (v1x * v1x + v1y * v1y).sqrt();
    let len2 = (v2x * v2x + v2y * v2y).sqrt();
    if len1 < 1e-8 || len2 < 1e-8 {
        return 0.0;
    }
    let dot = (v1x * v2x + v1y * v2y) / (len1 * len2);
    dot.clamp(-1.0, 1.0).acos()
}

/// Rileva vertici spigolosi in un tracciato chiuso: un'ellisse/cerchio disegnato a mano
/// ha variazioni di direzione graduali, mentre un poligono presenta una svolta netta
/// (es. pentagono 72°, esagono 60°, parallelogramma 60-120°).
fn has_sharp_turn(pts: &[Point2D]) -> bool {
    let mut n = pts.len();
    if n >= 2 && pts[0].dist(pts[n - 1]) < 1e-6 {
        n -= 1;
    }
    if n < 3 {
        return false;
    }
    let threshold = 59.5_f64.to_radians();
    let near_collinear = 0.001_f64.to_radians();
    let mut near_collinear_count = 0usize;
    let mut considered = 0usize;
    let mut max_turn = 0.0_f64;
    for i in 0..n {
        let prev = pts[(i + n - 1) % n];
        let curr = pts[i];
        let next = pts[(i + 1) % n];
        let ax = curr.x - prev.x;
        let ay = curr.y - prev.y;
        let bx = next.x - curr.x;
        let by = next.y - curr.y;
        let la = (ax * ax + ay * ay).sqrt();
        let lb = (bx * bx + by * by).sqrt();
        if la < 1e-9 || lb < 1e-9 {
            continue;
        }
        considered += 1;
        let cross = ax * by - ay * bx;
        let dot = ax * bx + ay * by;
        let turn = cross.atan2(dot).abs();
        if turn > threshold {
            return true;
        }
        max_turn = max_turn.max(turn);
        if turn < near_collinear {
            near_collinear_count += 1;
        }
    }
    // Poligono con lati rettilinei campionati: molti tratti consecutivi sono collineari
    // (svolta ~0) alternati a vertici con svolta netta.
    considered >= 8 && max_turn > 15.0_f64.to_radians() && near_collinear_count * 5 >= considered
}

/// Nodo dell'albero RDP costruito una sola volta e interrogabile con più epsilon.
struct RdpNode {
    start: usize,
    max_dist: f64,
    left: Option<usize>,
    right: Option<usize>,
}

/// Albero di semplificazione Ramer-Douglas-Peucker con costruzione iterativa su heap:
/// nessuna ricorsione profonda (niente stack overflow) e una sola scansione condivisa
/// per tutti i valori di epsilon usati dal riconoscimento.
struct RdpTree {
    nodes: Vec<RdpNode>,
    root: Option<usize>,
}

impl RdpTree {
    fn build(points: &[Point2D], min_epsilon: f64) -> Self {
        if points.len() < 2 {
            return Self {
                nodes: Vec::new(),
                root: None,
            };
        }
        let mut nodes = Vec::new();
        let mut root = None;
        let mut stack = vec![(0usize, points.len() - 1, None::<usize>, false)];
        while let Some((start, end, parent, is_right)) = stack.pop() {
            let mut max_dist = 0.0;
            let mut split = start;
            if end > start + 1 {
                let a = points[start];
                let b = points[end];
                for (offset, p) in points[(start + 1)..end].iter().enumerate() {
                    let d = dist_to_segment(*p, a, b);
                    if d > max_dist {
                        max_dist = d;
                        split = start + 1 + offset;
                    }
                }
            }
            let idx = nodes.len();
            nodes.push(RdpNode {
                start,
                max_dist,
                left: None,
                right: None,
            });
            if let Some(pidx) = parent {
                if is_right {
                    nodes[pidx].right = Some(idx);
                } else {
                    nodes[pidx].left = Some(idx);
                }
            } else {
                root = Some(idx);
            }
            if max_dist > min_epsilon && end > start + 1 {
                stack.push((split, end, Some(idx), true));
                stack.push((start, split, Some(idx), false));
            }
        }
        Self { nodes, root }
    }

    fn extract(&self, points: &[Point2D], epsilon: f64, out: &mut Vec<Point2D>) {
        let Some(root) = self.root else {
            return;
        };
        let mut stack = vec![root];
        while let Some(idx) = stack.pop() {
            let node = &self.nodes[idx];
            if node.max_dist > epsilon {
                if let Some(right) = node.right {
                    stack.push(right);
                }
                if let Some(left) = node.left {
                    stack.push(left);
                }
            } else {
                out.push(points[node.start]);
            }
        }
    }
}

/// Trova l'antipodo per dividere un tracciato chiuso in due catene.
fn farthest_split_index(points: &[Point2D]) -> usize {
    let p0 = points[0];
    let mut far_idx = 1;
    let mut max_d = 0.0;
    for (i, p) in points.iter().enumerate().skip(1) {
        let d = p0.dist(*p);
        if d > max_d {
            max_d = d;
            far_idx = i;
        }
    }
    if far_idx < 2 || far_idx >= points.len() - 2 {
        points.len() / 2
    } else {
        far_idx
    }
}

/// Pulisce i vertici rimuovendo quelli adiacenti troppo vicini o collineari.
fn clean_vertices(verts: &[Point2D], min_dist: f64) -> Vec<Point2D> {
    if verts.len() <= 3 {
        return verts.to_vec();
    }

    let mut out: Vec<Point2D> = Vec::with_capacity(verts.len());
    for &v in verts {
        if let Some(&last) = out.last() {
            if last.dist(v) < min_dist {
                continue;
            }
        }
        out.push(v);
    }

    if out.len() > 2 {
        if let (Some(&first), Some(&last)) = (out.first(), out.last()) {
            if first.dist(last) < min_dist {
                out.pop();
            }
        }
    }

    // Rimuovi vertici collineari intermedi (angolo ~180°)
    let mut i = 0;
    while out.len() > 3 && i < out.len() {
        let n = out.len();
        let prev = out[(i + n - 1) % n];
        let curr = out[i];
        let next = out[(i + 1) % n];
        let angle = corner_angle(prev, curr, next);
        // Se l'angolo interno è vicino a 180° (deviazione < 18°), il punto non è un angolo netto
        if (PI - angle).abs() < 18.0_f64.to_radians() {
            out.remove(i);
        } else {
            i += 1;
        }
    }

    out
}

/// Calcola distanza media e massima dei campioni del tratto dai lati di un poligono.
fn polygon_dist_stats(pts: &[Point2D], verts: &[Point2D]) -> (f64, f64) {
    if pts.is_empty() || verts.len() < 2 {
        return (0.0, 0.0);
    }
    let n = verts.len();
    let mut total_d = 0.0;
    let mut max_d = 0.0_f64;
    for &p in pts {
        let mut min_edge_d = f64::MAX;
        for i in 0..n {
            let a = verts[i];
            let b = verts[(i + 1) % n];
            let d = dist_to_segment(p, a, b);
            if d < min_edge_d {
                min_edge_d = d;
            }
        }
        total_d += min_edge_d;
        if min_edge_d > max_d {
            max_d = min_edge_d;
        }
    }
    (total_d / pts.len() as f64, max_d)
}

/// Costruisce raw_samples coerenti con i punti sintetizzati di una forma/linea:
/// un campione per punto, timestamp monotoni e fasi Down/Move/Up corrette.
fn synthesize_shape_raw_samples(src_stroke: &Stroke, points: &[StrokePoint]) -> Vec<InputSample> {
    let (device_kind, source_id) = src_stroke
        .raw_samples
        .first()
        .map(|s| (s.device_kind, s.source_id))
        .unwrap_or((DeviceKind::Stylus, 0));
    let n = points.len();
    let mut samples = Vec::with_capacity(n);
    for (i, p) in points.iter().enumerate() {
        let phase = if i == 0 {
            InputPhase::Down
        } else if i + 1 == n {
            InputPhase::Up
        } else {
            InputPhase::Move
        };
        samples.push(InputSample {
            position: (p.x, p.y),
            pressure: Some(p.pressure),
            tilt: None,
            timestamp_ns: p.timestamp_ns,
            device_kind,
            source_id,
            phase,
        });
    }
    samples
}

/// Rettifica un tratto aperto in una linea retta a due punti, applicando lo snap ortogonale
/// (orizzontale se entro 8° da 0° o 180°, verticale se entro 8° da 90° o 270°).
pub fn snap_line_orthogonal(stroke: &Stroke) -> Option<Stroke> {
    if stroke.points.len() < 2 {
        return None;
    }

    if stroke.points.iter().any(|p| {
        !p.x.is_finite() || !p.y.is_finite() || !p.width.is_finite() || !p.pressure.is_finite()
    }) {
        return None;
    }

    let p0 = stroke.points.first()?;
    let p_last = stroke.points.last()?;
    let dx = p_last.x - p0.x;
    let dy = p_last.y - p0.y;
    let dist = (dx * dx + dy * dy).sqrt();
    if !dist.is_finite() || dist < 3.0 {
        return None;
    }

    let theta = dy.atan2(dx);
    let delta = 8.0_f64.to_radians(); // ~0.1396 rad (8°)

    // Orizzontale: angolo vicino a 0, PI o -PI
    let is_horizontal = theta.abs() <= delta || (PI - theta.abs()).abs() <= delta;
    // Verticale: angolo vicino a PI/2 o -PI/2
    let is_vertical = (theta.abs() - std::f64::consts::FRAC_PI_2).abs() <= delta;

    let start_pt = p0.clone();
    let mut end_pt = p_last.clone();

    if is_horizontal {
        end_pt.y = start_pt.y;
    } else if is_vertical {
        end_pt.x = start_pt.x;
    }

    let mut new_stroke = Stroke::new(stroke.id, stroke.style.clone(), PipelineMode::Baseline);
    new_stroke.is_dot = false;
    new_stroke.points = vec![start_pt, end_pt];
    new_stroke.raw_samples = synthesize_shape_raw_samples(stroke, &new_stroke.points);
    new_stroke.recompute_cache();
    Some(new_stroke)
}

/// Stima l'orientamento degli assi di un'ellisse tramite covarianza calcolata su
/// un ricampionamento uniforme in lunghezza d'arco del contorno chiuso: elimina il
/// bias dovuto a campionamento non uniforme (addensato su un arco).
fn uniform_arc_covariance_angle(pts: &[Point2D], cx: f64, cy: f64) -> f64 {
    let mut n = pts.len();
    if n < 3 {
        return 0.0;
    }
    if pts[0].dist(pts[n - 1]) < 1e-6 {
        n -= 1;
    }
    if n < 3 {
        return 0.0;
    }

    let mut total_len = 0.0;
    for i in 0..n {
        total_len += pts[i].dist(pts[(i + 1) % n]);
    }
    if total_len <= 1e-9 {
        return 0.0;
    }

    const SAMPLES: usize = 64;
    let mut seg_idx = 0usize;
    let mut seg_start = 0.0;
    let mut seg_len = pts[0].dist(pts[1 % n]);
    let mut sum_xx = 0.0;
    let mut sum_yy = 0.0;
    let mut sum_xy = 0.0;
    for k in 0..SAMPLES {
        let target = (k as f64 + 0.5) * total_len / SAMPLES as f64;
        while seg_idx + 1 < n && seg_start + seg_len < target {
            seg_start += seg_len;
            seg_idx += 1;
            seg_len = pts[seg_idx].dist(pts[(seg_idx + 1) % n]);
        }
        let a = pts[seg_idx];
        let b = pts[(seg_idx + 1) % n];
        let t = if seg_len > 1e-12 {
            ((target - seg_start) / seg_len).clamp(0.0, 1.0)
        } else {
            0.0
        };
        let dx = a.x + t * (b.x - a.x) - cx;
        let dy = a.y + t * (b.y - a.y) - cy;
        sum_xx += dx * dx;
        sum_yy += dy * dy;
        sum_xy += dx * dy;
    }
    let cov_xx = sum_xx / SAMPLES as f64;
    let cov_yy = sum_yy / SAMPLES as f64;
    let cov_xy = sum_xy / SAMPLES as f64;
    0.5 * (2.0 * cov_xy).atan2(cov_xx - cov_yy)
}

/// Campiona width e pressure lungo il tracciato originale alla frazione di lunghezza `fraction`.
fn sample_original_metadata(src: &Stroke, fraction: f64, total_len: f64) -> (f64, f64) {
    if src.points.is_empty() {
        return (1.0, 0.5);
    }
    if src.points.len() < 2 || total_len <= 1e-9 {
        let p = &src.points[0];
        return (p.width, p.pressure);
    }
    let target = fraction.clamp(0.0, 1.0) * total_len;
    let mut acc = 0.0;
    for w in src.points.windows(2) {
        let seg_len = ((w[1].x - w[0].x).powi(2) + (w[1].y - w[0].y).powi(2)).sqrt();
        if seg_len <= 1e-12 {
            continue;
        }
        if acc + seg_len >= target {
            let t = ((target - acc) / seg_len).clamp(0.0, 1.0);
            let width = w[0].width + t * (w[1].width - w[0].width);
            let pressure = w[0].pressure + t * (w[1].pressure - w[0].pressure);
            return (width, pressure);
        }
        acc += seg_len;
    }
    let last = src.points.last().unwrap();
    (last.width, last.pressure)
}

/// Analizza un tratto completato e, se soddisfa le tolleranze geometriche, lo trasforma
/// in una forma geometrica canonica (linea con snap ortogonale, cerchio/ellisse, rettangolo o triangolo).
/// Restituisce `None` se il tratto è a mano libera e non corrisponde ad alcuna forma.
pub fn recognize_shape(stroke: &Stroke) -> Option<Stroke> {
    if stroke.points.len() < 2 {
        return None;
    }

    if stroke.points.iter().any(|p| {
        !p.x.is_finite() || !p.y.is_finite() || !p.width.is_finite() || !p.pressure.is_finite()
    }) {
        return None;
    }

    let n_points = stroke.points.len();
    let mut pts: Vec<Point2D> = Vec::with_capacity(n_points);
    let mut min_x = f64::MAX;
    let mut max_x = f64::MIN;
    let mut min_y = f64::MAX;
    let mut max_y = f64::MIN;
    for p in &stroke.points {
        let pt = Point2D::new(p.x, p.y);
        pts.push(pt);
        min_x = min_x.min(p.x);
        max_x = max_x.max(p.x);
        min_y = min_y.min(p.y);
        max_y = max_y.max(p.y);
    }

    let p0 = *pts.first()?;
    let p_last = *pts.last()?;

    let mut path_len = 0.0;
    for w in pts.windows(2) {
        path_len += w[0].dist(w[1]);
    }
    if path_len < 3.0 {
        return None;
    }

    let end_dist = p0.dist(p_last);
    let closure_ratio = end_dist / path_len;

    let w = max_x - min_x;
    let h = max_y - min_y;
    let diag = (w * w + h * h).sqrt();

    // 1. Candidato Linea Retta (tratto aperto e ben teso)
    if closure_ratio >= 0.90 && end_dist > 1e-6 {
        let mut max_line_dev = 0.0;
        for &p in &pts {
            let d = dist_to_line(p, p0, p_last);
            if d > max_line_dev {
                max_line_dev = d;
            }
        }
        let allowed_dev = (0.035 * end_dist).max(0.5);
        if max_line_dev <= allowed_dev {
            return snap_line_orthogonal(stroke);
        }
    }

    // Se il tracciato non è chiuso, non può essere un poligono o ellisse
    let is_closed = closure_ratio <= 0.08 || (end_dist <= 0.32 * diag && closure_ratio <= 0.40);
    if !is_closed {
        return None;
    }

    // 2. Prova riconoscimento Cerchio o Ellisse (superfici a curvatura continua)
    if !has_sharp_turn(&pts) {
        // Centro invariante rispetto alla densità di campionamento: centro del bbox
        let cx = (min_x + max_x) / 2.0;
        let cy = (min_y + max_y) / 2.0;

        let mut sum_r = 0.0;
        let mut sum_r2 = 0.0;
        let mut min_r = f64::MAX;
        let mut max_r = 0.0_f64;
        for p in &pts {
            let r = ((p.x - cx).powi(2) + (p.y - cy).powi(2)).sqrt();
            sum_r += r;
            sum_r2 += r * r;
            min_r = min_r.min(r);
            max_r = max_r.max(r);
        }
        let count = pts.len() as f64;
        let mean_r = sum_r / count;
        let variance_r = (sum_r2 / count - mean_r * mean_r).max(0.0);
        let cv_r = variance_r.sqrt() / mean_r.max(1e-12);
        let aspect_ratio = w.max(h) / w.min(h).max(1.0);
        let max_r_dev = if mean_r > 1e-12 {
            (max_r - mean_r).abs().max((mean_r - min_r).abs()) / mean_r
        } else {
            0.0
        };

        // Cerchio: CV <= 0.15, aspect ratio <= 1.12 e deviazione radiale massima <= 0.12
        // (tolleranze compatibili con schizzi a mano rumorosi ma non con poligoni netti).
        if mean_r >= 0.5 && cv_r <= 0.15 && aspect_ratio <= 1.12 && max_r_dev <= 0.12 {
            let radius = (w + h) / 4.0;
            if radius > 0.5 {
                let circle_points = synthesize_ellipse(cx, cy, radius, radius, 0.0, 48);
                let synthesized = create_stroke_from_points(stroke, &circle_points);
                return Some(synthesized);
            }
        }

        // Ellisse generale: aspect ratio <= 4.2, CV moderato o fit su assi ruotati
        if mean_r >= 0.5 && aspect_ratio <= 4.2 && cv_r <= 0.35 {
            // Orientamento robusto a campionamento non uniforme tramite ricampionamento
            // uniforme in lunghezza d'arco; assi dalle estensioni massime lungo gli assi.
            let mut angle = uniform_arc_covariance_angle(&pts, cx, cy);
            let snap_tol = 12.0_f64.to_radians();
            if angle.abs() <= snap_tol || (PI - angle.abs()).abs() <= snap_tol {
                angle = 0.0;
            } else if (angle.abs() - std::f64::consts::FRAC_PI_2).abs() <= snap_tol {
                angle = std::f64::consts::FRAC_PI_2;
            }

            let cos_a = angle.cos();
            let sin_a = angle.sin();

            let mut max_u = 0.0_f64;
            let mut max_v = 0.0_f64;
            for p in &pts {
                let dx = p.x - cx;
                let dy = p.y - cy;
                let u = dx * cos_a + dy * sin_a;
                let v = -dx * sin_a + dy * cos_a;
                max_u = max_u.max(u.abs());
                max_v = max_v.max(v.abs());
            }
            let semi_a = max_u;
            let semi_b = max_v;

            if semi_a > 0.5 && semi_b > 0.5 {
                // Verifica errore radiale relativo
                let mut total_rel_err = 0.0;
                let mut max_rel_err = 0.0_f64;
                for p in &pts {
                    let dx = p.x - cx;
                    let dy = p.y - cy;
                    let u = dx * cos_a + dy * sin_a;
                    let v = -dx * sin_a + dy * cos_a;
                    let rho = ((u / semi_a).powi(2) + (v / semi_b).powi(2)).sqrt();
                    let err = (rho - 1.0).abs();
                    total_rel_err += err;
                    max_rel_err = max_rel_err.max(err);
                }
                let mean_rel_err = total_rel_err / count;

                // Su un poligono regolare (esagono/pentagono) o parallelogramma l'errore
                // residuo o la presenza di spigoli netti fa fallire il riconoscimento.
                if mean_rel_err <= 0.06 && max_rel_err <= 0.08 {
                    let ellipse_points = synthesize_ellipse(cx, cy, semi_a, semi_b, angle, 48);
                    let synthesized = create_stroke_from_points(stroke, &ellipse_points);
                    return Some(synthesized);
                }
            }
        }
    }

    // 3. Prova riconoscimento Poligoni con RDP (Rettangolo e Triangolo)
    let epsilons = [0.030 * diag, 0.045 * diag, 0.060 * diag];

    // Costruisce una sola volta gli alberi RDP per le due catene chiuse, riusandoli
    // per tutti i tentativi di epsilon (SG-20, SG-22).
    let chains = if pts.len() >= 4 {
        let far_idx = farthest_split_index(&pts);
        let chain1 = &pts[..=far_idx];
        let mut chain2 = Vec::with_capacity(pts.len() - far_idx + 1);
        chain2.extend_from_slice(&pts[far_idx..]);
        chain2.push(pts[0]);
        let tree1 = RdpTree::build(chain1, epsilons[0]);
        let tree2 = RdpTree::build(&chain2, epsilons[0]);
        Some((far_idx, chain2, tree1, tree2))
    } else {
        None
    };

    for &eps in &epsilons {
        let verts: Vec<Point2D> = if let Some((far_idx, chain2, tree1, tree2)) = &chains {
            let chain1 = &pts[..=*far_idx];
            let mut result = Vec::new();
            tree1.extract(chain1, eps, &mut result);
            tree2.extract(chain2, eps, &mut result);
            clean_vertices(&result, eps * 0.8)
        } else {
            pts.clone()
        };

        // --- RETTANGOLO: 4 vertici ---
        if verts.len() == 4 {
            let mut right_angles_ok = true;
            let target_angle = std::f64::consts::FRAC_PI_2; // 90°
            let angle_tol = 18.0_f64.to_radians(); // +/- 18°

            for i in 0..4 {
                let prev = verts[(i + 3) % 4];
                let curr = verts[i];
                let next = verts[(i + 1) % 4];
                let angle = corner_angle(prev, curr, next);
                if (angle - target_angle).abs() > angle_tol {
                    right_angles_ok = false;
                    break;
                }
            }

            if right_angles_ok {
                // Verifica aderenza: i punti del tratto devono cadere vicini ai bordi
                let (mean_dev, max_dev) = polygon_dist_stats(&pts, &verts);
                let allowed_dev = (0.10 * w.min(h)).max(0.5);
                if mean_dev <= allowed_dev && max_dev <= allowed_dev {
                    // Snap opzionale agli assi ortogonali se entro 12°
                    let edge0_dx = verts[1].x - verts[0].x;
                    let edge0_dy = verts[1].y - verts[0].y;
                    let edge_angle = edge0_dy.atan2(edge0_dx);
                    let snap_tol = 12.0_f64.to_radians();

                    let is_axis_aligned = edge_angle.abs() <= snap_tol
                        || (PI - edge_angle.abs()).abs() <= snap_tol
                        || (edge_angle.abs() - std::f64::consts::FRAC_PI_2).abs() <= snap_tol;

                    let rect_points = synthesize_perfect_rectangle(
                        &verts,
                        min_x,
                        min_y,
                        max_x,
                        max_y,
                        is_axis_aligned,
                    );

                    let synthesized = create_stroke_from_points(stroke, &rect_points);
                    return Some(synthesized);
                }
            }
        }

        // --- TRIANGOLO: 3 vertici ---
        if verts.len() == 3 {
            let mut sharp_corners_ok = true;
            let min_angle = 20.0_f64.to_radians(); // > 20°
            let max_angle = 145.0_f64.to_radians();

            for i in 0..3 {
                let prev = verts[(i + 2) % 3];
                let curr = verts[i];
                let next = verts[(i + 1) % 3];
                let angle = corner_angle(prev, curr, next);
                if angle < min_angle || angle > max_angle {
                    sharp_corners_ok = false;
                    break;
                }
            }

            // Verifica non-collinearità (area > 5% del bounding box), calcolata in
            // coordinate traslate per stabilità numerica.
            let area = 0.5
                * (((verts[1].x - verts[0].x) * (verts[2].y - verts[0].y))
                    - ((verts[1].y - verts[0].y) * (verts[2].x - verts[0].x)))
                    .abs();
            let bb_area = w * h;

            if sharp_corners_ok && area >= 0.05 * bb_area && bb_area > 0.25 {
                let (mean_dev, max_dev) = polygon_dist_stats(&pts, &verts);
                let allowed_dev = (0.10 * w.min(h)).max(0.5);
                if mean_dev <= allowed_dev && max_dev <= allowed_dev {
                    let tri_points = vec![verts[0], verts[1], verts[2], verts[0]];
                    let synthesized = create_stroke_from_points(stroke, &tri_points);
                    return Some(synthesized);
                }
            }
        }
    }

    // Fallback: nessuna forma riconosciuta entro le tolleranze
    None
}

/// Genera punti parametrici per un cerchio o un'ellisse (eventualmente inclinata).
fn synthesize_ellipse(
    cx: f64,
    cy: f64,
    semi_a: f64,
    semi_b: f64,
    angle: f64,
    num_segments: usize,
) -> Vec<Point2D> {
    let mut points = Vec::with_capacity(num_segments + 1);
    let cos_a = angle.cos();
    let sin_a = angle.sin();

    for i in 0..=num_segments {
        let t = 2.0 * PI * (i as f64) / (num_segments as f64);
        let u = semi_a * t.cos();
        let v = semi_b * t.sin();
        let x = cx + u * cos_a - v * sin_a;
        let y = cy + u * sin_a + v * cos_a;
        points.push(Point2D::new(x, y));
    }
    points
}

/// Costruisce uno `Stroke` con `PipelineMode::Baseline` a partire da una sequenza di `Point2D`,
/// preservando timestamp monotoni interpolati, larghezza/pressione campionate dal tratto
/// originale e raw_samples coerenti con i nuovi punti.
fn create_stroke_from_points(src_stroke: &Stroke, pts: &[Point2D]) -> Stroke {
    let mut new_stroke = Stroke::new(
        src_stroke.id,
        src_stroke.style.clone(),
        PipelineMode::Baseline,
    );
    new_stroke.is_dot = false;

    let orig_len: f64 = src_stroke
        .points
        .windows(2)
        .map(|w| ((w[1].x - w[0].x).powi(2) + (w[1].y - w[0].y).powi(2)).sqrt())
        .sum();
    let synth_len: f64 = pts.windows(2).map(|w| w[0].dist(w[1])).sum::<f64>();
    let first = src_stroke.points.first();
    let last = src_stroke.points.last();
    let (first_ts, last_ts) = match (first, last) {
        (Some(f), Some(l)) => (f.timestamp_ns, l.timestamp_ns),
        _ => (0, 0),
    };

    let mut accum = 0.0;
    let mut out_points = Vec::with_capacity(pts.len());
    for (i, p) in pts.iter().enumerate() {
        if i > 0 {
            accum += pts[i - 1].dist(*p);
        }
        let fraction = if pts.len() <= 1 {
            0.0
        } else if i + 1 == pts.len() {
            1.0
        } else if synth_len > 1e-12 {
            (accum / synth_len).clamp(0.0, 1.0)
        } else {
            0.0
        };
        let (width, pressure) = sample_original_metadata(src_stroke, fraction, orig_len);
        let ts = if last_ts >= first_ts {
            let span = last_ts - first_ts;
            first_ts.saturating_add((fraction * span as f64).round() as u64)
        } else {
            first_ts
        };
        out_points.push(StrokePoint {
            x: p.x,
            y: p.y,
            pressure,
            width,
            timestamp_ns: ts,
        });
    }

    new_stroke.raw_samples = synthesize_shape_raw_samples(src_stroke, &out_points);
    new_stroke.points = out_points;
    new_stroke.recompute_cache();
    new_stroke
}

/// Costruisce i 5 punti chiusi del rettangolo allineato agli assi (AABB).
fn synthesize_aabb_rectangle(min_x: f64, min_y: f64, max_x: f64, max_y: f64) -> Vec<Point2D> {
    vec![
        Point2D::new(min_x, min_y),
        Point2D::new(max_x, min_y),
        Point2D::new(max_x, max_y),
        Point2D::new(min_x, max_y),
        Point2D::new(min_x, min_y),
    ]
}

/// Sintetizza un rettangolo matematicamente perfetto al 100% (4 angoli a 90° esatti, lati opposti paralleli e identici).
/// L'OBB preserva orientamento e lunghezze reali dei lati; lo snap all'AABB viene applicato solo se
/// l'allineamento agli assi è reale e l'AABB non deforma il rettangolo (errore di area/vertici contenuto).
fn synthesize_perfect_rectangle(
    verts: &[Point2D],
    min_x: f64,
    min_y: f64,
    max_x: f64,
    max_y: f64,
    is_axis_aligned: bool,
) -> Vec<Point2D> {
    if verts.len() < 4 {
        return synthesize_aabb_rectangle(min_x, min_y, max_x, max_y);
    }

    // Centroide dei 4 vertici
    let cx = (verts[0].x + verts[1].x + verts[2].x + verts[3].x) / 4.0;
    let cy = (verts[0].y + verts[1].y + verts[2].y + verts[3].y) / 4.0;
    let center = Point2D::new(cx, cy);

    // Vettore per il primo asse (lati opposti 0->1 e 3->2)
    let u1x = (verts[1].x - verts[0].x) + (verts[2].x - verts[3].x);
    let u1y = (verts[1].y - verts[0].y) + (verts[2].y - verts[3].y);
    let len_u = (u1x * u1x + u1y * u1y).sqrt();

    // Vettore per il secondo asse (lati opposti 1->2 e 0->3)
    let v1x = (verts[2].x - verts[1].x) + (verts[3].x - verts[0].x);
    let v1y = (verts[2].y - verts[1].y) + (verts[3].y - verts[0].y);
    let len_v = (v1x * v1x + v1y * v1y).sqrt();

    if len_u < 1e-4 || len_v < 1e-4 {
        return synthesize_aabb_rectangle(min_x, min_y, max_x, max_y);
    }

    // Direzione unitaria per u
    let angle_u = u1y.atan2(u1x);
    let ux = angle_u.cos();
    let uy = angle_u.sin();

    // Vettore unitario ortogonale per v (ruotato di 90° esatti: (-uy, ux))
    let mut vx = -uy;
    let mut vy = ux;

    // Preserva il verso relativo a v1
    if v1x * vx + v1y * vy < 0.0 {
        vx = -vx;
        vy = -vy;
    }

    let half_w = len_u / 4.0;
    let half_h = len_v / 4.0;

    let p0 = Point2D::new(
        center.x - half_w * ux - half_h * vx,
        center.y - half_w * uy - half_h * vy,
    );
    let p1 = Point2D::new(
        center.x + half_w * ux - half_h * vx,
        center.y + half_w * uy - half_h * vy,
    );
    let p2 = Point2D::new(
        center.x + half_w * ux + half_h * vx,
        center.y + half_w * uy + half_h * vy,
    );
    let p3 = Point2D::new(
        center.x - half_w * ux + half_h * vx,
        center.y - half_w * uy + half_h * vy,
    );

    // Snap all'AABB solo se il rettangolo è davvero assi-allineato e l'AABB non deforma
    // forma/area: un rettangolo lungo ruotato di pochi gradi ha un AABB molto più alto.
    if is_axis_aligned {
        let aabb_corners = [
            Point2D::new(min_x, min_y),
            Point2D::new(max_x, min_y),
            Point2D::new(max_x, max_y),
            Point2D::new(min_x, max_y),
        ];
        let obb_corners = [p0, p1, p2, p3];
        let max_corner_err = obb_corners
            .iter()
            .map(|q| {
                aabb_corners
                    .iter()
                    .map(|a| q.dist(*a))
                    .fold(f64::MAX, f64::min)
            })
            .fold(0.0_f64, f64::max);
        let area_aabb = (max_x - min_x).abs() * (max_y - min_y).abs();
        let area_obb = (len_u / 2.0) * (len_v / 2.0);
        let area_rel_err = if area_obb > 1e-6 {
            (area_aabb - area_obb).abs() / area_obb
        } else {
            f64::MAX
        };

        if max_corner_err <= 1.5 && area_rel_err <= 0.02 {
            return synthesize_aabb_rectangle(min_x, min_y, max_x, max_y);
        }
    }

    vec![p0, p1, p2, p3, p0]
}
