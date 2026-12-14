use crate::model::{Document, ImageItem, Item, ItemId, ItemKind, Page, PageBackground};
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use uninote_stroke::{Rect, Stroke};
use uuid::Uuid;

/// Soglia minima per i fattori di scala di `TransformItems` (stessa guardia in apply e revert).
const TRANSFORM_SCALE_EPS: f64 = 1e-9;

fn rect_is_finite(rect: Rect) -> bool {
    rect.min_x.is_finite()
        && rect.min_y.is_finite()
        && rect.max_x.is_finite()
        && rect.max_y.is_finite()
}

fn item_geometry_is_finite(item: &Item) -> bool {
    match &item.kind {
        ItemKind::Stroke(stroke) => {
            if !stroke.style.base_width.is_finite()
                || !stroke
                    .points
                    .iter()
                    .all(|p| p.x.is_finite() && p.y.is_finite() && p.width.is_finite())
                || !stroke
                    .raw_samples
                    .iter()
                    .all(|s| s.position.0.is_finite() && s.position.1.is_finite())
                || !stroke.cached_bezier.iter().all(|seg| {
                    seg.p0.0.is_finite()
                        && seg.p0.1.is_finite()
                        && seg.cp1.0.is_finite()
                        && seg.cp1.1.is_finite()
                        && seg.cp2.0.is_finite()
                        && seg.cp2.1.is_finite()
                        && seg.p1.0.is_finite()
                        && seg.p1.1.is_finite()
                        && seg.width0.is_finite()
                        && seg.width1.is_finite()
                })
            {
                return false;
            }
            if let Some(bbox) = stroke.cached_bbox {
                if !rect_is_finite(bbox) {
                    return false;
                }
            }
            match stroke.bounding_box() {
                Some(bbox) => rect_is_finite(bbox),
                None => true,
            }
        }
        ItemKind::Image(image) => rect_is_finite(image.bbox),
        ItemKind::Text(text) => rect_is_finite(text.bbox) && text.font_size.is_finite(),
    }
}

fn transform_params_valid(
    origin_x: f64,
    origin_y: f64,
    scale_x: f64,
    scale_y: f64,
    rotation_rad: f64,
    item_ids: &[ItemId],
) -> bool {
    origin_x.is_finite()
        && origin_y.is_finite()
        && scale_x.is_finite()
        && scale_y.is_finite()
        && rotation_rad.is_finite()
        && !item_ids.is_empty()
        && scale_x.abs() >= TRANSFORM_SCALE_EPS
        && scale_y.abs() >= TRANSFORM_SCALE_EPS
}

fn apply_geometry_transform(
    item: &mut Item,
    scale_x: f64,
    scale_y: f64,
    origin_x: f64,
    origin_y: f64,
    rotation_rad: f64,
) {
    match &mut item.kind {
        ItemKind::Stroke(stroke) => {
            if (scale_x - 1.0).abs() > TRANSFORM_SCALE_EPS
                || (scale_y - 1.0).abs() > TRANSFORM_SCALE_EPS
            {
                stroke.scale(scale_x, scale_y, origin_x, origin_y);
            }
            if rotation_rad.abs() > TRANSFORM_SCALE_EPS {
                stroke.rotate(rotation_rad, origin_x, origin_y);
            }
        }
        ItemKind::Image(image) => {
            if (scale_x - 1.0).abs() > TRANSFORM_SCALE_EPS
                || (scale_y - 1.0).abs() > TRANSFORM_SCALE_EPS
            {
                image.scale(scale_x, scale_y, origin_x, origin_y);
            }
        }
        ItemKind::Text(text) => {
            if (scale_x - 1.0).abs() > TRANSFORM_SCALE_EPS
                || (scale_y - 1.0).abs() > TRANSFORM_SCALE_EPS
            {
                text.scale(scale_x, scale_y, origin_x, origin_y);
            }
        }
    }
}

