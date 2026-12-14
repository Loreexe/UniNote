//! Test di regressione P0: validazione difensiva di `PageBackground` (finding C-12).

use uninote_core::model::{
    PageBackground, DEFAULT_GRID_SIZE_PT, DEFAULT_RULED_LINE_SPACING_PT,
    DEFAULT_RULED_MARGIN_LEFT_PT, MAX_BACKGROUND_STEP_PT, MIN_BACKGROUND_STEP_PT,
};

fn invalid_steps() -> [f64; 6] {
    [
        0.0,
        -1.0,
        -0.000_001,
        f64::NAN,
        f64::INFINITY,
        f64::NEG_INFINITY,
    ]
}

#[test]
fn test_ruled_and_grid_validation_fallbacks_and_bounds() {
    for value in invalid_steps() {
        assert_eq!(
            PageBackground::safe_line_spacing(value),
            DEFAULT_RULED_LINE_SPACING_PT
        );
        assert_eq!(PageBackground::safe_grid_size(value), DEFAULT_GRID_SIZE_PT);
    }

    for value in [
        f64::from_bits(1), // subnormale minimo
        f64::MIN_POSITIVE,
        1e-300,
        0.25,
        30.0,
        1e300,
        MAX_BACKGROUND_STEP_PT,
    ] {
        let ruled = PageBackground::safe_line_spacing(value);
        assert!(ruled.is_finite() && ruled >= MIN_BACKGROUND_STEP_PT);
        assert!(ruled <= MAX_BACKGROUND_STEP_PT);

        let grid = PageBackground::safe_grid_size(value);
        assert!(grid.is_finite() && grid >= MIN_BACKGROUND_STEP_PT);
        assert!(grid <= MAX_BACKGROUND_STEP_PT);
    }
    assert_eq!(PageBackground::safe_line_spacing(f64::from_bits(1)), 1.0);
    assert_eq!(PageBackground::safe_grid_size(f64::from_bits(1)), 1.0);

    assert_eq!(PageBackground::safe_line_spacing(18.5), 18.5);
    assert_eq!(PageBackground::safe_grid_size(10.0), 10.0);

    for margin in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
        assert_eq!(
            PageBackground::safe_margin_left(margin),
            DEFAULT_RULED_MARGIN_LEFT_PT
        );
    }
    assert_eq!(PageBackground::safe_margin_left(-50.0), 0.0);
    assert!(PageBackground::safe_margin_left(1e300).is_finite());
}

#[test]
fn test_page_background_sanitized_and_metrics() {
    for value in invalid_steps() {
        let ruled = PageBackground::Ruled {
            line_spacing: value,
            margin_left: f64::NAN,
        };
        assert_eq!(
            ruled.ruled_metrics(),
            Some((DEFAULT_RULED_LINE_SPACING_PT, DEFAULT_RULED_MARGIN_LEFT_PT))
        );
        assert_eq!(
            ruled.sanitized(),
            PageBackground::Ruled {
                line_spacing: DEFAULT_RULED_LINE_SPACING_PT,
                margin_left: DEFAULT_RULED_MARGIN_LEFT_PT,
            }
        );
        assert_eq!(ruled.grid_metrics(), None);

        let grid = PageBackground::Grid { grid_size: value };
        assert_eq!(grid.grid_metrics(), Some(DEFAULT_GRID_SIZE_PT));
        assert_eq!(
            grid.sanitized(),
            PageBackground::Grid {
                grid_size: DEFAULT_GRID_SIZE_PT
            }
        );
        assert_eq!(grid.ruled_metrics(), None);
    }

    let subnormal_grid = PageBackground::Grid {
        grid_size: f64::from_bits(1),
    };
    assert_eq!(subnormal_grid.grid_metrics(), Some(1.0));
    let subnormal_ruled = PageBackground::Ruled {
        line_spacing: f64::from_bits(1),
        margin_left: f64::INFINITY,
    };
    assert_eq!(
        subnormal_ruled.ruled_metrics(),
        Some((1.0, DEFAULT_RULED_MARGIN_LEFT_PT))
    );

    assert_eq!(PageBackground::Blank.sanitized(), PageBackground::Blank);
    let pdf = PageBackground::PdfPage {
        source_path: "/tmp/slide.pdf".into(),
        page_index: 2,
        original_width: 960.0,
        original_height: 540.0,
    };
    assert_eq!(pdf.sanitized(), pdf);
}

#[test]
fn test_page_background_deserialized_from_json_with_invalid_values_is_safe() {
    let ruled_json = r#"{"Ruled":{"line_spacing":0.0,"margin_left":35.0}}"#;
    let ruled: PageBackground = serde_json::from_str(ruled_json).expect("deserializzazione Ruled");
    assert_eq!(
        ruled.ruled_metrics(),
        Some((DEFAULT_RULED_LINE_SPACING_PT, 35.0))
    );

    let negative_grid_json = r#"{"Grid":{"grid_size":-14.17}}"#;
    let grid: PageBackground =
        serde_json::from_str(negative_grid_json).expect("deserializzazione Grid negativa");
    assert_eq!(grid.grid_metrics(), Some(DEFAULT_GRID_SIZE_PT));

    // La serializzazione resta compatibile con il formato esistente.
    let serialized = serde_json::to_string(&PageBackground::Ruled {
        line_spacing: 22.68,
        margin_left: 35.0,
    })
    .expect("serializzazione Ruled");
    let roundtrip: PageBackground = serde_json::from_str(&serialized).expect("roundtrip Ruled");
    assert_eq!(
        roundtrip,
        PageBackground::Ruled {
            line_spacing: 22.68,
            margin_left: 35.0,
        }
    );
}
