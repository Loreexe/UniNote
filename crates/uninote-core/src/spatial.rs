//! Motore di indicizzazione spaziale 2D basato su R*-tree per UniNote.
//!
//! Fornisce strutture leggere ad alte prestazioni per accelerare culling del viewport (120 FPS),
//! cancellazione con gomma (O(log N + K)) e pre-filtraggio per strumenti di selezione.

use crate::model::{Item, ItemId};
use rstar::{RTree, RTreeObject, AABB};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use uninote_stroke::Rect;

/// Converte un `Rect` di `uninote_stroke` in un `AABB<[f64; 2]>` di `rstar`.
/// Gestisce la normalizzazione e protegge da valori non finiti (NaN, Inf).
#[inline]
pub fn rect_to_aabb(rect: &Rect) -> AABB<[f64; 2]> {
    let norm = rect.normalized();
    let clamp_limit = 1e12;
    let min_x = if norm.min_x.is_finite() {
        norm.min_x.clamp(-clamp_limit, clamp_limit)
    } else {
        0.0
    };
    let min_y = if norm.min_y.is_finite() {
        norm.min_y.clamp(-clamp_limit, clamp_limit)
    } else {
        0.0
    };
    let max_x = if norm.max_x.is_finite() {
        norm.max_x.clamp(-clamp_limit, clamp_limit)
    } else {
        0.0
    };
    let max_y = if norm.max_y.is_finite() {
        norm.max_y.clamp(-clamp_limit, clamp_limit)
    } else {
        0.0
    };
    AABB::from_corners([min_x, min_y], [max_x, max_y])
}

/// Elemento leggero memorizzato nelle foglie dell'albero R*.
/// Occupa solo 48 byte ed implementa Copy per massimizzare la cache locality
/// e azzerare l'overhead di allocazione heap.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct SpatialItem {
    pub item_id: u64,
    pub z_index: u64,
    pub aabb: AABB<[f64; 2]>,
}

impl SpatialItem {
    /// Costruisce una nuova istanza di `SpatialItem` a partire dall'AABB specificato.
    #[inline]
    pub fn new(item_id: u64, z_index: u64, aabb: AABB<[f64; 2]>) -> Self {
        Self {
            item_id,
            z_index,
            aabb,
        }
    }

    /// Costruisce un `SpatialItem` a partire da un `Rect` delimitatore.
    #[inline]
    pub fn from_rect(item_id: u64, z_index: u64, bbox: &Rect) -> Self {
        Self {
            item_id,
            z_index,
            aabb: rect_to_aabb(bbox),
        }
    }
}

impl RTreeObject for SpatialItem {
    type Envelope = AABB<[f64; 2]>;

    #[inline]
    fn envelope(&self) -> Self::Envelope {
        self.aabb
    }
}

/// Indice spaziale 2D R*-Tree a livello di singola pagina per culling ed interrogazioni rapide.
#[derive(Debug, Clone)]
pub struct PageSpatialIndex {
    tree: RTree<SpatialItem>,
    /// Lookup esatto `ItemId -> SpatialItem` per rimozione O(1) e confronto O(N)
    /// senza scansioni lineari né allocazioni/ordinamenti.
    by_id: HashMap<ItemId, SpatialItem>,
}

impl PartialEq for PageSpatialIndex {
    fn eq(&self, other: &Self) -> bool {
        self.tree.size() == other.tree.size() && self.by_id == other.by_id
    }
}

impl Default for PageSpatialIndex {
    fn default() -> Self {
        Self::empty()
    }
}

impl PageSpatialIndex {
    /// Crea un indice spaziale vuoto.
    pub fn empty() -> Self {
        Self {
            tree: RTree::new(),
            by_id: HashMap::new(),
        }
    }

    /// Costruisce l'indice bilanciato ottimale tramite algoritmo OMT (Overlap-Minimizing Top-Down)
    /// su tutti gli elementi della pagina aventi un bounding box calcolabile.
    pub fn bulk_load(items: &[Item]) -> Self {
        let mut entries = Vec::with_capacity(items.len());
        let mut by_id = HashMap::with_capacity(items.len());
        for item in items {
            if let Some(bbox) = item.bounding_box() {
                let entry = SpatialItem::from_rect(item.id, item.z_index, &bbox);
                entries.push(entry);
                by_id.insert(item.id, entry);
            }
        }
        Self {
            tree: RTree::bulk_load(entries),
            by_id,
        }
    }

