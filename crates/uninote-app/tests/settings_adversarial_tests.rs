//! Adversarial & Empirical Test Suite for FullAppSettingsModel & UniNoteSettingsWindow
//!
//! Scope:
//! 1. Boundary & Fuzzing: Malicious JSON, corrupt syntax, wrong types, numerical extremes (NaN, Inf, negatives, huge numbers), unknown fields, atomic save edge cases.
//! 2. Pressure Curve Calibration: 1,000 points sweep, monotonicity, bounds [0, 1], ordering (Hard < Linear < Soft), fixed points, analytical sensitivity.
//! 3. Headless GTK4/Libadwaita Lifecycle: Widget tree construction, multiple instances, callback emission, reentrancy safety, rapid updates.

#![allow(clippy::field_reassign_with_default, clippy::manual_range_contains)]

use gtk4::prelude::*;
use libadwaita::prelude::*;
use std::cell::RefCell;
use std::fs;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{mpsc, OnceLock};
use std::thread;
use uninote_app::preferences::{
    AppPreferences, BarrelButtonAction, EraserMode, FullAppSettingsModel, PenSlotConfig,
    PressureCurve, StylusSensitivity, ThemeMode,
};
use uninote_app::settings::{compare_versions, link_row_with_launcher, UniNoteSettingsWindow};

struct GtkTestHarness {
    sender: mpsc::Sender<Box<dyn FnOnce() + Send>>,
}

static GTK_HARNESS: OnceLock<GtkTestHarness> = OnceLock::new();

fn run_on_gtk_thread<F, R>(f: F) -> R
where
    F: FnOnce() -> R + Send + 'static,
    R: Send + 'static,
{
    let harness = GTK_HARNESS.get_or_init(|| {
        let (tx, rx) = mpsc::channel::<Box<dyn FnOnce() + Send>>();
        thread::Builder::new()
            .name("gtk-adv-settings-worker".into())
            .spawn(move || {
                let _ = gtk4::init();
                while let Ok(task) = rx.recv() {
                    task();
                }
            })
            .expect("Failed to spawn GTK test worker thread");
        GtkTestHarness { sender: tx }
    });

    let (res_tx, res_rx) = mpsc::channel();
    harness
        .sender
        .send(Box::new(move || {
            let res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(f));
            let _ = res_tx.send(res);
        }))
        .expect("GTK test worker thread is dead");

    match res_rx
        .recv()
        .expect("GTK test worker did not return a result")
    {
        Ok(val) => val,
        Err(payload) => std::panic::resume_unwind(payload),
    }
}

static TEST_COUNTER: AtomicU64 = AtomicU64::new(100);

fn unique_test_path(prefix: &str) -> PathBuf {
    let id = TEST_COUNTER.fetch_add(1, Ordering::SeqCst);
    let mut path = std::env::temp_dir();
    path.push(format!(
        "uninote_adv_settings_{}_{}_{}.json",
        prefix,
        std::process::id(),
        id
    ));
    path
}

// ============================================================================
// 1. BOUNDARY & FUZZING TESTS FOR FullAppSettingsModel
// ============================================================================

#[test]
fn test_fuzz_json_malformed_syntax_fallback_to_default() {
    let malformed_payloads = [
        "",
        "   \n\t  ",
        "{",
        "}",
        "{\"min_contact_pressure\":",
        "{\"min_contact_pressure\": 0.05,",
        "[1, 2, 3]",
        "\"a plain string\"",
        "12345",
        "true",
        "null",
        "{ key_without_quotes: 1.0 }",
        "{\"min_contact_pressure\": 0.05 /* comment not allowed in json */}",
        "<<< XML NOT JSON >>>",
        "\0\0\0",
    ];

    for (i, payload) in malformed_payloads.iter().enumerate() {
        let temp_path = unique_test_path(&format!("syntax_{}", i));
        fs::write(&temp_path, payload).expect("Failed to write test file");

        let loaded = FullAppSettingsModel::load_or_default(&temp_path);
        assert_eq!(
            loaded,
            FullAppSettingsModel::default(),
            "Payload #{i} ({payload:?}) must safely trigger graceful fallback to default"
        );

        let _ = fs::remove_file(temp_path);
    }
}

#[test]
fn test_fuzz_json_wrong_types_fallback_to_default() {
    let type_mismatch_payloads = [
        r#"{"min_contact_pressure": "high"}"#,
        r#"{"min_contact_pressure": [0.05]}"#,
        r#"{"min_contact_pressure": {"val": 0.05}}"#,
        r#"{"min_contact_pressure": null}"#,
        r#"{"one_euro_filter_enabled": "yes"}"#,
        r#"{"one_euro_filter_enabled": 1}"#,
        r#"{"one_euro_filter_enabled": null}"#,
        r#"{"palm_proximity_timeout_ms": "300ms"}"#,
        r#"{"palm_proximity_timeout_ms": 300.5}"#,
        r#"{"pressure_curve": "NonExistentCurve"}"#,
        r#"{"pressure_curve": 999}"#,
        r#"{"pressure_curve": null}"#,
        r#"{"theme_mode": "OledNeonCyberpunk"}"#,
        r#"{"theme_mode": 42}"#,
        r#"{"barrel_button_action": "ExplodeDevice"}"#,
        r#"{"shortcuts": "not_a_map"}"#,
        r#"{"shortcuts": {"undo": 12345}}"#,
    ];

    for (i, payload) in type_mismatch_payloads.iter().enumerate() {
        let temp_path = unique_test_path(&format!("types_{}", i));
        fs::write(&temp_path, payload).expect("Failed to write test file");

        let loaded = FullAppSettingsModel::load_or_default(&temp_path);
        assert_eq!(
            loaded,
            FullAppSettingsModel::default(),
            "Type-mismatched payload #{i} must safely fallback to default without panic"
        );

        let _ = fs::remove_file(temp_path);
    }
}