fn revert_geometry_transform(
    item: &mut Item,
    scale_x: f64,
    scale_y: f64,
    origin_x: f64,
    origin_y: f64,
    rotation_rad: f64,
) {
    let inv_sx = 1.0 / scale_x;
    let inv_sy = 1.0 / scale_y;
    let inv_rot = -rotation_rad;

    match &mut item.kind {
        ItemKind::Stroke(stroke) => {
            // Inverti rotazione prima e poi scala
            if inv_rot.abs() > TRANSFORM_SCALE_EPS {
                stroke.rotate(inv_rot, origin_x, origin_y);
            }
            if (inv_sx - 1.0).abs() > TRANSFORM_SCALE_EPS
                || (inv_sy - 1.0).abs() > TRANSFORM_SCALE_EPS
            {
                stroke.scale(inv_sx, inv_sy, origin_x, origin_y);
            }
        }
        ItemKind::Image(image) => {
            if (inv_sx - 1.0).abs() > TRANSFORM_SCALE_EPS
                || (inv_sy - 1.0).abs() > TRANSFORM_SCALE_EPS
            {
                image.scale(inv_sx, inv_sy, origin_x, origin_y);
            }
        }
        ItemKind::Text(text) => {
            if (inv_sx - 1.0).abs() > TRANSFORM_SCALE_EPS
                || (inv_sy - 1.0).abs() > TRANSFORM_SCALE_EPS
            {
                text.scale(inv_sx, inv_sy, origin_x, origin_y);
            }
        }
    }
}

/// Comando reversibile sul documento UniNote.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum DocCommand {
    /// Aggiunta di un nuovo tratto a una pagina.
    AddStroke {
        page_id: Uuid,
        stroke: Stroke,
        #[serde(default)]
        item_id: Option<ItemId>,
    },
    /// Aggiunta di una nuova immagine a una pagina.
    AddImage { page_id: Uuid, item: Item },
    /// Aggiunta di una nuova casella di testo o formula matematica a una pagina.
    AddText { page_id: Uuid, item: Item },
    /// Modifica del contenuto testuale e bounding box di una casella di testo.
    EditText {
        page_id: Uuid,
        item_id: ItemId,
        old_text: String,
        new_text: String,
        old_bbox: uninote_stroke::Rect,
        new_bbox: uninote_stroke::Rect,
    },
    /// Cancellazione di uno o più elementi con preservazione per Undo.
    EraseItems {
        page_id: Uuid,
        erased_items: Vec<Item>,
    },
    /// Aggiunta di una nuova pagina in coda.
    AddPage { page: Page },
    /// Modifica del template di sfondo di una pagina.
    ChangeBackground {
        page_id: Uuid,
        old_bg: PageBackground,
        new_bg: PageBackground,
    },
    /// Spostamento relativo di uno o più elementi su una pagina.
    MoveItems {
        page_id: Uuid,
        item_ids: Vec<ItemId>,
        delta_x: f64,
        delta_y: f64,
    },
    /// Incolla di uno o più elementi su una pagina con preservazione R-Tree e z-index.
    PasteItems { page_id: Uuid, items: Vec<Item> },
    /// Trasformazione affine (scala e/o rotazione) di uno o più elementi attorno a un perno.
    TransformItems {
        page_id: Uuid,
        item_ids: Vec<ItemId>,
        origin_x: f64,
        origin_y: f64,
        scale_x: f64,
        scale_y: f64,
        rotation_rad: f64,
    },
    /// Modifica di stile (colore e/o spessore base) di elementi con snapshot pre/post per Undo.
    ModifyItemsStyle {
        page_id: Uuid,
        items_style: Vec<(
            ItemId,
            uninote_stroke::StrokeStyle,
            uninote_stroke::StrokeStyle,
        )>,
    },
    /// Sostituzione atomica di un tratto originale con N frammenti (taglio analitico con gomma a segmento).
    SliceStroke {
        page_id: Uuid,
        original_stroke: Item,
        new_strokes: Vec<Item>,
    },
    /// Riordino atomico dello z-index di uno o più elementi con storico per Undo / Redo.
    ReorderItemsZIndex {
        page_id: Uuid,
        changes: Vec<(ItemId, u64, u64)>,
    },
    /// Esecuzione atomica raggruppata di più comandi (es. un intero gesto di cancellazione).
    Batch { commands: Vec<DocCommand> },
}

