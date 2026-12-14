//! Modulo per il taglio geometrico analitico dei tratti vettoriali tramite gomma circolare.
//!
//! Implementa l'algoritmo esatto di intersezione tra cerchio e spline di Bézier cubiche,
//! la suddivisione tramite de Casteljau e la ricostruzione fedele dei sotto-tratti risultanti
//! con interpolazione di spessori, pressioni, timestamp e cache geometrica coerente.
//!
//! Contratto del raggio: `slice_stroke_with_circle` applica sempre il raggio geometrico
//! alla centerline del tratto (sia per i dot sia per i tratti multi-punto); l'eventuale
//! spessore dell'inchiostro viene aggiunto dal chiamante nel raggio efficace.

use crate::geometry::CubicBezierSegment;
use crate::types::{DeviceKind, InputPhase, InputSample, PipelineMode, Rect, Stroke, StrokePoint};

/// Calcola la derivata vettoriale B'(t) di un segmento di Bézier cubico per t in [0.0, 1.0].
///
/// B'(t) = 3(1-t)^2 (cp1 - p0) + 6(1-t)t (cp2 - cp1) + 3t^2 (p1 - cp2)
#[inline]
pub fn bezier_derivative(seg: &CubicBezierSegment, t: f64) -> (f64, f64) {
    let t = t.clamp(0.0, 1.0);
    let u = 1.0 - t;
    let c0 = 3.0 * u * u;
    let c1 = 6.0 * u * t;
    let c2 = 3.0 * t * t;

    let dx =
        c0 * (seg.cp1.0 - seg.p0.0) + c1 * (seg.cp2.0 - seg.cp1.0) + c2 * (seg.p1.0 - seg.cp2.0);
    let dy =
        c0 * (seg.cp1.1 - seg.p0.1) + c1 * (seg.cp2.1 - seg.cp1.1) + c2 * (seg.p1.1 - seg.cp2.1);

    (dx, dy)
}

/// Suddivide esattamente un segmento di Bézier cubico in due sotto-segmenti nel punto parametrico t in [0.0, 1.0]
/// utilizzando l'algoritmo numericamente stabile di de Casteljau.
pub fn subdivide_cubic_bezier(
    seg: &CubicBezierSegment,
    t: f64,
) -> (CubicBezierSegment, CubicBezierSegment) {
    let t = t.clamp(0.0, 1.0);
    let u = 1.0 - t;

    let lerp = |p1: (f64, f64), p2: (f64, f64)| -> (f64, f64) {
        (u * p1.0 + t * p2.0, u * p1.1 + t * p2.1)
    };

    let q0 = lerp(seg.p0, seg.cp1);
    let q1 = lerp(seg.cp1, seg.cp2);
    let q2 = lerp(seg.cp2, seg.p1);

    let r0 = lerp(q0, q1);
    let r1 = lerp(q1, q2);

    let s0 = lerp(r0, r1);

    let w_mid = seg.evaluate_width(t);

    let left = CubicBezierSegment {
        p0: seg.p0,
        cp1: q0,
        cp2: r0,
        p1: s0,
        width0: seg.width0,
        width1: w_mid,
    };
    let right = CubicBezierSegment {
        p0: s0,
        cp1: r1,
        cp2: q2,
        p1: seg.p1,
        width0: w_mid,
        width1: seg.width1,
    };

    (left, right)
}

/// Estrae un sotto-segmento di Bézier cubico nell'intervallo [t_start, t_end] in [0.0, 1.0].
pub fn extract_bezier_subsegment(
    seg: &CubicBezierSegment,
    t_start: f64,
    t_end: f64,
) -> CubicBezierSegment {
    let t_start = t_start.clamp(0.0, 1.0);
    let t_end = t_end.clamp(0.0, 1.0);

    if t_end <= t_start + 1e-9 {
        let pt = seg.evaluate(t_start);
        let w = seg.evaluate_width(t_start);
        return CubicBezierSegment {
            p0: pt,
            cp1: pt,
            cp2: pt,
            p1: pt,
            width0: w,
            width1: w,
        };
    }

    if t_start <= 1e-9 && t_end >= 1.0 - 1e-9 {
        return seg.clone();
    }

    if t_start <= 1e-9 {
        let (left, _) = subdivide_cubic_bezier(seg, t_end);
        return left;
    }

    if t_end >= 1.0 - 1e-9 {
        let (_, right) = subdivide_cubic_bezier(seg, t_start);
        return right;
    }

    // Caso generale: suddividi a t_start e prendi la parte destra, poi suddividi a t_end relativo
    let (_, right) = subdivide_cubic_bezier(seg, t_start);
    let rem = 1.0 - t_start;
    let t_sub = if rem > 1e-9 {
        ((t_end - t_start) / rem).clamp(0.0, 1.0)
    } else {
        1.0
    };
    let (sub, _) = subdivide_cubic_bezier(&right, t_sub);
    sub
}

/// Trova tutti i valori parametrici t in [0.0, 1.0] in cui il segmento di Bézier cubico
/// interseca la circonferenza di centro (center.0, center.1) e raggio `radius`.
pub fn find_bezier_circle_intersections(
    seg: &CubicBezierSegment,
    center: (f64, f64),
    radius: f64,
) -> Vec<f64> {
    let mut roots = Vec::new();
    collect_bezier_circle_intersections(seg, center, radius, &mut roots);

    roots.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    dedup_roots_geometrically(seg, &mut roots);
    roots
}