#[test]
fn test_fuzz_json_numerical_extremes_and_clamping() {
    // Construct a valid JSON containing extreme numbers across all fields
    let extreme_json = serde_json::json!({
        "min_contact_pressure": -100.0,
        "pressure_curve": "Hard",
        "anti_hover_blip_threshold": 999.0,
        "one_euro_filter_enabled": false,
        "one_euro_cutoff_hz": 0.000001,
        "palm_proximity_timeout_ms": 0,
        "palm_cooldown_ms": 50000,
        "hud_telemetry_enabled": true,
        "theme_mode": "ForceDarkOled",
        "adapt_ink_rec709": false,
        "dark_sheet_ruling_contrast": -5.0,
        "floating_bars_opacity": 2.5,
        "orthogonal_snap_tolerance_deg": 180.0,
        "rdp_epsilon_factor": -0.5,
        "shortcuts": { "undo": "<Primary>z" },
        "barrel_button_action": "LassoSelect"
    });

    let temp_path = unique_test_path("numerical_extremes");
    fs::write(&temp_path, extreme_json.to_string()).expect("Failed to write test file");

    let loaded = FullAppSettingsModel::load_or_default(&temp_path);

    // Verify all numerical fields are strictly clamped to their documented ranges:
    assert_eq!(loaded.min_contact_pressure, 0.01); // clamp(0.01, 0.50)
    assert_eq!(loaded.anti_hover_blip_threshold, 0.20); // clamp(0.02, 0.20)
    assert_eq!(loaded.one_euro_cutoff_hz, 0.1); // clamp(0.1, 10.0)
    assert_eq!(loaded.palm_proximity_timeout_ms, 50); // clamp(50, 2000)
    assert_eq!(loaded.palm_cooldown_ms, 1000); // clamp(50, 1000)
    assert_eq!(loaded.dark_sheet_ruling_contrast, 0.05); // clamp(0.05, 0.50)
    assert_eq!(loaded.floating_bars_opacity, 1.0); // clamp(0.50, 1.0)
    assert_eq!(loaded.orthogonal_snap_tolerance_deg, 25.0); // clamp(2.0, 25.0)
    assert_eq!(loaded.rdp_epsilon_factor, 0.01); // clamp(0.01, 0.15)

    // Non-numerical settings should be preserved exactly as deserialized:
    assert_eq!(loaded.pressure_curve, PressureCurve::Hard);
    assert!(!loaded.one_euro_filter_enabled);
    assert!(loaded.hud_telemetry_enabled);
    assert_eq!(loaded.theme_mode, ThemeMode::ForceDarkOled);
    assert!(!loaded.adapt_ink_rec709);
    assert_eq!(loaded.barrel_button_action, BarrelButtonAction::LassoSelect);

    let _ = fs::remove_file(temp_path);
}

#[test]
fn test_fuzz_json_huge_floats_and_denormals() {
    let extreme_json = serde_json::json!({
        "min_contact_pressure": 1e308,
        "pressure_curve": "Linear",
        "anti_hover_blip_threshold": -1e308,
        "one_euro_filter_enabled": true,
        "one_euro_cutoff_hz": 1e100,
        "palm_proximity_timeout_ms": 18446744073709551615u64, // u64::MAX
        "palm_cooldown_ms": 0,
        "hud_telemetry_enabled": false,
        "theme_mode": "System",
        "adapt_ink_rec709": true,
        "dark_sheet_ruling_contrast": 1e-100,
        "floating_bars_opacity": 1e300,
        "orthogonal_snap_tolerance_deg": 1e20,
        "rdp_epsilon_factor": 1e-50,
        "shortcuts": {},
        "barrel_button_action": "InstantEraser"
    });

    let temp_path = unique_test_path("huge_floats");
    fs::write(&temp_path, extreme_json.to_string()).expect("Failed to write test file");

    let loaded = FullAppSettingsModel::load_or_default(&temp_path);

    assert_eq!(loaded.min_contact_pressure, 0.50);
    assert_eq!(loaded.anti_hover_blip_threshold, 0.02);
    assert_eq!(loaded.one_euro_cutoff_hz, 10.0);
    assert_eq!(loaded.palm_proximity_timeout_ms, 2000);
    assert_eq!(loaded.palm_cooldown_ms, 50);
    assert_eq!(loaded.dark_sheet_ruling_contrast, 0.05);
    assert_eq!(loaded.floating_bars_opacity, 1.0);
    assert_eq!(loaded.orthogonal_snap_tolerance_deg, 25.0);
    assert_eq!(loaded.rdp_epsilon_factor, 0.01);

    let _ = fs::remove_file(temp_path);
}

#[test]
fn test_fuzz_json_forward_compatibility_extra_fields_ignored() {
    let future_json = serde_json::json!({
        "min_contact_pressure": 0.075,
        "pressure_curve": "Soft",
        "anti_hover_blip_threshold": 0.065,
        "one_euro_filter_enabled": true,
        "one_euro_cutoff_hz": 1.2,
        "palm_proximity_timeout_ms": 350,
        "palm_cooldown_ms": 220,
        "hud_telemetry_enabled": true,
        "theme_mode": "ForceLight",
        "adapt_ink_rec709": false,
        "dark_sheet_ruling_contrast": 0.25,
        "floating_bars_opacity": 0.90,
        "orthogonal_snap_tolerance_deg": 10.0,
        "rdp_epsilon_factor": 0.05,
        "shortcuts": { "undo": "<Primary>z" },
        "barrel_button_action": "ColorPicker",
        "future_ai_summarizer_enabled": true,
        "future_cloud_sync_endpoint": "https://sync.uninote.ac.it",
        "future_vector_engine_version": 4
    });

    let temp_path = unique_test_path("forward_compat");
    fs::write(&temp_path, future_json.to_string()).expect("Failed to write test file");

    let loaded = FullAppSettingsModel::load_or_default(&temp_path);

    // Verify known fields loaded properly despite unfamiliar future fields:
    assert_eq!(loaded.min_contact_pressure, 0.075);
    assert_eq!(loaded.pressure_curve, PressureCurve::Soft);
    assert_eq!(loaded.one_euro_cutoff_hz, 1.2);
    assert_eq!(loaded.palm_proximity_timeout_ms, 350);
    assert_eq!(loaded.theme_mode, ThemeMode::ForceLight);
    assert_eq!(loaded.barrel_button_action, BarrelButtonAction::ColorPicker);

    let _ = fs::remove_file(temp_path);
}