    /// Inserisce un elemento nell'indice spaziale in tempo O(log N).
    /// Se lo stesso `ItemId` è già indicizzato, la vecchia entry viene sostituita.
    pub fn insert(&mut self, item: &Item) {
        if let Some(bbox) = item.bounding_box() {
            if let Some(existing) = self.by_id.remove(&item.id) {
                self.tree.remove(&existing);
            }
            let entry = SpatialItem::from_rect(item.id, item.z_index, &bbox);
            self.tree.insert(entry);
            self.by_id.insert(item.id, entry);
        }
    }

    /// Rimuove un elemento dall'indice spaziale identificato da `item_id`.
    /// Il parametro `bbox` è mantenuto per compatibilità API, ma la rimozione è
    /// basata sulla mappa esatta per `ItemId` (O(log N), indipendente da bbox stantii).
    pub fn remove(&mut self, item_id: u64, _bbox: &Rect) -> bool {
        self.remove_by_id(item_id)
    }

    /// Rimuove un elemento dall'indice in base al solo `ItemId`.
    pub fn remove_by_id(&mut self, item_id: u64) -> bool {
        if let Some(target_item) = self.by_id.remove(&item_id) {
            self.tree.remove(&target_item).is_some()
        } else {
            false
        }
    }

    /// Rimuove un `Item` dall'indice spaziale. Funziona anche se il bounding box
    /// corrente è `None` o diverso da quello indicizzato.
    pub fn remove_item(&mut self, item: &Item) -> bool {
        self.remove_by_id(item.id)
    }

    /// Query spaziale su un inviluppo rettangolare (min_x, min_y, max_x, max_y).
    /// Restituisce tutti gli elementi intersecanti ordinati rigorosamente per `z_index` crescente,
    /// garantendo il corretto ordine pittorico naturale durante il rendering.
    pub fn locate_in_envelope(
        &self,
        min_x: f64,
        min_y: f64,
        max_x: f64,
        max_y: f64,
    ) -> Vec<SpatialItem> {
        let clamp_limit = 1e12;
        let x1 = if min_x.is_nan() {
            -clamp_limit
        } else {
            min_x.clamp(-clamp_limit, clamp_limit)
        };
        let x2 = if max_x.is_nan() {
            clamp_limit
        } else {
            max_x.clamp(-clamp_limit, clamp_limit)
        };
        let y1 = if min_y.is_nan() {
            -clamp_limit
        } else {
            min_y.clamp(-clamp_limit, clamp_limit)
        };
        let y2 = if max_y.is_nan() {
            clamp_limit
        } else {
            max_y.clamp(-clamp_limit, clamp_limit)
        };

        let env_min_x = x1.min(x2);
        let env_max_x = x1.max(x2);
        let env_min_y = y1.min(y2);
        let env_max_y = y1.max(y2);

        let envelope = AABB::from_corners([env_min_x, env_min_y], [env_max_x, env_max_y]);
        let mut results: Vec<SpatialItem> = self
            .tree
            .locate_in_envelope_intersecting(envelope)
            .copied()
            .collect();
        results.sort_unstable_by_key(|it| (it.z_index, it.item_id));
        results
    }

    /// Restituisce il numero di elementi indicizzati nell'albero R*.
    #[inline]
    pub fn len(&self) -> usize {
        self.tree.size()
    }

    /// Restituisce true se l'indice è vuoto.
    #[inline]
    pub fn is_empty(&self) -> bool {
        self.tree.size() == 0
    }

    /// Riferimento all'albero R* sottostante per ispezione o query avanzate.
    #[inline]
    pub fn tree(&self) -> &RTree<SpatialItem> {
        &self.tree
    }

    /// Svuota completamente l'indice spaziale.
    pub fn clear(&mut self) {
        self.tree = RTree::new();
        self.by_id.clear();
    }
}
