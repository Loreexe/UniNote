//! Test dei trait di piattaforma: directory, misura testo, raster e backend PDF.

use std::path::{Path, PathBuf};

use uninote_core::platform::{
    PathsProvider, PdfEngine, PdfError, RasterImage, StaticPaths, TextMeasurement, TextMeasurer,
};

#[test]
fn static_paths_builds_app_directories() {
    let paths = StaticPaths::new("/cfg", "/cache", "/docs", "/tmp");

    assert_eq!(paths.config_dir(), PathBuf::from("/cfg"));
    assert_eq!(paths.cache_dir(), PathBuf::from("/cache"));
    assert_eq!(paths.documents_dir(), PathBuf::from("/docs"));
    assert_eq!(paths.temp_dir(), PathBuf::from("/tmp"));
    assert_eq!(paths.app_config_dir(), PathBuf::from("/cfg/uninote"));
    assert_eq!(paths.app_cache_dir(), PathBuf::from("/cache/uninote"));
    assert_eq!(
        paths.app_config_file("preferences.json"),
        PathBuf::from("/cfg/uninote/preferences.json")
    );
    assert_eq!(paths.default_notes_dir(), PathBuf::from("/docs/UniNote"));
}

struct FixedMeasurer;

impl TextMeasurer for FixedMeasurer {
    fn measure(&self, text: &str, font_size_pt: f64, max_width_pt: f64) -> TextMeasurement {
        let chars_per_line = (max_width_pt / font_size_pt).max(1.0) as usize;
        let lines = text.chars().count().div_ceil(chars_per_line).max(1);
        TextMeasurement::new(
            text.chars().count().min(chars_per_line) as f64 * font_size_pt,
            lines as f64 * font_size_pt * 1.2,
            font_size_pt,
        )
    }
}

#[test]
fn text_measurer_contract_can_be_mocked() {
    let measurer = FixedMeasurer;
    let one_line = measurer.measure("ciao", 10.0, 200.0);
    assert_eq!(one_line.baseline_pt, 10.0);
    assert!((one_line.height_pt - 12.0).abs() < 1e-12);

    let wrapped = measurer.measure(&"x".repeat(60), 10.0, 100.0);
    assert!(wrapped.height_pt > one_line.height_pt);
}

#[test]
fn raster_image_validates_rgba_length() {
    let image = RasterImage::from_rgba(2, 3, vec![0; 24]).expect("immagine valida");
    assert_eq!(image.width, 2);
    assert_eq!(image.height, 3);
    assert_eq!(image.stride, 8);

    let error = RasterImage::from_rgba(2, 3, vec![0; 23]).expect_err("buffer corto");
    assert!(matches!(error, PdfError::Render(_)));
}

#[test]
fn raster_image_rejects_overflowing_dimensions() {
    let error = RasterImage::from_rgba(u32::MAX, u32::MAX, Vec::new()).expect_err("overflow");
    assert!(matches!(error, PdfError::Render(_)));
}

#[test]
fn pdf_error_display_is_informative() {
    let error = PdfError::PageOutOfRange {
        index: 3,
        page_count: 2,
    };
    let message = error.to_string();
    assert!(message.contains('3'));
    assert!(message.contains('2'));

    assert!(PdfError::Io("permesso negato".into())
        .to_string()
        .contains("permesso negato"));
}

struct MockPdf {
    pages: usize,
    size: (f64, f64),
}

impl PdfEngine for MockPdf {
    fn page_count(&self, _source: &Path) -> Result<usize, PdfError> {
        Ok(self.pages)
    }

    fn page_size_pt(&self, _source: &Path, page_index: usize) -> Result<(f64, f64), PdfError> {
        if page_index >= self.pages {
            return Err(PdfError::PageOutOfRange {
                index: page_index,
                page_count: self.pages,
            });
        }
        Ok(self.size)
    }

    fn render_page_rgba(
        &self,
        _source: &Path,
        page_index: usize,
        scale: f64,
    ) -> Result<RasterImage, PdfError> {
        if page_index >= self.pages {
            return Err(PdfError::PageOutOfRange {
                index: page_index,
                page_count: self.pages,
            });
        }
        if !scale.is_finite() || scale <= 0.0 {
            return Err(PdfError::Render("scala non valida".to_string()));
        }
        let width = (self.size.0 * scale).round() as u32;
        let height = (self.size.1 * scale).round() as u32;
        RasterImage::from_rgba(width, height, vec![0; width as usize * height as usize * 4])
    }
}

#[test]
fn pdf_engine_contract_can_be_mocked() {
    let engine = MockPdf {
        pages: 2,
        size: (100.0, 50.0),
    };
    let source = Path::new("/tmp/lezione.pdf");

    assert_eq!(engine.page_count(source).expect("pagine"), 2);
    assert_eq!(engine.page_size_pt(source, 1).expect("size"), (100.0, 50.0));

    let raster = engine.render_page_rgba(source, 0, 2.0).expect("raster");
    assert_eq!(raster.width, 200);
    assert_eq!(raster.height, 100);
    assert_eq!(raster.rgba.len(), 200 * 100 * 4);

    assert!(matches!(
        engine.page_size_pt(source, 5),
        Err(PdfError::PageOutOfRange { .. })
    ));
    assert!(matches!(
        engine.render_page_rgba(source, 0, f64::NAN),
        Err(PdfError::Render(_))
    ));
}
