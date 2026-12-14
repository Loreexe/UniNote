use uninote_stroke::{
    catmull_rom_to_bezier, dot_max_travel, sample_catmull_rom_spline, DeviceKind, InputDisposition,
    InputPhase, InputSample, OneEuroConfig, OneEuroPointFilter, PalmRejectionEngine, PalmState,
    PipelineMode, RecordedSession, Stroke, StrokeBuilder, StrokeConfig, StrokePoint, StrokeStyle,
    TouchMode,
};

#[test]
fn test_stroke_discrete_dot() {
    let style = StrokeStyle::default();
    let mut builder = StrokeBuilder::new(1, style, PipelineMode::Baseline);

    let sample_down = InputSample::new(
        (100.0, 100.0),
        Some(0.6),
        1_000_000,
        DeviceKind::Stylus,
        InputPhase::Down,
    );
    builder.process_sample(sample_down);

    let sample_up = InputSample::new(
        (100.5, 100.5),
        Some(0.6),
        2_000_000,
        DeviceKind::Stylus,
        InputPhase::Up,
    );
    builder.process_sample(sample_up);

    let stroke = builder.finish();
    assert!(
        stroke.is_dot,
        "Dovrebbe essere riconosciuto come punto isolato"
    );
    assert_eq!(stroke.points.len(), 1);
}

#[test]
fn test_stroke_short_line_with_fine_pen_is_not_dot() {
    // Regressione BUG-002: con penna Micro (0.3 pt) o Fine (1.0 pt), un tratto breve (1.5 pt)
    // non deve collassare in un punto isolato (is_dot = true), ma preservare traiettoria e Bézier.
    let micro_style = StrokeStyle {
        color: (0.1, 0.1, 0.1, 1.0),
        base_width: 0.3,
        min_width_factor: 0.4,
        max_width_factor: 1.8,
    };
    let mut builder = StrokeBuilder::new(10, micro_style, PipelineMode::CatmullRomSpline);

    builder.process_sample(InputSample::new(
        (100.0, 100.0),
        Some(0.5),
        1_000_000,
        DeviceKind::Stylus,
        InputPhase::Down,
    ));

    builder.process_sample(InputSample::new(
        (101.5, 100.0),
        Some(0.5),
        2_000_000,
        DeviceKind::Stylus,
        InputPhase::Move,
    ));

    builder.process_sample(InputSample::new(
        (101.5, 100.0),
        Some(0.5),
        3_000_000,
        DeviceKind::Stylus,
        InputPhase::Up,
    ));

    let stroke = builder.finish();
    assert!(
        !stroke.is_dot,
        "Un tratto di 1.5 pt con penna 0.3 pt deve essere un tratto, non un punto"
    );
    assert_eq!(stroke.points.len(), 2);
    assert_eq!(
        stroke.cached_bezier.len(),
        1,
        "Deve avere 1 segmento Bézier valido memorizzato in cache"
    );
}

#[test]
fn test_stroke_micro_tap_with_fine_pen_is_dot() {
    // Un vero tap sul posto con micro-jitter <= 0.15 pt deve rimanere classificato come dot
    let micro_style = StrokeStyle {
        color: (0.1, 0.1, 0.1, 1.0),
        base_width: 0.3,
        min_width_factor: 0.4,
        max_width_factor: 1.8,
    };
    let mut builder = StrokeBuilder::new(11, micro_style, PipelineMode::CatmullRomSpline);

    builder.process_sample(InputSample::new(
        (100.0, 100.0),
        Some(0.5),
        1_000_000,
        DeviceKind::Stylus,
        InputPhase::Down,
    ));

    builder.process_sample(InputSample::new(
        (100.1, 100.05),
        Some(0.5),
        2_000_000,
        DeviceKind::Stylus,
        InputPhase::Move,
    ));

    builder.process_sample(InputSample::new(
        (100.1, 100.05),
        Some(0.5),
        3_000_000,
        DeviceKind::Stylus,
        InputPhase::Up,
    ));

    let stroke = builder.finish();
    assert!(
        stroke.is_dot,
        "Un micro-tap di 0.11 pt deve essere classificato come dot"
    );
}

#[test]
fn test_dot_max_travel_scaling() {
    // Verifica clamping e proporzionalità
    assert!((dot_max_travel(0.25) - 0.20).abs() < 1e-6);
    assert!((dot_max_travel(0.3) - 0.20).abs() < 1e-6);
    assert!((dot_max_travel(1.0) - 0.60).abs() < 1e-6);
    assert!((dot_max_travel(2.0) - 1.20).abs() < 1e-6);
    assert!((dot_max_travel(2.8) - 1.68).abs() < 1e-6);
    assert!((dot_max_travel(4.0) - 1.80).abs() < 1e-6);
    assert!((dot_max_travel(14.0) - 1.80).abs() < 1e-6);
}

