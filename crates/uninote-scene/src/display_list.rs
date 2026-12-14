//! Costruzione della display list visibile per una pagina.
//!
//! La display list contiene riferimenti agli elementi del documento, già filtrati per
//! viewport e ordinati secondo il Painter's Algorithm `(z_index, item_id)`. Nessuna
//! allocazione di geometria: i renderer riusano i dati (`cached_bezier`, bbox) del modello.

use std::cell::RefCell;
use std::collections::HashMap;

use uninote_core::coordinates::{PAGE_GAP_PT, PAGE_TOP_MARGIN_PT};
use uninote_core::model::{Document, ImageItem, Item, ItemId, Page, TextItem, TextLayer};
use uninote_core::spatial::{rect_to_aabb, SpatialItem};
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

    /// Bounding box normalizzato dell'elemento in coordinate documento, se calcolabile.
    #[inline]
    pub fn bounds(&self) -> Option<Rect> {
        match self.kind {
            SceneItemKind::Stroke(stroke) => stroke.bounding_box().map(|b| b.normalized()),
            SceneItemKind::Image(image) => Some(image.bbox.normalized()),
            SceneItemKind::Text(text) => Some(text.bbox.normalized()),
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
    /// Numero totale di elementi renderizzabili presenti nella pagina.
    pub total_items: usize,
    /// Numero di elementi inclusi nella display list.
    pub visible_items: usize,
}

impl SceneMeta {
    /// Percentuale di elementi scartati dal culling (0.0 se la pagina è vuota).
    ///
    /// Il valore è sempre compreso in `[0.0, 1.0]`, anche in presenza di indici
    /// spaziali stale o duplicati.
    #[inline]
    pub fn culled_ratio(&self) -> f64 {
        if self.total_items == 0 {
            0.0
        } else {
            (1.0 - (self.visible_items as f64 / self.total_items as f64)).clamp(0.0, 1.0)
        }
    }
}

thread_local! {
    static SCRATCH_ITEM_MAP: RefCell<HashMap<ItemId, usize>> = RefCell::new(HashMap::new());
    static SCRATCH_SPATIAL: RefCell<Vec<SpatialItem>> =
        const { RefCell::new(Vec::new()) };
}

/// Lookup da `ItemId` a elemento della pagina.
///
/// Per pagine ordinate per `(z_index, item_id)` usa la ricerca binaria O(log N);
/// per pagine non ordinate costruisce una mappa O(N) una sola volta, evitando
/// il fallback lineare O(N) per ogni foglia dell'indice spaziale.
pub(crate) struct PageItemLookup<'a> {
    page: &'a Page,
    lazy_map: RefCell<Option<HashMap<ItemId, &'a Item>>>,
}

impl<'a> PageItemLookup<'a> {
    pub(crate) fn new(page: &'a Page) -> Self {
        Self {
            page,
            lazy_map: RefCell::new(None),
        }
    }

    #[inline]
    pub(crate) fn resolve(&self, spatial: &SpatialItem) -> Option<&'a Item> {
        // Fast path O(log N) per pagine ordinate per (z_index, item_id): nessuna scansione O(N)
        // né allocazione a ogni query di selezione/hit-test.
        if let Ok(idx) = self
            .page
            .items
            .binary_search_by_key(&(spatial.z_index, spatial.item_id), |it| {
                (it.z_index, it.id)
            })
        {
            let item = &self.page.items[idx];
            if item.id == spatial.item_id {
                return Some(item);
            }
        }

        // Fallback lazy per pagine non ordinate o con z-index stale: mappa costruita una
        // sola volta per istanza di lookup (una per operazione, non per singolo candidato).
        let mut slot = self.lazy_map.borrow_mut();
        if slot.is_none() {
            let mut map = HashMap::with_capacity(self.page.items.len());
            for item in &self.page.items {
                map.entry(item.id).or_insert(item);
            }
            *slot = Some(map);
        }
        slot.as_ref().and_then(|m| m.get(&spatial.item_id).copied())
    }
}

