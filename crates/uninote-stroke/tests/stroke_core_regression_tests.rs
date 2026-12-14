use std::time::Instant;
use uninote_stroke::geometry::{
    catmull_rom_to_bezier, compute_width, distance, dot_max_travel, is_discrete_dot,
    sample_catmull_rom_spline, CubicBezierSegment,
};
use uninote_stroke::palm::{InputDisposition, PalmRejectionEngine, TouchMode};
use uninote_stroke::pipeline::{PipelineMode, StrokeBuilder, StrokeConfig};
use uninote_stroke::recorder::RecordedSession;
use uninote_stroke::selection::{
    is_stroke_selected_by_lasso, is_stroke_selected_by_rect, point_in_polygon, SelectionEngine,
};
use uninote_stroke::types::{
    DeviceKind, InputPhase, InputSample, Rect, Stroke, StrokePoint, StrokeStyle,
};

fn sample(
    x: f64,
    y: f64,
    pressure: Option<f64>,
    ts: u64,
    kind: DeviceKind,
    phase: InputPhase,
) -> InputSample {
    InputSample::new((x, y), pressure, ts, kind, phase)
}

fn test_stroke(id: u64, coords: &[(f64, f64)]) -> Stroke {
    let points = coords
        .iter()
        .enumerate()
        .map(|(i, &(x, y))| StrokePoint {
            x,
            y,
            pressure: 0.5,
            width: 2.8,
            timestamp_ns: i as u64,
        })
        .collect();
    Stroke::with_points_and_mode(
        id,
        StrokeStyle::default(),
        PipelineMode::CatmullRomSpline,
        points,
    )
}

// =========================================================================
// SC-07: raw_samples contiene solo campioni accettati e dedup corretta
// =========================================================================
#[test]
fn test_sc07_raw_samples_only_accepted_and_dedup_after_hover() {
    let mut builder = StrokeBuilder::new(1, StrokeStyle::default(), PipelineMode::CatmullRomSpline);
    assert!(builder
        .process_sample(sample(
            10.0,
            10.0,
            Some(0.5),
            1_000_000,
            DeviceKind::Stylus,
            InputPhase::Down
        ))
        .is_some());
    assert_eq!(builder.stroke.raw_samples.len(), 1);

    for i in 0..100 {
        let hover = sample(
            20.0 + i as f64,
            10.0,
            None,
            2_000_000 + i as u64,
            DeviceKind::Stylus,
            InputPhase::Move,
        );
        assert!(builder.process_sample(hover).is_none());
    }
    assert_eq!(
        builder.stroke.raw_samples.len(),
        1,
        "100 Move hover scartati non devono accumularsi in raw_samples"
    );
    assert_eq!(builder.stroke.points.len(), 1);

    // Contatto identico all'ultimo accettato dopo hover scartato: non deve duplicare.
    assert!(builder
        .process_sample(sample(
            10.0,
            10.0,
            Some(0.5),
            3_000_000,
            DeviceKind::Stylus,
            InputPhase::Move
        ))
        .is_none());
    assert_eq!(builder.stroke.points.len(), 1);

    // Up non deve essere aggiunto a raw_samples.
    builder.process_sample(sample(
        10.0,
        10.0,
        Some(0.5),
        4_000_000,
        DeviceKind::Stylus,
        InputPhase::Up,
    ));
    assert_eq!(builder.stroke.raw_samples.len(), 1);

    // Primo campione Move senza Down non deve essere scartato come duplicato.
    let mut first_move =
        StrokeBuilder::new(2, StrokeStyle::default(), PipelineMode::CatmullRomSpline);
    let pt = first_move.process_sample(sample(
        5.0,
        5.0,
        Some(0.5),
        1_000_000,
        DeviceKind::Stylus,
        InputPhase::Move,
    ));
    assert!(
        pt.is_some(),
        "Move come primo campione deve essere accettato"
    );
    assert_eq!(first_move.stroke.raw_samples.len(), 1);
}