/// Versione interna che accumula le radici in un buffer riutilizzabile, senza allocare
/// una `Vec` dedicata a ogni segmento durante il taglio.
fn collect_bezier_circle_intersections(
    seg: &CubicBezierSegment,
    center: (f64, f64),
    radius: f64,
    roots: &mut Vec<f64>,
) {
    if !radius.is_finite()
        || radius <= 0.0
        || !center.0.is_finite()
        || !center.1.is_finite()
        || !seg.is_finite()
        || seg.width0 < 0.0
        || seg.width1 < 0.0
    {
        return;
    }

    // 1. Pre-filtro AABB rapido sui 4 punti di controllo
    let min_x = seg.p0.0.min(seg.cp1.0).min(seg.cp2.0).min(seg.p1.0);
    let max_x = seg.p0.0.max(seg.cp1.0).max(seg.cp2.0).max(seg.p1.0);
    let min_y = seg.p0.1.min(seg.cp1.1).min(seg.cp2.1).min(seg.p1.1);
    let max_y = seg.p0.1.max(seg.cp1.1).max(seg.cp2.1).max(seg.p1.1);

    if max_x < center.0 - radius
        || min_x > center.0 + radius
        || max_y < center.1 - radius
        || min_y > center.1 + radius
    {
        return;
    }

    let query = CircleQuery { center, radius };
    find_intersections_recursive(seg, seg, (0.0, 1.0), query, 0, roots);
}

/// Deduplica le radici in base alla distanza geometrica tra i punti valutati sulla curva,
/// non in base alla differenza in `t`: su segmenti molto lunghi due radici vicine in `t`
/// possono corrispondere a intersezioni fisicamente distinte.
fn dedup_roots_geometrically(seg: &CubicBezierSegment, roots: &mut Vec<f64>) {
    let mut write = 0usize;
    for read in 0..roots.len() {
        let t = roots[read];
        let duplicate = if write > 0 {
            let prev = roots[write - 1];
            let p_prev = seg.evaluate(prev);
            let p_curr = seg.evaluate(t);
            let dx = p_prev.0 - p_curr.0;
            let dy = p_prev.1 - p_curr.1;
            dx * dx + dy * dy < 1e-6
        } else {
            false
        };
        if !duplicate {
            roots[write] = t;
            write += 1;
        }
    }
    roots.truncate(write);
}

#[derive(Clone, Copy)]
struct CircleQuery {
    center: (f64, f64),
    radius: f64,
}

fn dist_sq(p: (f64, f64), c: (f64, f64)) -> f64 {
    let dx = p.0 - c.0;
    let dy = p.1 - c.1;
    dx * dx + dy * dy
}

/// Distanza minima al quadrato dal punto `p` al segmento [a, b].
fn dist_sq_point_segment(p: (f64, f64), a: (f64, f64), b: (f64, f64)) -> f64 {
    let dx = b.0 - a.0;
    let dy = b.1 - a.1;
    let len_sq = dx * dx + dy * dy;
    if len_sq <= 1e-30 {
        return dist_sq(p, a);
    }
    let t = (((p.0 - a.0) * dx + (p.1 - a.1) * dy) / len_sq).clamp(0.0, 1.0);
    dist_sq(p, (a.0 + t * dx, a.1 + t * dy))
}

/// Verifica se il punto `p` è interno al triangolo (a, b, c) (inclusi i bordi).
fn point_in_triangle(p: (f64, f64), a: (f64, f64), b: (f64, f64), c: (f64, f64)) -> bool {
    let cross = |u: (f64, f64), v: (f64, f64), w: (f64, f64)| -> f64 {
        (v.0 - u.0) * (w.1 - u.1) - (v.1 - u.1) * (w.0 - u.0)
    };
    let d1 = cross(a, b, p);
    let d2 = cross(b, c, p);
    let d3 = cross(c, a, p);
    let has_neg = d1 < 0.0 || d2 < 0.0 || d3 < 0.0;
    let has_pos = d1 > 0.0 || d2 > 0.0 || d3 > 0.0;
    !(has_neg && has_pos)
}

/// Verifica se il centro è interno al convex hull dei 4 punti di controllo.
fn center_in_control_hull(center: (f64, f64), seg: &CubicBezierSegment) -> bool {
    let pts = [seg.p0, seg.cp1, seg.cp2, seg.p1];
    for i in 0..4 {
        for j in (i + 1)..4 {
            for k in (j + 1)..4 {
                if point_in_triangle(center, pts[i], pts[j], pts[k]) {
                    return true;
                }
            }
        }
    }
    false
}

/// Distanza minima al quadrato dal centro al convex hull dei punti di controllo,
/// assumendo che il centro sia esterno al hull.
fn dist_sq_center_to_control_hull(center: (f64, f64), seg: &CubicBezierSegment) -> f64 {
    let pts = [seg.p0, seg.cp1, seg.cp2, seg.p1];
    let mut min_d = f64::MAX;
    for i in 0..4 {
        for j in (i + 1)..4 {
            let d = dist_sq_point_segment(center, pts[i], pts[j]);
            if d < min_d {
                min_d = d;
            }
        }
    }
    min_d
}

/// Profondità massima di suddivisione adattiva (stack/ricorsione limitata; il criterio
/// primario di arresto è la deviazione geometrica, non una soglia fissa in `depth`).
const MAX_SUBDIVISION_DEPTH: usize = 48;

/// Tolleranza di planarità assoluta (px) rapportata al raggio: garantisce che la corda
/// approssimi la curva abbastanza da non perdere intersezioni anche su curve molto grandi.
fn flatness_tolerance(radius: f64) -> f64 {
    (radius * 0.005).clamp(1e-7, 0.05)
}