impl DocCommand {
    /// Costruisce un comando di aggiunta tratto; l'ItemId viene allocato alla prima esecuzione.
    pub fn add_stroke(page_id: Uuid, stroke: Stroke) -> Self {
        Self::AddStroke {
            page_id,
            stroke,
            item_id: None,
        }
    }

    /// Costruisce un comando di aggiunta immagine incapsulando direttamente l'Item.
    pub fn add_image(page_id: Uuid, item_id: ItemId, z_index: u64, mut image: ImageItem) -> Self {
        image.page_id = page_id;
        image.z_index = z_index as i64;
        Self::AddImage {
            page_id,
            item: Item::new_image(item_id, z_index, image),
        }
    }

    /// Costruisce un comando di aggiunta testo o formula incapsulando direttamente l'Item.
    pub fn add_text(
        page_id: Uuid,
        item_id: ItemId,
        z_index: u64,
        mut text: crate::model::TextItem,
    ) -> Self {
        text.page_id = page_id;
        text.z_index = z_index as i64;
        Self::AddText {
            page_id,
            item: Item::new_text(item_id, z_index, text),
        }
    }
}

/// Gestore della cronologia dei comandi per Undo / Redo e tracciamento delle revisioni monotone.
#[derive(Debug)]
pub struct CommandHistory {
    undo_stack: Vec<DocCommand>,
    redo_stack: Vec<DocCommand>,
    pub current_revision: u64,
    pub saved_revision: u64,
    pub max_depth: usize,
    next_item_id: u64,
    active_batch: Option<Vec<DocCommand>>,
}

impl Default for CommandHistory {
    fn default() -> Self {
        Self::new(100)
    }
}

impl CommandHistory {
    pub fn new(max_depth: usize) -> Self {
        Self::with_next_id(max_depth, 1)
    }

    pub fn with_next_id(max_depth: usize, next_id: u64) -> Self {
        Self {
            undo_stack: Vec::new(),
            redo_stack: Vec::new(),
            current_revision: 0,
            saved_revision: 0,
            max_depth,
            next_item_id: next_id.max(1),
            active_batch: None,
        }
    }

    pub fn next_item_id(&self) -> u64 {
        self.next_item_id
    }

    pub fn set_next_item_id(&mut self, next_id: u64) {
        self.next_item_id = next_id.max(1);
    }

    pub fn alloc_item_id(&mut self) -> u64 {
        let id = self.next_item_id;
        self.next_item_id += 1;
        id
    }

    pub fn can_undo(&self) -> bool {
        !self.undo_stack.is_empty()
    }

    pub fn can_redo(&self) -> bool {
        !self.redo_stack.is_empty()
    }

    pub fn is_dirty(&self) -> bool {
        self.current_revision != self.saved_revision
    }

    pub fn mark_saved(&mut self, revision: u64) {
        self.saved_revision = revision;
    }

    /// Ritorna true se un raggruppamento atomico di comandi è attualmente attivo.
    pub fn is_batch_active(&self) -> bool {
        self.active_batch.is_some()
    }

    /// Inizia un nuovo blocco di comandi raggruppati che verranno unificati in un unico step di Undo.
    pub fn begin_batch(&mut self) {
        if self.active_batch.is_none() {
            self.active_batch = Some(Vec::new());
        }
    }