// =========================================================================
// SC-08: tail trimming su pressione grezza e width coerente
// =========================================================================
#[test]
fn test_sc08_tail_trim_uses_raw_pressure_and_width_matches_filtered_pressure() {
    let mut builder = StrokeBuilder::new(3, StrokeStyle::default(), PipelineMode::CatmullRomSpline);
    builder.process_sample(sample(
        10.0,
        10.0,
        Some(0.8),
        1_000_000,
        DeviceKind::Stylus,
        InputPhase::Down,
    ));
    builder.process_sample(sample(
        20.0,
        10.0,
        Some(0.8),
        2_000_000,
        DeviceKind::Stylus,
        InputPhase::Move,
    ));
    let last = builder
        .process_sample(sample(
            30.0,
            10.0,
            Some(0.065),
            3_000_000,
            DeviceKind::Stylus,
            InputPhase::Move,
        ))
        .expect("Move a soglia accettato");
    assert!(last.pressure > 0.1, "lag del filtro atteso");

    let stroke = builder.finish();
    assert_eq!(
        stroke.points.len(),
        2,
        "coda a pressione grezza bassa rifilata"
    );
    assert_eq!(stroke.raw_samples.len(), 2);
    assert_eq!(stroke.points.last().unwrap().x, 20.0);
    for p in &stroke.points {
        let expected = compute_width(Some(p.pressure), &stroke.style);
        assert!((p.width - expected).abs() < 1e-12);
    }
}

// =========================================================================
// SC-09: Cancel pulisce punti, raw_samples, cache e stato dot
// =========================================================================
#[test]
fn test_sc09_cancel_clears_points_raw_cache_and_bezier() {
    let mut builder = StrokeBuilder::new(4, StrokeStyle::default(), PipelineMode::CatmullRomSpline);
    builder.process_sample(sample(
        0.0,
        0.0,
        Some(0.5),
        1_000_000,
        DeviceKind::Stylus,
        InputPhase::Down,
    ));
    builder.process_sample(sample(
        10.0,
        10.0,
        Some(0.5),
        2_000_000,
        DeviceKind::Stylus,
        InputPhase::Move,
    ));
    assert!(builder.stroke.cached_bbox.is_some());
    assert_eq!(builder.stroke.cached_bezier.len(), 1);
    assert_eq!(builder.stroke.raw_samples.len(), 2);

    assert!(builder
        .process_sample(sample(
            10.0,
            10.0,
            Some(0.0),
            3_000_000,
            DeviceKind::Stylus,
            InputPhase::Cancel,
        ))
        .is_none());

    assert!(builder.stroke.points.is_empty());
    assert!(builder.stroke.raw_samples.is_empty());
    assert_eq!(builder.stroke.cached_bbox, None);
    assert!(builder.stroke.cached_bezier.is_empty());
    assert!(!builder.stroke.is_dot);
    assert_eq!(builder.stroke.bounding_box(), None);
    assert!(builder.stroke.bezier_segments().is_empty());

    let stroke = builder.finish();
    assert!(stroke.points.is_empty());
    assert!(stroke.raw_samples.is_empty());
    assert_eq!(stroke.cached_bbox, None);
    assert!(stroke.cached_bezier.is_empty());
    assert!(!stroke.is_dot);
}

// =========================================================================
// SC-10: TouchMode::Off rimuove slot attivi e cambio modalità riconcilia
// =========================================================================
#[test]
fn test_sc10_touch_mode_off_releases_slots_and_mode_switch_reconciles() {
    let mut engine = PalmRejectionEngine::new(TouchMode::Off);
    for slot in 0..10u64 {
        let down = InputSample {
            position: (10.0, 10.0),
            pressure: None,
            tilt: None,
            timestamp_ns: slot * 1_000_000 + 1,
            device_kind: DeviceKind::Touch,
            source_id: slot,
            phase: InputPhase::Down,
        };
        assert_eq!(engine.evaluate_sample(&down), InputDisposition::Suppress);
        let up = InputSample {
            phase: InputPhase::Up,
            timestamp_ns: down.timestamp_ns + 1,
            ..down
        };
        assert_eq!(engine.evaluate_sample(&up), InputDisposition::Suppress);
    }
    assert_eq!(engine.active_touch_slots_count(), 0);
    assert_eq!(engine.suppressed_touch_slots_count(), 0);

    // Down attivo in Off e switch a GesturesOnly: nessuno slot stale.
    let down = InputSample {
        position: (5.0, 5.0),
        pressure: None,
        tilt: None,
        timestamp_ns: 100_000_000,
        device_kind: DeviceKind::Touch,
        source_id: 77,
        phase: InputPhase::Down,
    };
    assert_eq!(engine.evaluate_sample(&down), InputDisposition::Suppress);
    assert_eq!(engine.active_touch_slots_count(), 1);
    engine.set_touch_mode(TouchMode::GesturesOnly);
    assert_eq!(engine.active_touch_slots_count(), 0);
    assert_eq!(engine.suppressed_touch_slots_count(), 0);

    let fresh = InputSample {
        timestamp_ns: 200_000_000,
        ..down
    };
    assert_eq!(
        engine.evaluate_sample(&fresh),
        InputDisposition::AcceptGesture
    );
    let fresh_up = InputSample {
        phase: InputPhase::Up,
        timestamp_ns: 200_000_001,
        ..fresh
    };
    assert_eq!(
        engine.evaluate_sample(&fresh_up),
        InputDisposition::AcceptGesture
    );
    assert_eq!(engine.active_touch_slots_count(), 0);
}