#[test]
fn test_stroke_duplicate_samples_dropped_unless_pressure_changes() {
    let style = StrokeStyle::default();
    let mut builder = StrokeBuilder::new(2, style, PipelineMode::Baseline);

    // Down
    builder.process_sample(InputSample::new(
        (50.0, 50.0),
        Some(0.5),
        100_000,
        DeviceKind::Stylus,
        InputPhase::Down,
    ));

    // Identico campione: posizione e pressione uguali -> scartato
    let pt1 = builder.process_sample(InputSample::new(
        (50.0, 50.0),
        Some(0.5),
        200_000,
        DeviceKind::Stylus,
        InputPhase::Move,
    ));
    assert!(pt1.is_none());

    // Stessa posizione ma pressione cambiata -> accettato
    let pt2 = builder.process_sample(InputSample::new(
        (50.0, 50.0),
        Some(0.8),
        300_000,
        DeviceKind::Stylus,
        InputPhase::Move,
    ));
    assert!(pt2.is_some());

    let (received, dropped) = builder.samples_stats();
    assert_eq!(received, 3);
    assert_eq!(dropped, 1);
}

#[test]
fn test_one_euro_filter_robustness() {
    let mut filter = OneEuroPointFilter::new(OneEuroConfig::default());

    // Campione iniziale
    let (x0, y0) = filter.filter(10.0, 20.0, 1_000_000_000);
    assert_eq!((x0, y0), (10.0, 20.0));

    // Timestamp con delta negativo o zero non deve andare in crash o generare NaN
    let (x1, y1) = filter.filter(11.0, 21.0, 1_000_000_000);
    assert!(x1.is_finite());
    assert!(y1.is_finite());

    // Salto rapido: verifica reattività
    let (x2, y2) = filter.filter(100.0, 200.0, 2_000_000_000);
    assert!(x2 > 10.0 && x2 <= 100.0);
    assert!(y2 > 20.0 && y2 <= 200.0);
}

#[test]
fn test_palm_rejection_state_machine() {
    let mut engine = PalmRejectionEngine::new(TouchMode::GesturesOnly);

    // Inizialmente Idle: tocco ammesso per gesti
    let touch_down = InputSample {
        position: (200.0, 200.0),
        pressure: None,
        tilt: None,
        timestamp_ns: 1_000_000,
        device_kind: DeviceKind::Touch,
        source_id: 10,
        phase: InputPhase::Down,
    };
    assert_eq!(
        engine.evaluate_sample(&touch_down),
        InputDisposition::AcceptGesture
    );

    // Penna tocca il vetro: stato PenDrawing
    let pen_down = InputSample::new(
        (50.0, 50.0),
        Some(0.7),
        2_000_000,
        DeviceKind::Stylus,
        InputPhase::Down,
    );
    assert_eq!(
        engine.evaluate_sample(&pen_down),
        InputDisposition::AcceptDraw
    );
    assert_eq!(engine.current_state(), PalmState::PenDrawing);

    // Mentre la penna è attiva, qualsiasi contatto touch viene soppresso
    let palm_down = InputSample {
        position: (300.0, 400.0),
        pressure: None,
        tilt: None,
        timestamp_ns: 3_000_000,
        device_kind: DeviceKind::Touch,
        source_id: 20,
        phase: InputPhase::Down,
    };
    assert_eq!(
        engine.evaluate_sample(&palm_down),
        InputDisposition::Suppress
    );

    // Penna rilasciata: passa a PenCooldown
    let pen_up = InputSample::new(
        (60.0, 60.0),
        Some(0.1),
        4_000_000,
        DeviceKind::Stylus,
        InputPhase::Up,
    );
    assert_eq!(
        engine.evaluate_sample(&pen_up),
        InputDisposition::AcceptDraw
    );
    assert_eq!(engine.current_state(), PalmState::PenCooldown);

    // Lo slot del palmo (source_id 20) continua a essere soppresso anche se la penna si è alzata
    let palm_move = InputSample {
        position: (305.0, 405.0),
        pressure: None,
        tilt: None,
        timestamp_ns: 5_000_000,
        device_kind: DeviceKind::Touch,
        source_id: 20,
        phase: InputPhase::Move,
    };
    assert_eq!(
        engine.evaluate_sample(&palm_move),
        InputDisposition::Suppress
    );

    // Modalità TouchMode::Off: sopprime qualsiasi tocco
    engine.set_touch_mode(TouchMode::Off);
    let touch_off_sample = InputSample {
        position: (10.0, 10.0),
        pressure: None,
        tilt: None,
        timestamp_ns: 10_000_000_000,
        device_kind: DeviceKind::Touch,
        source_id: 30,
        phase: InputPhase::Down,
    };
    assert_eq!(
        engine.evaluate_sample(&touch_off_sample),
        InputDisposition::Suppress
    );
}

