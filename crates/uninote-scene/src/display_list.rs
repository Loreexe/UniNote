//! Costruzione della display list visibile per una pagina.
//!
//! La display list contiene riferimenti agli elementi del documento, già filtrati per
//! viewport e ordinati secondo il Painter's Algorithm `(z_index, item_id)`. Nessuna
//! allocazione di geometria: i renderer riusano i dati (`cached_bezier`, bbox) del modello.

use uninote_core::model::{Document, ImageItem, Item, ItemId, Page, TextItem, TextLayer};
use uninote_core::spatial::SpatialItem;
use uninote_stroke::{Rect, Stroke};

/// Riferimento a un elemento visibile nella scena.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SceneItem<'a> {
    /// Identificativo dell'elemento nel documento.
    pub id: ItemId,
    /// Profondità pittorica crescente (il valore più alto è disegnato sopra).
    pub z_index: u64,
    /// Indice della pagina a cui appartiene l'elemento.
    pub page_index: usize,
    /// Contenuto tipizzato, in prestito dal documento.
    pub kind: SceneItemKind<'a>,
}

/// Contenuto di un elemento della scena.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum SceneItemKind<'a> {
    Stroke(&'a Stroke),
    Image(&'a ImageItem),
    Text(&'a TextItem),
}

impl<'a> SceneItem<'a> {
    /// Restituisce `true` se l'elemento è testo sul layer di fondo (Underlay).
    #[inline]
    pub fn is_text_underlay(&self) -> bool {
        matches!(self.kind, SceneItemKind::Text(t) if t.layer == TextLayer::Underlay)
    }

    /// Bounding box dell'elemento in coordinate documento, se calcolabile.
    #[inline]
    pub fn bounds(&self) -> Option<Rect> {
        match self.kind {
            SceneItemKind::Stroke(stroke) => stroke.bounding_box(),
            SceneItemKind::Image(image) => Some(image.bbox),
            SceneItemKind::Text(text) => Some(text.bbox),
        }
    }
}

/// Metadati della scena costruita, utili per telemetria e culling.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SceneMeta {
    /// Indice della pagina renderizzata.
    pub page_index: usize,
    /// Rettangolo della pagina in coordinate documento (può essere infinito in lavagna).
    pub page_bounds: Rect,
    /// Numero totale di elementi presenti nella pagina.
    pub total_items: usize,
    /// Numero di elementi inclusi nella display list.
    pub visible_items: usize,
}

impl SceneMeta {
    /// Percentuale di elementi scartati dal culling (0.0 se la pagina è vuota).
    #[inline]
    pub fn culled_ratio(&self) -> f64 {
        if self.total_items == 0 {
            0.0
        } else {
            1.0 - (self.visible_items as f64 / self.total_items as f64)
        }
    }
}

/// Costruisce la display list della pagina `page_index` per il rettangolo visibile
/// `visible_doc_rect` (coordinate documento).
///
/// Il buffer `out` viene svuotato e riempito; riusarlo tra frame evita allocazioni.
/// Restituisce `None` se la pagina non esiste o se il rettangolo visibile non interseca
/// la pagina.
pub fn build_scene<'a>(
    document: &'a Document,
    page_index: usize,
    visible_doc_rect: Rect,
    out: &mut Vec<SceneItem<'a>>,
) -> Option<SceneMeta> {
    out.clear();

    let page = document.pages.get(page_index)?;
    let page_bounds = page_bounds(document, page_index)?;
    let clip = intersect(page_bounds, visible_doc_rect)?;

    let mut spatial_items = if page.spatial_index.is_empty() && !page.items.is_empty() {
        fallback_spatial_items(page, clip)
    } else {
        page.spatial_index
            .locate_in_envelope(clip.min_x, clip.min_y, clip.max_x, clip.max_y)
    };

    // L'indice spaziale restituisce già l'ordine `(z_index, item_id)`; il fallback
    // replica lo stesso ordinamento per garantire un output identico.
    if page.spatial_index.is_empty() && !page.items.is_empty() {
        spatial_items.sort_unstable_by_key(|it| (it.z_index, it.item_id));
    }

    for spatial in &spatial_items {
        if let Some(item) = resolve_item(page, spatial) {
            out.push(scene_item(item, page_index));
        }
    }

    Some(SceneMeta {
        page_index,
        page_bounds,
        total_items: page.items.len(),
        visible_items: out.len(),
    })
}

/// Risolve l'elemento della pagina corrispondente a una foglia dell'indice spaziale.
///
/// Normalmente `page.items` è ordinato per `(z_index, item_id)` e la ricerca binaria è
/// O(log N); il fallback lineare copre documenti caricati o modificati fuori ordine.
#[inline]
pub(crate) fn resolve_item<'a>(page: &'a Page, spatial: &SpatialItem) -> Option<&'a Item> {
    page.items
        .binary_search_by_key(&(spatial.z_index, spatial.item_id), |it| {
            (it.z_index, it.id)
        })
        .ok()
        .map(|idx| &page.items[idx])
        .or_else(|| page.items.iter().find(|it| it.id == spatial.item_id))
}

fn scene_item<'a>(item: &'a Item, page_index: usize) -> SceneItem<'a> {
    let kind = match &item.kind {
        uninote_core::model::ItemKind::Stroke(stroke) => SceneItemKind::Stroke(stroke),
        uninote_core::model::ItemKind::Image(image) => SceneItemKind::Image(image),
        uninote_core::model::ItemKind::Text(text) => SceneItemKind::Text(text),
    };
    SceneItem {
        id: item.id,
        z_index: item.z_index,
        page_index,
        kind,
    }
}

fn page_bounds(document: &Document, page_index: usize) -> Option<Rect> {
    let page = document.pages.get(page_index)?;
    // La lavagna infinita accetta coordinate negative: il modello la rappresenta con
    // dimensioni infinite a partire da (0, 0), quindi qui l'inviluppo va esteso a ±∞.
    if page.width.is_infinite() && page.height.is_infinite() {
        return Some(Rect::new(
            f64::NEG_INFINITY,
            f64::NEG_INFINITY,
            f64::INFINITY,
            f64::INFINITY,
        ));
    }
    let rect = document.page_rect(page_index)?;
    Some(Rect::new(
        rect.x,
        rect.y,
        rect.x + rect.width,
        rect.y + rect.height,
    ))
}

fn intersect(a: Rect, b: Rect) -> Option<Rect> {
    let min_x = a.min_x.max(b.min_x);
    let min_y = a.min_y.max(b.min_y);
    let max_x = a.max_x.min(b.max_x);
    let max_y = a.max_y.min(b.max_y);
    if min_x <= max_x && min_y <= max_y {
        Some(Rect::new(min_x, min_y, max_x, max_y))
    } else {
        None
    }
}

fn fallback_spatial_items(page: &Page, clip: Rect) -> Vec<SpatialItem> {
    page.items
        .iter()
        .filter_map(|item| {
            let bbox = item.bounding_box()?;
            if intersects(bbox, clip) {
                Some(SpatialItem::from_rect(item.id, item.z_index, &bbox))
            } else {
                None
            }
        })
        .collect()
}

#[inline]
fn intersects(a: Rect, b: Rect) -> bool {
    a.min_x <= b.max_x && a.max_x >= b.min_x && a.min_y <= b.max_y && a.max_y >= b.min_y
}