// =========================================================================
// SC-11: translate e transform CubicBezierSegment rifiutano non finiti
// =========================================================================
#[test]
fn test_sc11_translate_and_segment_transforms_ignore_non_finite() {
    let mut stroke = Stroke::with_points_and_mode(
        5,
        StrokeStyle::default(),
        PipelineMode::CatmullRomSpline,
        vec![
            StrokePoint {
                x: 0.0,
                y: 0.0,
                pressure: 0.5,
                width: 2.0,
                timestamp_ns: 1,
            },
            StrokePoint {
                x: 10.0,
                y: 20.0,
                pressure: 0.5,
                width: 2.0,
                timestamp_ns: 2,
            },
        ],
    );
    stroke.raw_samples.push(sample(
        0.0,
        0.0,
        Some(0.5),
        1,
        DeviceKind::Stylus,
        InputPhase::Down,
    ));
    let before = stroke.clone();
    let before_bbox = stroke.cached_bbox;
    let before_bezier = stroke.cached_bezier.clone();

    for &(dx, dy) in &[
        (f64::NAN, 0.0),
        (0.0, f64::NAN),
        (f64::INFINITY, 0.0),
        (f64::NEG_INFINITY, 1.0),
    ] {
        stroke.translate(dx, dy);
    }
    assert_eq!(stroke.points, before.points);
    assert_eq!(stroke.raw_samples, before.raw_samples);
    assert_eq!(stroke.cached_bbox, before_bbox);
    assert_eq!(stroke.cached_bezier, before_bezier);

    let mut seg = CubicBezierSegment {
        p0: (1.0, 2.0),
        cp1: (2.0, 3.0),
        cp2: (4.0, 5.0),
        p1: (6.0, 7.0),
        width0: 2.0,
        width1: 3.0,
    };
    let seg_before = seg.clone();
    seg.translate(f64::NAN, 1.0);
    seg.translate(1.0, f64::INFINITY);
    seg.scale(f64::NAN, 1.0, 0.0, 0.0);
    seg.scale(1.0, f64::INFINITY, 0.0, 0.0);
    seg.scale(1.0, 1.0, f64::NAN, 0.0);
    seg.rotate(f64::NAN, 0.0, 0.0);
    seg.rotate(1.0, f64::INFINITY, 0.0);
    assert_eq!(seg, seg_before);
}

