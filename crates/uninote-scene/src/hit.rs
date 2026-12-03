//! Hit-testing di base indipendente dalla piattaforma.
//!
//! Il test opera sui bounding box degli elementi, non sulla geometria fine del tratto:
//! la verifica analitica (punti campionati, fette di gomma, poligoni di lazo) resta nei
//! motori `uninote-stroke` e viene applicata dai tool dopo il pre-filtro spaziale.

use uninote_core::model::{Document, Item};

use crate::display_list::resolve_item;

/// Restituisce l'elemento più in alto (z-index maggiore) il cui bounding box contiene
/// il punto, oppure `None`.
///
/// Il punto è espresso in coordinate documento, le stesse usate da `Item::bounding_box`.
pub fn pick_topmost_at(document: &Document, page_index: usize, point: (f64, f64)) -> Option<&Item> {
    if !point.0.is_finite() || !point.1.is_finite() {
        return None;
    }

    let page = document.pages.get(page_index)?;

    if page.spatial_index.is_empty() && !page.items.is_empty() {
        return page
            .items
            .iter()
            .filter(|item| bbox_contains(item, point))
            .max_by_key(|item| (item.z_index, item.id));
    }

    let candidates = page
        .spatial_index
        .locate_in_envelope(point.0, point.1, point.0, point.1);

    // L'indice restituisce ordine crescente: il primo match partendo dal fondo è il topmost.
    candidates
        .iter()
        .rev()
        .filter_map(|spatial| resolve_item(page, spatial))
        .find(|item| bbox_contains(item, point))
}

#[inline]
fn bbox_contains(item: &Item, point: (f64, f64)) -> bool {
    item.bounding_box()
        .map(|bbox| bbox.contains_point(point.0, point.1))
        .unwrap_or(false)
}
