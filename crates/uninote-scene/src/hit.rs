//! Hit-testing di base indipendente dalla piattaforma.
//!
//! Il test opera sui bounding box degli elementi, non sulla geometria fine del tratto:
//! la verifica analitica (punti campionati, fette di gomma, poligoni di lazo) resta nei
//! motori `uninote-stroke` e viene applicata dai tool dopo il pre-filtro spaziale.

use uninote_core::model::{Document, Item};
use uninote_core::spatial::rect_to_aabb;
use uninote_stroke::Rect;

use crate::display_list::{spatial_index_is_usable, PageItemLookup};

/// Restituisce l'elemento più in alto (z-index maggiore) il cui bounding box contiene
/// il punto, oppure `None`.
///
/// Il punto è espresso in coordinate documento, le stesse usate da `Item::bounding_box`.
pub fn pick_topmost_at(document: &Document, page_index: usize, point: (f64, f64)) -> Option<&Item> {
    if !point.0.is_finite() || !point.1.is_finite() {
        return None;
    }

    let page = document.pages.get(page_index)?;

    if !spatial_index_is_usable(page) {
        return page
            .items
            .iter()
            .filter(|item| bbox_contains(item, point))
            .max_by_key(|item| (item.z_index, item.id));
    }

    // Query diretta dell'albero senza allocare né ordinare i candidati: si tiene
    // il massimo `(z_index, item_id)` tra quelli che contengono davvero il punto.
    let lookup = PageItemLookup::new(page);
    let probe = Rect::new(point.0, point.1, point.0, point.1);
    let envelope = rect_to_aabb(&probe);
    let mut best: Option<&Item> = None;
    for spatial in page
        .spatial_index
        .tree()
        .locate_in_envelope_intersecting(envelope)
    {
        let Some(item) = lookup.resolve(spatial) else {
            continue;
        };
        if !bbox_contains(item, point) {
            continue;
        }
        let better = match best {
            Some(cur) => (item.z_index, item.id) > (cur.z_index, cur.id),
            None => true,
        };
        if better {
            best = Some(item);
        }
    }
    best
}

#[inline]
fn bbox_contains(item: &Item, point: (f64, f64)) -> bool {
    item.bounding_box()
        .map(|bbox| bbox.normalized().contains_point(point.0, point.1))
        .unwrap_or(false)
}