// =========================================================================
// SC-12: set_base_width dopo base nulla/invalida rigenera le width
// =========================================================================
#[test]
fn test_sc12_set_base_width_recovers_from_zero_or_invalid_old_base() {
    let make = || {
        Stroke::with_points_and_mode(
            6,
            StrokeStyle::default(),
            PipelineMode::CatmullRomSpline,
            vec![
                StrokePoint {
                    x: 0.0,
                    y: 0.0,
                    pressure: 0.2,
                    width: compute_width(Some(0.2), &StrokeStyle::default()),
                    timestamp_ns: 1,
                },
                StrokePoint {
                    x: 10.0,
                    y: 0.0,
                    pressure: 0.8,
                    width: compute_width(Some(0.8), &StrokeStyle::default()),
                    timestamp_ns: 2,
                },
            ],
        )
    };

    for invalid_old in [0.0, 1e-7, -1.0, f64::NAN] {
        let mut stroke = make();
        stroke.style.base_width = invalid_old;
        stroke.set_base_width(4.0);
        assert_eq!(stroke.style.base_width, 4.0);
        for p in &stroke.points {
            let expected = compute_width(Some(p.pressure), &stroke.style);
            assert!(p.width.is_finite() && p.width > 0.0);
            assert!((p.width - expected).abs() < 1e-9);
        }
        for seg in &stroke.cached_bezier {
            assert!(seg.width0 > 0.0 && seg.width1 > 0.0);
        }
    }

    // Anche dopo scale(0,0) la base torna utilizzabile.
    let mut stroke = make();
    stroke.scale(0.0, 0.0, 0.0, 0.0);
    assert_eq!(stroke.style.base_width, 0.0);
    stroke.set_base_width(5.0);
    assert!(stroke
        .points
        .iter()
        .all(|p| p.width > 0.0 && p.width.is_finite()));
    assert!(stroke.cached_bezier.iter().all(|s| s.width0 > 0.0));
}

// =========================================================================
// SC-13: validazione input NaN/Inf e pressione clampata in [0,1]
// =========================================================================
#[test]
fn test_sc13_invalid_inputs_rejected_and_pressure_clamped() {
    let modes = [
        PipelineMode::Baseline,
        PipelineMode::CatmullRomSpline,
        PipelineMode::OneEuroFiltered,
    ];
    for mode in modes {
        let mut builder = StrokeBuilder::new(7, StrokeStyle::default(), mode);
        for bad_pos in [
            (f64::NAN, 0.0),
            (0.0, f64::INFINITY),
            (f64::NEG_INFINITY, 1.0),
            (1.0, f64::NAN),
        ] {
            assert!(builder
                .process_sample(sample(
                    bad_pos.0,
                    bad_pos.1,
                    Some(0.5),
                    1_000_000,
                    DeviceKind::Stylus,
                    InputPhase::Down
                ))
                .is_none());
        }
        assert!(builder.stroke.points.is_empty());
        assert!(builder
            .process_sample(sample(
                10.0,
                10.0,
                Some(f64::NAN),
                2_000_000,
                DeviceKind::Stylus,
                InputPhase::Down
            ))
            .is_none());

        let config_off = StrokeConfig {
            anti_hover_enabled: false,
            anti_hover_blip_threshold: 0.065,
        };
        let mut builder = StrokeBuilder::with_config(
            8,
            StrokeStyle {
                base_width: f64::NAN,
                min_width_factor: f64::NAN,
                max_width_factor: f64::INFINITY,
                ..StrokeStyle::default()
            },
            mode,
            config_off,
        );
        assert!(builder
            .process_sample(sample(
                0.0,
                0.0,
                Some(-2.0),
                1_000_000,
                DeviceKind::Stylus,
                InputPhase::Down
            ))
            .is_some());
        assert!(builder
            .process_sample(sample(
                10.0,
                0.0,
                Some(2.0),
                2_000_000,
                DeviceKind::Stylus,
                InputPhase::Move
            ))
            .is_some());
        assert!(builder
            .process_sample(sample(
                20.0,
                0.0,
                Some(f64::NAN),
                3_000_000,
                DeviceKind::Stylus,
                InputPhase::Move
            ))
            .is_none());
        let stroke = builder.finish();
        assert!(!stroke.points.is_empty());
        for p in &stroke.points {
            assert!(p.x.is_finite() && p.y.is_finite());
            assert!(p.width.is_finite() && p.width >= 0.0);
            assert!(p.pressure.is_finite() && (0.0..=1.0).contains(&p.pressure));
        }
        if let Some(bbox) = stroke.cached_bbox {
            assert!(
                bbox.min_x.is_finite()
                    && bbox.min_y.is_finite()
                    && bbox.max_x.is_finite()
                    && bbox.max_y.is_finite()
            );
        }
    }

    let w = compute_width(Some(f64::NAN), &StrokeStyle::default());
    assert!(w.is_finite() && w >= 0.0);
    let w2 = compute_width(Some(0.5), &StrokeStyle::default());
    assert!(w2.is_finite() && w2 > 0.0);
}