    /// Conclude il blocco di comandi raggruppati e ne inserisce l'equivalente atomico nello stack di Undo.
    pub fn end_batch(&mut self) {
        if let Some(commands) = self.active_batch.take() {
            if commands.is_empty() {
                return;
            }
            let batch_cmd = if commands.len() == 1 {
                commands.into_iter().next().unwrap()
            } else {
                DocCommand::Batch { commands }
            };
            self.undo_stack.push(batch_cmd);
            self.redo_stack.clear();
            self.current_revision += 1;

            if self.undo_stack.len() > self.max_depth {
                self.undo_stack.remove(0);
            }
        }
    }

    /// Esegue un comando sul documento, aggiornando la cronologia e la revisione.
    /// Se un batch è attivo, il comando viene applicato immediatamente al documento live
    /// e accumulato nel batch in attesa di `end_batch()`.
    pub fn execute(&mut self, mut cmd: DocCommand, doc: &mut Document) {
        self.resolve_command_ids(&mut cmd);
        if !self.apply_command(&cmd, doc) {
            return;
        }
        if let Some(ref mut batch) = self.active_batch {
            batch.push(cmd);
        } else {
            self.undo_stack.push(cmd);
            self.redo_stack.clear();
            self.current_revision += 1;

            if self.undo_stack.len() > self.max_depth {
                self.undo_stack.remove(0);
            }
        }
    }

    /// Annulla l'ultimo comando eseguito (Undo).
    pub fn undo(&mut self, doc: &mut Document) -> bool {
        if self.active_batch.is_some() {
            self.end_batch();
        }
        if let Some(cmd) = self.undo_stack.pop() {
            if !self.revert_command(&cmd, doc) {
                self.undo_stack.push(cmd);
                return false;
            }
            self.redo_stack.push(cmd);
            self.current_revision += 1;
            true
        } else {
            false
        }
    }

    /// Ripristina l'ultimo comando annullato (Redo).
    pub fn redo(&mut self, doc: &mut Document) -> bool {
        if self.active_batch.is_some() {
            self.end_batch();
        }
        if let Some(cmd) = self.redo_stack.pop() {
            if !self.apply_command(&cmd, doc) {
                self.redo_stack.push(cmd);
                return false;
            }
            self.undo_stack.push(cmd);
            self.current_revision += 1;
            true
        } else {
            false
        }
    }

    /// Risolve una sola volta gli ItemId dei comandi che ne hanno bisogno, mutando il comando
    /// prima di salvarlo nello stack di Undo così che redo/undo riutilizzino lo stesso id.
    fn resolve_command_ids(&mut self, cmd: &mut DocCommand) {
        match cmd {
            DocCommand::AddStroke { item_id, .. } => {
                if let Some(id) = *item_id {
                    let next = id.saturating_add(1);
                    if next > self.next_item_id {
                        self.next_item_id = next;
                    }
                } else {
                    *item_id = Some(self.alloc_item_id());
                }
            }
            DocCommand::Batch { commands } => {
                for c in commands {
                    self.resolve_command_ids(c);
                }
            }
            _ => {}
        }
    }