/// Verifica rapida di coerenza tra indice spaziale e lista elementi della pagina.
///
/// Il conteggio dei nodi deve combaciare con gli elementi: un indice vuoto o incompleto
/// (es. item inseriti direttamente in `page.items` senza aggiornare l'indice) fa ricadere
/// sul fallback lineare. Le mutazioni tramite `Page::item_mut` aggiornano l'indice al Drop.
pub(crate) fn spatial_index_is_usable(page: &Page) -> bool {
    !page.spatial_index.is_empty() && page.spatial_index.len() == page.items.len()
}

/// Esegue `f` sui candidati spaziali ordine stabile `(z_index, item_id)` che
/// intersecano `query`, riusando un buffer thread-local (nessuna allocazione
/// per chiamata dopo il primo utilizzo).
pub(crate) fn with_spatial_candidates<R>(
    page: &Page,
    query: Rect,
    use_index: bool,
    f: impl FnOnce(&[SpatialItem]) -> R,
) -> R {
    let query = query.normalized();
    SCRATCH_SPATIAL.with(|cell| {
        let mut buf = cell.borrow_mut();
        buf.clear();
        if use_index {
            let envelope = rect_to_aabb(&query);
            buf.extend(
                page.spatial_index
                    .tree()
                    .locate_in_envelope_intersecting(envelope)
                    .copied(),
            );
        } else {
            for item in &page.items {
                if let Some(bbox) = item.bounding_box() {
                    let bbox = bbox.normalized();
                    if intersects(bbox, query) {
                        buf.push(SpatialItem::from_rect(item.id, item.z_index, &bbox));
                    }
                }
            }
        }
        // Ordinamento stabile per garantire ordine deterministico anche con chiavi duplicate.
        buf.sort_by_key(|it| (it.z_index, it.item_id));
        f(&buf)
    })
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

    let use_index = spatial_index_is_usable(page);
    let lookup = PageItemLookup::new(page);

    with_spatial_candidates(page, clip, use_index, |candidates| {
        for spatial in candidates {
            let Some(item) = lookup.resolve(spatial) else {
                continue;
            };
            // Con indice popolato il clamp a ±1e12 può produrre falsi candidati:
            // verifica sempre l'intersezione reale bbox/clip (e normalizza la bbox).
            let Some(bbox) = item.bounding_box() else {
                continue;
            };
            if !intersects(bbox.normalized(), clip) {
                continue;
            }
            // Deduplica eventuali foglie duplicate consecutive dello stesso elemento.
            if out
                .last()
                .is_some_and(|last| last.id == item.id && last.z_index == item.z_index)
            {
                continue;
            }
            out.push(scene_item(item, page_index));
        }
    });

    let total_items = page
        .items
        .iter()
        .filter(|item| item.bounding_box().is_some())
        .count();

    Some(SceneMeta {
        page_index,
        page_bounds,
        total_items,
        visible_items: out.len(),
    })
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

    // Calcola il bordo superiore con altezze sanificate: una pagina precedente con
    // altezza infinita/non finita non deve propagare `inf`/`NaN` alle pagine successive.
    let mut top = PAGE_TOP_MARGIN_PT;
    for prev in document.pages.iter().take(page_index) {
        let h = if prev.height.is_finite() && prev.height > 0.0 {
            prev.height
        } else {
            0.0
        };
        top += h + PAGE_GAP_PT;
    }

    // La lavagna infinita accetta coordinate negative: ogni asse infinito viene esteso
    // separatamente a ±∞, anche quando solo una dimensione è infinita.
    let (min_x, max_x) = if page.width.is_infinite() {
        (f64::NEG_INFINITY, f64::INFINITY)
    } else {
        let w = if page.width.is_finite() {
            page.width.max(0.0)
        } else {
            0.0
        };
        (0.0, w)
    };
    let (min_y, max_y) = if page.height.is_infinite() {
        (f64::NEG_INFINITY, f64::INFINITY)
    } else {
        let h = if page.height.is_finite() {
            page.height.max(0.0)
        } else {
            0.0
        };
        (top, top + h)
    };
    Some(Rect::new(min_x, min_y, max_x, max_y))
}

fn intersect(a: Rect, b: Rect) -> Option<Rect> {
    let a = a.normalized();
    let b = b.normalized();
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

#[inline]
fn intersects(a: Rect, b: Rect) -> bool {
    let a = a.normalized();
    let b = b.normalized();
    a.min_x <= b.max_x && a.max_x >= b.min_x && a.min_y <= b.max_y && a.max_y >= b.min_y
}