// =========================================================================
// SC-14: continuità C1 vettoriale anche con clamp overshoot attivo
// =========================================================================
#[test]
fn test_sc14_c1_vector_continuity_with_overshoot_clamp() {
    let pts = vec![
        StrokePoint {
            x: 0.0,
            y: 0.0,
            pressure: 0.5,
            width: 2.0,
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
            pressure: 0.5,
            width: 2.0,
            timestamp_ns: 3,
        },
        StrokePoint {
            x: 10.2,
            y: 50.1,
            pressure: 0.5,
            width: 2.0,
            timestamp_ns: 4,
        },
    ];
    let segments = catmull_rom_to_bezier(&pts);
    assert_eq!(segments.len(), 3);
    for i in 0..segments.len() - 1 {
        let a = &segments[i];
        let b = &segments[i + 1];
        let incoming = (a.p1.0 - a.cp2.0, a.p1.1 - a.cp2.1);
        let outgoing = (b.cp1.0 - b.p0.0, b.cp1.1 - b.p0.1);
        assert!(
            (incoming.0 - outgoing.0).abs() < 1e-9 && (incoming.1 - outgoing.1).abs() < 1e-9,
            "C1 vettoriale violata al giunto {i}: incoming={incoming:?}, outgoing={outgoing:?}"
        );
        let chord = distance(a.p0, a.p1);
        let handle1 = distance(a.p0, a.cp1);
        let handle2 = distance(a.p1, a.cp2);
        assert!(handle1 <= chord / 3.0 + 1e-6);
        assert!(handle2 <= chord / 3.0 + 1e-6);
    }
}

// =========================================================================
// SC-15: OneEuro robusto a timestamp e config non validi / regressivi
// =========================================================================
#[test]
fn test_sc15_one_euro_timestamp_and_config_validation() {
    let mut filter = uninote_stroke::OneEuroScalar::new(uninote_stroke::OneEuroConfig::default());
    let v0 = filter.filter(10.0, f64::NAN);
    let v1 = filter.filter(20.0, f64::INFINITY);
    let v2 = filter.filter(30.0, 1.0);
    let v3 = filter.filter(30.0, 1.001);
    let v4 = filter.filter(50.0, f64::NAN);
    let v5 = filter.filter(60.0, 1.002);
    for v in [v0, v1, v2, v3, v4, v5] {
        assert!(v.is_finite(), "OneEuro non deve produrre NaN/Inf");
    }
    assert_eq!(v4, v3, "timestamp non valido deve ignorare il campione");

    for min_cutoff in [0.0, -1.0, f64::NAN, f64::INFINITY] {
        let config = uninote_stroke::OneEuroConfig {
            min_cutoff,
            beta: f64::NAN,
            d_cutoff: 0.0,
        };
        let mut filter = uninote_stroke::OneEuroScalar::new(config);
        let a = filter.filter(1.0, 0.0);
        let b = filter.filter(10.0, 0.1);
        assert!(a.is_finite() && b.is_finite());
        assert!(b > a, "config sanitizzata deve restare reattiva");
    }

    // Timestamp regressivo non deve spostare indietro la base temporale né congelare.
    let mut filter = uninote_stroke::OneEuroScalar::new(uninote_stroke::OneEuroConfig {
        min_cutoff: 10.0,
        beta: 0.0,
        d_cutoff: 1.0,
    });
    let _ = filter.filter(0.0, 0.0);
    let b = filter.filter(10.0, 1.0);
    let c = filter.filter(10.0, 0.5);
    let d = filter.filter(20.0, 1.5);
    assert!(b.is_finite() && c.is_finite() && d.is_finite());
    assert!(d > c, "dopo timestamp regressivo il filtro deve riprendere");
}