    fn apply_command(&mut self, cmd: &DocCommand, doc: &mut Document) -> bool {
        match cmd {
            DocCommand::AddStroke {
                page_id,
                stroke,
                item_id,
            } => {
                if let (Some(item_id), Some(page)) = (item_id, doc.get_page_mut(*page_id)) {
                    let z_index = page.items.len() as u64 + 1;
                    let item = Item {
                        id: *item_id,
                        z_index,
                        kind: ItemKind::Stroke(stroke.clone()),
                    };
                    page.spatial_index.insert(&item);
                    page.items.push(item);
                }
                true
            }
            DocCommand::AddImage { page_id, item } => {
                if let Some(page) = doc.get_page_mut(*page_id) {
                    page.spatial_index.insert(item);
                    page.items.push(item.clone());
                }
                true
            }
            DocCommand::AddText { page_id, item } => {
                if let Some(page) = doc.get_page_mut(*page_id) {
                    page.spatial_index.insert(item);
                    page.items.push(item.clone());
                }
                true
            }
            DocCommand::EditText {
                page_id,
                item_id,
                new_text,
                new_bbox,
                ..
            } => {
                if let Some(page) = doc.get_page_mut(*page_id) {
                    if let Some(pos) = page.items.iter().position(|it| it.id == *item_id) {
                        if let Some(old_b) = page.items[pos].bounding_box() {
                            page.spatial_index.remove(*item_id, &old_b);
                        }
                        if let Some(text_item) = page.items[pos].as_text_mut() {
                            text_item.raw_text = new_text.clone();
                            text_item.bbox = *new_bbox;
                        }
                        page.spatial_index.insert(&page.items[pos]);
                    }
                }
                true
            }
            DocCommand::EraseItems {
                page_id,
                erased_items,
            } => {
                if let Some(page) = doc.get_page_mut(*page_id) {
                    let ids_to_remove: std::collections::HashSet<u64> =
                        erased_items.iter().map(|it| it.id).collect();
                    for it in erased_items {
                        page.spatial_index.remove_item(it);
                    }
                    page.items.retain(|it| !ids_to_remove.contains(&it.id));
                }
                true
            }
            DocCommand::AddPage { page } => {
                doc.pages.push(page.clone());
                true
            }
            DocCommand::ChangeBackground {
                page_id, new_bg, ..
            } => {
                if let Some(page) = doc.get_page_mut(*page_id) {
                    page.background = new_bg.clone();
                }
                true
            }
            DocCommand::MoveItems {
                page_id,
                item_ids,
                delta_x,
                delta_y,
            } => {
                if !delta_x.is_finite() || !delta_y.is_finite() || item_ids.is_empty() {
                    return true;
                }
                if let Some(page) = doc.get_page_mut(*page_id) {
                    let id_set: HashSet<ItemId> = item_ids.iter().copied().collect();
                    const REBUILD_THRESHOLD: usize = 250;
                    if item_ids.len() > REBUILD_THRESHOLD {
                        for item in &mut page.items {
                            if id_set.contains(&item.id) {
                                item.translate(*delta_x, *delta_y);
                            }
                        }
                        page.rebuild_spatial_index();
                    } else {
                        for item in &mut page.items {
                            if id_set.contains(&item.id) {
                                if let Some(old_bbox) = item.bounding_box() {
                                    page.spatial_index.remove(item.id, &old_bbox);
                                }
                                item.translate(*delta_x, *delta_y);
                                page.spatial_index.insert(item);
                            }
                        }
                    }
                }
                true
            }
            DocCommand::PasteItems { page_id, items } => {
                if let Some(page) = doc.get_page_mut(*page_id) {
                    for item in items {
                        page.spatial_index.insert(item);
                        page.items.push(item.clone());
                    }
                    page.items.sort_by_key(|it| it.z_index);
                }
                true
            }
            DocCommand::TransformItems {
                page_id,
                item_ids,
                origin_x,
                origin_y,
                scale_x,
                scale_y,
                rotation_rad,
            } => {
                if !transform_params_valid(
                    *origin_x,
                    *origin_y,
                    *scale_x,
                    *scale_y,
                    *rotation_rad,
                    item_ids,
                ) {
                    return false;
                }
                let page = match doc.get_page_mut(*page_id) {
                    Some(page) => page,
                    None => return true,
                };
                let id_set: HashSet<ItemId> = item_ids.iter().copied().collect();

                // Calcola e valida tutte le trasformazioni prima di mutare il documento.
                let mut updates: Vec<(usize, Item)> = Vec::new();
                for (idx, item) in page.items.iter().enumerate() {
                    if !id_set.contains(&item.id) {
                        continue;
                    }
                    let mut transformed = item.clone();
                    apply_geometry_transform(
                        &mut transformed,
                        *scale_x,
                        *scale_y,
                        *origin_x,
                        *origin_y,
                        *rotation_rad,
                    );
                    if !item_geometry_is_finite(&transformed) {
                        return false;
                    }
                    updates.push((idx, transformed));
                }

                for (idx, transformed) in updates {
                    if let Some(old_bbox) = page.items[idx].bounding_box() {
                        page.spatial_index.remove(page.items[idx].id, &old_bbox);
                    }
                    page.items[idx] = transformed;
                    page.spatial_index.insert(&page.items[idx]);
                }
                true
            }
            DocCommand::ModifyItemsStyle {
                page_id,
                items_style,
            } => {
                if let Some(page) = doc.get_page_mut(*page_id) {
                    for (id, _old_style, new_style) in items_style {
                        if let Some(item) = page.items.iter_mut().find(|it| it.id == *id) {
                            let item_id = item.id;
                            if let Some(stroke) = item.as_stroke_mut() {
                                if let Some(old_bbox) = stroke.bounding_box() {
                                    page.spatial_index.remove(item_id, &old_bbox);
                                }
                                stroke.style = new_style.clone();
                                stroke.recompute_cache();
                                page.spatial_index.insert(item);
                            }
                        }
                    }
                }
                true
            }
            DocCommand::SliceStroke {
                page_id,
                original_stroke,
                new_strokes,
            } => {
                if let Some(page) = doc.get_page_mut(*page_id) {
                    // 1. Rimuove original_stroke dall'indice spaziale
                    page.spatial_index.remove_item(original_stroke);

                    // 2. Rimuove original_stroke da page.items preservando la posizione di inserimento
                    let orig_pos = page.items.iter().position(|it| it.id == original_stroke.id);
                    if let Some(pos) = orig_pos {
                        page.items.remove(pos);
                        // 3. Inserisce i nuovi frammenti nella pagina e nell'indice spaziale
                        for (idx, new_item) in new_strokes.iter().enumerate() {
                            page.spatial_index.insert(new_item);
                            page.items.insert(pos + idx, new_item.clone());
                        }
                    } else {
                        // Fallback difensivo nel caso improbabile in cui l'ID non sia all'indice previsto
                        page.items.retain(|it| it.id != original_stroke.id);
                        for new_item in new_strokes {
                            page.spatial_index.insert(new_item);
                            page.items.push(new_item.clone());
                        }
                        page.items.sort_by_key(|it| it.z_index);
                    }
                }
                true
            }
            DocCommand::ReorderItemsZIndex { page_id, changes } => {
                if let Some(page) = doc.get_page_mut(*page_id) {
                    let change_map: std::collections::HashMap<ItemId, u64> = changes
                        .iter()
                        .map(|&(id, _old_z, new_z)| (id, new_z))
                        .collect();
                    for item in &mut page.items {
                        if let Some(&new_z) = change_map.get(&item.id) {
                            item.z_index = new_z;
                            if let ItemKind::Image(ref mut img) = item.kind {
                                img.z_index = new_z as i64;
                            }
                        }
                    }
                    page.items.sort_by_key(|it| it.z_index);
                    page.rebuild_spatial_index();
                }
                true
            }
            DocCommand::Batch { commands } => {
                if commands.is_empty() {
                    return true;
                }
                // Applicazione atomica: se un sotto-comando fallisce ripristiniamo lo stato
                // precedente al batch per evitare applicazioni parziali incoerenti.
                let backup = doc.clone();
                for c in commands {
                    if !self.apply_command(c, doc) {
                        *doc = backup;
                        return false;
                    }
                }
                true
            }
        }
    }

