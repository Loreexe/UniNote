use uninote_stroke::shape::recognize_shape;
use uninote_stroke::{PipelineMode, Stroke, StrokePoint, StrokeStyle};

fn baseline_stroke(id: u64, coords: &[(f64, f64)]) -> Stroke {
    let pts = coords
        .iter()
        .map(|&(x, y)| StrokePoint {
            x,
            y,
            pressure: 0.5,
            width: 2.0,
            timestamp_ns: 0,
        })
        .collect();
    Stroke::with_points_and_mode(id, StrokeStyle::default(), PipelineMode::Baseline, pts)
}

fn shape_stroke(id: u64, coords: &[(f64, f64)]) -> Stroke {
    let pts = coords
        .iter()
        .map(|&(x, y)| StrokePoint {
            x,
            y,
            pressure: 0.5,
            width: 2.8,
            timestamp_ns: 0,
        })
        .collect();
    let mut stroke = Stroke::new(id, StrokeStyle::default(), PipelineMode::CatmullRomSpline);
    stroke.points = pts;
    stroke
}

fn dist_point_segment(p: (f64, f64), a: (f64, f64), b: (f64, f64)) -> f64 {
    let dx = b.0 - a.0;
    let dy = b.1 - a.1;
    let len_sq = dx * dx + dy * dy;
    if len_sq < 1e-12 {
        return ((p.0 - a.0).powi(2) + (p.1 - a.1).powi(2)).sqrt();
    }
    let t = (((p.0 - a.0) * dx + (p.1 - a.1) * dy) / len_sq).clamp(0.0, 1.0);
    let proj = (a.0 + t * dx, a.1 + t * dy);
    ((p.0 - proj.0).powi(2) + (p.1 - proj.1).powi(2)).sqrt()
}

fn dist_to_polyline(p: (f64, f64), coords: &[(f64, f64)]) -> f64 {
    coords
        .windows(2)
        .map(|w| dist_point_segment(p, w[0], w[1]))
        .fold(f64::MAX, f64::min)
}

#[test]
fn test_slice_baseline_l_polyline_stays_on_render_geometry() {
    // Tratto Baseline a L: la geometria renderizzata sono i lati della polilinea,
    // non la spline Catmull-Rom che arrotonda l'angolo.
    let coords = [(0.0, 0.0), (100.0, 0.0), (100.0, 100.0)];
    let stroke = baseline_stroke(8101, &coords);
    assert!(stroke.cached_bezier.is_empty());

    let center = (50.0, 0.0);
    let radius = 15.0;
    let frags = stroke.slice_with_circle(center, radius);
    assert_eq!(
        frags.len(),
        2,
        "Il cerchio deve dividere il tratto L in 2 frammenti"
    );

    for frag in &frags {
        assert_eq!(frag.mode, PipelineMode::Baseline);
        assert!(
            frag.cached_bezier.is_empty(),
            "Baseline deve mantenere cached_bezier vuota"
        );
        for p in &frag.points {
            let d_poly = dist_to_polyline((p.x, p.y), &coords);
            assert!(
                d_poly < 1e-4,
                "Punto ({}, {}) non giace sulla polilinea originale (dist={})",
                p.x,
                p.y,
                d_poly
            );
            let dc = ((p.x - center.0).powi(2) + (p.y - center.1).powi(2)).sqrt();
            assert!(
                dc >= radius - 1e-3,
                "Punto ({}, {}) troppo vicino al centro gomma (dist={} < {})",
                p.x,
                p.y,
                dc,
                radius
            );
        }
    }

    // Endpoint di taglio all'intersezione polilinea-cerchio: x = 50 -/+ 15.
    let left_end = frags[0].points.last().unwrap();
    let right_start = frags[1].points.first().unwrap();
    assert!((left_end.x - 35.0).abs() < 1e-2 && left_end.y.abs() < 1e-4);
    assert!((right_start.x - 65.0).abs() < 1e-2 && right_start.y.abs() < 1e-4);
}

#[test]
fn test_slice_baseline_zigzag_cut_across_corner_no_bending() {
    // Zig-zag Baseline con cerchio centrato su un vertice: taglia due segmenti adiacenti.
    let coords = [(0.0, 0.0), (120.0, 0.0), (40.0, 60.0), (120.0, 120.0)];
    let stroke = baseline_stroke(8102, &coords);

    let center = (120.0, 0.0);
    let radius = 20.0;
    let frags = stroke.slice_with_circle(center, radius);
    assert_eq!(frags.len(), 2, "Il cerchio deve lasciare 2 frammenti");

    for frag in &frags {
        assert_eq!(frag.mode, PipelineMode::Baseline);
        assert!(frag.cached_bezier.is_empty());
        for p in &frag.points {
            let d_poly = dist_to_polyline((p.x, p.y), &coords);
            assert!(
                d_poly < 1e-4,
                "Punto ({}, {}) piegato fuori dalla polilinea originale (dist={})",
                p.x,
                p.y,
                d_poly
            );
            let dc = ((p.x - center.0).powi(2) + (p.y - center.1).powi(2)).sqrt();
            assert!(
                dc >= radius - 1e-3,
                "Punto ({}, {}) dentro il cerchio gomma (dist={})",
                p.x,
                p.y,
                dc
            );
        }
    }

    // Intersezioni attese con la polilinea: (100, 0) e (104, 12).
    let left_end = frags[0].points.last().unwrap();
    let right_start = frags[1].points.first().unwrap();
    assert!((left_end.x - 100.0).abs() < 1e-2 && left_end.y.abs() < 1e-4);
    assert!((right_start.x - 104.0).abs() < 1e-2 && (right_start.y - 12.0).abs() < 1e-2);
}