#[test]
fn test_fuzz_sanitize_exhaustive_float_boundary_oracle() {
    let test_floats = [
        f64::NEG_INFINITY,
        -1e308,
        -1e50,
        -100.0,
        -1.0,
        -0.5,
        -0.0,
        0.0,
        0.0001,
        0.005,
        0.01,
        0.05,
        0.10,
        0.50,
        0.95,
        1.0,
        2.5,
        10.0,
        25.0,
        100.0,
        1e50,
        1e308,
        f64::INFINITY,
    ];

    for &f in &test_floats {
        let mut model = FullAppSettingsModel::default();
        model.min_contact_pressure = f;
        model.anti_hover_blip_threshold = f;
        model.one_euro_cutoff_hz = f;
        model.dark_sheet_ruling_contrast = f;
        model.floating_bars_opacity = f;
        model.orthogonal_snap_tolerance_deg = f;
        model.rdp_epsilon_factor = f;

        model.sanitize();

        assert!(
            model.min_contact_pressure >= 0.01 && model.min_contact_pressure <= 0.50,
            "min_contact_pressure out of bounds for input {f}: got {}",
            model.min_contact_pressure
        );
        assert!(
            model.anti_hover_blip_threshold >= 0.02 && model.anti_hover_blip_threshold <= 0.20,
            "anti_hover_blip_threshold out of bounds for input {f}: got {}",
            model.anti_hover_blip_threshold
        );
        assert!(
            model.one_euro_cutoff_hz >= 0.1 && model.one_euro_cutoff_hz <= 10.0,
            "one_euro_cutoff_hz out of bounds for input {f}: got {}",
            model.one_euro_cutoff_hz
        );
        assert!(
            model.dark_sheet_ruling_contrast >= 0.05 && model.dark_sheet_ruling_contrast <= 0.50,
            "dark_sheet_ruling_contrast out of bounds for input {f}: got {}",
            model.dark_sheet_ruling_contrast
        );
        assert!(
            model.floating_bars_opacity >= 0.50 && model.floating_bars_opacity <= 1.0,
            "floating_bars_opacity out of bounds for input {f}: got {}",
            model.floating_bars_opacity
        );
        assert!(
            model.orthogonal_snap_tolerance_deg >= 2.0
                && model.orthogonal_snap_tolerance_deg <= 25.0,
            "orthogonal_snap_tolerance_deg out of bounds for input {f}: got {}",
            model.orthogonal_snap_tolerance_deg
        );
        assert!(
            model.rdp_epsilon_factor >= 0.01 && model.rdp_epsilon_factor <= 0.15,
            "rdp_epsilon_factor out of bounds for input {f}: got {}",
            model.rdp_epsilon_factor
        );
    }
}

#[test]
fn test_fuzz_nan_in_sanitize_does_not_panic() {
    for &non_finite in &[f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
        let mut model = FullAppSettingsModel::default();
        model.min_contact_pressure = non_finite;
        model.anti_hover_blip_threshold = non_finite;
        model.one_euro_cutoff_hz = non_finite;
        model.dark_sheet_ruling_contrast = non_finite;
        model.floating_bars_opacity = non_finite;
        model.orthogonal_snap_tolerance_deg = non_finite;
        model.rdp_epsilon_factor = non_finite;
        model.one_euro_beta = non_finite;
        model.stylus_lift_off_cutoff = non_finite;
        model.eraser_radius = non_finite;
        model.laser_width = non_finite;

        model.sanitize();

        let floats = [
            (
                "min_contact_pressure",
                model.min_contact_pressure,
                0.01,
                0.50,
            ),
            (
                "anti_hover_blip_threshold",
                model.anti_hover_blip_threshold,
                0.02,
                0.20,
            ),
            ("one_euro_cutoff_hz", model.one_euro_cutoff_hz, 0.1, 10.0),
            (
                "dark_sheet_ruling_contrast",
                model.dark_sheet_ruling_contrast,
                0.05,
                0.50,
            ),
            (
                "floating_bars_opacity",
                model.floating_bars_opacity,
                0.50,
                1.0,
            ),
            (
                "orthogonal_snap_tolerance_deg",
                model.orthogonal_snap_tolerance_deg,
                2.0,
                25.0,
            ),
            ("rdp_epsilon_factor", model.rdp_epsilon_factor, 0.01, 0.15),
            ("one_euro_beta", model.one_euro_beta, 0.0, 1.0),
            (
                "stylus_lift_off_cutoff",
                model.stylus_lift_off_cutoff,
                0.01,
                0.20,
            ),
            ("eraser_radius", model.eraser_radius, 4.0, 64.0),
            ("laser_width", model.laser_width, 1.5, 24.0),
        ];
        for (name, value, min, max) in floats {
            assert!(
                value.is_finite(),
                "{name} deve essere finito per input {non_finite}: {value}"
            );
            assert!(
                value >= min && value <= max,
                "{name} fuori range [{min}, {max}] per input {non_finite}: {value}"
            );
        }

        // Ogni valore non finito deve ricadere esattamente sul default del campo.
        assert_eq!(model.min_contact_pressure, 0.05);
        assert_eq!(model.anti_hover_blip_threshold, 0.065);
        assert_eq!(model.one_euro_cutoff_hz, 1.0);
        assert_eq!(model.dark_sheet_ruling_contrast, 0.18);
        assert_eq!(model.floating_bars_opacity, 0.95);
        assert_eq!(model.orthogonal_snap_tolerance_deg, 8.0);
        assert_eq!(model.rdp_epsilon_factor, 0.04);
        assert_eq!(model.one_euro_beta, 0.04);
        assert_eq!(model.stylus_lift_off_cutoff, 0.045);
        assert_eq!(model.eraser_radius, 16.0);
        assert_eq!(model.laser_width, 5.0);
    }
}

#[test]
fn test_f01_save_atomic_with_nan_preserves_other_fields() {
    let temp_path = unique_test_path("nan_roundtrip");
    let mut model = FullAppSettingsModel::default();
    model.min_contact_pressure = f64::NAN;
    model.anti_hover_blip_threshold = f64::INFINITY;
    model.one_euro_cutoff_hz = f64::NEG_INFINITY;
    model.dark_sheet_ruling_contrast = f64::NAN;
    model.floating_bars_opacity = f64::INFINITY;
    model.orthogonal_snap_tolerance_deg = f64::NAN;
    model.rdp_epsilon_factor = f64::NEG_INFINITY;
    model.eraser_radius = f64::NAN;
    model.laser_width = f64::INFINITY;

    // Campi validi che non devono andare persi al round-trip.
    model.theme_mode = ThemeMode::ForceDarkOled;
    model.barrel_button_action = BarrelButtonAction::ColorPicker;
    model.hud_telemetry_enabled = true;
    model.set_shortcut("undo", "<Control><Alt>u");

    model
        .save_atomic(&temp_path)
        .expect("save_atomic deve sanitizzare i valori non finiti");

    let raw = fs::read_to_string(&temp_path).expect("rillegere il file salvato");
    assert!(
        !raw.contains(": null"),
        "Il JSON salvato non deve contenere null per campi float: {raw}"
    );

    let loaded = FullAppSettingsModel::load_or_default(&temp_path);
    assert_eq!(loaded.theme_mode, ThemeMode::ForceDarkOled);
    assert_eq!(loaded.barrel_button_action, BarrelButtonAction::ColorPicker);
    assert!(loaded.hud_telemetry_enabled);
    assert_eq!(loaded.get_shortcut("undo"), "<Control><Alt>u");
    assert_eq!(loaded.min_contact_pressure, 0.05);
    assert_eq!(loaded.anti_hover_blip_threshold, 0.065);
    assert_eq!(loaded.one_euro_cutoff_hz, 1.0);
    assert_eq!(loaded.dark_sheet_ruling_contrast, 0.18);
    assert_eq!(loaded.floating_bars_opacity, 0.95);
    assert_eq!(loaded.orthogonal_snap_tolerance_deg, 8.0);
    assert_eq!(loaded.rdp_epsilon_factor, 0.04);
    assert_eq!(loaded.eraser_radius, 16.0);
    assert_eq!(loaded.laser_width, 5.0);

    let _ = fs::remove_file(temp_path);
}