fn refine_root(
    original: &CubicBezierSegment,
    query: CircleQuery,
    mut t_cand: f64,
    bound_min: f64,
    bound_max: f64,
    roots: &mut Vec<f64>,
) {
    let r_sq = query.radius * query.radius;
    for _ in 0..4 {
        let pt = original.evaluate(t_cand);
        let qx = pt.0 - query.center.0;
        let qy = pt.1 - query.center.1;
        let f = qx * qx + qy * qy - r_sq;
        let b_prime = bezier_derivative(original, t_cand);
        let f_prime = 2.0 * (qx * b_prime.0 + qy * b_prime.1);

        if f_prime.abs() > 1e-9 {
            t_cand = (t_cand - f / f_prime).clamp(bound_min, bound_max);
        }
    }

    let pt_final = original.evaluate(t_cand);
    let d_final = dist_sq(pt_final, query.center).sqrt();
    if (d_final - query.radius).abs() < 0.5 {
        roots.push(t_cand.clamp(0.0, 1.0));
    }
}

/// Fallback solo per nodi che raggiungono la profondità massima: campiona la sotto-curva
/// e raffina con Newton le radici isolate, così nessuna intersezione viene persa silenziosamente.
fn sample_and_refine_roots(
    original: &CubicBezierSegment,
    query: CircleQuery,
    t_min: f64,
    t_max: f64,
    roots: &mut Vec<f64>,
) {
    const SAMPLES: usize = 32;
    let r_sq = query.radius * query.radius;
    let f_at = |t: f64| -> f64 {
        let pt = original.evaluate(t);
        dist_sq(pt, query.center) - r_sq
    };

    let mut prev_t = t_min;
    let mut prev_f = f_at(prev_t);
    for i in 1..=SAMPLES {
        let curr_t = t_min + (t_max - t_min) * (i as f64 / SAMPLES as f64);
        let curr_f = f_at(curr_t);

        if prev_f == 0.0 {
            refine_root(original, query, prev_t, t_min, t_max, roots);
        } else if (prev_f < 0.0 && curr_f > 0.0) || (prev_f > 0.0 && curr_f < 0.0) {
            // Bisezione per localizzare il cambio di segno, poi Newton.
            let mut lo = prev_t;
            let mut hi = curr_t;
            let mut f_lo = prev_f;
            for _ in 0..48 {
                let mid = (lo + hi) * 0.5;
                let f_mid = f_at(mid);
                if (f_lo < 0.0 && f_mid < 0.0) || (f_lo > 0.0 && f_mid > 0.0) {
                    lo = mid;
                    f_lo = f_mid;
                } else {
                    hi = mid;
                }
            }
            refine_root(original, query, (lo + hi) * 0.5, t_min, t_max, roots);
        }
        prev_t = curr_t;
        prev_f = curr_f;
    }
    if prev_t <= t_max && prev_f == 0.0 {
        refine_root(original, query, prev_t, t_min, t_max, roots);
    }
}

