use std::f64::consts::PI;
use uninote_stroke::shape::{recognize_shape, snap_line_orthogonal};
use uninote_stroke::{PipelineMode, Stroke, StrokePoint, StrokeStyle};

fn create_stroke_from_coords(coords: &[(f64, f64)]) -> Stroke {
    let mut stroke = Stroke::new(1, StrokeStyle::default(), PipelineMode::CatmullRomSpline);
    stroke.points = coords
        .iter()
        .map(|&(x, y)| StrokePoint {
            x,
            y,
            pressure: 0.5,
            width: 2.8,
            timestamp_ns: 0,
        })
        .collect();
    stroke
}

#[test]
fn test_snap_line_orthogonal_horizontal() {
    // Linea quasi orizzontale (inclinazione ~1.1° <= 8°)
    let stroke = create_stroke_from_coords(&[(10.0, 100.0), (100.0, 101.0), (200.0, 104.0)]);
    let snapped = snap_line_orthogonal(&stroke).expect("Dovrebbe rettificare la linea");

    assert_eq!(snapped.points.len(), 2);
    assert_eq!(snapped.mode, PipelineMode::Baseline);
    assert_eq!(snapped.points[0].x, 10.0);
    assert_eq!(snapped.points[0].y, 100.0);
    assert_eq!(snapped.points[1].x, 200.0);
    // y dell'estremo finale deve essere snappata a 100.0 esatti
    assert_eq!(
        snapped.points[1].y, 100.0,
        "La linea deve essere perfettamente orizzontale"
    );
}

#[test]
fn test_snap_line_orthogonal_vertical() {
    // Linea quasi verticale (inclinazione ~89° <= 8° da 90°)
    let stroke = create_stroke_from_coords(&[(150.0, 20.0), (151.0, 150.0), (153.0, 300.0)]);
    let snapped = snap_line_orthogonal(&stroke).expect("Dovrebbe rettificare la linea");

    assert_eq!(snapped.points.len(), 2);
    assert_eq!(snapped.mode, PipelineMode::Baseline);
    assert_eq!(snapped.points[0].x, 150.0);
    assert_eq!(snapped.points[0].y, 20.0);
    // x dell'estremo finale deve essere snappata a 150.0 esatti
    assert_eq!(
        snapped.points[1].x, 150.0,
        "La linea deve essere perfettamente verticale"
    );
    assert_eq!(snapped.points[1].y, 300.0);
}

#[test]
fn test_snap_line_diagonal_preserves_endpoints() {
    // Linea diagonale a 45°: non deve subire snap orizzontale o verticale
    let stroke = create_stroke_from_coords(&[(0.0, 0.0), (50.0, 50.0), (100.0, 100.0)]);
    let snapped = snap_line_orthogonal(&stroke).expect("Dovrebbe produrre linea retta a 2 punti");

    assert_eq!(snapped.points.len(), 2);
    assert_eq!(snapped.mode, PipelineMode::Baseline);
    assert_eq!(snapped.points[0].x, 0.0);
    assert_eq!(snapped.points[0].y, 0.0);
    assert_eq!(snapped.points[1].x, 100.0);
    assert_eq!(snapped.points[1].y, 100.0);
}

#[test]
fn test_recognize_shape_straight_line() {
    // Tratto aperto teso con piccolo jitter manuale
    let mut coords = Vec::new();
    for i in 0..=20 {
        let t = i as f64 / 20.0;
        let x = 10.0 + t * 150.0;
        let y = 50.0 + (i % 3) as f64 * 0.5; // jitter <= 1.0px
        coords.push((x, y));
    }
    let stroke = create_stroke_from_coords(&coords);
    let shape = recognize_shape(&stroke).expect("Dovrebbe riconoscere una linea retta");

    assert_eq!(shape.points.len(), 2);
    assert_eq!(shape.mode, PipelineMode::Baseline);
    assert_eq!(shape.points[0].y, shape.points[1].y);
}

