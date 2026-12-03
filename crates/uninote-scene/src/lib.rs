//! Display list indipendente dalla piattaforma per il rendering di UniNote.
//!
//! Il crate non dipende da GTK, Cairo, Pango o Poppler: descrive *cosa* deve essere
//! disegnato (elementi visibili, ordine pittorico, limiti della pagina) lasciando ai
//! renderer di piattaforma (Cairo su desktop, Skia/front-buffered su Android) il compito
//! di tradurlo in comandi grafici.
//!
//! Le coordinate degli elementi sono in punti del documento (come nel modello
//! `uninote-core`), non in coordinate di pagina o di schermo.

#![forbid(unsafe_code)]

pub mod display_list;
pub mod hit;
pub mod selection;

pub use display_list::{build_scene, SceneItem, SceneItemKind, SceneMeta};
pub use hit::pick_topmost_at;
pub use selection::{
    compute_scale_factors, compute_text_reflow_bbox, handle_resizes_text_width,
    is_image_selected_by_lasso, is_image_selected_by_rect, is_rect_selected_by_lasso,
    is_rect_selected_by_rect, AppSelectionEngine, HandleId, SelectionDragKind,
    SelectionHitTestResult,
};