fn find_intersections_recursive(
    original: &CubicBezierSegment,
    sub_seg: &CubicBezierSegment,
    t_range: (f64, f64),
    query: CircleQuery,
    depth: usize,
    roots: &mut Vec<f64>,
) {
    let center = query.center;
    let radius = query.radius;
    let (t_min, t_max) = t_range;
    let r_sq = radius * radius;

    // Controllo AABB del sub-segmento
    let min_x = sub_seg
        .p0
        .0
        .min(sub_seg.cp1.0)
        .min(sub_seg.cp2.0)
        .min(sub_seg.p1.0);
    let max_x = sub_seg
        .p0
        .0
        .max(sub_seg.cp1.0)
        .max(sub_seg.cp2.0)
        .max(sub_seg.p1.0);
    let min_y = sub_seg
        .p0
        .1
        .min(sub_seg.cp1.1)
        .min(sub_seg.cp2.1)
        .min(sub_seg.p1.1);
    let max_y = sub_seg
        .p0
        .1
        .max(sub_seg.cp1.1)
        .max(sub_seg.cp2.1)
        .max(sub_seg.p1.1);

    if max_x < center.0 - radius
        || min_x > center.0 + radius
        || max_y < center.1 - radius
        || min_y > center.1 + radius
    {
        return;
    }

    let d0 = dist_sq(sub_seg.p0, center);
    let d1 = dist_sq(sub_seg.cp1, center);
    let d2 = dist_sq(sub_seg.cp2, center);
    let d3 = dist_sq(sub_seg.p1, center);

    // Se tutti i 4 punti di controllo sono strettamente interni al cerchio:
    // per convessità del disco, l'intero tratto è interno => zero intersezioni con la circonferenza.
    if d0 < r_sq && d1 < r_sq && d2 < r_sq && d3 < r_sq {
        return;
    }

    // Se tutti i 4 punti di controllo sono esterni e il convex hull è completamente
    // esterno al disco, la curva (contenuta nel hull) non può intersecare il cerchio.
    if d0 > r_sq
        && d1 > r_sq
        && d2 > r_sq
        && d3 > r_sq
        && !center_in_control_hull(center, sub_seg)
        && dist_sq_center_to_control_hull(center, sub_seg) > r_sq
    {
        return;
    }

    // Se l'AABB non contiene il cerchio e la distanza minima dell'AABB dal centro > radius:
    // l'intero tratto è strettamente esterno => zero intersezioni.
    let dx_closest = if center.0 < min_x {
        min_x - center.0
    } else if center.0 > max_x {
        center.0 - max_x
    } else {
        0.0
    };
    let dy_closest = if center.1 < min_y {
        min_y - center.1
    } else if center.1 > max_y {
        center.1 - max_y
    } else {
        0.0
    };
    if dx_closest * dx_closest + dy_closest * dy_closest > r_sq {
        return;
    }

    // Test di planarità della corda
    let chord_dx = sub_seg.p1.0 - sub_seg.p0.0;
    let chord_dy = sub_seg.p1.1 - sub_seg.p0.1;
    let chord_len_sq = chord_dx * chord_dx + chord_dy * chord_dy;

    if chord_len_sq < 1e-12 {
        let cp1_dist_sq =
            (sub_seg.cp1.0 - sub_seg.p0.0).powi(2) + (sub_seg.cp1.1 - sub_seg.p0.1).powi(2);
        let cp2_dist_sq =
            (sub_seg.cp2.0 - sub_seg.p0.0).powi(2) + (sub_seg.cp2.1 - sub_seg.p0.1).powi(2);

        if cp1_dist_sq <= 1e-12 && cp2_dist_sq <= 1e-12 {
            let d = d0.sqrt();
            if (d - radius).abs() < 0.5 {
                roots.push(((t_min + t_max) / 2.0).clamp(0.0, 1.0));
            }
            return;
        }

        if depth >= MAX_SUBDIVISION_DEPTH {
            sample_and_refine_roots(original, query, t_min, t_max, roots);
            return;
        }

        let (left, right) = subdivide_cubic_bezier(sub_seg, 0.5);
        let t_mid = (t_min + t_max) / 2.0;
        find_intersections_recursive(original, &left, (t_min, t_mid), query, depth + 1, roots);
        find_intersections_recursive(original, &right, (t_mid, t_max), query, depth + 1, roots);
        return;
    }

    // Deviazione perpendicolare di cp1 e cp2 rispetto alla corda
    let d_cp1 = (chord_dy * (sub_seg.cp1.0 - sub_seg.p0.0)
        - chord_dx * (sub_seg.cp1.1 - sub_seg.p0.1))
        .abs();
    let d_cp2 = (chord_dy * (sub_seg.cp2.0 - sub_seg.p0.0)
        - chord_dx * (sub_seg.cp2.1 - sub_seg.p0.1))
        .abs();
    let chord_len = chord_len_sq.sqrt();
    let max_dev = d_cp1.max(d_cp2) / chord_len;

    // Uniformità della velocità parametrica lungo la corda
    let t_proj1 = (chord_dx * (sub_seg.cp1.0 - sub_seg.p0.0)
        + chord_dy * (sub_seg.cp1.1 - sub_seg.p0.1))
        / chord_len_sq;
    let t_proj2 = (chord_dx * (sub_seg.cp2.0 - sub_seg.p0.0)
        + chord_dy * (sub_seg.cp2.1 - sub_seg.p0.1))
        / chord_len_sq;
    let is_param_uniform = (t_proj1 - 1.0 / 3.0).abs() < 0.15 && (t_proj2 - 2.0 / 3.0).abs() < 0.15;

    let is_flat = max_dev <= flatness_tolerance(radius) && is_param_uniform;

    if is_flat {
        // Risoluzione esatta quadratica dell'intersezione cerchio-corda
        // p(u) = p0 + u * V,  ||p(u) - C||^2 = R^2
        let delta_x = sub_seg.p0.0 - center.0;
        let delta_y = sub_seg.p0.1 - center.1;

        let a = chord_len_sq;
        let b = 2.0 * (delta_x * chord_dx + delta_y * chord_dy);
        let c = delta_x * delta_x + delta_y * delta_y - r_sq;

        let disc = b * b - 4.0 * a * c;
        if disc < 0.0 {
            // La corda non attraversa il cerchio: se la deviazione residua è ancora
            // significativa, suddividi per non trascurare eventuali rigonfiamenti della curva.
            if max_dev > 1e-6 && depth < MAX_SUBDIVISION_DEPTH {
                let (left, right) = subdivide_cubic_bezier(sub_seg, 0.5);
                let t_mid = (t_min + t_max) / 2.0;
                find_intersections_recursive(
                    original,
                    &left,
                    (t_min, t_mid),
                    query,
                    depth + 1,
                    roots,
                );
                find_intersections_recursive(
                    original,
                    &right,
                    (t_mid, t_max),
                    query,
                    depth + 1,
                    roots,
                );
            }
            return;
        }

        let sqrt_disc = disc.sqrt();
        let mut u1 = (-b - sqrt_disc) / (2.0 * a);
        let mut u2 = (-b + sqrt_disc) / (2.0 * a);
        if u1 > u2 {
            std::mem::swap(&mut u1, &mut u2);
        }

        let u_mid = (u1 + u2) / 2.0;

        for (idx, u) in [u1, u2].iter().enumerate() {
            if (-0.05..=1.05).contains(u) {
                let u_clamped = u.clamp(0.0, 1.0);
                let t_cand = t_min + u_clamped * (t_max - t_min);

                // Range di clamping per evitare che una radice collassi nel bacino dell'altra
                let (t_bound_min, t_bound_max) = if (u2 - u1).abs() > 1e-4 {
                    let t_split = (t_min + u_mid * (t_max - t_min)).clamp(t_min, t_max);
                    if idx == 0 {
                        (t_min.max(0.0), t_split)
                    } else {
                        (t_split, t_max.min(1.0))
                    }
                } else {
                    (t_min.max(0.0), t_max.min(1.0))
                };

                refine_root(original, query, t_cand, t_bound_min, t_bound_max, roots);
            }
        }
        return;
    }

    if depth >= MAX_SUBDIVISION_DEPTH {
        sample_and_refine_roots(original, query, t_min, t_max, roots);
        return;
    }

    // Suddivisione ricorsiva a metà
    let (left, right) = subdivide_cubic_bezier(sub_seg, 0.5);
    let t_mid = (t_min + t_max) / 2.0;
    find_intersections_recursive(original, &left, (t_min, t_mid), query, depth + 1, roots);
    find_intersections_recursive(original, &right, (t_mid, t_max), query, depth + 1, roots);
}