#[test]
fn test_recognize_shape_circle() {
    // Cerchio di raggio 40.0 centrato in (100, 100) con lieve rumore
    let mut coords = Vec::new();
    let num_pts = 40;
    for i in 0..num_pts {
        let angle = 2.0 * PI * (i as f64) / (num_pts as f64);
        let jitter = if i % 2 == 0 { 0.5 } else { -0.5 };
        let r = 40.0 + jitter;
        coords.push((100.0 + r * angle.cos(), 100.0 + r * angle.sin()));
    }
    // Chiudi il cerchio
    coords.push(coords[0]);

    let stroke = create_stroke_from_coords(&coords);
    let shape = recognize_shape(&stroke).expect("Dovrebbe riconoscere un cerchio");

    assert_eq!(shape.mode, PipelineMode::Baseline);
    assert!(
        shape.points.len() >= 30,
        "Il cerchio deve avere loop liscio"
    );
    // Verifica chiusura
    let first = &shape.points[0];
    let last = shape.points.last().unwrap();
    assert!((first.x - last.x).abs() < 1e-4 && (first.y - last.y).abs() < 1e-4);

    // Verifica che i punti siano equidistanti dal centro (~100, 100)
    for p in &shape.points {
        let dist = ((p.x - 100.0).powi(2) + (p.y - 100.0).powi(2)).sqrt();
        assert!(
            (dist - 40.0).abs() < 3.0,
            "Punto fuori tolleranza raggio: {}",
            dist
        );
    }
}

#[test]
fn test_recognize_shape_ellipse() {
    // Ellisse con a=70.0, b=30.0 (aspect ratio ~2.33)
    let mut coords = Vec::new();
    let num_pts = 40;
    for i in 0..num_pts {
        let angle = 2.0 * PI * (i as f64) / (num_pts as f64);
        coords.push((150.0 + 70.0 * angle.cos(), 150.0 + 30.0 * angle.sin()));
    }
    coords.push(coords[0]);

    let stroke = create_stroke_from_coords(&coords);
    let shape = recognize_shape(&stroke).expect("Dovrebbe riconoscere un'ellisse");

    assert_eq!(shape.mode, PipelineMode::Baseline);
    let first = &shape.points[0];
    let last = shape.points.last().unwrap();
    assert!((first.x - last.x).abs() < 1e-4 && (first.y - last.y).abs() < 1e-4);
}

#[test]
fn test_recognize_shape_rectangle() {
    // Rettangolo asse-allineato con vertici (40, 40) a (160, 110)
    let mut coords = Vec::new();
    // Lato superiore: da (40, 40) a (160, 40)
    for i in 0..10 {
        let t = i as f64 / 10.0;
        coords.push((40.0 + t * 120.0, 40.0 + (i % 2) as f64 * 0.4));
    }
    // Lato destro: da (160, 40) a (160, 110)
    for i in 0..10 {
        let t = i as f64 / 10.0;
        coords.push((160.0 + (i % 2) as f64 * 0.4, 40.0 + t * 70.0));
    }
    // Lato inferiore: da (160, 110) a (40, 110)
    for i in 0..10 {
        let t = i as f64 / 10.0;
        coords.push((160.0 - t * 120.0, 110.0 + (i % 2) as f64 * 0.4));
    }
    // Lato sinistro: da (40, 110) a (40, 40)
    for i in 0..10 {
        let t = i as f64 / 10.0;
        coords.push((40.0 + (i % 2) as f64 * 0.4, 110.0 - t * 70.0));
    }
    coords.push((40.0, 40.0));

    let stroke = create_stroke_from_coords(&coords);
    let shape = recognize_shape(&stroke).expect("Dovrebbe riconoscere un rettangolo");

    assert_eq!(shape.mode, PipelineMode::Baseline);
    // Deve avere 5 punti (4 angoli + chiusura)
    assert_eq!(shape.points.len(), 5);
    // Primo e ultimo punto coincidenti
    assert_eq!(shape.points[0].x, shape.points[4].x);
    assert_eq!(shape.points[0].y, shape.points[4].y);
}