// =========================================================================
// SC-16: replay rispetta DeviceKind/palm, finalizza su Down e inoltra Cancel
// =========================================================================
#[test]
fn test_sc16_replay_palm_rejection_and_open_stroke_handling() {
    // Sessione Touch: nessun tratto disegnato.
    let mut touch_session = RecordedSession::new("touch");
    touch_session.record_sample(sample(
        10.0,
        10.0,
        None,
        1,
        DeviceKind::Touch,
        InputPhase::Down,
    ));
    touch_session.record_sample(sample(
        20.0,
        20.0,
        None,
        2,
        DeviceKind::Touch,
        InputPhase::Move,
    ));
    touch_session.record_sample(sample(
        30.0,
        30.0,
        None,
        3,
        DeviceKind::Touch,
        InputPhase::Up,
    ));
    assert!(touch_session
        .replay(PipelineMode::CatmullRomSpline, StrokeStyle::default())
        .is_empty());

    // Due Down consecutivi senza Up: il primo tratto non va perso.
    let mut double_down = RecordedSession::new("double_down");
    double_down.record_sample(sample(
        0.0,
        0.0,
        Some(0.5),
        1,
        DeviceKind::Stylus,
        InputPhase::Down,
    ));
    double_down.record_sample(sample(
        10.0,
        0.0,
        Some(0.5),
        2,
        DeviceKind::Stylus,
        InputPhase::Move,
    ));
    double_down.record_sample(sample(
        20.0,
        0.0,
        Some(0.5),
        3,
        DeviceKind::Stylus,
        InputPhase::Down,
    ));
    double_down.record_sample(sample(
        30.0,
        0.0,
        Some(0.5),
        4,
        DeviceKind::Stylus,
        InputPhase::Move,
    ));
    let strokes = double_down.replay(PipelineMode::CatmullRomSpline, StrokeStyle::default());
    assert_eq!(strokes.len(), 2);
    assert_eq!(strokes[0].points.len(), 2);
    assert_eq!(strokes[1].points.len(), 2);

    // Cancel inoltrato e builder scartato: nessun tratto residuo.
    let mut cancel_session = RecordedSession::new("cancel");
    cancel_session.record_sample(sample(
        0.0,
        0.0,
        Some(0.5),
        1,
        DeviceKind::Stylus,
        InputPhase::Down,
    ));
    cancel_session.record_sample(sample(
        10.0,
        0.0,
        Some(0.5),
        2,
        DeviceKind::Stylus,
        InputPhase::Move,
    ));
    cancel_session.record_sample(sample(
        10.0,
        0.0,
        Some(0.0),
        3,
        DeviceKind::Stylus,
        InputPhase::Cancel,
    ));
    assert!(cancel_session
        .replay(PipelineMode::CatmullRomSpline, StrokeStyle::default())
        .is_empty());

    // Touch intercalato durante un tratto Stylus non deve produrre tratti né alterarlo.
    let mut mixed = RecordedSession::new("mixed");
    mixed.record_sample(sample(
        0.0,
        0.0,
        Some(0.5),
        1,
        DeviceKind::Stylus,
        InputPhase::Down,
    ));
    mixed.record_sample(sample(
        5.0,
        5.0,
        None,
        2,
        DeviceKind::Touch,
        InputPhase::Down,
    ));
    mixed.record_sample(sample(
        10.0,
        0.0,
        Some(0.5),
        3,
        DeviceKind::Stylus,
        InputPhase::Move,
    ));
    mixed.record_sample(sample(5.0, 5.0, None, 4, DeviceKind::Touch, InputPhase::Up));
    mixed.record_sample(sample(
        10.0,
        0.0,
        Some(0.5),
        5,
        DeviceKind::Stylus,
        InputPhase::Up,
    ));
    let strokes = mixed.replay(PipelineMode::Baseline, StrokeStyle::default());
    assert_eq!(strokes.len(), 1);
    assert_eq!(strokes[0].points.len(), 2);
}

// =========================================================================
// SC-17: cache Bézier popolata live durante Down/Move
// =========================================================================
#[test]
fn test_sc17_live_builder_bezier_cache_incremental() {
    let mut builder = StrokeBuilder::new(9, StrokeStyle::default(), PipelineMode::OneEuroFiltered);
    builder.process_sample(sample(
        0.0,
        0.0,
        Some(0.5),
        1_000_000,
        DeviceKind::Stylus,
        InputPhase::Down,
    ));
    for i in 1..=25 {
        let x = i as f64 * 4.0;
        let y = (i as f64 * 0.5).sin() * 20.0;
        builder.process_sample(sample(
            x,
            y,
            Some(0.6),
            (i as u64 + 1) * 1_000_000,
            DeviceKind::Stylus,
            InputPhase::Move,
        ));
        assert_eq!(
            builder.stroke.cached_bezier,
            catmull_rom_to_bezier(&builder.stroke.points),
            "cache live disallineata al campione {i}"
        );
    }
}

