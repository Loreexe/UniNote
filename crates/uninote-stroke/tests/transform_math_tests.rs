use uninote_stroke::geometry::{catmull_rom_to_bezier, CubicBezierSegment};
use uninote_stroke::types::{PipelineMode, Stroke, StrokePoint, StrokeStyle};

fn make_sample_stroke(id: u64, origin: (f64, f64)) -> Stroke {
    let mut s = Stroke::new(id, StrokeStyle::default(), PipelineMode::CatmullRomSpline);
    s.points.push(StrokePoint {
        x: origin.0,
        y: origin.1,
        pressure: 0.5,
        width: 3.0,
        timestamp_ns: 1000,
    });
    s.points.push(StrokePoint {
        x: origin.0 + 10.0,
        y: origin.1 + 10.0,
        pressure: 0.5,
        width: 3.0,
        timestamp_ns: 2000,
    });
    s.recompute_cache();
    s
}

#[test]
fn test_stroke_scale_and_rotate_pure_math() {
    let mut stroke = make_sample_stroke(1, (10.0, 10.0));
    let initial_bbox = stroke.bounding_box().expect("bbox must exist");

    // Scala 2.0x con origine al centro del bbox
    let center_x = (initial_bbox.min_x + initial_bbox.max_x) / 2.0;
    let center_y = (initial_bbox.min_y + initial_bbox.max_y) / 2.0;
    stroke.scale(2.0, 2.0, center_x, center_y);
    let scaled_bbox = stroke.bounding_box().expect("scaled bbox");
    assert!((scaled_bbox.width() - initial_bbox.width() * 2.0).abs() < 1e-4);

    // Rotazione di 360 gradi (TAU) deve riportare i punti alla posizione iniziale
    let before_rot = stroke.clone();
    stroke.rotate(std::f64::consts::TAU, center_x, center_y);
    for (p1, p2) in stroke.points.iter().zip(before_rot.points.iter()) {
        assert!((p1.x - p2.x).abs() < 1e-5);
        assert!((p1.y - p2.y).abs() < 1e-5);
    }
}

#[test]
fn test_stroke_set_color_and_base_width() {
    let mut stroke = make_sample_stroke(2, (50.0, 50.0));
    assert_eq!(stroke.style.color, (0.1, 0.1, 0.12, 1.0));

    // Ricolorazione
    let new_color = (0.8, 0.2, 0.2, 1.0);
    stroke.set_color(new_color);
    assert_eq!(stroke.style.color, new_color);

    // Modifica spessore base
    let old_base = stroke.style.base_width;
    stroke.set_base_width(old_base * 2.0);
    assert_eq!(stroke.style.base_width, old_base * 2.0);
    assert!((stroke.points[0].width - 6.0).abs() < 1e-5);
}

#[test]
fn test_anisotropic_scale_inverse_restores_widths_and_bezier_cache() {
    // Curva con punto a spigolo che attiva il clamp overshoot di Catmull-Rom.
    let points = vec![
        StrokePoint {
            x: 0.0,
            y: 0.0,
            pressure: 0.4,
            width: 1.5,
            timestamp_ns: 1,
        },
        StrokePoint {
            x: 10.0,
            y: 0.0,
            pressure: 0.5,
            width: 2.0,
            timestamp_ns: 2,
        },
        StrokePoint {
            x: 10.1,
            y: 50.0,
            pressure: 0.6,
            width: 2.5,
            timestamp_ns: 3,
        },
        StrokePoint {
            x: 10.2,
            y: 50.1,
            pressure: 0.7,
            width: 3.0,
            timestamp_ns: 4,
        },
    ];
    let mut stroke = Stroke::with_points_and_mode(
        3,
        StrokeStyle::default(),
        PipelineMode::CatmullRomSpline,
        points,
    );
    let orig_base_width = stroke.style.base_width;
    let orig_widths: Vec<f64> = stroke.points.iter().map(|p| p.width).collect();
    let orig_coords: Vec<(f64, f64)> = stroke.points.iter().map(|p| (p.x, p.y)).collect();

    // Scala anisotropa (2, 1): la cache Bézier deve coincidere con la spline ricalcolata.
    stroke.scale(2.0, 1.0, 0.0, 0.0);
    let recomputed = catmull_rom_to_bezier(&stroke.points);
    assert_eq!(stroke.cached_bezier.len(), recomputed.len());
    for (cached, expected) in stroke.cached_bezier.iter().zip(recomputed.iter()) {
        assert!((cached.p0.0 - expected.p0.0).abs() < 1e-9);
        assert!((cached.p0.1 - expected.p0.1).abs() < 1e-9);
        assert!((cached.cp1.0 - expected.cp1.0).abs() < 1e-9);
        assert!((cached.cp1.1 - expected.cp1.1).abs() < 1e-9);
        assert!((cached.cp2.0 - expected.cp2.0).abs() < 1e-9);
        assert!((cached.cp2.1 - expected.cp2.1).abs() < 1e-9);
        assert!((cached.p1.0 - expected.p1.0).abs() < 1e-9);
        assert!((cached.p1.1 - expected.p1.1).abs() < 1e-9);
        assert!((cached.width0 - expected.width0).abs() < 1e-9);
        assert!((cached.width1 - expected.width1).abs() < 1e-9);
    }

    // Scala inversa (0.5, 1): base_width e tutte le width tornano ai valori originali.
    stroke.scale(0.5, 1.0, 0.0, 0.0);
    assert!((stroke.style.base_width - orig_base_width).abs() < 1e-9);
    for (p, expected_width) in stroke.points.iter().zip(orig_widths.iter()) {
        assert!((p.width - expected_width).abs() < 1e-9);
    }
    for (p, (x, y)) in stroke.points.iter().zip(orig_coords.iter()) {
        assert!((p.x - x).abs() < 1e-9);
        assert!((p.y - y).abs() < 1e-9);
    }
    let recomputed_after = catmull_rom_to_bezier(&stroke.points);
    assert_eq!(stroke.cached_bezier, recomputed_after);

    // Anche il transform pubblico del singolo segmento usa il fattore invertibile.
    let mut seg = CubicBezierSegment {
        p0: (0.0, 0.0),
        cp1: (1.0, 0.0),
        cp2: (2.0, 0.0),
        p1: (3.0, 0.0),
        width0: 2.0,
        width1: 4.0,
    };
    seg.scale(2.0, 1.0, 0.0, 0.0);
    seg.scale(0.5, 1.0, 0.0, 0.0);
    assert!((seg.width0 - 2.0).abs() < 1e-9);
    assert!((seg.width1 - 4.0).abs() < 1e-9);
}