#[test]
fn test_recognize_shape_triangle() {
    // Triangolo con vertici in (100, 30), (170, 150), (30, 150)
    let mut coords = Vec::new();
    let v0 = (100.0, 30.0);
    let v1 = (170.0, 150.0);
    let v2 = (30.0, 150.0);

    // Lato v0 -> v1
    for i in 0..10 {
        let t = i as f64 / 10.0;
        coords.push((v0.0 + t * (v1.0 - v0.0), v0.1 + t * (v1.1 - v0.1)));
    }
    // Lato v1 -> v2
    for i in 0..10 {
        let t = i as f64 / 10.0;
        coords.push((v1.0 + t * (v2.0 - v1.0), v1.1 + t * (v2.1 - v1.1)));
    }
    // Lato v2 -> v0
    for i in 0..10 {
        let t = i as f64 / 10.0;
        coords.push((v2.0 + t * (v0.0 - v2.0), v2.1 + t * (v0.1 - v2.1)));
    }
    coords.push(v0);

    let stroke = create_stroke_from_coords(&coords);
    let shape = recognize_shape(&stroke).expect("Dovrebbe riconoscere un triangolo");

    assert_eq!(shape.mode, PipelineMode::Baseline);
    assert_eq!(shape.points.len(), 4, "3 vertici + chiusura");
    assert_eq!(shape.points[0].x, shape.points[3].x);
    assert_eq!(shape.points[0].y, shape.points[3].y);
}

#[test]
fn test_recognize_shape_fallback_freehand() {
    // Tratto a forma di 'S' / sinusoide aperta: non deve essere convertito in forma
    let mut coords = Vec::new();
    for i in 0..40 {
        let t = i as f64 / 40.0;
        coords.push((10.0 + t * 100.0, 50.0 + 30.0 * (t * 4.0 * PI).sin()));
    }
    let stroke = create_stroke_from_coords(&coords);
    assert!(
        recognize_shape(&stroke).is_none(),
        "Una curva complessa aperta non deve corrispondere ad alcuna forma"
    );
}

#[test]
fn test_recognize_shape_degenerate() {
    let empty_stroke = create_stroke_from_coords(&[]);
    assert!(recognize_shape(&empty_stroke).is_none());

    let single_pt = create_stroke_from_coords(&[(50.0, 50.0)]);
    assert!(recognize_shape(&single_pt).is_none());
}

// =========================================================================
// Regression tests for stroke-geometry shape findings (SG-14..SG-23)
// =========================================================================

fn shape_stroke_with_metadata(coords: &[(f64, f64)]) -> Stroke {
    let mut stroke = Stroke::new(9500, StrokeStyle::default(), PipelineMode::CatmullRomSpline);
    stroke.points = coords
        .iter()
        .enumerate()
        .map(|(i, &(x, y))| StrokePoint {
            x,
            y,
            pressure: 0.25 + 0.5 * (i as f64 / coords.len().max(2) as f64),
            width: 2.0 + (i % 4) as f64 * 0.5,
            timestamp_ns: 10_000_000 + i as u64 * 1_000_000,
        })
        .collect();
    stroke.raw_samples = stroke
        .points
        .iter()
        .enumerate()
        .map(|(i, p)| {
            uninote_stroke::InputSample::new(
                (p.x, p.y),
                Some(p.pressure),
                p.timestamp_ns,
                uninote_stroke::DeviceKind::Stylus,
                if i == 0 {
                    uninote_stroke::InputPhase::Down
                } else if i + 1 == stroke.points.len() {
                    uninote_stroke::InputPhase::Up
                } else {
                    uninote_stroke::InputPhase::Move
                },
            )
        })
        .collect();
    stroke
}