// =========================================================================
// SC-18: campionamento Catmull-Rom senza limite fisso a 32 step
// =========================================================================
#[test]
fn test_sc18_sample_long_segment_respects_max_step() {
    let points = vec![
        StrokePoint {
            x: 0.0,
            y: 0.0,
            pressure: 0.5,
            width: 2.0,
            timestamp_ns: 1,
        },
        StrokePoint {
            x: 200.0,
            y: 0.0,
            pressure: 0.5,
            width: 2.0,
            timestamp_ns: 2,
        },
    ];
    let sampled = sample_catmull_rom_spline(&points, 2.0);
    assert!(
        sampled.len() >= 101,
        "attesi >=101 campioni, got {}",
        sampled.len()
    );
    for w in sampled.windows(2) {
        let d = (w[1].0 - w[0].0).hypot(w[1].1 - w[0].1);
        assert!(d <= 2.0 + 1e-6, "spaziatura {d} > max_step_px");
    }
}

// =========================================================================
// SC-19: hypot, dot_max_travel e intersezioni con coordinate estreme
// =========================================================================
#[test]
fn test_sc19_hypot_dot_max_travel_and_extreme_intersections() {
    let d = distance((0.0, 0.0), (1e200, 1e200));
    assert!(d.is_finite() && d > 1e200);

    let stroke = Stroke::with_points_and_mode(
        10,
        StrokeStyle::default(),
        PipelineMode::CatmullRomSpline,
        vec![
            StrokePoint {
                x: 0.0,
                y: 0.0,
                pressure: 0.5,
                width: 2.0,
                timestamp_ns: 1,
            },
            StrokePoint {
                x: 1e200,
                y: 0.0,
                pressure: 0.5,
                width: 2.0,
                timestamp_ns: 2,
            },
        ],
    );
    assert!(stroke.total_length().is_finite());
    assert!((stroke.total_length() - 1e200).abs() <= 1e186);
    assert!(
        stroke.intersects_point((5e199, 0.0), 1.0),
        "intersezione con segmento estremo non deve fallire per overflow"
    );
    assert!(stroke.intersects_centerline((5e199, 0.0), 1.0));

    for invalid in [f64::NAN, f64::INFINITY, -1.0] {
        let travel = dot_max_travel(invalid);
        assert!(travel.is_finite() && (0.20..=1.8).contains(&travel));
    }
    let far_points = vec![
        StrokePoint {
            x: 0.0,
            y: 0.0,
            pressure: 0.5,
            width: 2.0,
            timestamp_ns: 1,
        },
        StrokePoint {
            x: 100.0,
            y: 0.0,
            pressure: 0.5,
            width: 2.0,
            timestamp_ns: 2,
        },
    ];
    assert!(!is_discrete_dot(&far_points, f64::NAN));
    assert!(!is_discrete_dot(&far_points, dot_max_travel(f64::NAN)));
}

// =========================================================================
// SC-20: selezione valida input finiti e semantica bordo inclusiva
// =========================================================================
#[test]
fn test_sc20_selection_rejects_non_finite_and_includes_boundary() {
    let stroke = test_stroke(11, &[(50.0, 100.0), (60.0, 110.0)]);
    let poly = [(10.0, 50.0), (100.0, 50.0), (100.0, 150.0), (10.0, 150.0)];

    // Boundary inclusivo: edge e vertici.
    assert!(point_in_polygon(50.0, 50.0, &poly));
    assert!(point_in_polygon(50.0, 150.0, &poly));
    assert!(point_in_polygon(10.0, 100.0, &poly));
    assert!(point_in_polygon(100.0, 100.0, &poly));
    for &(x, y) in &poly {
        assert!(point_in_polygon(x, y, &poly));
    }
    assert!(!point_in_polygon(100.0 + 1e-6, 100.0, &poly));

    for bad_rect in [
        Rect::new(
            f64::NEG_INFINITY,
            f64::NEG_INFINITY,
            f64::INFINITY,
            f64::INFINITY,
        ),
        Rect::new(f64::NAN, 0.0, 100.0, 100.0),
    ] {
        assert!(!is_stroke_selected_by_rect(&stroke, &bad_rect));
        assert!(SelectionEngine::select_rect([&stroke], bad_rect).is_empty());
    }

    let nan_poly = [(0.0, 0.0), (f64::NAN, 0.0), (100.0, 100.0)];
    let inf_poly = [(0.0, 0.0), (f64::INFINITY, 0.0), (100.0, 100.0)];
    assert!(!point_in_polygon(10.0, 10.0, &nan_poly));
    assert!(!point_in_polygon(10.0, 10.0, &inf_poly));
    assert!(!is_stroke_selected_by_lasso(&stroke, &nan_poly));
    assert!(SelectionEngine::select_lasso([&stroke], &inf_poly).is_empty());

    let mut nan_stroke = test_stroke(12, &[(50.0, 100.0), (60.0, 110.0)]);
    nan_stroke.points[1].x = f64::NAN;
    assert!(!is_stroke_selected_by_lasso(&nan_stroke, &poly));
    assert!(!is_stroke_selected_by_rect(
        &nan_stroke,
        &Rect::new(0.0, 0.0, 200.0, 200.0)
    ));
}