/// Valuta la posizione lungo la sequenza di segmenti al parametro globale `theta` in [0, m].
fn evaluate_theta(segments: &[CubicBezierSegment], theta: f64) -> (f64, f64) {
    let m = segments.len();
    let theta = theta.clamp(0.0, m as f64);
    if theta >= m as f64 {
        return segments[m - 1].evaluate(1.0);
    }
    let idx = (theta.floor() as usize).min(m - 1);
    let local_t = (theta - idx as f64).clamp(0.0, 1.0);
    segments[idx].evaluate(local_t)
}

/// Interpola il timestamp tra due estremi evitando che l'arrotondamento a `u64`
/// faccia collassare valori distinti sullo stesso timestamp.
fn interpolate_timestamp(start: u64, end: u64, t: f64) -> u64 {
    if end <= start || t <= 0.0 {
        return start;
    }
    if t >= 1.0 {
        return end;
    }
    let delta = end - start;
    let offset = (t * delta as f64).round() as u64;
    if delta >= 2 {
        start.saturating_add(offset.clamp(1, delta - 1))
    } else if offset >= 1 {
        end
    } else {
        start
    }
}

/// Estrae pressione e timestamp coerenti per il punto al parametro locale `t` del segmento `seg_idx`.
fn point_pressure_and_timestamp(original_stroke: &Stroke, seg_idx: usize, t: f64) -> (f64, u64) {
    let t = t.clamp(0.0, 1.0);
    let max_pt_idx = original_stroke.points.len().saturating_sub(1);
    let prev_idx = seg_idx.min(max_pt_idx);
    let next_idx = (seg_idx + 1).min(max_pt_idx);
    let p_prev = &original_stroke.points[prev_idx];
    let p_next = &original_stroke.points[next_idx];

    let pressure = p_prev.pressure + t * (p_next.pressure - p_prev.pressure);
    let ts = interpolate_timestamp(p_prev.timestamp_ns, p_next.timestamp_ns, t);
    (pressure, ts)
}