#[test]
fn test_regression_circle_center_robust_to_nonuniform_sampling() {
    let cx = 120.0;
    let cy = 140.0;
    let r = 50.0;
    let mut angles = Vec::new();
    for i in 0..24 {
        angles.push(2.0 * PI * (i as f64) / 24.0);
    }
    // 10 campioni extra concentrati sull'arco destro, interleaved lungo il verso di percorrenza.
    for i in 0..10 {
        let theta = -0.6 + 1.2 * (i as f64 / 9.0);
        angles.push(if theta < 0.0 { theta + 2.0 * PI } else { theta });
    }
    angles.sort_by(|a, b| a.partial_cmp(b).unwrap());
    let mut coords: Vec<(f64, f64)> = angles
        .into_iter()
        .map(|theta| (cx + r * theta.cos(), cy + r * theta.sin()))
        .collect();
    coords.push(coords[0]);

    let stroke = create_stroke_from_coords(&coords);
    let shape = recognize_shape(&stroke).expect("Cerchio non uniforme riconosciuto");
    assert!(shape.points.len() >= 30);

    let avg_x = shape.points.iter().map(|p| p.x).sum::<f64>() / shape.points.len() as f64;
    let avg_y = shape.points.iter().map(|p| p.y).sum::<f64>() / shape.points.len() as f64;
    assert!(
        (avg_x - cx).abs() < 1.5 && (avg_y - cy).abs() < 1.5,
        "Centro sintetizzato ({}, {}) distante dal centro reale ({}, {})",
        avg_x,
        avg_y,
        cx,
        cy
    );
    for p in &shape.points[..shape.points.len() - 1] {
        let d = ((p.x - cx).powi(2) + (p.y - cy).powi(2)).sqrt();
        assert!((d - r).abs() < 1.5, "Raggio sintetizzato errato: {}", d);
    }
}

#[test]
fn test_regression_ellipse_uniform_arc_fit_with_nonuniform_sampling() {
    let cx = 180.0;
    let cy = 170.0;
    let a = 60.0;
    let b = 35.0;
    let rot = 30.0_f64.to_radians();
    let mut angles = Vec::new();
    for i in 0..24 {
        angles.push(2.0 * PI * (i as f64) / 24.0);
    }
    for i in 0..12 {
        let theta = -0.5 + 1.0 * (i as f64 / 11.0);
        angles.push(if theta < 0.0 { theta + 2.0 * PI } else { theta });
    }
    angles.sort_by(|x, y| x.partial_cmp(y).unwrap());
    let mut coords: Vec<(f64, f64)> = angles
        .into_iter()
        .map(|t| {
            let u = a * t.cos();
            let v = b * t.sin();
            (
                cx + u * rot.cos() - v * rot.sin(),
                cy + u * rot.sin() + v * rot.cos(),
            )
        })
        .collect();
    coords.push(coords[0]);

    let shape = recognize_shape(&create_stroke_from_coords(&coords))
        .expect("Ellisse con campionamento non uniforme riconosciuta");
    assert_eq!(shape.points.len(), 49);
    let avg_x = shape.points.iter().map(|p| p.x).sum::<f64>() / shape.points.len() as f64;
    let avg_y = shape.points.iter().map(|p| p.y).sum::<f64>() / shape.points.len() as f64;
    assert!((avg_x - cx).abs() < 1.5 && (avg_y - cy).abs() < 1.5);
}

#[test]
fn test_regression_mildly_eccentric_ellipse_not_absorbed_by_circle() {
    let cx = 150.0;
    let cy = 150.0;
    let a = 60.0;
    let b = 50.0;
    let mut coords = Vec::new();
    for i in 0..48 {
        let t = 2.0 * PI * (i as f64) / 48.0;
        coords.push((cx + a * t.cos(), cy + b * t.sin()));
    }
    coords.push(coords[0]);
    let stroke = create_stroke_from_coords(&coords);
    let shape = recognize_shape(&stroke).expect("Ellisse 60x50 riconosciuta");
    assert_eq!(shape.points.len(), 49);
    let min_x = shape.points.iter().map(|p| p.x).fold(f64::MAX, f64::min);
    let max_x = shape.points.iter().map(|p| p.x).fold(f64::MIN, f64::max);
    let min_y = shape.points.iter().map(|p| p.y).fold(f64::MAX, f64::min);
    let max_y = shape.points.iter().map(|p| p.y).fold(f64::MIN, f64::max);
    assert!(
        ((max_x - min_x) / 2.0 - a).abs() < 1.5,
        "Semi-asse a perso: {}",
        (max_x - min_x) / 2.0
    );
    assert!(
        ((max_y - min_y) / 2.0 - b).abs() < 1.5,
        "Semi-asse b perso: {}",
        (max_y - min_y) / 2.0
    );
}