// =========================================================================
// SC-22: selezione lazo con pre-filtro AABB ed early-exit
// =========================================================================
#[test]
fn test_sc22_lasso_prefilter_and_early_exit() {
    let lasso = [(0.0, 0.0), (100.0, 0.0), (100.0, 100.0), (0.0, 100.0)];

    // 80% interni concentrati all'inizio -> early-accept.
    let mut early_accept_coords = Vec::new();
    for i in 0..80 {
        early_accept_coords.push((10.0 + (i % 50) as f64, 50.0));
    }
    for i in 0..20 {
        early_accept_coords.push((1000.0 + i as f64, 50.0));
    }
    let early_accept = test_stroke(21, &early_accept_coords);
    assert!(is_stroke_selected_by_lasso(&early_accept, &lasso));

    // 81% esterni all'inizio -> early-reject.
    let mut early_reject_coords = Vec::new();
    for i in 0..81 {
        early_reject_coords.push((1000.0 + i as f64, 50.0));
    }
    for i in 0..19 {
        early_reject_coords.push((10.0 + i as f64, 50.0));
    }
    let early_reject = test_stroke(22, &early_reject_coords);
    assert!(!is_stroke_selected_by_lasso(&early_reject, &lasso));

    // Molti tratti lontani dal lazo: il pre-filtro AABB li scarta subito.
    let mut strokes = Vec::new();
    for i in 0..2_000 {
        let far = 500.0 + i as f64;
        let coords: Vec<(f64, f64)> = (0..100)
            .map(|j| (far + (j % 10) as f64, far + (j / 10) as f64))
            .collect();
        strokes.push(test_stroke(i as u64 + 100, &coords));
    }
    strokes.push(test_stroke(
        9999,
        &[(20.0, 20.0), (30.0, 30.0), (40.0, 40.0)],
    ));
    let start = Instant::now();
    let selected = SelectionEngine::select_lasso(&strokes, &lasso);
    let elapsed = start.elapsed();
    assert_eq!(selected, vec![9999]);
    assert!(
        elapsed.as_millis() < 300,
        "selezione con pre-filtro troppo lenta: {}ms",
        elapsed.as_millis()
    );
}

// =========================================================================
// SC-21: test aggiuntivi di regressione per transform e campionamento
// =========================================================================
#[test]
fn test_cubic_bezier_and_stroke_scale_roundtrip_anisotropic() {
    let mut stroke = test_stroke(30, &[(0.0, 0.0), (10.0, 0.0), (20.0, 10.0)]);
    let orig_base = stroke.style.base_width;
    let orig_widths: Vec<f64> = stroke.points.iter().map(|p| p.width).collect();
    stroke.scale(3.0, 0.5, 0.0, 0.0);
    assert_eq!(stroke.cached_bezier, catmull_rom_to_bezier(&stroke.points));
    stroke.scale(1.0 / 3.0, 2.0, 0.0, 0.0);
    assert!((stroke.style.base_width - orig_base).abs() < 1e-9);
    for (p, &w) in stroke.points.iter().zip(orig_widths.iter()) {
        assert!((p.width - w).abs() < 1e-9);
    }
}