/// Costruisce raw_samples sintetici coerenti con i punti del frammento (un campione per punto,
/// fasi Down/Move/Up corrette) quando quelli originali non sono affidabili o assenti.
fn synthesize_raw_samples(original_stroke: &Stroke, points: &[StrokePoint]) -> Vec<InputSample> {
    let (device_kind, source_id) = original_stroke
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

fn timestamps_strictly_increasing_points(points: &[StrokePoint]) -> bool {
    points
        .windows(2)
        .all(|w| w[1].timestamp_ns > w[0].timestamp_ns)
}

fn timestamps_strictly_increasing_samples(samples: &[InputSample]) -> bool {
    samples
        .windows(2)
        .all(|w| w[1].timestamp_ns > w[0].timestamp_ns)
}

/// Bounding box che include sia i punti sia il convex hull dei punti di controllo dei
/// segmenti Bézier incassati, espansi dello spessore massimo del segmento.
fn compute_bezier_aware_bbox(
    points: &[StrokePoint],
    cached_bezier: &[CubicBezierSegment],
) -> Option<Rect> {
    let mut bbox: Option<Rect> = None;
    for p in points {
        let r = Rect::from_point(p.x, p.y, p.width.max(0.0) / 2.0);
        bbox = Some(match bbox {
            Some(b) => b.union(&r),
            None => r,
        });
    }
    for seg in cached_bezier {
        let half_w = seg.width0.abs().max(seg.width1.abs()) / 2.0;
        for (x, y) in [seg.p0, seg.cp1, seg.cp2, seg.p1] {
            let r = Rect::from_point(x, y, half_w);
            bbox = Some(match bbox {
                Some(b) => b.union(&r),
                None => r,
            });
        }
    }
    bbox
}

/// Ricostruisce un sotto-tratto valido e ben condizionato per l'intervallo di parametri globali
/// [theta_start, theta_end] con theta in [0.0, segments.len()].
///
/// Restituisce `None` se la lunghezza totale del sotto-tratto è inferiore a 1.5 px (scarto polvere visiva).
pub fn reconstruct_sub_stroke(
    original_stroke: &Stroke,
    segments: &[CubicBezierSegment],
    mut theta_start: f64,
    mut theta_end: f64,
    new_id: u64,
) -> Option<Stroke> {
    let m = segments.len();
    if m == 0 || original_stroke.points.is_empty() {
        return None;
    }

    if !theta_start.is_finite() || !theta_end.is_finite() {
        return None;
    }

    if theta_end <= theta_start + 1e-6 {
        return None;
    }

    if original_stroke.points.iter().any(|p| {
        !p.x.is_finite()
            || !p.y.is_finite()
            || !p.width.is_finite()
            || p.width < 0.0
            || !p.pressure.is_finite()
    }) {
        return None;
    }

    if segments
        .iter()
        .any(|s| !s.is_finite() || s.width0 < 0.0 || s.width1 < 0.0)
    {
        return None;
    }

    let is_aligned = m == original_stroke.points.len().saturating_sub(1);

    theta_start = theta_start.clamp(0.0, m as f64);
    theta_end = theta_end.clamp(0.0, m as f64);

    let mut i_a = (theta_start.floor() as usize).min(m - 1);
    let mut t_a = (theta_start - i_a as f64).clamp(0.0, 1.0);
    let mut i_b = (theta_end.floor() as usize).min(m - 1);
    let mut t_b = (theta_end - i_b as f64).clamp(0.0, 1.0);

    // Normalizzazione per evitare segmenti microscopici degeneri ai bordi.
    // La stessa soglia viene usata per includere i vertici intermedi: punti e
    // sotto-segmenti restano così sempre allineati (SG-06).
    const BOUNDARY_EPS: f64 = 1e-4;
    if (1.0 - t_a) < BOUNDARY_EPS && i_a < i_b && i_a < m - 1 {
        i_a += 1;
        t_a = 0.0;
    }
    if t_b < BOUNDARY_EPS && i_b > i_a {
        i_b -= 1;
        t_b = 1.0;
    }

    if i_a > i_b {
        return None;
    }

    if i_a == i_b && t_b <= t_a + 1e-5 {
        return None;
    }

    // 1. Estrazione dei segmenti Bézier esatti via de Casteljau, con metadati parametrici
    //    (indice del segmento sorgente, t iniziale e finale) per ricavare i punti dai confini.
    let mut sub_bezier: Vec<CubicBezierSegment> = Vec::with_capacity(i_b - i_a + 2);
    let mut metas: Vec<(usize, f64, f64)> = Vec::with_capacity(i_b - i_a + 2);
    if i_a == i_b {
        let seg = extract_bezier_subsegment(&segments[i_a], t_a, t_b);
        sub_bezier.push(seg);
        metas.push((i_a, t_a, t_b));
    } else {
        sub_bezier.push(extract_bezier_subsegment(&segments[i_a], t_a, 1.0));
        metas.push((i_a, t_a, 1.0));
        if i_a < i_b {
            for (k, seg) in segments.iter().enumerate().take(i_b).skip(i_a + 1) {
                sub_bezier.push(seg.clone());
                metas.push((k, 0.0, 1.0));
            }
        }
        sub_bezier.push(extract_bezier_subsegment(&segments[i_b], 0.0, t_b));
        metas.push((i_b, 0.0, t_b));
    }

    // 2. Controllo scarto polvere visiva (< 1.5 px)
    let total_len: f64 = sub_bezier.iter().map(|s| s.approximate_length()).sum();
    if total_len < 1.5 {
        return None;
    }

    if i_a == i_b {
        // Se il tratto è interamente dentro un singolo segmento:
        // Controlliamo se è significativamente curvo (> 0.25 px)
        let s = &sub_bezier[0];
        let chord_dx = s.p1.0 - s.p0.0;
        let chord_dy = s.p1.1 - s.p0.1;
        let chord_len_sq = chord_dx * chord_dx + chord_dy * chord_dy;
        let is_curved = if chord_len_sq > 1e-6 {
            let d1 = (chord_dy * (s.cp1.0 - s.p0.0) - chord_dx * (s.cp1.1 - s.p0.1)).abs();
            let d2 = (chord_dy * (s.cp2.0 - s.p0.0) - chord_dx * (s.cp2.1 - s.p0.1)).abs();
            d1.max(d2).powi(2) > 0.0625 * chord_len_sq
        } else {
            let cp1_dist_sq = (s.cp1.0 - s.p0.0).powi(2) + (s.cp1.1 - s.p0.1).powi(2);
            let cp2_dist_sq = (s.cp2.0 - s.p0.0).powi(2) + (s.cp2.1 - s.p0.1).powi(2);
            cp1_dist_sq > 0.25 || cp2_dist_sq > 0.25
        };

        if is_curved {
            // Inserisci punto mediano per preservare la curvatura su serializzazione e reload
            let mid_t = (t_a + t_b) / 2.0;
            let (b_left, b_right) = subdivide_cubic_bezier(&sub_bezier[0], 0.5);
            sub_bezier = vec![b_left, b_right];
            metas = vec![(i_a, t_a, mid_t), (i_a, mid_t, t_b)];
        }
    }

    // 3. Costruzione punti direttamente dai confini dei sotto-segmenti (allineamento garantito).
    //    Lo spessore proviene dai segmenti Bézier (evaluate_width/width0/width1), non dai punti originali.
    let mut raw_points: Vec<StrokePoint> = Vec::with_capacity(sub_bezier.len() + 1);
    let first_seg = &sub_bezier[0];
    let (pressure0, ts0) = point_pressure_and_timestamp(original_stroke, metas[0].0, metas[0].1);
    raw_points.push(StrokePoint {
        x: first_seg.p0.0,
        y: first_seg.p0.1,
        pressure: pressure0,
        width: first_seg.width0,
        timestamp_ns: ts0,
    });

    for (j, seg) in sub_bezier.iter().enumerate() {
        let (seg_idx, _t0, t1) = metas[j];
        let (pressure, ts) = point_pressure_and_timestamp(original_stroke, seg_idx, t1);
        raw_points.push(StrokePoint {
            x: seg.p1.0,
            y: seg.p1.1,
            pressure,
            width: seg.width1,
            timestamp_ns: ts,
        });
    }

    // Deduplicazione punti coincidenti (distanza < 1e-3 px) coerente anche sui segmenti:
    // scartando un punto si scarta il segmento degenere che vi termina.
    let mut deduped_points: Vec<StrokePoint> = Vec::with_capacity(raw_points.len());
    let mut deduped_segments: Vec<CubicBezierSegment> = Vec::with_capacity(sub_bezier.len());
    deduped_points.push(raw_points[0].clone());
    for j in 0..sub_bezier.len() {
        let next_pt = &raw_points[j + 1];
        let last = deduped_points.last().unwrap();
        let dx = next_pt.x - last.x;
        let dy = next_pt.y - last.y;
        if dx * dx + dy * dy < 1e-6 {
            continue;
        }
        let mut seg = sub_bezier[j].clone();
        seg.p0 = (last.x, last.y);
        seg.width0 = last.width;
        deduped_segments.push(seg);
        deduped_points.push(next_pt.clone());
    }

    if deduped_points.len() < 2 {
        return None;
    }

    // 4. Filtraggio o sintesi coerente dei raw_samples (SG-05).
    let start_ts = deduped_points.first().unwrap().timestamp_ns;
    let end_ts = deduped_points.last().unwrap().timestamp_ns;
    let can_filter_raw_samples = !original_stroke.raw_samples.is_empty()
        && end_ts > start_ts
        && timestamps_strictly_increasing_points(&original_stroke.points)
        && timestamps_strictly_increasing_samples(&original_stroke.raw_samples);

    let mut raw_samples: Vec<InputSample> = if can_filter_raw_samples {
        original_stroke
            .raw_samples
            .iter()
            .filter(|s| s.timestamp_ns >= start_ts && s.timestamp_ns <= end_ts)
            .cloned()
            .collect()
    } else {
        Vec::new()
    };

    if raw_samples.len() >= 2 {
        let n = raw_samples.len();
        for (i, sample) in raw_samples.iter_mut().enumerate() {
            sample.phase = if i == 0 {
                InputPhase::Down
            } else if i + 1 == n {
                InputPhase::Up
            } else {
                InputPhase::Move
            };
        }
    } else {
        raw_samples = synthesize_raw_samples(original_stroke, &deduped_points);
    }

    let cached_bezier = if original_stroke.mode == PipelineMode::Baseline || !is_aligned {
        Vec::new()
    } else {
        deduped_segments
    };

    let mut sub_stroke = Stroke {
        id: new_id,
        style: original_stroke.style.clone(),
        points: deduped_points,
        raw_samples,
        is_dot: false,
        mode: original_stroke.mode,
        cached_bbox: None,
        cached_bezier,
    };
    if sub_stroke.mode != PipelineMode::Baseline
        && sub_stroke.cached_bezier.len() + 1 != sub_stroke.points.len()
    {
        sub_stroke.recompute_cache();
    }
    sub_stroke.cached_bbox =
        compute_bezier_aware_bbox(&sub_stroke.points, &sub_stroke.cached_bezier);

    Some(sub_stroke)
}

/// Converte una polilinea in segmenti cubici rettilinei equivalenti ai singoli lati.
///
/// Usato per `PipelineMode::Baseline`, la cui geometria renderizzata è la polilinea dei punti
/// e non la spline Catmull-Rom.
fn polyline_to_bezier(points: &[StrokePoint]) -> Vec<CubicBezierSegment> {
    if points.len() < 2 {
        return Vec::new();
    }

    let mut segments = Vec::with_capacity(points.len() - 1);
    for w in points.windows(2) {
        let p0 = (w[0].x, w[0].y);
        let p1 = (w[1].x, w[1].y);
        let dx = p1.0 - p0.0;
        let dy = p1.1 - p0.1;
        segments.push(CubicBezierSegment {
            p0,
            cp1: (p0.0 + dx / 3.0, p0.1 + dy / 3.0),
            cp2: (p0.0 + 2.0 * dx / 3.0, p0.1 + 2.0 * dy / 3.0),
            p1,
            width0: w[0].width,
            width1: w[1].width,
        });
    }
    segments
}

/// Esegue il taglio geometrico analitico del tratto vettoriale con un cerchio gomma.
///
/// Il raggio è il raggio geometrico applicato alla centerline (per dot e tratti multi-punto).
///
/// Restituisce:
/// - `Vec::new()` se il tratto è interamente cancellato o se i frammenti sono polvere (< 1.5 px).
/// - `vec![stroke.clone()]` se non c'è intersezione con la gomma.
/// - `vec![accorciato]` se viene tagliata un'estremità iniziale o finale.
/// - `vec![frammento_1, frammento_2, ...]` se il tratto viene suddiviso internamente.
pub fn slice_stroke_with_circle(stroke: &Stroke, center: (f64, f64), radius: f64) -> Vec<Stroke> {
    if !radius.is_finite() || radius <= 0.0 || !center.0.is_finite() || !center.1.is_finite() {
        return vec![stroke.clone()];
    }

    if stroke.points.is_empty() {
        return Vec::new();
    }

    if stroke.points.iter().any(|p| {
        !p.x.is_finite()
            || !p.y.is_finite()
            || !p.width.is_finite()
            || p.width < 0.0
            || !p.pressure.is_finite()
    }) {
        return vec![stroke.clone()];
    }

    // Gestione punto isolato / dot stroke: valuta tutti i campioni del dot con lo stesso
    // contratto di raggio geometrico dei tratti multi-punto (SG-03, SG-04).
    if stroke.is_dot || stroke.points.len() == 1 {
        let hit = stroke.points.iter().any(|p| {
            let d_sq = (p.x - center.0).powi(2) + (p.y - center.1).powi(2);
            d_sq <= radius * radius
        });
        if hit {
            return Vec::new(); // Cancellato
        } else {
            return vec![stroke.clone()]; // Intatto
        }
    }

    // Pre-filtro AABB rapido O(1)
    if let Some(bbox) = stroke.bounding_box() {
        if center.0 < bbox.min_x - radius
            || center.0 > bbox.max_x + radius
            || center.1 < bbox.min_y - radius
            || center.1 > bbox.max_y + radius
        {
            return vec![stroke.clone()];
        }
    }

    // Recupero segmenti geometrici senza clonare l'intera cache quando è valida:
    // - Baseline usa la polilinea renderizzata (segmenti rettilinei, mai Catmull-Rom);
    // - le altre modalità usano la cache Bézier se allineata e finita, altrimenti ricalcolano.
    let computed_segments;
    let segments: &[CubicBezierSegment] = if stroke.mode == PipelineMode::Baseline {
        computed_segments = polyline_to_bezier(&stroke.points);
        &computed_segments
    } else if !stroke.cached_bezier.is_empty()
        && stroke.cached_bezier.len() == stroke.points.len().saturating_sub(1)
        && stroke
            .cached_bezier
            .iter()
            .all(|s| s.is_finite() && s.width0 >= 0.0 && s.width1 >= 0.0)
    {
        &stroke.cached_bezier
    } else {
        computed_segments = crate::geometry::catmull_rom_to_bezier(&stroke.points);
        &computed_segments
    };

    if segments.is_empty() {
        return vec![stroke.clone()];
    }

    let m = segments.len();
    let mut cut_thetas: Vec<f64> = Vec::new();
    let mut roots_buf: Vec<f64> = Vec::new();

    for (i, seg) in segments.iter().enumerate() {
        roots_buf.clear();
        collect_bezier_circle_intersections(seg, center, radius, &mut roots_buf);
        for &t in &roots_buf {
            cut_thetas.push((i as f64) + t.clamp(0.0, 1.0));
        }
    }

    // Nessuna intersezione con la circonferenza: il tratto è interamente dentro o fuori.
    if cut_thetas.is_empty() {
        let first = &stroke.points[0];
        let first_inside =
            (first.x - center.0).powi(2) + (first.y - center.1).powi(2) <= radius * radius;
        return if first_inside {
            Vec::new()
        } else {
            vec![stroke.clone()]
        };
    }

    // Aggiungi estremi globali del tratto
    let m_f = m as f64;
    cut_thetas.push(0.0);
    cut_thetas.push(m_f);
    cut_thetas.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));

    // Deduplicazione geometrica dei punti di taglio (non in t): preserva gli estremi
    // globali 0 e m anche quando il tratto è un loop chiuso.
    let mut unique_thetas: Vec<f64> = Vec::with_capacity(cut_thetas.len());
    for theta in cut_thetas {
        let theta = theta.clamp(0.0, m_f);
        if theta == 0.0 {
            if unique_thetas.last().copied() != Some(0.0) {
                unique_thetas.push(0.0);
            }
            continue;
        }
        if theta == m_f {
            if let Some(&last) = unique_thetas.last() {
                if last > 0.0 {
                    let p_last = evaluate_theta(segments, last);
                    let p_end = evaluate_theta(segments, m_f);
                    let dx = p_last.0 - p_end.0;
                    let dy = p_last.1 - p_end.1;
                    if dx * dx + dy * dy < 1e-6 {
                        unique_thetas.pop();
                    }
                }
            }
            unique_thetas.push(m_f);
            continue;
        }
        if let Some(&last) = unique_thetas.last() {
            let p_last = evaluate_theta(segments, last);
            let p_curr = evaluate_theta(segments, theta);
            let dx = p_last.0 - p_curr.0;
            let dy = p_last.1 - p_curr.1;
            if dx * dx + dy * dy < 1e-6 {
                continue;
            }
        }
        unique_thetas.push(theta);
    }

    // Determinazione intervalli sopravvissuti (esterni al cerchio gomma)
    let mut surviving_intervals: Vec<(f64, f64)> = Vec::new();

    for w in unique_thetas.windows(2) {
        let t0 = w[0];
        let t1 = w[1];
        if t1 <= t0 {
            continue;
        }

        let t_mid = (t0 + t1) / 2.0;
        let pt = evaluate_theta(segments, t_mid);
        let dist_sq = (pt.0 - center.0).powi(2) + (pt.1 - center.1).powi(2);

        if dist_sq > radius * radius {
            if let Some(last) = surviving_intervals.last_mut() {
                // Unisci solo intervalli realmente adiacenti: se tra loro c'è un
                // intervallo interno al cerchio, il foro non deve essere richiuso.
                if last.1 == t0 {
                    last.1 = t1;
                    continue;
                }
            }
            surviving_intervals.push((t0, t1));
        }
    }

    // Esito globale
    if surviving_intervals.is_empty() {
        return Vec::new(); // Cancellazione completa
    }

    if surviving_intervals.len() == 1 {
        let (t_start, t_end) = surviving_intervals[0];
        if t_start == 0.0 && t_end == m_f {
            return vec![stroke.clone()]; // Nessuna intersezione effettiva
        }
    }

    // Ricostruzione sotto-tratti
    let mut result_strokes = Vec::with_capacity(surviving_intervals.len());
    for (sub_idx, (t_start, t_end)) in surviving_intervals.into_iter().enumerate() {
        let sub_id = if sub_idx == 0 {
            stroke.id
        } else {
            // Calcolo deterministico univoco per ciascun frammento successivo:
            // combina stroke.id, sub_idx e t_start per prevenire collisioni
            // anche in caso di affettamenti ricorsivi successivi sul frammento 0.
            let t_bits = t_start.to_bits();
            let mut h = stroke
                .id
                .wrapping_add((sub_idx as u64).wrapping_mul(0x9E3779B97F4A7C15));
            h ^= t_bits.wrapping_mul(0xBF58476D1CE4E5B9);
            h = (h ^ (h >> 30)).wrapping_mul(0xBF58476D1CE4E5B9);
            h = (h ^ (h >> 27)).wrapping_mul(0x94D049BB133111EB);
            let candidate = h ^ (h >> 31);
            if candidate == stroke.id {
                candidate.wrapping_add(0x9E3779B97F4A7C15)
            } else {
                candidate
            }
        };

        if let Some(sub_stroke) = reconstruct_sub_stroke(stroke, segments, t_start, t_end, sub_id) {
            result_strokes.push(sub_stroke);
        }
    }

    result_strokes
}