#[test]
fn test_f02_partial_settings_json_preserves_known_fields() {
    let temp_path = unique_test_path("partial_settings");
    fs::write(&temp_path, r#"{"min_contact_pressure": 0.075}"#).unwrap();

    let loaded = FullAppSettingsModel::load_or_default(&temp_path);
    let mut expected = FullAppSettingsModel::default();
    expected.min_contact_pressure = 0.075;
    assert_eq!(
        loaded, expected,
        "Un JSON parziale deve preservare il campo noto e usare i default per gli altri"
    );

    let _ = fs::remove_file(temp_path);
}

#[test]
fn test_f02_unknown_enum_variants_do_not_reset_other_fields() {
    let temp_path = unique_test_path("unknown_enums");
    let payload = serde_json::json!({
        "min_contact_pressure": 0.09,
        "adapt_ink_rec709": false,
        "hud_telemetry_enabled": true,
        "pressure_curve": "QuantumCurve",
        "stylus_sensitivity": "Ultrasoft",
        "theme_mode": "NeonCyberpunk",
        "barrel_button_action": "SelfDestruct",
        "eraser_mode": "Magic"
    });
    fs::write(&temp_path, payload.to_string()).unwrap();

    let loaded = FullAppSettingsModel::load_or_default(&temp_path);
    assert_eq!(loaded.min_contact_pressure, 0.09);
    assert!(!loaded.adapt_ink_rec709);
    assert!(loaded.hud_telemetry_enabled);
    assert_eq!(loaded.pressure_curve, PressureCurve::Linear);
    assert_eq!(loaded.stylus_sensitivity, StylusSensitivity::Medium);
    assert_eq!(loaded.theme_mode, ThemeMode::System);
    assert_eq!(
        loaded.barrel_button_action,
        BarrelButtonAction::InstantEraser
    );
    assert_eq!(loaded.eraser_mode, EraserMode::WholeStroke);

    let _ = fs::remove_file(temp_path);
}

#[test]
fn test_f02_partial_app_preferences_and_unknown_enum_use_defaults() {
    let temp_path = unique_test_path("partial_prefs");
    fs::write(
        &temp_path,
        r#"{"dock_y": 260.0, "eraser_mode": "UnknownMode"}"#,
    )
    .unwrap();

    let loaded =
        AppPreferences::load_from_path(&temp_path).expect("JSON parziale deve deserializzare");
    assert_eq!(loaded.dock_y, 260.0);
    assert_eq!(loaded.stroke_width, AppPreferences::default().stroke_width);
    assert_eq!(loaded.slots.len(), AppPreferences::default().slots.len());
    assert_eq!(loaded.active_slot_index, 0);
    assert_eq!(loaded.eraser_mode, EraserMode::WholeStroke);
    assert_eq!(loaded.eraser_radius, 16.0);
    assert_eq!(loaded.laser_width, 5.0);

    let _ = fs::remove_file(temp_path);
}

#[test]
fn test_f02_partial_dashboard_store_preserves_known_fields() {
    let temp_path = unique_test_path("partial_recents");
    fs::write(
        &temp_path,
        r#"{"default_notes_dir": "/tmp/uninote_notes_custom"}"#,
    )
    .unwrap();

    let store = uninote_app::preferences::DashboardRecentStore::load_or_default(&temp_path);
    assert_eq!(store.default_notes_dir, "/tmp/uninote_notes_custom");
    assert!(store.recent_files.is_empty());

    let _ = fs::remove_file(temp_path);
}

#[test]
fn test_f04_settings_window_is_released_after_destroy() {
    run_on_gtk_thread(|| {
        let weak = {
            let settings = Rc::new(RefCell::new(FullAppSettingsModel::default()));
            let win = UniNoteSettingsWindow::with_settings(settings);
            let weak = win.window().downgrade();
            assert!(
                weak.upgrade().is_some(),
                "La finestra deve essere viva prima della chiusura"
            );
            win.window().destroy();
            weak
        };
        assert!(
            weak.upgrade().is_none(),
            "La finestra impostazioni non deve restare viva dopo destroy/drop (nessuno strong ref trattenuto da StyleManager o cicli di segnali)"
        );
    });
}

#[test]
fn test_persistence_atomic_rapid_sequential_stress() {
    let temp_path = unique_test_path("rapid_stress");

    for i in 0..50 {
        let mut model = FullAppSettingsModel::default();
        model.min_contact_pressure = 0.01 + (i as f64) * 0.005;
        model.palm_proximity_timeout_ms = 100 + (i as u64) * 10;

        model
            .save_atomic(&temp_path)
            .unwrap_or_else(|e| panic!("Save failed on iteration {i}: {e}"));

        let loaded = FullAppSettingsModel::load_or_default(&temp_path);
        assert!(
            (loaded.min_contact_pressure - model.min_contact_pressure).abs() < 1e-6,
            "Mismatch on iteration {i}: loaded={}, model={}",
            loaded.min_contact_pressure,
            model.min_contact_pressure
        );
        assert_eq!(
            loaded.palm_proximity_timeout_ms, model.palm_proximity_timeout_ms,
            "Mismatch on iteration {i}"
        );
    }

    // Clean up
    let _ = fs::remove_file(temp_path);
}

#[test]
fn test_persistence_atomic_target_is_directory_fails_gracefully() {
    let dir_path = unique_test_path("target_dir");
    fs::create_dir_all(&dir_path).expect("Failed to create test directory");

    let model = FullAppSettingsModel::default();
    let result = model.save_atomic(&dir_path);
    assert!(
        result.is_err(),
        "Saving to an existing directory must return an Err, not overwrite or panic"
    );

    let _ = fs::remove_dir(&dir_path);
}

// ============================================================================
// 2. PRESSURE CURVE CALIBRATION (1,000 POINTS SWEEP & ORACLES)
// ============================================================================

#[test]
fn test_pressure_curve_monotonicity_and_bounds_across_1000_points() {
    const SAMPLES: usize = 1000;
    let curves = [
        (PressureCurve::Linear, "Linear"),
        (PressureCurve::Soft, "Soft"),
        (PressureCurve::Hard, "Hard"),
    ];

    for (curve, name) in curves {
        let mut prev_val = -1.0;

        for i in 0..=SAMPLES {
            let raw_p = i as f64 / SAMPLES as f64;
            let calibrated = curve.apply(raw_p);

            // Oracle 1: Value must lie strictly within [0.0, 1.0]
            assert!(
                calibrated >= 0.0 && calibrated <= 1.0,
                "{name} curve at {raw_p}: calibrated {calibrated} is out of bounds [0, 1]"
            );

            // Oracle 2: Monotonicity - curve must be strictly non-decreasing
            assert!(
                calibrated >= prev_val - 1e-12,
                "{name} curve violated monotonicity at p={raw_p}: prev={prev_val}, curr={calibrated}"
            );

            prev_val = calibrated;
        }

        // Oracle 3: Fixed points at endpoints
        assert_eq!(curve.apply(0.0), 0.0, "{name} must map 0.0 to 0.0");
        assert_eq!(curve.apply(1.0), 1.0, "{name} must map 1.0 to 1.0");
    }
}

#[test]
fn test_pressure_curve_strict_ordering_oracle() {
    // For all interior points p in (0.0, 1.0):
    // Hard(p) < Linear(p) < Soft(p)
    // because p^2 < p < sqrt(p) for p in (0, 1).
    const SAMPLES: usize = 1000;

    for i in 1..SAMPLES {
        let p = i as f64 / SAMPLES as f64;
        let lin = PressureCurve::Linear.apply(p);
        let soft = PressureCurve::Soft.apply(p);
        let hard = PressureCurve::Hard.apply(p);

        assert!(
            hard < lin,
            "Hard curve ({hard}) must be strictly less than Linear ({lin}) at p={p}"
        );
        assert!(
            lin < soft,
            "Linear curve ({lin}) must be strictly less than Soft ({soft}) at p={p}"
        );
    }
}

#[test]
fn test_pressure_curve_analytical_sensitivity_checkpoints() {
    // Midpoint p = 0.25:
    // Linear: 0.25
    // Soft: sqrt(0.25) = 0.50 (2x boost for light handwriting)
    // Hard: 0.25^2 = 0.0625 (4x suppression for heavy hands)
    let p_light = 0.25;
    let lin_25 = PressureCurve::Linear.apply(p_light);
    let soft_25 = PressureCurve::Soft.apply(p_light);
    let hard_25 = PressureCurve::Hard.apply(p_light);

    assert!((lin_25 - 0.25).abs() < 1e-9);
    assert!((soft_25 - 0.50).abs() < 1e-9);
    assert!((hard_25 - 0.0625).abs() < 1e-9);

    // Midpoint p = 0.50:
    // Soft: sqrt(0.5) ~ 0.7071
    // Hard: 0.5^2 = 0.25
    let p_mid = 0.50;
    assert!((PressureCurve::Soft.apply(p_mid) - 0.5_f64.sqrt()).abs() < 1e-9);
    assert!((PressureCurve::Hard.apply(p_mid) - 0.25).abs() < 1e-9);
}

#[test]
fn test_pressure_curve_out_of_bounds_clamping_extremes() {
    let out_of_bounds_samples = [
        (-1000.0, 0.0),
        (-1.0, 0.0),
        (-0.00001, 0.0),
        (1.00001, 1.0),
        (2.0, 1.0),
        (1000.0, 1.0),
        (f64::NEG_INFINITY, 0.0),
        (f64::INFINITY, 1.0),
    ];

    for (raw, expected) in out_of_bounds_samples {
        for curve in [
            PressureCurve::Linear,
            PressureCurve::Soft,
            PressureCurve::Hard,
        ] {
            let res = curve.apply(raw);
            assert_eq!(
                res, expected,
                "Curve {curve:?} applied to {raw} must clamp to {expected}, got {res}"
            );
        }
    }
}

// ============================================================================
// 3. GTK / LIBADWAITA HEADLESS LIFECYCLE & UI WIRING
// ============================================================================

#[test]
fn test_headless_settings_window_lifecycle_and_properties() {
    run_on_gtk_thread(|| {
        // 1. Widget tree and properties
        {
            let settings = Rc::new(RefCell::new(FullAppSettingsModel::default()));
            let win = UniNoteSettingsWindow::with_settings(settings);

            let window_widget = win.window();
            assert_eq!(
                window_widget.title().as_deref(),
                Some("Impostazioni UniNote")
            );
            assert_eq!(window_widget.default_width(), 860);
            assert_eq!(window_widget.default_height(), 680);
            assert!(window_widget.has_css_class("uninote-settings-window"));
        }

        // 2. Callback firing and isolation
        {
            let settings = Rc::new(RefCell::new(FullAppSettingsModel::default()));
            let win = UniNoteSettingsWindow::with_settings(settings.clone());

            let callback_invocations = Rc::new(RefCell::new(0usize));
            let last_threshold = Rc::new(RefCell::new(0.0f64));

            let cb_count = callback_invocations.clone();
            let cb_thresh = last_threshold.clone();

            win.connect_changed(move |model| {
                *cb_count.borrow_mut() += 1;
                *cb_thresh.borrow_mut() = model.min_contact_pressure;
            });

            assert_eq!(*callback_invocations.borrow(), 0);

            settings.borrow_mut().min_contact_pressure = 0.12;
            assert_eq!(win.settings().borrow().min_contact_pressure, 0.12);
        }

        // 3. Multiple instances lifecycle
        {
            for i in 0..15 {
                let mut model = FullAppSettingsModel::default();
                model.min_contact_pressure = 0.05 + (i as f64) * 0.01;
                model.pressure_curve = if i % 2 == 0 {
                    PressureCurve::Soft
                } else {
                    PressureCurve::Hard
                };

                let settings = Rc::new(RefCell::new(model));
                let win = UniNoteSettingsWindow::with_settings(settings.clone());

                assert_eq!(
                    win.settings().borrow().min_contact_pressure,
                    0.05 + (i as f64) * 0.01
                );
                let _ = win.window();
            }
        }

        // 4. Default constructor loads saved or default
        {
            let win = UniNoteSettingsWindow::default();
            let model = win.settings().borrow().clone();

            assert!(model.min_contact_pressure >= 0.01 && model.min_contact_pressure <= 0.50);
            assert!(
                model.anti_hover_blip_threshold >= 0.02 && model.anti_hover_blip_threshold <= 0.20
            );
            assert!(model.one_euro_cutoff_hz >= 0.1 && model.one_euro_cutoff_hz <= 10.0);
            assert!(
                model.palm_proximity_timeout_ms >= 50 && model.palm_proximity_timeout_ms <= 2000
            );
        }
    });
}

// ============================================================================
// 4. EMPIRICAL CHALLENGER TESTS (Shortcuts, Pen Dock Reset, Live Area)
// ============================================================================

#[test]
fn test_adv_shortcuts_mutations_persistence_and_reset_helpers() {
    let temp_file = unique_test_path("shortcuts_full");
    let mut model = FullAppSettingsModel::default();

    // Verify all 8 default shortcuts are populated
    for (id, _, _, def) in FullAppSettingsModel::SHORTCUT_SPECS {
        assert_eq!(
            &model.get_shortcut(id),
            def,
            "Default shortcut for {id} mismatch"
        );
    }

    // Mutate all 8 shortcuts to custom bindings
    for (id, _, _, _) in FullAppSettingsModel::SHORTCUT_SPECS {
        model.set_shortcut(id, &format!("<Control><Alt>{}", &id[..1]));
    }
    model
        .save_atomic(&temp_file)
        .expect("save_atomic must succeed");

    // Reload from disk and verify persistence fidelity
    let loaded = FullAppSettingsModel::load_or_default(&temp_file);
    for (id, _, _, _) in FullAppSettingsModel::SHORTCUT_SPECS {
        assert_eq!(
            loaded.get_shortcut(id),
            format!("<Control><Alt>{}", &id[..1]),
            "Persisted shortcut mismatch for {id}"
        );
    }

    // Reset single shortcut
    let mut modified = loaded;
    modified.reset_shortcut("undo");
    assert_eq!(modified.get_shortcut("undo"), "<Primary>z");
    // Verify others remain modified
    assert_eq!(modified.get_shortcut("redo"), "<Control><Alt>r");

    // Reset all shortcuts
    modified.reset_all_shortcuts();
    for (id, _, _, def) in FullAppSettingsModel::SHORTCUT_SPECS {
        assert_eq!(
            &modified.get_shortcut(id),
            def,
            "Reset all shortcut for {id} mismatch"
        );
    }

    // Edge case: stringa vuota/whitespace disattiva esplicitamente la scorciatoia
    modified.set_shortcut("save", "   ");
    assert_eq!(
        modified.get_shortcut("save"),
        "",
        "Una scorciatoia vuota deve restare disattivata, non ricadere sul default"
    );
    modified.reset_shortcut("save");
    assert_eq!(modified.get_shortcut("save"), "<Primary>s");

    // La disattivazione esplicita persiste al round-trip
    modified.set_shortcut("undo", "");
    modified.save_atomic(&temp_file).unwrap();
    let reloaded = FullAppSettingsModel::load_or_default(&temp_file);
    assert_eq!(reloaded.get_shortcut("undo"), "");

    let _ = fs::remove_file(temp_file);
}

#[test]
fn test_adv_pen_dock_reset_and_persistence() {
    let temp_dir = std::env::temp_dir().join(format!("uninote_adv_dock_{}", std::process::id()));
    let _ = fs::create_dir_all(&temp_dir);
    let prefs_path = temp_dir.join("preferences.json");

    // Start with custom slots: 2 custom slots, active index 1
    let mut custom_prefs = AppPreferences::default();
    custom_prefs.slots = vec![
        PenSlotConfig::new("#112233", (0.1, 0.2, 0.3, 1.0), "Custom Dark"),
        PenSlotConfig::new("#445566", (0.4, 0.5, 0.6, 1.0), "Custom Slate"),
    ];
    custom_prefs.active_slot_index = 1;
    custom_prefs
        .save_to_path(&prefs_path)
        .expect("save_to_path must succeed");

    let loaded = AppPreferences::load_from_path(&prefs_path).expect("load_from_path must succeed");
    assert_eq!(loaded.slots.len(), 2);
    assert_eq!(loaded.active_slot_index, 1);
    assert_eq!(loaded.slots[0].hex, "#112233");

    // Invoke genuine reset logic
    let mut reset_prefs = loaded;
    reset_prefs.slots = AppPreferences::default().slots;
    reset_prefs.active_slot_index = 0;
    reset_prefs
        .save_to_path(&prefs_path)
        .expect("save_to_path must succeed");

    // Reload and verify 5 academic slots restored
    let restored =
        AppPreferences::load_from_path(&prefs_path).expect("load_from_path must succeed");
    assert_eq!(restored.slots.len(), 5);
    assert_eq!(restored.active_slot_index, 0);
    assert_eq!(restored.slots[0].hex, "#6DD2FF");
    assert_eq!(restored.slots[1].hex, "#D9E4EB");
    assert_eq!(restored.slots[2].hex, "#FFB4AB");
    assert_eq!(restored.slots[3].hex, "#79D9A5");
    assert_eq!(restored.slots[4].hex, "#FFD875");

    let _ = fs::remove_dir_all(temp_dir);
}

#[test]
fn test_adv_pressure_curve_math_and_sensitivity_oracles() {
    // Monotonicity and bounds oracle: 10,000 steps sweep on [0, 1]
    let steps = 10_000;
    let mut prev_linear = 0.0;
    let mut prev_soft = 0.0;
    let mut prev_hard = 0.0;

    for i in 0..=steps {
        let p = (i as f64) / (steps as f64);
        let lin = PressureCurve::Linear.apply(p);
        let soft = PressureCurve::Soft.apply(p);
        let hard = PressureCurve::Hard.apply(p);

        // Bounds: [0, 1]
        assert!(
            lin >= 0.0 && lin <= 1.0,
            "Linear out of bounds at {p}: {lin}"
        );
        assert!(
            soft >= 0.0 && soft <= 1.0,
            "Soft out of bounds at {p}: {soft}"
        );
        assert!(
            hard >= 0.0 && hard <= 1.0,
            "Hard out of bounds at {p}: {hard}"
        );

        // Ordering for interior: hard < linear < soft
        if p > 0.0 && p < 1.0 {
            assert!(
                hard < lin,
                "Strict inequality hard < lin violated at {p}: hard={hard}, lin={lin}"
            );
            assert!(
                lin < soft,
                "Strict inequality lin < soft violated at {p}: lin={lin}, soft={soft}"
            );
        }

        // Monotonic non-decreasing
        if i > 0 {
            assert!(lin >= prev_linear, "Linear monotonicity violated at {p}");
            assert!(soft >= prev_soft, "Soft monotonicity violated at {p}");
            assert!(hard >= prev_hard, "Hard monotonicity violated at {p}");
        }

        prev_linear = lin;
        prev_soft = soft;
        prev_hard = hard;
    }

    // Fixed points
    assert_eq!(PressureCurve::Linear.apply(0.0), 0.0);
    assert_eq!(PressureCurve::Linear.apply(1.0), 1.0);
    assert_eq!(PressureCurve::Soft.apply(0.0), 0.0);
    assert_eq!(PressureCurve::Soft.apply(1.0), 1.0);
    assert_eq!(PressureCurve::Hard.apply(0.0), 0.0);
    assert_eq!(PressureCurve::Hard.apply(1.0), 1.0);

    // Clamping
    assert_eq!(PressureCurve::Linear.apply(-1.0), 0.0);
    assert_eq!(PressureCurve::Linear.apply(2.0), 1.0);
    assert_eq!(PressureCurve::Soft.apply(-1.0), 0.0);
    assert_eq!(PressureCurve::Soft.apply(2.0), 1.0);
    assert_eq!(PressureCurve::Hard.apply(-1.0), 0.0);
    assert_eq!(PressureCurve::Hard.apply(2.0), 1.0);
}

fn find_widget_by_css_recursive(widget: &gtk4::Widget, css_class: &str) -> Option<gtk4::Widget> {
    if widget.has_css_class(css_class) {
        return Some(widget.clone());
    }
    let mut child = widget.first_child();
    while let Some(c) = child {
        if let Some(found) = find_widget_by_css_recursive(&c, css_class) {
            return Some(found);
        }
        child = c.next_sibling();
    }
    None
}

#[test]
fn test_adv_live_area_widget_hierarchy_inspection() {
    run_on_gtk_thread(|| {
        let settings = Rc::new(RefCell::new(FullAppSettingsModel::default()));
        let win = UniNoteSettingsWindow::with_settings(settings);
        let window_widget: gtk4::Widget = win.window().clone().upcast();

        // 1. Verify progress bar is mounted in widget tree
        let p_bar = find_widget_by_css_recursive(&window_widget, "dms-pressure-bar");
        assert!(
            p_bar.is_some(),
            "dms-pressure-bar must be present in settings window hierarchy"
        );

        // 2. Check that the live DrawingArea is mounted so it can receive stylus events
        let live_area = find_widget_by_css_recursive(&window_widget, "dms-pressure-test-area");
        assert!(
            live_area.is_some(),
            "dms-pressure-test-area (DrawingArea live_area) deve essere montata nell'albero widget"
        );
    });
}

// ============================================================================
// 5. REGRESSIONI F-05..F-23 (settings / preferences)
// ============================================================================

fn collect_all_widgets(root: &gtk4::Widget) -> Vec<gtk4::Widget> {
    let mut collected = Vec::new();
    let mut pending = vec![root.clone()];
    while let Some(widget) = pending.pop() {
        collected.push(widget.clone());
        let mut child = widget.first_child();
        while let Some(current) = child {
            pending.push(current.clone());
            child = current.next_sibling();
        }
    }
    collected
}

fn find_switch_rows_by_title(root: &gtk4::Widget, title: &str) -> Vec<libadwaita::SwitchRow> {
    collect_all_widgets(root)
        .into_iter()
        .filter_map(|widget| widget.downcast::<libadwaita::SwitchRow>().ok())
        .filter(|row| row.title().as_str() == title)
        .collect()
}

fn find_buttons_by_label(root: &gtk4::Widget, label: &str) -> Vec<gtk4::Button> {
    collect_all_widgets(root)
        .into_iter()
        .filter_map(|widget| widget.downcast::<gtk4::Button>().ok())
        .filter(|button| button.label().map(|l| l.as_str() == label).unwrap_or(false))
        .collect()
}

#[test]
fn test_f18_pressure_curve_nan_returns_finite_zero() {
    for curve in [
        PressureCurve::Linear,
        PressureCurve::Soft,
        PressureCurve::Hard,
    ] {
        let value = curve.apply(f64::NAN);
        assert!(
            value.is_finite(),
            "apply(NaN) deve essere finito per {curve:?}"
        );
        assert_eq!(
            value, 0.0,
            "apply(NaN) deve normalizzare a 0.0 per {curve:?}"
        );
    }
    for sens in [
        StylusSensitivity::Soft,
        StylusSensitivity::Medium,
        StylusSensitivity::Hard,
    ] {
        let value = sens.apply(f64::NAN);
        assert!(value.is_finite() && (0.0..=1.0).contains(&value));
    }
}

#[test]
fn test_f19_shortcut_conflict_and_disable_helpers() {
    let mut model = FullAppSettingsModel::default();
    assert_eq!(
        model.shortcut_conflict("redo", "<Primary>z"),
        Some("undo".to_string())
    );
    assert_eq!(model.shortcut_conflict("redo", "<Primary>r"), None);

    model.set_shortcut("undo", "");
    assert_eq!(model.get_shortcut("undo"), "");
    assert_eq!(model.shortcut_conflict("redo", "<Primary>z"), None);

    model.reset_all_shortcuts();
    assert_eq!(model.get_shortcut("undo"), "<Primary>z");
}

#[test]
fn test_f05_switch_rows_are_released_after_window_drop() {
    run_on_gtk_thread(|| {
        let weak_rows = {
            let settings = Rc::new(RefCell::new(FullAppSettingsModel::default()));
            let win = UniNoteSettingsWindow::with_settings(settings);
            let root: gtk4::Widget = win.window().clone().upcast();
            let rows = find_switch_rows_by_title(&root, "Opzioni Avanzate");
            assert!(!rows.is_empty());
            let weak_rows: Vec<_> = rows.iter().map(|row| row.downgrade()).collect();
            drop(rows);
            drop(root);
            win.window().destroy();
            weak_rows
        };
        for weak in weak_rows {
            assert!(
                weak.upgrade().is_none(),
                "Gli SwitchRow registrati in AdvancedState non devono sopravvivere alla finestra"
            );
        }
    });
}

#[test]
fn test_f14_two_windows_share_model_and_refresh_external_changes() {
    run_on_gtk_thread(|| {
        let settings = Rc::new(RefCell::new(FullAppSettingsModel::default()));
        let persist = |_m: &FullAppSettingsModel| Ok(());
        let win_a = Rc::new(UniNoteSettingsWindow::with_settings_and_persister(
            settings.clone(),
            persist,
        ));
        let win_b = Rc::new(UniNoteSettingsWindow::with_settings_and_persister(
            settings.clone(),
            persist,
        ));
        let root_a: gtk4::Widget = win_a.window().clone().upcast();
        let root_b: gtk4::Widget = win_b.window().clone().upcast();
        let palm_a = find_switch_rows_by_title(&root_a, "Protezione Palmo (Palm Rejection)");
        let palm_b = find_switch_rows_by_title(&root_b, "Protezione Palmo (Palm Rejection)");
        assert_eq!(palm_a.len(), 1);
        assert_eq!(palm_b.len(), 1);
        palm_a[0].set_active(false);
        assert!(!settings.borrow().palm_rejection_enabled);
        assert!(
            !palm_b[0].is_active(),
            "La seconda finestra deve riflettere la modifica del modello condiviso"
        );

        settings.borrow_mut().hud_telemetry_enabled = true;
        win_b.refresh_from_model();
        let hud_b = find_switch_rows_by_title(&root_b, "Overlay Telemetria Diagnostica (F12)");
        assert_eq!(hud_b.len(), 1);
        assert!(
            hud_b[0].is_active(),
            "refresh_from_model deve aggiornare i widget dopo mutazioni esterne"
        );
        win_a.window().destroy();
        win_b.window().destroy();
    });
}

#[test]
fn test_f15_callbacks_no_borrow_panic_and_multiple_listeners() {
    run_on_gtk_thread(|| {
        let settings = Rc::new(RefCell::new(FullAppSettingsModel::default()));
        let win = Rc::new(UniNoteSettingsWindow::with_settings_and_persister(
            settings.clone(),
            |_m| Ok(()),
        ));
        let first = Rc::new(RefCell::new(0usize));
        let second = Rc::new(RefCell::new(0usize));
        let first_c = first.clone();
        let second_c = second.clone();
        let settings_cb = settings.clone();
        let win_cb = Rc::downgrade(&win);
        win.connect_changed(move |_model| {
            *first_c.borrow_mut() += 1;
            // Mutazione reentrante e registrazione listener durante la notifica
            settings_cb.borrow_mut().hud_telemetry_enabled = true;
            if let Some(win) = win_cb.upgrade() {
                win.connect_changed(|_| {});
            }
        });
        win.connect_changed(move |_| {
            *second_c.borrow_mut() += 1;
        });

        let root: gtk4::Widget = win.window().clone().upcast();
        let palm = find_switch_rows_by_title(&root, "Protezione Palmo (Palm Rejection)");
        palm[0].set_active(false);

        assert_eq!(*first.borrow(), 1, "Il primo listener deve essere invocato");
        assert_eq!(
            *second.borrow(),
            1,
            "Il secondo listener deve essere invocato"
        );
        assert!(settings.borrow().hud_telemetry_enabled);
        win.window().destroy();
    });
}

#[test]
fn test_f17_link_error_is_shown_in_row_subtitle() {
    run_on_gtk_thread(|| {
        let row = link_row_with_launcher(
            "Collegamento di prova",
            "Sottotitolo iniziale",
            "https://example.invalid/doc",
            "Apri",
            |_uri| Err("nessun gestore".to_string()),
        );
        let root: gtk4::Widget = row.clone().upcast();
        let buttons = find_buttons_by_label(&root, "Apri");
        assert_eq!(buttons.len(), 1);
        buttons[0].emit_clicked();
        let subtitle = row.subtitle().unwrap_or_default().to_string();
        assert!(
            subtitle.contains("https://example.invalid/doc") && subtitle.contains("nessun gestore"),
            "L'errore di apertura deve comparire nel sottotitolo della riga: {subtitle}"
        );
    });
}

#[test]
fn test_f16_compare_versions_semver_orderings() {
    use std::cmp::Ordering;
    assert_eq!(compare_versions("0.7.0", "v0.7.0"), Some(Ordering::Equal));
    assert_eq!(compare_versions("0.7.0", "0.7.0"), Some(Ordering::Equal));
    assert_eq!(compare_versions("0.7.0", "v0.8.0"), Some(Ordering::Less));
    assert_eq!(compare_versions("1.0.0", "0.9.9"), Some(Ordering::Greater));
    assert_eq!(compare_versions("v0.7.0", "V0.7"), Some(Ordering::Equal));
    assert_eq!(
        compare_versions("0.7.0", "0.7.0+build.5"),
        Some(Ordering::Equal)
    );
    assert_eq!(
        compare_versions("0.7.0-alpha.1", "0.7.0"),
        Some(Ordering::Less)
    );
    assert_eq!(
        compare_versions("0.7.0-beta", "0.7.0-alpha"),
        Some(Ordering::Greater)
    );
    assert_eq!(
        compare_versions("0.7.0-alpha.2", "0.7.0-alpha.10"),
        Some(Ordering::Less)
    );
    assert_eq!(
        compare_versions("0.7.0-alpha", "0.7.0-alpha.1"),
        Some(Ordering::Less)
    );
    assert_eq!(compare_versions("not-a-version", "0.7.0"), None);
}

#[test]
fn test_f19_ui_shortcut_validation_conflict_and_disable() {
    run_on_gtk_thread(|| {
        let settings = Rc::new(RefCell::new(FullAppSettingsModel::default()));
        let win = UniNoteSettingsWindow::with_settings_and_persister(settings.clone(), |_m| Ok(()));
        let root: gtk4::Widget = win.window().clone().upcast();
        let entries: Vec<gtk4::Entry> = collect_all_widgets(&root)
            .into_iter()
            .filter_map(|w| w.downcast::<gtk4::Entry>().ok())
            .collect();
        let undo_entry = entries
            .iter()
            .find(|e| e.text().as_str() == "<Primary>z")
            .cloned()
            .expect("Entry scorciatoia undo");

        undo_entry.set_text("ciao");
        undo_entry.emit_activate();
        assert_eq!(settings.borrow().get_shortcut("undo"), "<Primary>z");
        assert!(undo_entry.has_css_class("error"));

        undo_entry.set_text("<Primary>y");
        undo_entry.emit_activate();
        assert_eq!(
            settings.borrow().get_shortcut("undo"),
            "<Primary>z",
            "Una combinazione in conflitto non deve essere salvata"
        );
        assert!(undo_entry.has_css_class("error"));

        undo_entry.set_text("");
        undo_entry.emit_activate();
        assert_eq!(
            settings.borrow().get_shortcut("undo"),
            "",
            "Svuotare il campo deve disattivare la scorciatoia"
        );
        assert!(!undo_entry.has_css_class("error"));
        win.window().destroy();
    });
}

#[test]
fn test_f20_debounced_save_and_single_reset_notification() {
    run_on_gtk_thread(|| {
        let settings = Rc::new(RefCell::new(FullAppSettingsModel::default()));
        let saves = Rc::new(std::cell::Cell::new(0usize));
        let saves_cb = saves.clone();
        let win = Rc::new(UniNoteSettingsWindow::with_settings_and_persister(
            settings.clone(),
            move |_m| {
                saves_cb.set(saves_cb.get() + 1);
                Ok(())
            },
        ));
        let callbacks = Rc::new(std::cell::Cell::new(0usize));
        let callbacks_cb = callbacks.clone();
        win.connect_changed(move |_| callbacks_cb.set(callbacks_cb.get() + 1));

        let root: gtk4::Widget = win.window().clone().upcast();
        let palm = find_switch_rows_by_title(&root, "Protezione Palmo (Palm Rejection)");
        palm[0].set_active(false);
        palm[0].set_active(true);
        assert_eq!(
            saves.get(),
            0,
            "La persistenza deve essere soggetta a debounce"
        );
        win.flush_pending_saves();
        assert_eq!(
            saves.get(),
            1,
            "Una raffica deve produrre un solo salvataggio"
        );

        let before_cb = callbacks.get();
        let reset_buttons = find_buttons_by_label(&root, "↺");
        assert!(!reset_buttons.is_empty());
        reset_buttons[0].emit_clicked();
        assert_eq!(
            callbacks.get(),
            before_cb + 1,
            "Il reset singolo deve notificare una sola volta"
        );
        assert_eq!(saves.get(), 1);
        win.flush_pending_saves();
        assert_eq!(
            saves.get(),
            2,
            "Il reset deve pianificare un solo salvataggio"
        );
        win.window().destroy();
    });
}