#[test]
fn test_recorder_and_replay_determinism() {
    let mut session = RecordedSession::new("test_session");

    let style = StrokeStyle::default();
    session.record_sample(InputSample::new(
        (10.0, 10.0),
        Some(0.5),
        1_000_000,
        DeviceKind::Stylus,
        InputPhase::Down,
    ));
    session.record_sample(InputSample::new(
        (20.0, 20.0),
        Some(0.6),
        2_000_000,
        DeviceKind::Stylus,
        InputPhase::Move,
    ));
    session.record_sample(InputSample::new(
        (30.0, 30.0),
        Some(0.7),
        3_000_000,
        DeviceKind::Stylus,
        InputPhase::Up,
    ));

    // Serializzazione e deserializzazione JSON
    let json = session.to_json().expect("Serializzazione JSON fallita");
    let deserialized = RecordedSession::from_json(&json).expect("Deserializzazione JSON fallita");
    assert_eq!(deserialized.samples.len(), 3);

    // Esecuzione replay
    let strokes_base = session.replay(PipelineMode::Baseline, style.clone());
    let strokes_filtered = session.replay(PipelineMode::OneEuroFiltered, style);

    assert_eq!(strokes_base.len(), 1);
    assert_eq!(strokes_filtered.len(), 1);
    assert_eq!(strokes_base[0].points.len(), 2);
    assert_eq!(strokes_filtered[0].points.len(), 2);

    // Nella baseline, la posizione finale del punto 1 coincide esattamente con il campione
    assert_eq!(strokes_base[0].points[1].x, 20.0);
    assert_eq!(strokes_base[0].points[1].y, 20.0);
}

#[test]
fn test_one_euro_filter_high_frequency_and_direction_reversal() {
    let mut filter = OneEuroPointFilter::new(OneEuroConfig::default());

    // Simula digitizer ad alta frequenza (240 Hz = ~4.16 ms per campione)
    let dt_ns = 4_166_666;
    let mut t_ns = 1_000_000_000;

    // Tratto verso destra ad alta velocità: da x=0 a x=100
    for i in 0..10 {
        t_ns += dt_ns;
        let raw_x = i as f64 * 10.0;
        let (fx, fy) = filter.filter(raw_x, 50.0, t_ns);
        assert!(fx.is_finite());
        assert!(fy.is_finite());
    }

    // Inversione improvvisa verso sinistra a spigolo acuto (come nella lettera 'V')
    for i in 1..=10 {
        t_ns += dt_ns;
        let raw_x = 100.0 - (i as f64 * 10.0);
        let (fx, fy) = filter.filter(raw_x, 50.0, t_ns);
        assert!(fx.is_finite());
        assert!(fy.is_finite());
        // Non deve esserci overshoot oltre 105.0
        assert!(fx <= 105.0);
    }
}

#[test]
fn test_palm_raw_touch_capture_suppression() {
    let mut engine = PalmRejectionEngine::new(TouchMode::Off);

    // In TouchMode::Off qualsiasi tocco a livello Capture viene soppresso immediatamente
    assert!(engine.should_suppress_raw_touch(true, 100, 1_000_000));
    assert!(engine.should_suppress_raw_touch(false, 100, 2_000_000));
    assert_eq!(engine.suppressed_touch_events, 2);

    // In TouchMode::GesturesOnly con penna in prossimità
    engine.set_touch_mode(TouchMode::GesturesOnly);
    engine.on_pen_proximity(true, 3_000_000);
    assert_eq!(engine.current_state(), PalmState::PenProximity);

    // Palmo che tocca il vetro: bloccato al 100%
    assert!(engine.should_suppress_raw_touch(true, 200, 4_000_000));
    assert!(engine.should_suppress_raw_touch(false, 200, 5_000_000));

    // Rilascio slot touch
    engine.on_touch_release(200);
}

#[test]
fn test_mouse_strictly_suppressed_when_pen_active() {
    let mut engine = PalmRejectionEngine::new(TouchMode::Off);

    // Con penna in prossimità, il mouse non deve poter iniziare a disegnare
    engine.on_pen_proximity(true, 1_000_000);
    let mouse_sample = InputSample::new(
        (50.0, 50.0),
        None,
        2_000_000,
        DeviceKind::Mouse,
        InputPhase::Down,
    );
    assert_eq!(
        engine.evaluate_sample(&mouse_sample),
        InputDisposition::Suppress
    );

    // Con penna che scrive, mouse soppresso
    let pen_down = InputSample::new(
        (10.0, 10.0),
        Some(0.8),
        3_000_000,
        DeviceKind::Stylus,
        InputPhase::Down,
    );
    assert_eq!(
        engine.evaluate_sample(&pen_down),
        InputDisposition::AcceptDraw
    );
    assert_eq!(
        engine.evaluate_sample(&mouse_sample),
        InputDisposition::Suppress
    );

    // Con penna in cooldown, mouse ancora soppresso
    let pen_up = InputSample::new(
        (12.0, 12.0),
        Some(0.1),
        4_000_000,
        DeviceKind::Stylus,
        InputPhase::Up,
    );
    assert_eq!(
        engine.evaluate_sample(&pen_up),
        InputDisposition::AcceptDraw
    );
    assert_eq!(engine.current_state(), PalmState::PenCooldown);
    assert_eq!(
        engine.evaluate_sample(&mouse_sample),
        InputDisposition::Suppress
    );
}

