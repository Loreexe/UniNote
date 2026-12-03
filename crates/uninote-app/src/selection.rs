//! Re-export del motore di selezione puro, spostato in `uninote-scene`.
//!
//! La logica (pre-filtro R-Tree, lazo, rettangolo, maniglie, reflow del testo) non
//! dipendeva da GTK: vive ora nel crate condiviso per poter essere riusata dal
//! front-end Android. Il percorso pubblico `uninote_app::selection::*` resta invariato.

pub use uninote_scene::selection::*;
