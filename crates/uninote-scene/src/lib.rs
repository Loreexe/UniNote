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

pub use display_list::{build_scene, SceneItem, SceneItemKind, SceneMeta};
pub use hit::pick_topmost_at;
