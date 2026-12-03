//! Modulo Core di UniNote: modello del documento, pagine, coordinate e comandi.

pub mod command;
pub mod coordinates;
#[cfg(feature = "academic-dataset")]
pub mod dataset;
pub mod model;
pub mod platform;
pub mod spatial;

pub use command::{CommandHistory, DocCommand};
pub use coordinates::{Point2D, Rect2D, Viewport, PAGE_GAP_PT, PAGE_TOP_MARGIN_PT};
#[cfg(feature = "academic-dataset")]
pub use dataset::{
    AcademicDatasetGenerator, AcademicScale, DeterministicPrng, DEFAULT_ACADEMIC_SEED,
};
pub use model::{
    Document, DocumentFormat, ImageItem, Item, ItemId, ItemKind, Page, PageBackground, TextItem,
    TextLayer, A4_HEIGHT_PT, A4_WIDTH_PT,
};
pub use platform::{
    PathsProvider, PdfEngine, PdfError, RasterImage, StaticPaths, TextMeasurement, TextMeasurer,
};
pub use spatial::{PageSpatialIndex, SpatialItem};