#[test]
fn test_catmull_rom_spline_math_and_continuity() {
    // 0 o 1 punto non generano segmenti
    assert!(catmull_rom_to_bezier(&[]).is_empty());

    let pt0 = StrokePoint {
        x: 0.0,
        y: 0.0,
        pressure: 0.5,
        width: 2.0,
        timestamp_ns: 1,
    };
    assert!(catmull_rom_to_bezier(std::slice::from_ref(&pt0)).is_empty());

    // 2 punti generano 1 segmento retto con punti di controllo a 1/3 e 2/3
    let pt1 = StrokePoint {
        x: 30.0,
        y: 0.0,
        pressure: 0.6,
        width: 2.5,
        timestamp_ns: 2,
    };
    let two_pts = catmull_rom_to_bezier(&[pt0.clone(), pt1.clone()]);
    assert_eq!(two_pts.len(), 1);
    assert!((two_pts[0].cp1.0 - 10.0).abs() < 1e-4);
    assert!((two_pts[0].cp2.0 - 20.0).abs() < 1e-4);

    // 4 punti che formano una curva
    let pt2 = StrokePoint {
        x: 40.0,
        y: 20.0,
        pressure: 0.7,
        width: 3.0,
        timestamp_ns: 3,
    };
    let pt3 = StrokePoint {
        x: 30.0,
        y: 40.0,
        pressure: 0.8,
        width: 3.5,
        timestamp_ns: 4,
    };

    let segments = catmull_rom_to_bezier(&[pt0, pt1, pt2, pt3]);
    assert_eq!(segments.len(), 3);

    // C0 continuity: p1 del segmento i coincide con p0 del segmento i+1
    for i in 0..(segments.len() - 1) {
        let seg_curr = &segments[i];
        let seg_next = &segments[i + 1];
        assert!((seg_curr.p1.0 - seg_next.p0.0).abs() < 1e-5);
        assert!((seg_curr.p1.1 - seg_next.p0.1).abs() < 1e-5);
    }

    // C1 continuity: vettore tangente uscente seg[i] collineare al vettore entrante seg[i+1]
    for i in 0..(segments.len() - 1) {
        let incoming_tan = (
            segments[i].p1.0 - segments[i].cp2.0,
            segments[i].p1.1 - segments[i].cp2.1,
        );
        let outgoing_tan = (
            segments[i + 1].cp1.0 - segments[i + 1].p0.0,
            segments[i + 1].cp1.1 - segments[i + 1].p0.1,
        );

        assert!((incoming_tan.0 - outgoing_tan.0).abs() < 1e-5);
        assert!((incoming_tan.1 - outgoing_tan.1).abs() < 1e-5);
    }
}