struct RotatedRectangleFixture {
    coords: Vec<(f64, f64)>,
    corners: [(f64, f64); 4],
}

fn rotated_rectangle_points(
    cx: f64,
    cy: f64,
    width: f64,
    height: f64,
    deg: f64,
    samples_per_edge: usize,
) -> RotatedRectangleFixture {
    let angle = deg.to_radians();
    let cos_a = angle.cos();
    let sin_a = angle.sin();
    let local_corners = [
        (-width / 2.0, -height / 2.0),
        (width / 2.0, -height / 2.0),
        (width / 2.0, height / 2.0),
        (-width / 2.0, height / 2.0),
    ];
    let to_world = |x: f64, y: f64| (cx + x * cos_a - y * sin_a, cy + x * sin_a + y * cos_a);
    let corners = [
        to_world(local_corners[0].0, local_corners[0].1),
        to_world(local_corners[1].0, local_corners[1].1),
        to_world(local_corners[2].0, local_corners[2].1),
        to_world(local_corners[3].0, local_corners[3].1),
    ];

    let mut pts = Vec::new();
    for i in 0..4 {
        let a = local_corners[i];
        let b = local_corners[(i + 1) % 4];
        for s in 0..samples_per_edge {
            let t = s as f64 / samples_per_edge as f64;
            pts.push(to_world(a.0 + t * (b.0 - a.0), a.1 + t * (b.1 - a.1)));
        }
    }
    pts.push(pts[0]);
    RotatedRectangleFixture {
        coords: pts,
        corners,
    }
}

fn polygon_area(points: &[(f64, f64)]) -> f64 {
    let mut sum = 0.0;
    for i in 0..points.len() {
        let a = points[i];
        let b = points[(i + 1) % points.len()];
        sum += a.0 * b.1 - b.0 * a.1;
    }
    0.5 * sum.abs()
}

#[test]
fn test_rotated_thin_rectangle_preserves_obb_and_area() {
    let width = 200.0;
    let height = 20.0;
    let cx = 300.0;
    let cy = 200.0;

    for &deg in &[5.0_f64, 10.0, 11.9, 12.1] {
        let fixture = rotated_rectangle_points(cx, cy, width, height, deg, 12);
        let stroke = shape_stroke(8200 + deg as u64, &fixture.coords);
        let shape = recognize_shape(&stroke)
            .unwrap_or_else(|| panic!("Rettangolo ruotato a {}° deve essere riconosciuto", deg));

        assert_eq!(shape.points.len(), 5);
        assert_eq!(shape.mode, PipelineMode::Baseline);

        let synthesized = [
            (shape.points[0].x, shape.points[0].y),
            (shape.points[1].x, shape.points[1].y),
            (shape.points[2].x, shape.points[2].y),
            (shape.points[3].x, shape.points[3].y),
        ];
        for &(x, y) in &synthesized {
            let nearest = fixture
                .corners
                .iter()
                .map(|&(ox, oy)| ((x - ox).powi(2) + (y - oy).powi(2)).sqrt())
                .fold(f64::MAX, f64::min);
            assert!(
                nearest < 1.5,
                "Vertice sintetizzato ({}, {}) a {}° dista {} px dall'originale",
                x,
                y,
                deg,
                nearest
            );
        }

        let synth_area = polygon_area(&synthesized);
        let expected_area = width * height;
        let rel_err = (synth_area - expected_area).abs() / expected_area;
        assert!(
            rel_err <= 0.02,
            "Area a {}° non preservata: {} vs {} (err rel {})",
            deg,
            synth_area,
            expected_area,
            rel_err
        );
    }
}

#[test]
fn test_axis_aligned_rectangle_keeps_aabb_snap() {
    let width = 200.0;
    let height = 20.0;
    let cx = 300.0;
    let cy = 200.0;
    let fixture = rotated_rectangle_points(cx, cy, width, height, 0.0, 12);
    let stroke = shape_stroke(8300, &fixture.coords);
    let shape =
        recognize_shape(&stroke).expect("Rettangolo assi-allineato deve essere riconosciuto");
    assert_eq!(shape.points.len(), 5);

    let min_x = cx - width / 2.0;
    let max_x = cx + width / 2.0;
    let min_y = cy - height / 2.0;
    let max_y = cy + height / 2.0;
    let expected = [
        (min_x, min_y),
        (max_x, min_y),
        (max_x, max_y),
        (min_x, max_y),
    ];
    for (i, &(ex, ey)) in expected.iter().enumerate() {
        let p = &shape.points[i];
        assert!((p.x - ex).abs() < 1e-6 && (p.y - ey).abs() < 1e-6);
    }
}