    fn revert_command(&mut self, cmd: &DocCommand, doc: &mut Document) -> bool {
        match cmd {
            DocCommand::AddStroke {
                page_id, item_id, ..
            } => {
                if let (Some(item_id), Some(page)) = (item_id, doc.get_page_mut(*page_id)) {
                    if let Some(pos) = page.items.iter().position(|it| it.id == *item_id) {
                        let item = page.items.remove(pos);
                        page.spatial_index.remove_item(&item);
                    }
                }
                true
            }
            DocCommand::AddImage { page_id, item } => {
                if let Some(page) = doc.get_page_mut(*page_id) {
                    page.spatial_index.remove_item(item);
                    page.items.retain(|it| it.id != item.id);
                }
                true
            }
            DocCommand::AddText { page_id, item } => {
                if let Some(page) = doc.get_page_mut(*page_id) {
                    page.spatial_index.remove_item(item);
                    page.items.retain(|it| it.id != item.id);
                }
                true
            }
            DocCommand::EditText {
                page_id,
                item_id,
                old_text,
                old_bbox,
                ..
            } => {
                if let Some(page) = doc.get_page_mut(*page_id) {
                    if let Some(pos) = page.items.iter().position(|it| it.id == *item_id) {
                        if let Some(cur_b) = page.items[pos].bounding_box() {
                            page.spatial_index.remove(*item_id, &cur_b);
                        }
                        if let Some(text_item) = page.items[pos].as_text_mut() {
                            text_item.raw_text = old_text.clone();
                            text_item.bbox = *old_bbox;
                        }
                        page.spatial_index.insert(&page.items[pos]);
                    }
                }
                true
            }
            DocCommand::EraseItems {
                page_id,
                erased_items,
            } => {
                if let Some(page) = doc.get_page_mut(*page_id) {
                    for item in erased_items {
                        page.spatial_index.insert(item);
                        page.items.push(item.clone());
                    }
                    // Ripristina l'ordine corretto tramite z_index
                    page.items.sort_by_key(|it| it.z_index);
                }
                true
            }
            DocCommand::AddPage { page } => {
                doc.pages.retain(|p| p.id != page.id);
                true
            }
            DocCommand::ChangeBackground {
                page_id, old_bg, ..
            } => {
                if let Some(page) = doc.get_page_mut(*page_id) {
                    page.background = old_bg.clone();
                }
                true
            }
            DocCommand::MoveItems {
                page_id,
                item_ids,
                delta_x,
                delta_y,
            } => {
                if !delta_x.is_finite() || !delta_y.is_finite() || item_ids.is_empty() {
                    return true;
                }
                if let Some(page) = doc.get_page_mut(*page_id) {
                    let id_set: HashSet<ItemId> = item_ids.iter().copied().collect();
                    const REBUILD_THRESHOLD: usize = 250;
                    if item_ids.len() > REBUILD_THRESHOLD {
                        for item in &mut page.items {
                            if id_set.contains(&item.id) {
                                item.translate(-*delta_x, -*delta_y);
                            }
                        }
                        page.rebuild_spatial_index();
                    } else {
                        for item in &mut page.items {
                            if id_set.contains(&item.id) {
                                if let Some(cur_bbox) = item.bounding_box() {
                                    page.spatial_index.remove(item.id, &cur_bbox);
                                }
                                item.translate(-*delta_x, -*delta_y);
                                page.spatial_index.insert(item);
                            }
                        }
                    }
                }
                true
            }
            DocCommand::PasteItems { page_id, items } => {
                if let Some(page) = doc.get_page_mut(*page_id) {
                    let ids_to_remove: HashSet<u64> = items.iter().map(|it| it.id).collect();
                    for it in items {
                        page.spatial_index.remove_item(it);
                    }
                    page.items.retain(|it| !ids_to_remove.contains(&it.id));
                }
                true
            }
            DocCommand::TransformItems {
                page_id,
                item_ids,
                origin_x,
                origin_y,
                scale_x,
                scale_y,
                rotation_rad,
            } => {
                if !transform_params_valid(
                    *origin_x,
                    *origin_y,
                    *scale_x,
                    *scale_y,
                    *rotation_rad,
                    item_ids,
                ) {
                    return false;
                }
                let page = match doc.get_page_mut(*page_id) {
                    Some(page) => page,
                    None => return true,
                };
                let id_set: HashSet<ItemId> = item_ids.iter().copied().collect();

                let mut updates: Vec<(usize, Item)> = Vec::new();
                for (idx, item) in page.items.iter().enumerate() {
                    if !id_set.contains(&item.id) {
                        continue;
                    }
                    let mut reverted = item.clone();
                    revert_geometry_transform(
                        &mut reverted,
                        *scale_x,
                        *scale_y,
                        *origin_x,
                        *origin_y,
                        *rotation_rad,
                    );
                    if !item_geometry_is_finite(&reverted) {
                        return false;
                    }
                    updates.push((idx, reverted));
                }

                for (idx, reverted) in updates {
                    if let Some(cur_bbox) = page.items[idx].bounding_box() {
                        page.spatial_index.remove(page.items[idx].id, &cur_bbox);
                    }
                    page.items[idx] = reverted;
                    page.spatial_index.insert(&page.items[idx]);
                }
                true
            }
            DocCommand::ModifyItemsStyle {
                page_id,
                items_style,
            } => {
                if let Some(page) = doc.get_page_mut(*page_id) {
                    for (id, old_style, _new_style) in items_style {
                        if let Some(item) = page.items.iter_mut().find(|it| it.id == *id) {
                            let item_id = item.id;
                            if let Some(stroke) = item.as_stroke_mut() {
                                if let Some(cur_bbox) = stroke.bounding_box() {
                                    page.spatial_index.remove(item_id, &cur_bbox);
                                }
                                stroke.style = old_style.clone();
                                stroke.recompute_cache();
                                page.spatial_index.insert(item);
                            }
                        }
                    }
                }
                true
            }
            DocCommand::SliceStroke {
                page_id,
                original_stroke,
                new_strokes,
            } => {
                if let Some(page) = doc.get_page_mut(*page_id) {
                    // 1. Rimuove tutti i frammenti new_strokes dall'indice spaziale
                    for new_item in new_strokes {
                        page.spatial_index.remove_item(new_item);
                    }

                    // 2. Rimuove i frammenti da page.items, individuando la posizione del primo per il reinserimento in-place
                    let restore_pos = if !new_strokes.is_empty() {
                        page.items.iter().position(|it| it.id == new_strokes[0].id)
                    } else {
                        None
                    };

                    let new_ids: HashSet<u64> = new_strokes.iter().map(|it| it.id).collect();
                    page.items.retain(|it| !new_ids.contains(&it.id));

                    // 3. Ripristina original_stroke in page.items
                    if let Some(pos) = restore_pos {
                        page.items
                            .insert(pos.min(page.items.len()), original_stroke.clone());
                    } else {
                        // Caso cancellazione completa (new_strokes vuoto o non trovato): riordina per z_index
                        page.items.push(original_stroke.clone());
                        page.items.sort_by_key(|it| it.z_index);
                    }

                    // 4. Ripristina original_stroke nell'indice spaziale
                    page.spatial_index.insert(original_stroke);
                }
                true
            }
            DocCommand::ReorderItemsZIndex { page_id, changes } => {
                if let Some(page) = doc.get_page_mut(*page_id) {
                    let change_map: std::collections::HashMap<ItemId, u64> = changes
                        .iter()
                        .map(|&(id, old_z, _new_z)| (id, old_z))
                        .collect();
                    for item in &mut page.items {
                        if let Some(&old_z) = change_map.get(&item.id) {
                            item.z_index = old_z;
                            if let ItemKind::Image(ref mut img) = item.kind {
                                img.z_index = old_z as i64;
                            }
                        }
                    }
                    page.items.sort_by_key(|it| it.z_index);
                    page.rebuild_spatial_index();
                }
                true
            }
            DocCommand::Batch { commands } => {
                if commands.is_empty() {
                    return true;
                }
                let backup = doc.clone();
                for c in commands.iter().rev() {
                    if !self.revert_command(c, doc) {
                        *doc = backup;
                        return false;
                    }
                }
                true
            }
        }
    }
}