#[test]
fn test_catmull_rom_overshoot_control() {
    // Sequenza con brusco salto per innescare potenziale overshoot
    let points = vec![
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

    let segments = catmull_rom_to_bezier(&points);
    assert_eq!(segments.len(), 3);

    // Controllo che i bracci tangenti non superino chord_len / 3.0
    for seg in &segments {
        let chord = ((seg.p1.0 - seg.p0.0).powi(2) + (seg.p1.1 - seg.p0.1).powi(2)).sqrt();
        let max_allowed = chord / 3.0 + 1e-6;

        let handle1 = ((seg.cp1.0 - seg.p0.0).powi(2) + (seg.cp1.1 - seg.p0.1).powi(2)).sqrt();
        let handle2 = ((seg.p1.0 - seg.cp2.0).powi(2) + (seg.p1.1 - seg.cp2.1).powi(2)).sqrt();

        assert!(handle1 <= max_allowed, "Handle 1 {handle1} > {max_allowed}");
        assert!(handle2 <= max_allowed, "Handle 2 {handle2} > {max_allowed}");
    }
}

#[test]
fn test_sample_catmull_rom_spline_density_and_width() {
    let points = vec![
        StrokePoint {
            x: 0.0,
            y: 0.0,
            pressure: 0.2,
            width: 1.0,
            timestamp_ns: 1,
        },
        StrokePoint {
            x: 10.0,
            y: 10.0,
            pressure: 0.5,
            width: 2.0,
            timestamp_ns: 2,
        },
        StrokePoint {
            x: 30.0,
            y: 15.0,
            pressure: 0.8,
            width: 4.0,
            timestamp_ns: 3,
        },
    ];

    let sampled = sample_catmull_rom_spline(&points, 2.0);
    assert!(!sampled.is_empty());

    // Coordinate e larghezze finite
    for (x, y, w) in &sampled {
        assert!(x.is_finite());
        assert!(y.is_finite());
        assert!(*w >= 0.99 && *w <= 4.01);
    }

    // Distanza massima tra punti consecutivi campionati non deve superare significativamente max_step_px
    for w in sampled.windows(2) {
        let d = ((w[1].0 - w[0].0).powi(2) + (w[1].1 - w[0].1).powi(2)).sqrt();
        assert!(d <= 3.5, "Distanza campionata troppo ampia: {d}");
    }
}

#[test]
fn test_tail_trimming_on_stroke_finish() {
    let style = StrokeStyle::default();
    let mut builder = StrokeBuilder::new(10, style, PipelineMode::CatmullRomSpline);

    // Down con pressione valida
    builder.process_sample(InputSample::new(
        (10.0, 10.0),
        Some(0.5),
        1_000_000,
        DeviceKind::Stylus,
        InputPhase::Down,
    ));

    // Move con pressione valida
    builder.process_sample(InputSample::new(
        (20.0, 10.0),
        Some(0.4),
        2_000_000,
        DeviceKind::Stylus,
        InputPhase::Move,
    ));

    // Move finale a pressione grezza esattamente alla soglia (0.065): accettato dalla pipeline,
    // ma il filtro One Euro ha ancora pressione filtrata alta (lag). Il tail trimming deve
    // usare la pressione grezza e rifilare il punto in finish (SC-08/SC-21).
    let last_pt = builder.process_sample(InputSample::new(
        (40.0, 10.0),
        Some(0.065),
        3_000_000,
        DeviceKind::Stylus,
        InputPhase::Move,
    ));
    assert!(last_pt.is_some(), "Move a p=0.065 deve essere accettato");
    assert!(
        last_pt.unwrap().pressure > 0.1,
        "La pressione filtrata deve mostrare lag rispetto alla pressione grezza"
    );

    // Finish deve rifilare via il punto finale usando la pressione grezza (SC-08).
    let stroke = builder.finish();
    assert_eq!(
        stroke.points.len(),
        2,
        "Il punto finale a pressione grezza <= soglia deve essere rifilato"
    );
    assert_eq!(stroke.points.last().unwrap().x, 20.0);
    assert_eq!(stroke.raw_samples.len(), 2);
    assert_eq!(stroke.raw_samples.last().unwrap().position.0, 20.0);
}

#[test]
fn test_stylus_hover_none_pressure_dropped() {
    let style = StrokeStyle::default();
    let mut builder = StrokeBuilder::new(11, style, PipelineMode::CatmullRomSpline);

    builder.process_sample(InputSample::new(
        (10.0, 10.0),
        Some(0.4),
        1_000_000,
        DeviceKind::Stylus,
        InputPhase::Down,
    ));

    // Campione Move con pressure: None (hover / transizione del digitizer in volo)
    let dropped_pt = builder.process_sample(InputSample::new(
        (30.0, 15.0),
        None,
        2_000_000,
        DeviceKind::Stylus,
        InputPhase::Move,
    ));
    assert!(
        dropped_pt.is_none(),
        "Un punto di stylus Move con pressure None deve essere scartato"
    );

    let (rec, drop) = builder.samples_stats();
    assert_eq!(rec, 2);
    assert_eq!(drop, 1);
    let stroke = builder.finish();
    assert_eq!(stroke.points.len(), 1);
}

#[test]
fn test_stroke_intersects_point_for_eraser() {
    let mut stroke = Stroke::new(1, StrokeStyle::default(), PipelineMode::CatmullRomSpline);
    stroke.points.push(uninote_stroke::StrokePoint {
        x: 100.0,
        y: 100.0,
        pressure: 0.5,
        timestamp_ns: 0,
        width: 3.0,
    });
    stroke.points.push(uninote_stroke::StrokePoint {
        x: 200.0,
        y: 100.0,
        pressure: 0.5,
        timestamp_ns: 10,
        width: 3.0,
    });

    // Punto vicino al segmento orizzontale (150, 102) con raggio 4 -> interseca
    assert!(stroke.intersects_point((150.0, 102.0), 4.0));

    // Punto distante (150, 150) -> non interseca
    assert!(!stroke.intersects_point((150.0, 150.0), 4.0));

    // Punto vicino agli estremi (98, 100) -> interseca
    assert!(stroke.intersects_point((98.0, 100.0), 4.0));
}

#[test]
fn test_palm_proximity_timeout_auto_expiry() {
    let mut engine = PalmRejectionEngine::new(TouchMode::GesturesOnly);

    // Penna entra in prossimità al tempo t = 1.000.000.000 ns
    let t0 = 1_000_000_000;
    engine.on_pen_proximity(true, t0);
    assert_eq!(engine.current_state(), PalmState::PenProximity);

    // Dopo 100ms (t = 1.100.000.000), il tocco deve essere soppresso perché siamo entro i 300ms
    let t_100ms = t0 + 100_000_000;
    assert!(
        engine.should_suppress_raw_touch(true, 10, t_100ms),
        "Tocco entro 100ms da prossimità deve essere soppresso"
    );
    assert_eq!(engine.current_state(), PalmState::PenProximity);

    // Rilascia lo slot 10
    engine.on_touch_release(10);

    // Dopo 300ms esatti o oltre (t = 1.300.000.001 ns), la prossimità deve scadere automaticamente a Idle
    let t_300ms_plus = t0 + uninote_stroke::PROXIMITY_TIMEOUT_NS + 1;
    let suppressed = engine.should_suppress_raw_touch(true, 20, t_300ms_plus);
    assert!(
        !suppressed,
        "Tocco dopo timeout di 300ms deve essere consentito"
    );
    assert_eq!(engine.current_state(), PalmState::Idle);

    // Verifica auto-expiry anche attraverso evaluate_sample con InputSample
    engine.on_pen_proximity(true, 2_000_000_000);
    assert_eq!(engine.current_state(), PalmState::PenProximity);

    let sample_after_expiry = InputSample {
        position: (250.0, 250.0),
        pressure: None,
        tilt: None,
        timestamp_ns: 2_000_000_000 + uninote_stroke::PROXIMITY_TIMEOUT_NS + 1_000,
        device_kind: DeviceKind::Touch,
        source_id: 30,
        phase: InputPhase::Down,
    };
    assert_eq!(
        engine.evaluate_sample(&sample_after_expiry),
        InputDisposition::AcceptGesture
    );
    assert_eq!(engine.current_state(), PalmState::Idle);
}

#[test]
fn test_palm_touch_slot_tracking_and_full_release_clear() {
    let mut engine = PalmRejectionEngine::new(TouchMode::GesturesOnly);

    // Inizialmente 0 slot attivi e 0 soppressi
    assert_eq!(engine.active_touch_slots_count(), 0);
    assert_eq!(engine.suppressed_touch_slots_count(), 0);

    // Due dita a contatto fisico: slot 1 e slot 2
    assert!(!engine.should_suppress_raw_touch(true, 1, 1_000_000));
    assert!(!engine.should_suppress_raw_touch(true, 2, 2_000_000));
    assert_eq!(engine.active_touch_slots_count(), 2);
    assert_eq!(engine.suppressed_touch_slots_count(), 0);

    // Penna tocca il vetro: lo stato passa a PenDrawing
    let pen_sample = InputSample::new(
        (100.0, 100.0),
        Some(0.8),
        3_000_000,
        DeviceKind::Stylus,
        InputPhase::Down,
    );
    assert_eq!(
        engine.evaluate_sample(&pen_sample),
        InputDisposition::AcceptDraw
    );

    // Appoggio del palmo (slot 3) mentre la penna è attiva: viene soppresso e inserito negli slot soppressi.
    // Anche i due tocchi preesistenti (slot 1 e 2) sono ora soppressi fino al rilascio fisico.
    assert!(engine.should_suppress_raw_touch(true, 3, 4_000_000));
    assert_eq!(engine.active_touch_slots_count(), 3);
    assert_eq!(engine.suppressed_touch_slots_count(), 3);

    // Penna si solleva (cooldown 200ms)
    let pen_up = InputSample::new(
        (100.0, 100.0),
        Some(0.0),
        5_000_000,
        DeviceKind::Stylus,
        InputPhase::Up,
    );
    engine.evaluate_sample(&pen_up);

    // Tempo avanza di 250ms (cooldown scaduto)
    let now = 5_000_000 + 250_000_000;

    // Slot 3 è ancora a contatto ed era iniziato durante la penna: deve rimanere soppresso
    assert!(engine.should_suppress_raw_touch(false, 3, now));

    // Si sollevano le dita: rilascio slot 1
    engine.on_touch_release(1);
    assert_eq!(engine.active_touch_slots_count(), 2);
    assert_eq!(engine.suppressed_touch_slots_count(), 2);

    // Rilascio slot 2
    engine.on_touch_release(2);
    assert_eq!(engine.active_touch_slots_count(), 1);
    assert_eq!(engine.suppressed_touch_slots_count(), 1);

    // Rilascio ultimo tocco (slot 3): lo schermo è completamente libero
    engine.on_touch_release(3);
    assert_eq!(engine.active_touch_slots_count(), 0);
    // TUTTI gli slot soppressi devono essere stati resettati
    assert_eq!(engine.suppressed_touch_slots_count(), 0);

    // Se ora lo slot 3 torna a toccare lo schermo, NON deve rimanere bloccato
    let new_touch = engine.should_suppress_raw_touch(true, 3, now + 10_000_000);
    assert!(
        !new_touch,
        "Lo slot 3 deve essere riammesso una volta che tutti i contatti sono stati rilasciati"
    );
    assert_eq!(engine.active_touch_slots_count(), 1);
}

#[test]
fn test_touch_active_before_pen_stays_suppressed_after_cooldown_evaluate_sample() {
    let mut engine = PalmRejectionEngine::new(TouchMode::GesturesOnly);
    let t0 = 1_000_000;

    // Dito già a contatto in Idle.
    let touch_down = InputSample {
        position: (200.0, 200.0),
        pressure: None,
        tilt: None,
        timestamp_ns: t0,
        device_kind: DeviceKind::Touch,
        source_id: 7,
        phase: InputPhase::Down,
    };
    assert_eq!(
        engine.evaluate_sample(&touch_down),
        InputDisposition::AcceptGesture
    );
    assert_eq!(engine.active_touch_slots_count(), 1);
    assert_eq!(engine.suppressed_touch_slots_count(), 0);

    // La penna inizia e termina il contatto.
    let pen_down = InputSample::new(
        (50.0, 50.0),
        Some(0.8),
        t0 + 1_000_000,
        DeviceKind::Stylus,
        InputPhase::Down,
    );
    assert_eq!(
        engine.evaluate_sample(&pen_down),
        InputDisposition::AcceptDraw
    );
    assert_eq!(engine.suppressed_touch_slots_count(), 1);

    let pen_up = InputSample::new(
        (60.0, 60.0),
        Some(0.0),
        t0 + 2_000_000,
        DeviceKind::Stylus,
        InputPhase::Up,
    );
    engine.evaluate_sample(&pen_up);

    // Cooldown scaduto: il dito ancora a contatto non deve riemergere.
    let after_cooldown = t0 + 2_000_000 + 250_000_000;
    let touch_move = InputSample {
        position: (205.0, 205.0),
        pressure: None,
        tilt: None,
        timestamp_ns: after_cooldown,
        device_kind: DeviceKind::Touch,
        source_id: 7,
        phase: InputPhase::Move,
    };
    assert_eq!(
        engine.evaluate_sample(&touch_move),
        InputDisposition::Suppress,
        "Un Move dello slot preesistente deve restare soppresso dopo il cooldown"
    );

    let touch_up = InputSample {
        position: (205.0, 205.0),
        pressure: None,
        tilt: None,
        timestamp_ns: after_cooldown + 1_000_000,
        device_kind: DeviceKind::Touch,
        source_id: 7,
        phase: InputPhase::Up,
    };
    assert_eq!(
        engine.evaluate_sample(&touch_up),
        InputDisposition::Suppress,
        "Anche l'Up dello slot soppresso deve restare soppresso"
    );
    assert_eq!(engine.active_touch_slots_count(), 0);
    assert_eq!(engine.suppressed_touch_slots_count(), 0);

    // Dopo il rilascio fisico completo il nuovo contatto è riammesso.
    let new_down = InputSample {
        position: (210.0, 210.0),
        pressure: None,
        tilt: None,
        timestamp_ns: after_cooldown + 2_000_000,
        device_kind: DeviceKind::Touch,
        source_id: 7,
        phase: InputPhase::Down,
    };
    assert_eq!(
        engine.evaluate_sample(&new_down),
        InputDisposition::AcceptGesture
    );
}

#[test]
fn test_stylus_down_below_threshold_creates_no_stroke() {
    for pressure in [None, Some(0.0), Some(0.04)] {
        let mut builder =
            StrokeBuilder::new(20, StrokeStyle::default(), PipelineMode::CatmullRomSpline);

        let pt = builder.process_sample(InputSample::new(
            (10.0, 10.0),
            pressure,
            1_000_000,
            DeviceKind::Stylus,
            InputPhase::Down,
        ));
        assert!(
            pt.is_none(),
            "Down con pressione {pressure:?} non deve creare un punto"
        );
        assert!(builder.has_pending_down());

        builder.process_sample(InputSample::new(
            (10.0, 10.0),
            pressure,
            2_000_000,
            DeviceKind::Stylus,
            InputPhase::Up,
        ));
        let stroke = builder.finish();
        assert!(
            stroke.points.is_empty(),
            "Down con pressione {pressure:?} e Up non deve produrre un tratto"
        );
        assert!(!stroke.is_dot);
        assert_eq!(stroke.cached_bbox, None);
        assert!(stroke.cached_bezier.is_empty());
    }

    // Contatto reale: il Down con pressione sufficiente crea il punto.
    let mut builder = StrokeBuilder::new(21, StrokeStyle::default(), PipelineMode::Baseline);
    let pt = builder.process_sample(InputSample::new(
        (10.0, 10.0),
        Some(0.5),
        1_000_000,
        DeviceKind::Stylus,
        InputPhase::Down,
    ));
    assert!(
        pt.is_some(),
        "Down con pressione reale deve creare un punto"
    );
    builder.process_sample(InputSample::new(
        (10.0, 10.0),
        Some(0.5),
        2_000_000,
        DeviceKind::Stylus,
        InputPhase::Up,
    ));
    let stroke = builder.finish();
    assert_eq!(stroke.points.len(), 1);
    assert!(stroke.is_dot);
    assert!(stroke.points[0].width > 0.0);
}

#[test]
fn test_replay_stylus_down_below_threshold_creates_no_points() {
    for pressure in [None, Some(0.0), Some(0.04)] {
        let mut session = RecordedSession::new("down_sotto_soglia");
        session.record_sample(InputSample::new(
            (10.0, 10.0),
            pressure,
            1_000_000,
            DeviceKind::Stylus,
            InputPhase::Down,
        ));
        session.record_sample(InputSample::new(
            (10.0, 10.0),
            pressure,
            2_000_000,
            DeviceKind::Stylus,
            InputPhase::Up,
        ));
        let strokes = session.replay(PipelineMode::Baseline, StrokeStyle::default());
        assert!(
            strokes.iter().all(|s| s.points.is_empty() && !s.is_dot),
            "Replay di Down {pressure:?} sotto soglia non deve produrre punti"
        );
    }
}

#[test]
fn test_anti_blip_default_threshold_matches_rules() {
    // Soglia di default RULES §2.2: p = 0.060 scartato, p = 0.066 accettato.
    let mut builder = StrokeBuilder::new(30, StrokeStyle::default(), PipelineMode::Baseline);
    assert_eq!(
        builder.config().anti_hover_blip_threshold,
        uninote_stroke::DEFAULT_ANTI_HOVER_BLIP_THRESHOLD
    );
    assert!((builder.config().anti_hover_blip_threshold - 0.065).abs() < 1e-12);
    builder.process_sample(InputSample::new(
        (10.0, 10.0),
        Some(0.5),
        1_000_000,
        DeviceKind::Stylus,
        InputPhase::Down,
    ));
    assert!(builder
        .process_sample(InputSample::new(
            (20.0, 10.0),
            Some(0.060),
            2_000_000,
            DeviceKind::Stylus,
            InputPhase::Move,
        ))
        .is_none());
    assert!(builder
        .process_sample(InputSample::new(
            (21.0, 10.0),
            Some(0.066),
            3_000_000,
            DeviceKind::Stylus,
            InputPhase::Move,
        ))
        .is_some());
}

#[test]
fn test_stroke_config_custom_threshold_and_anti_hover_flag() {
    // Soglia personalizzata più alta: 0.075 scartato, 0.085 accettato.
    let config_high = StrokeConfig {
        anti_hover_enabled: true,
        anti_hover_blip_threshold: 0.08,
    };
    let mut builder = StrokeBuilder::with_config(
        40,
        StrokeStyle::default(),
        PipelineMode::Baseline,
        config_high,
    );
    builder.process_sample(InputSample::new(
        (10.0, 10.0),
        Some(0.5),
        1_000_000,
        DeviceKind::Stylus,
        InputPhase::Down,
    ));
    assert!(builder
        .process_sample(InputSample::new(
            (20.0, 10.0),
            Some(0.075),
            2_000_000,
            DeviceKind::Stylus,
            InputPhase::Move,
        ))
        .is_none());
    assert!(builder
        .process_sample(InputSample::new(
            (21.0, 10.0),
            Some(0.085),
            3_000_000,
            DeviceKind::Stylus,
            InputPhase::Move,
        ))
        .is_some());

    // Soglia personalizzata più bassa: 0.04 accettato.
    let config_low = StrokeConfig {
        anti_hover_enabled: true,
        anti_hover_blip_threshold: 0.03,
    };
    let mut builder = StrokeBuilder::with_config(
        41,
        StrokeStyle::default(),
        PipelineMode::Baseline,
        config_low,
    );
    builder.process_sample(InputSample::new(
        (10.0, 10.0),
        Some(0.5),
        1_000_000,
        DeviceKind::Stylus,
        InputPhase::Down,
    ));
    assert!(builder
        .process_sample(InputSample::new(
            (20.0, 10.0),
            Some(0.04),
            2_000_000,
            DeviceKind::Stylus,
            InputPhase::Move,
        ))
        .is_some());

    // Flag anti_hover disattivato: pressioni basse accettate anche in Down/Move.
    let config_off = StrokeConfig {
        anti_hover_enabled: false,
        anti_hover_blip_threshold: 0.065,
    };
    let mut builder = StrokeBuilder::with_config(
        42,
        StrokeStyle::default(),
        PipelineMode::Baseline,
        config_off,
    );
    assert!(builder
        .process_sample(InputSample::new(
            (10.0, 10.0),
            Some(0.04),
            1_000_000,
            DeviceKind::Stylus,
            InputPhase::Down,
        ))
        .is_some());
    assert!(builder
        .process_sample(InputSample::new(
            (20.0, 10.0),
            Some(0.02),
            2_000_000,
            DeviceKind::Stylus,
            InputPhase::Move,
        ))
        .is_some());
}