#[test]
fn test_regression_line_rejects_shallow_arc_and_low_frequency_wave() {
    // Arco poco profondo: freccia 5% della corda (20 px su 400 px).
    let mut arc = Vec::new();
    let chord = 400.0;
    let sagitta = 20.0;
    for i in 0..=80 {
        let t = i as f64 / 80.0;
        let x = 50.0 + t * chord;
        let y = 200.0 + 4.0 * sagitta * t * (1.0 - t);
        arc.push((x, y));
    }
    assert!(
        recognize_shape(&create_stroke_from_coords(&arc)).is_none(),
        "Un arco poco profondo non deve diventare una retta"
    );

    // Onda a bassa frequenza (1 ciclo) con ampiezza 5% della corda.
    let mut wave = Vec::new();
    for i in 0..=100 {
        let t = i as f64 / 100.0;
        wave.push((50.0 + t * 400.0, 300.0 + 20.0 * (2.0 * PI * t).sin()));
    }
    assert!(
        recognize_shape(&create_stroke_from_coords(&wave)).is_none(),
        "Un'onda a bassa frequenza non deve diventare una retta"
    );
}

#[test]
fn test_regression_shape_thresholds_scale_invariant() {
    // Cerchio, rettangolo e linea devono restare riconosciuti alla stessa categoria a 0.25x e 4x.
    let mut circle = Vec::new();
    for i in 0..40 {
        let t = 2.0 * PI * (i as f64) / 40.0;
        circle.push((100.0 + 40.0 * t.cos(), 100.0 + 40.0 * t.sin()));
    }
    circle.push(circle[0]);

    let corners = [(40.0, 40.0), (160.0, 40.0), (160.0, 110.0), (40.0, 110.0)];
    let mut rect = Vec::new();
    for i in 0..4 {
        let a = corners[i];
        let b = corners[(i + 1) % 4];
        for s in 0..10 {
            let t = s as f64 / 10.0;
            rect.push((a.0 + t * (b.0 - a.0), a.1 + t * (b.1 - a.1)));
        }
    }
    rect.push(corners[0]);

    let line: Vec<(f64, f64)> = (0..=20)
        .map(|i| {
            let t = i as f64 / 20.0;
            (10.0 + t * 150.0, 50.0 + (i % 3) as f64 * 0.5)
        })
        .collect();

    for scale in [0.25_f64, 4.0] {
        let scaled_circle: Vec<_> = circle
            .iter()
            .map(|&(x, y)| (x * scale, y * scale))
            .collect();
        let s = recognize_shape(&create_stroke_from_coords(&scaled_circle))
            .expect("Cerchio scalato riconosciuto");
        assert!(s.points.len() >= 30, "scale {}: cerchio perso", scale);

        let scaled_rect: Vec<_> = rect.iter().map(|&(x, y)| (x * scale, y * scale)).collect();
        let r = recognize_shape(&create_stroke_from_coords(&scaled_rect))
            .expect("Rettangolo scalato riconosciuto");
        assert_eq!(r.points.len(), 5, "scale {}: rettangolo perso", scale);

        let scaled_line: Vec<_> = line.iter().map(|&(x, y)| (x * scale, y * scale)).collect();
        let l = recognize_shape(&create_stroke_from_coords(&scaled_line))
            .expect("Linea scalata riconosciuta");
        assert_eq!(l.points.len(), 2, "scale {}: linea persa", scale);
    }
}

#[test]
fn test_regression_recognized_shape_preserves_timestamps_and_raw_samples() {
    let mut coords = Vec::new();
    for i in 0..4 {
        let (x0, y0, x1, y1) = match i {
            0 => (40.0, 40.0, 160.0, 40.0),
            1 => (160.0, 40.0, 160.0, 110.0),
            2 => (160.0, 110.0, 40.0, 110.0),
            _ => (40.0, 110.0, 40.0, 40.0),
        };
        for s in 0..10 {
            let t = s as f64 / 10.0;
            coords.push((x0 + t * (x1 - x0), y0 + t * (y1 - y0)));
        }
    }
    coords.push(coords[0]);
    let stroke = shape_stroke_with_metadata(&coords);
    let shape = recognize_shape(&stroke).expect("Rettangolo con metadati riconosciuto");

    // Timestamp monotoni e non azzerati.
    assert!(shape
        .points
        .windows(2)
        .all(|w| w[1].timestamp_ns >= w[0].timestamp_ns));
    assert!(shape.points.last().unwrap().timestamp_ns > 0);
    // raw_samples non persi e coerenti con i punti.
    assert_eq!(shape.raw_samples.len(), shape.points.len());
    assert_eq!(
        shape.raw_samples.first().unwrap().phase,
        uninote_stroke::InputPhase::Down
    );
    assert_eq!(
        shape.raw_samples.last().unwrap().phase,
        uninote_stroke::InputPhase::Up
    );
    for (sample, point) in shape.raw_samples.iter().zip(shape.points.iter()) {
        assert_eq!(sample.position, (point.x, point.y));
        assert_eq!(sample.timestamp_ns, point.timestamp_ns);
    }

    // Anche la linea con snap ortogonale conserva raw_samples/timestamp.
    let line_coords: Vec<_> = (0..=10)
        .map(|i| {
            let t = i as f64 / 10.0;
            (20.0 + t * 200.0, 100.0 + t * 2.0)
        })
        .collect();
    let line = shape_stroke_with_metadata(&line_coords);
    let snapped = snap_line_orthogonal(&line).expect("linea rettificata");
    assert!(snapped.raw_samples.len() >= 2);
    assert_eq!(
        snapped.raw_samples.first().unwrap().phase,
        uninote_stroke::InputPhase::Down
    );
    assert_eq!(
        snapped.raw_samples.last().unwrap().phase,
        uninote_stroke::InputPhase::Up
    );
    assert_eq!(snapped.points[0].timestamp_ns, line.points[0].timestamp_ns);
    assert_eq!(
        snapped.points[1].timestamp_ns,
        line.points.last().unwrap().timestamp_ns
    );
}

#[test]
fn test_regression_shape_recognition_translation_invariant_stable() {
    let dx = 1e8;
    let dy = -1e8;

    let mut line = Vec::new();
    for i in 0..=20 {
        let t = i as f64 / 20.0;
        line.push((10.0 + t * 150.0, 50.0 + t * 50.0));
    }
    let mut rect = Vec::new();
    let corners = [(40.0, 40.0), (160.0, 40.0), (160.0, 110.0), (40.0, 110.0)];
    for i in 0..4 {
        let a = corners[i];
        let b = corners[(i + 1) % 4];
        for s in 0..10 {
            let t = s as f64 / 10.0;
            rect.push((a.0 + t * (b.0 - a.0), a.1 + t * (b.1 - a.1)));
        }
    }
    rect.push(corners[0]);
    let tri_corners = [(100.0, 30.0), (170.0, 150.0), (30.0, 150.0)];
    let mut tri = Vec::new();
    for i in 0..3 {
        let a = tri_corners[i];
        let b = tri_corners[(i + 1) % 3];
        for s in 0..10 {
            let t = s as f64 / 10.0;
            tri.push((a.0 + t * (b.0 - a.0), a.1 + t * (b.1 - a.1)));
        }
    }
    tri.push(tri_corners[0]);

    for (name, coords, expected_len) in [
        ("linea", line, 2usize),
        ("rettangolo", rect, 5usize),
        ("triangolo", tri, 4usize),
    ] {
        let original = recognize_shape(&create_stroke_from_coords(&coords))
            .unwrap_or_else(|| panic!("{} originale non riconosciuto", name));
        let translated_coords: Vec<_> = coords.iter().map(|&(x, y)| (x + dx, y + dy)).collect();
        let translated = recognize_shape(&create_stroke_from_coords(&translated_coords))
            .unwrap_or_else(|| panic!("{} traslato non riconosciuto", name));
        assert_eq!(original.mode, translated.mode, "{} mode diverso", name);
        assert_eq!(original.points.len(), expected_len, "{} originale", name);
        assert_eq!(translated.points.len(), expected_len, "{} traslato", name);
        for (p_orig, p_trans) in original.points.iter().zip(translated.points.iter()) {
            assert!(
                ((p_trans.x - dx) - p_orig.x).abs() < 1e-3
                    && ((p_trans.y - dy) - p_orig.y).abs() < 1e-3,
                "{}: vertice traslato divergente ({}, {}) vs ({}, {})",
                name,
                p_trans.x - dx,
                p_trans.y - dy,
                p_orig.x,
                p_orig.y
            );
        }
    }
}
