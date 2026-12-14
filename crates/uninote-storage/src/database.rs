use crate::schema;
use rusqlite::types::ValueRef;
use rusqlite::{ffi, params, Connection, Error, Result, TransactionBehavior};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::fmt::Write as _;
use std::path::Path;
use uninote_core::{
    Document, DocumentFormat, ImageItem, Item, ItemKind, Page, PageBackground, TextItem,
};
use uninote_stroke::Stroke;
use uuid::Uuid;

/// Metadati serializzati in JSON per sfondi PDF salvati nella colonna `background_extra`.
///
/// `source_path` è una dipendenza esterna al file `.uninote`: i percorsi relativi vengono
/// risolti rispetto alla working directory al momento del salvataggio, mentre i percorsi
/// assoluti (inclusi quelli in stile Windows) sono preservati verbatim. Il backup portabile
/// copia il database SQLite ma non incorpora il contenuto del PDF esterno.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PdfPageStorageMeta {
    pub source_path: String,
    pub page_index: usize,
    pub original_width: f64,
    pub original_height: f64,
}

/// Metadati serializzati in JSON per sfondi a righe salvati nella colonna `background_extra`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
struct RuledPageStorageMeta {
    margin_left: f64,
}

#[derive(Debug, Clone, PartialEq)]
struct PageRow {
    id: String,
    page_index: i64,
    width: f64,
    height: f64,
    background_type: String,
    background_spacing: f64,
    background_extra: String,
}

#[derive(Debug, Clone, PartialEq)]
struct ItemRow {
    id: i64,
    page_id: String,
    z_index: i64,
    item_type: String,
    bounding_box: String,
    data_json: String,
}

struct RawPage {
    id: Uuid,
    index: usize,
    width: f64,
    height: f64,
    bg_type: String,
    bg_spacing: f64,
    bg_extra: String,
}

fn storage_error(message: impl Into<String>) -> Error {
    Error::SqliteFailure(ffi::Error::new(ffi::SQLITE_MISMATCH), Some(message.into()))
}

fn ensure_finite(value: f64, field: &str) -> Result<()> {
    if value.is_finite() {
        Ok(())
    } else {
        Err(storage_error(format!(
            "Valore non finito per {field}: {value}"
        )))
    }
}

fn validate_rect(rect: &uninote_stroke::Rect, prefix: &str) -> Result<()> {
    ensure_finite(rect.min_x, &format!("{prefix}.min_x"))?;
    ensure_finite(rect.min_y, &format!("{prefix}.min_y"))?;
    ensure_finite(rect.max_x, &format!("{prefix}.max_x"))?;
    ensure_finite(rect.max_y, &format!("{prefix}.max_y"))
}

fn validate_stroke(stroke: &Stroke) -> Result<()> {
    let prefix = format!("stroke {}", stroke.id);
    let color = [
        stroke.style.color.0,
        stroke.style.color.1,
        stroke.style.color.2,
        stroke.style.color.3,
    ];
    for (i, channel) in color.iter().enumerate() {
        ensure_finite(*channel, &format!("{prefix}.style.color[{i}]"))?;
    }
    ensure_finite(
        stroke.style.base_width,
        &format!("{prefix}.style.base_width"),
    )?;
    ensure_finite(
        stroke.style.min_width_factor,
        &format!("{prefix}.style.min_width_factor"),
    )?;
    ensure_finite(
        stroke.style.max_width_factor,
        &format!("{prefix}.style.max_width_factor"),
    )?;

    for (i, point) in stroke.points.iter().enumerate() {
        ensure_finite(point.x, &format!("{prefix}.points[{i}].x"))?;
        ensure_finite(point.y, &format!("{prefix}.points[{i}].y"))?;
        ensure_finite(point.pressure, &format!("{prefix}.points[{i}].pressure"))?;
        ensure_finite(point.width, &format!("{prefix}.points[{i}].width"))?;
    }

    for (i, sample) in stroke.raw_samples.iter().enumerate() {
        ensure_finite(
            sample.position.0,
            &format!("{prefix}.raw_samples[{i}].position.0"),
        )?;
        ensure_finite(
            sample.position.1,
            &format!("{prefix}.raw_samples[{i}].position.1"),
        )?;
        if let Some(pressure) = sample.pressure {
            ensure_finite(pressure, &format!("{prefix}.raw_samples[{i}].pressure"))?;
        }
        if let Some((tilt_x, tilt_y)) = sample.tilt {
            ensure_finite(tilt_x, &format!("{prefix}.raw_samples[{i}].tilt.0"))?;
            ensure_finite(tilt_y, &format!("{prefix}.raw_samples[{i}].tilt.1"))?;
        }
    }

    if let Some(bbox) = stroke.bounding_box() {
        validate_rect(&bbox, &format!("{prefix}.bounding_box"))?;
    }
    Ok(())
}

fn validate_image(image: &ImageItem) -> Result<()> {
    validate_rect(&image.bbox, "image.bbox")?;
    ensure_finite(image.opacity, "image.opacity")?;
    if image.asset_hash.trim().is_empty() {
        return Err(storage_error("Asset hash immagine vuoto"));
    }
    Ok(())
}

fn validate_text(text: &TextItem) -> Result<()> {
    validate_rect(&text.bbox, "text.bbox")?;
    ensure_finite(text.font_size, "text.font_size")?;
    for (i, channel) in text.text_color.iter().enumerate() {
        ensure_finite(*channel, &format!("text.text_color[{i}]"))?;
    }
    if let Some(fill) = text.background_fill {
        for (i, channel) in fill.iter().enumerate() {
            ensure_finite(*channel, &format!("text.background_fill[{i}]"))?;
        }
    }
    if let Some(border) = text.border_color {
        for (i, channel) in border.iter().enumerate() {
            ensure_finite(*channel, &format!("text.border_color[{i}]"))?;
        }
    }
    Ok(())
}

fn serialize_json_string<T: Serialize>(value: &T, context: &str) -> Result<String> {
    serde_json::to_string(value)
        .map_err(|e| storage_error(format!("Errore di serializzazione {context}: {e}")))
}

fn serialize_json_buf<T: Serialize>(buf: &mut Vec<u8>, value: &T, context: &str) -> Result<()> {
    buf.clear();
    serde_json::to_writer(&mut *buf, value)
        .map_err(|e| storage_error(format!("Errore di serializzazione {context}: {e}")))
}

fn looks_absolute_pdf_path(path: &str) -> bool {
    if Path::new(path).is_absolute() {
        return true;
    }
    let bytes = path.as_bytes();
    let windows_drive = bytes.len() >= 3
        && bytes[0].is_ascii_alphabetic()
        && bytes[1] == b':'
        && (bytes[2] == b'\\' || bytes[2] == b'/');
    windows_drive || path.starts_with("\\\\")
}

fn normalize_pdf_source_path(source_path: &str) -> Result<String> {
    if source_path.trim().is_empty() {
        return Err(storage_error("Percorso PDF vuoto"));
    }
    if source_path.contains('\0') {
        return Err(storage_error("Percorso PDF contiene un byte NUL"));
    }
    if looks_absolute_pdf_path(source_path) {
        return Ok(source_path.to_string());
    }
    let cwd = std::env::current_dir()
        .map_err(|e| storage_error(format!("Impossibile leggere la directory corrente: {e}")))?;
    Ok(cwd.join(source_path).to_string_lossy().into_owned())
}

fn normalize_uuid_or_deterministic(raw: &str) -> Uuid {
    Uuid::parse_str(raw).unwrap_or_else(|_| deterministic_uuid_from_str(raw))
}

/// UUID deterministico (FNV-1a a 128 bit) per identificativi legacy non canonici: evita
/// che caricamenti ripetuti dello stesso DB generino UUID casuali diversi.
fn deterministic_uuid_from_str(input: &str) -> Uuid {
    let mut h1: u64 = 0xcbf2_9ce4_8422_2325;
    let mut h2: u64 = 0x8422_2325_cbf2_9ce4;
    for &byte in input.as_bytes() {
        h1 ^= u64::from(byte);
        h1 = h1.wrapping_mul(0x0000_0100_0000_01b3);
        h2 = h2.wrapping_mul(0x0000_0100_0000_01b3);
        h2 ^= u64::from(byte).rotate_left(7);
    }
    let mut bytes = [0u8; 16];
    bytes[..8].copy_from_slice(&h1.to_be_bytes());
    bytes[8..].copy_from_slice(&h2.to_be_bytes());
    bytes[6] = (bytes[6] & 0x0f) | 0x50;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    Uuid::from_bytes(bytes)
}

pub struct DocumentStore {
    conn: Connection,
}

impl DocumentStore {
    pub fn open_or_create(path: &Path) -> Result<Self> {
        let mut conn = Connection::open(path)?;
        schema::initialize_schema(&mut conn)?;
        Ok(Self { conn })
    }

    pub fn open_in_memory() -> Result<Self> {
        let mut conn = Connection::open_in_memory()?;
        schema::initialize_schema(&mut conn)?;
        Ok(Self { conn })
    }

    pub fn connection(&self) -> &Connection {
        &self.conn
    }

    pub fn connection_mut(&mut self) -> &mut Connection {
        &mut self.conn
    }

    pub fn verify_integrity(&self) -> Result<bool> {
        let mut stmt = self.conn.prepare("PRAGMA integrity_check;")?;
        let result: String = stmt.query_row([], |row| row.get(0))?;
        Ok(result == "ok")
    }

    /// Salva un asset binario con deduplicazione automatica per contenuto.
    ///
    /// Un hash già presente con payload o MIME diversi viene rifiutato esplicitamente invece
    /// di essere ignorato silenziosamente.
    pub fn save_asset(&self, hash: &str, mime_type: &str, data: &[u8]) -> Result<()> {
        if hash.trim().is_empty() || hash.contains('\0') {
            return Err(storage_error("Hash asset non valido: vuoto o con byte NUL"));
        }
        if hash.chars().any(|c| c.is_control()) {
            return Err(storage_error(
                "Hash asset non valido: contiene caratteri di controllo",
            ));
        }
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs() as i64;
        let mut stmt = self.conn.prepare_cached(
            "INSERT OR IGNORE INTO assets (hash, mime_type, data, created_at) VALUES (?1, ?2, ?3, ?4)",
        )?;
        let inserted = stmt.execute(params![hash, mime_type, data, now])?;
        if inserted == 0 {
            let existing: Option<(String, i64)> = {
                let mut check = self
                    .conn
                    .prepare_cached("SELECT mime_type, (data = ?2) FROM assets WHERE hash = ?1")?;
                let mut rows = check.query(params![hash, data])?;
                if let Some(row) = rows.next()? {
                    let existing_mime: String = row.get(0)?;
                    let same_data: i64 = row.get(1)?;
                    Some((existing_mime, same_data))
                } else {
                    None
                }
            };
            match existing {
                Some((existing_mime, same_data))
                    if existing_mime == mime_type && same_data == 1 =>
                {
                    return Ok(());
                }
                Some((existing_mime, _)) => {
                    return Err(storage_error(format!(
                        "Conflitto asset per hash '{hash}': MIME esistente '{existing_mime}', nuovo '{mime_type}' o contenuto diverso"
                    )));
                }
                None => {
                    return Err(storage_error(format!(
                        "Inserimento asset '{hash}' ignorato per conflitto sconosciuto"
                    )));
                }
            }
        }
        Ok(())
    }

    /// Carica i byte binari di un asset a partire dal suo digest SHA-256.
    pub fn load_asset(&self, hash: &str) -> Result<Option<Vec<u8>>> {
        let mut stmt = self
            .conn
            .prepare_cached("SELECT data FROM assets WHERE hash = ?1")?;
        let mut rows = stmt.query(params![hash])?;
        if let Some(row) = rows.next()? {
            let data: Vec<u8> = row.get(0)?;
            Ok(Some(data))
        } else {
            Ok(None)
        }
    }

    /// Carica MIME type e byte binari di un asset a partire dal suo digest SHA-256.
    ///
    /// Metodo additivo usato per copiare gli asset tra store preservandone il formato.
    pub fn load_asset_with_mime(&self, hash: &str) -> Result<Option<(String, Vec<u8>)>> {
        let mut stmt = self
            .conn
            .prepare_cached("SELECT mime_type, data FROM assets WHERE hash = ?1")?;
        let mut rows = stmt.query(params![hash])?;
        if let Some(row) = rows.next()? {
            let mime_type: String = row.get(0)?;
            let data: Vec<u8> = row.get(1)?;
            Ok(Some((mime_type, data)))
        } else {
            Ok(None)
        }
    }

    /// Rimuove esplicitamente tutti gli asset non referenziati da alcun item immagine.
    pub fn prune_unused_assets(&mut self) -> Result<usize> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let mut referenced = HashSet::new();
        {
            let mut stmt =
                tx.prepare_cached("SELECT data_json FROM items WHERE item_type = 'image'")?;
            let mut rows = stmt.query([])?;
            while let Some(row) = rows.next()? {
                let data_json = row.get_ref(0)?.as_str()?;
                if let Ok(image) = serde_json::from_str::<ImageItem>(data_json) {
                    if !image.asset_hash.is_empty() {
                        referenced.insert(image.asset_hash);
                    }
                }
            }
        }
        let asset_hashes: Vec<String> = {
            let mut stmt = tx.prepare_cached("SELECT hash FROM assets")?;
            let rows = stmt.query_map([], |row| row.get::<_, String>(0))?;
            rows.collect::<Result<Vec<_>, _>>()?
        };
        let mut deleted = 0usize;
        {
            let mut delete_stmt = tx.prepare_cached("DELETE FROM assets WHERE hash = ?1")?;
            for hash in asset_hashes {
                if !referenced.contains(&hash) {
                    deleted += delete_stmt.execute(params![hash])?;
                }
            }
        }
        tx.commit()?;
        Ok(deleted)
    }

    pub fn save_document(&mut self, doc: &Document) -> Result<()> {
        // Gli ID item sono PK globali nello schema: validazione esplicita prima di ogni
        // mutazione, senza generare errori UNIQUE a metà transazione.
        let mut seen_item_ids = HashSet::new();
        for page in &doc.pages {
            for item in &page.items {
                if !seen_item_ids.insert(item.id) {
                    return Err(storage_error(format!(
                        "ItemId duplicato nel documento: {}",
                        item.id
                    )));
                }
            }
        }

        // Prepara e valida tutte le nuove righe in memoria prima di scrivere sul DB.
        let mut new_pages: Vec<PageRow> = Vec::with_capacity(doc.pages.len());
        let mut new_items: Vec<ItemRow> = Vec::new();
        let mut new_asset_refs: HashSet<String> = HashSet::new();
        let mut page_id_buf = String::with_capacity(36);
        let mut json_buf = Vec::with_capacity(4096);
        let mut bbox_buf = Vec::with_capacity(128);

        for page in &doc.pages {
            let (bg_type, bg_spacing, bg_extra) = match &page.background {
                PageBackground::Blank => ("blank", 0.0, String::new()),
                PageBackground::Ruled {
                    line_spacing,
                    margin_left,
                } => {
                    ensure_finite(*line_spacing, "ruled.line_spacing")?;
                    ensure_finite(*margin_left, "ruled.margin_left")?;
                    let meta = RuledPageStorageMeta {
                        margin_left: *margin_left,
                    };
                    let extra = serialize_json_string(&meta, "ruled.background_extra")?;
                    ("ruled", *line_spacing, extra)
                }
                PageBackground::Grid { grid_size } => {
                    ensure_finite(*grid_size, "grid.grid_size")?;
                    ("grid", *grid_size, String::new())
                }
                PageBackground::PdfPage {
                    source_path,
                    page_index,
                    original_width,
                    original_height,
                } => {
                    ensure_finite(*original_width, "pdf_page.original_width")?;
                    ensure_finite(*original_height, "pdf_page.original_height")?;
                    let normalized_path = normalize_pdf_source_path(source_path)?;
                    let meta = PdfPageStorageMeta {
                        source_path: normalized_path,
                        page_index: *page_index,
                        original_width: *original_width,
                        original_height: *original_height,
                    };
                    let extra = serialize_json_string(&meta, "pdf_page.background_extra")?;
                    ("pdf_page", *page_index as f64, extra)
                }
            };

            // Le pagine Whiteboard usano legittimamente dimensioni infinite; SQLite gestisce
            // f64::INFINITY in REAL, mentre NaN verrebbe convertito in NULL (vietato NOT NULL).
            if page.width.is_nan() {
                return Err(storage_error("Valore non valido per page.width: NaN"));
            }
            if page.height.is_nan() {
                return Err(storage_error("Valore non valido per page.height: NaN"));
            }
            page_id_buf.clear();
            let _ = write!(&mut page_id_buf, "{}", page.id);
            let page_id_str = page_id_buf.clone();
            new_pages.push(PageRow {
                id: page_id_str.clone(),
                page_index: page.index as i64,
                width: page.width,
                height: page.height,
                background_type: bg_type.to_string(),
                background_spacing: bg_spacing,
                background_extra: bg_extra,
            });

            for item in &page.items {
                let (item_type, bbox_str, item_json) = match &item.kind {
                    ItemKind::Stroke(stroke) => {
                        validate_stroke(stroke)?;
                        serialize_json_buf(
                            &mut bbox_buf,
                            &stroke.bounding_box(),
                            "stroke.bounding_box",
                        )?;
                        let b_str = std::str::from_utf8(&bbox_buf)
                            .map_err(|e| storage_error(format!("Bounding box non UTF-8: {e}")))?;

                        serialize_json_buf(&mut json_buf, stroke, "stroke")?;
                        let s_str = std::str::from_utf8(&json_buf)
                            .map_err(|e| storage_error(format!("Payload stroke non UTF-8: {e}")))?;

                        ("stroke", b_str, s_str)
                    }
                    ItemKind::Image(image) => {
                        validate_image(image)?;
                        if image.page_id != page.id {
                            return Err(storage_error(format!(
                                "Item {}: page_id immagine non corrisponde alla pagina {}",
                                item.id, page.id
                            )));
                        }
                        if !image.asset_hash.trim().is_empty() {
                            new_asset_refs.insert(image.asset_hash.clone());
                        }
                        serialize_json_buf(&mut bbox_buf, &image.bbox, "image.bbox")?;
                        let b_str = std::str::from_utf8(&bbox_buf)
                            .map_err(|e| storage_error(format!("Bounding box non UTF-8: {e}")))?;

                        serialize_json_buf(&mut json_buf, image, "image")?;
                        let s_str = std::str::from_utf8(&json_buf)
                            .map_err(|e| storage_error(format!("Payload image non UTF-8: {e}")))?;

                        ("image", b_str, s_str)
                    }
                    ItemKind::Text(text) => {
                        validate_text(text)?;
                        if text.page_id != page.id {
                            return Err(storage_error(format!(
                                "Item {}: page_id testo non corrisponde alla pagina {}",
                                item.id, page.id
                            )));
                        }
                        serialize_json_buf(&mut bbox_buf, &text.bbox, "text.bbox")?;
                        let b_str = std::str::from_utf8(&bbox_buf)
                            .map_err(|e| storage_error(format!("Bounding box non UTF-8: {e}")))?;

                        serialize_json_buf(&mut json_buf, text, "text")?;
                        let s_str = std::str::from_utf8(&json_buf)
                            .map_err(|e| storage_error(format!("Payload text non UTF-8: {e}")))?;

                        ("text", b_str, s_str)
                    }
                };

                new_items.push(ItemRow {
                    id: item.id as i64,
                    page_id: page_id_str.clone(),
                    z_index: item.z_index as i64,
                    item_type: item_type.to_string(),
                    bounding_box: bbox_str.to_string(),
                    data_json: item_json.to_string(),
                });
            }
        }

        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;

        // Validazione referenziale: nessun item immagine può puntare ad un asset assente.
        if !new_asset_refs.is_empty() {
            let mut asset_stmt =
                tx.prepare_cached("SELECT 1 FROM assets WHERE hash = ?1 LIMIT 1")?;
            for hash in &new_asset_refs {
                if !asset_stmt.exists(params![hash])? {
                    return Err(storage_error(format!(
                        "Asset immagine referenziato non trovato: '{hash}'"
                    )));
                }
            }
        }

        // Snapshot dello stato esistente per un salvataggio incrementale (solo righe cambiate).
        let mut existing_meta: HashMap<String, String> = HashMap::new();
        {
            let mut stmt = tx.prepare_cached("SELECT key, value FROM metadata")?;
            let mut rows = stmt.query([])?;
            while let Some(row) = rows.next()? {
                let key: String = row.get(0)?;
                let value: String = row.get(1)?;
                existing_meta.insert(key, value);
            }
        }

        let mut existing_pages: HashMap<String, PageRow> = HashMap::new();
        {
            let mut stmt = tx.prepare_cached(
                "SELECT id, page_index, width, height, background_type, background_spacing, background_extra FROM pages",
            )?;
            let mut rows = stmt.query([])?;
            while let Some(row) = rows.next()? {
                let page = PageRow {
                    id: row.get(0)?,
                    page_index: row.get(1)?,
                    width: row.get(2)?,
                    height: row.get(3)?,
                    background_type: row.get(4)?,
                    background_spacing: row.get(5)?,
                    background_extra: row.get(6)?,
                };
                existing_pages.insert(page.id.clone(), page);
            }
        }

        let mut existing_items: HashMap<i64, ItemRow> = HashMap::new();
        {
            let mut stmt = tx.prepare_cached(
                "SELECT id, page_id, z_index, item_type, bounding_box, data_json FROM items",
            )?;
            let mut rows = stmt.query([])?;
            while let Some(row) = rows.next()? {
                let item = ItemRow {
                    id: row.get(0)?,
                    page_id: row.get(1)?,
                    z_index: row.get(2)?,
                    item_type: row.get(3)?,
                    bounding_box: row.get(4)?,
                    data_json: row.get(5)?,
                };
                existing_items.insert(item.id, item);
            }
        }

        // Asset referenziati dal documento precedente: solo questi possono diventare orfani
        // per effetto di questo salvataggio (gli asset appena pre-salvati restano intatti).
        let mut old_asset_refs: HashSet<String> = HashSet::new();
        for row in existing_items.values() {
            if row.item_type == "image" {
                if let Ok(image) = serde_json::from_str::<ImageItem>(&row.data_json) {
                    if !image.asset_hash.is_empty() {
                        old_asset_refs.insert(image.asset_hash.clone());
                    }
                }
            }
        }

        // Metadata: aggiorna solo le chiavi modificate o mancanti.
        let format_str = match doc.format {
            DocumentFormat::Notebook => "notebook",
            DocumentFormat::Whiteboard => "whiteboard",
        };
        let desired_meta = [
            ("doc_id", doc.id.to_string()),
            ("title", doc.title.clone()),
            ("version", doc.version.to_string()),
            ("document_format", format_str.to_string()),
        ];
        {
            let mut meta_stmt = tx.prepare_cached(
                "INSERT INTO metadata (key, value) VALUES (?1, ?2)
                 ON CONFLICT(key) DO UPDATE SET value = excluded.value",
            )?;
            for (key, value) in &desired_meta {
                if existing_meta.get(*key).map(String::as_str) != Some(value.as_str()) {
                    meta_stmt.execute(params![key, value])?;
                }
            }
        }

        // Pagine: upsert solo se nuove o modificate.
        {
            let mut page_stmt = tx.prepare_cached(
                "INSERT INTO pages (id, page_index, width, height, background_type, background_spacing, background_extra)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
                 ON CONFLICT(id) DO UPDATE SET
                     page_index = excluded.page_index,
                     width = excluded.width,
                     height = excluded.height,
                     background_type = excluded.background_type,
                     background_spacing = excluded.background_spacing,
                     background_extra = excluded.background_extra",
            )?;
            for page in &new_pages {
                if existing_pages.get(&page.id) != Some(page) {
                    page_stmt.execute(params![
                        &page.id,
                        page.page_index,
                        page.width,
                        page.height,
                        &page.background_type,
                        page.background_spacing,
                        &page.background_extra,
                    ])?;
                }
            }
        }

        // Item: upsert solo se nuovi o modificati.
        let mut new_item_ids: HashSet<i64> = HashSet::with_capacity(new_items.len());
        {
            let mut item_stmt = tx.prepare_cached(
                "INSERT INTO items (id, page_id, z_index, item_type, bounding_box, data_json)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6)
                 ON CONFLICT(id) DO UPDATE SET
                     page_id = excluded.page_id,
                     z_index = excluded.z_index,
                     item_type = excluded.item_type,
                     bounding_box = excluded.bounding_box,
                     data_json = excluded.data_json",
            )?;
            for item in &new_items {
                new_item_ids.insert(item.id);
                if existing_items.get(&item.id) != Some(item) {
                    item_stmt.execute(params![
                        item.id,
                        &item.page_id,
                        item.z_index,
                        &item.item_type,
                        &item.bounding_box,
                        &item.data_json,
                    ])?;
                }
            }
        }

        // Rimozione delle righe obsolete (prima gli item, poi le pagine: niente cascade inutile).
        {
            let mut delete_item_stmt = tx.prepare_cached("DELETE FROM items WHERE id = ?1")?;
            for id in existing_items.keys() {
                if !new_item_ids.contains(id) {
                    delete_item_stmt.execute(params![id])?;
                }
            }
        }
        {
            let new_page_ids: HashSet<&str> =
                new_pages.iter().map(|page| page.id.as_str()).collect();
            let mut delete_page_stmt = tx.prepare_cached("DELETE FROM pages WHERE id = ?1")?;
            for id in existing_pages.keys() {
                if !new_page_ids.contains(id.as_str()) {
                    delete_page_stmt.execute(params![id])?;
                }
            }
        }

        // Garbage collection degli asset che erano referenziati e non lo sono più.
        let removed_asset_refs: Vec<&String> = old_asset_refs
            .iter()
            .filter(|hash| !new_asset_refs.contains(*hash))
            .collect();
        if !removed_asset_refs.is_empty() {
            let mut delete_asset_stmt = tx.prepare_cached("DELETE FROM assets WHERE hash = ?1")?;
            for hash in removed_asset_refs {
                delete_asset_stmt.execute(params![hash])?;
            }
        }

        tx.commit()?;
        Ok(())
    }

    pub fn load_document(&self) -> Result<Document> {
        // Transazione di lettura DEFERRED: tutte le SELECT (metadata, pagine, item)
        // condividono lo stesso snapshot WAL ed evitano letture tornite con writer concorrenti.
        let tx = self.conn.unchecked_transaction()?;

        // Un'unica query per tutti i metadata; gli errori SQL vengono propagati.
        let mut doc_id_raw: Option<String> = None;
        let mut title_raw: Option<String> = None;
        let mut version_raw: Option<String> = None;
        let mut format_raw: Option<String> = None;
        {
            let mut meta_stmt = tx.prepare_cached(
                "SELECT key, value FROM metadata
                 WHERE key IN ('doc_id', 'title', 'version', 'document_format')",
            )?;
            let mut rows = meta_stmt.query([])?;
            while let Some(row) = rows.next()? {
                let key: String = row.get(0)?;
                match row.get_ref(1)? {
                    ValueRef::Text(bytes) => {
                        let value = std::str::from_utf8(bytes)
                            .map_err(|e| {
                                storage_error(format!("Metadato '{key}' non valid UTF-8: {e}"))
                            })?
                            .to_string();
                        match key.as_str() {
                            "doc_id" => doc_id_raw = Some(value),
                            "title" => title_raw = Some(value),
                            "version" => version_raw = Some(value),
                            "document_format" => format_raw = Some(value),
                            _ => {}
                        }
                    }
                    ValueRef::Null
                    | ValueRef::Integer(_)
                    | ValueRef::Real(_)
                    | ValueRef::Blob(_) => {
                        match key.as_str() {
                            "doc_id" | "title" | "version" => {
                                return Err(storage_error(format!(
                                    "Metadato '{key}' con tipo non testuale"
                                )));
                            }
                            // Compatibilità legacy: tipo inatteso su document_format -> Notebook.
                            "document_format" => {}
                            _ => {}
                        }
                    }
                }
            }
        }

        let doc_id = match doc_id_raw {
            Some(raw) => normalize_uuid_or_deterministic(&raw),
            None => Uuid::nil(),
        };
        let title = title_raw.unwrap_or_else(|| "Senza titolo".to_string());
        let version = match version_raw {
            Some(raw) => raw.parse::<u32>().map_err(|e| {
                storage_error(format!("Metadato 'version' non valido ('{raw}'): {e}"))
            })?,
            None => 1,
        };
        let format = match format_raw.as_deref() {
            Some("whiteboard") => DocumentFormat::Whiteboard,
            _ => DocumentFormat::Notebook,
        };

        let raw_pages: Vec<RawPage> = {
            let mut page_stmt = tx.prepare_cached(
                "SELECT id, page_index, width, height, background_type, background_spacing, background_extra
                 FROM pages ORDER BY page_index ASC",
            )?;
            let page_rows = page_stmt.query_map([], |row| {
                let id_str: String = row.get(0)?;
                let index: i64 = row.get(1)?;
                let width: f64 = row.get(2)?;
                let height: f64 = row.get(3)?;
                let bg_type: String = row.get(4)?;
                let bg_spacing: f64 = row.get(5)?;
                let bg_extra: String = row.get(6)?;
                Ok((id_str, index, width, height, bg_type, bg_spacing, bg_extra))
            })?;
            let mut pages = Vec::new();
            for page in page_rows {
                let (id_str, index, width, height, bg_type, bg_spacing, bg_extra) = page?;
                let id = normalize_uuid_or_deterministic(&id_str);
                pages.push(RawPage {
                    id,
                    index: index as usize,
                    width,
                    height,
                    bg_type,
                    bg_spacing,
                    bg_extra,
                });
            }
            pages
        };

        let mut items_by_page: HashMap<Uuid, Vec<Item>> = HashMap::with_capacity(raw_pages.len());
        for page in &raw_pages {
            items_by_page.insert(page.id, Vec::new());
        }

        if !raw_pages.is_empty() {
            let mut item_stmt = tx.prepare_cached(
                "SELECT i.page_id, i.id, i.z_index, i.item_type, i.data_json
                 FROM items i
                 WHERE lower(i.page_id) IN (SELECT lower(id) FROM pages)
                 ORDER BY i.page_id, i.z_index ASC, i.id ASC",
            )?;

            let mut item_rows = item_stmt.query([])?;
            while let Some(row) = item_rows.next()? {
                let page_id_str = row.get_ref(0)?.as_str()?;
                let page_id = normalize_uuid_or_deterministic(page_id_str);
                if let Some(items) = items_by_page.get_mut(&page_id) {
                    let id: i64 = row.get(1)?;
                    let z_index: i64 = row.get(2)?;
                    let item_type = row.get_ref(3)?.as_str()?;
                    match item_type {
                        "stroke" => {
                            let data_json = row.get_ref(4)?.as_str()?;
                            if let Ok(mut stroke) = serde_json::from_str::<Stroke>(data_json) {
                                stroke.ensure_cache();
                                items.push(Item {
                                    id: id as u64,
                                    z_index: z_index as u64,
                                    kind: ItemKind::Stroke(stroke),
                                });
                            }
                        }
                        "image" => {
                            let data_json = row.get_ref(4)?.as_str()?;
                            if let Ok(image) = serde_json::from_str::<ImageItem>(data_json) {
                                if image.page_id != page_id {
                                    return Err(storage_error(format!(
                                        "Item immagine {id} associato a pagina diversa da '{page_id_str}'"
                                    )));
                                }
                                items.push(Item {
                                    id: id as u64,
                                    z_index: z_index as u64,
                                    kind: ItemKind::Image(image),
                                });
                            }
                        }
                        "text" => {
                            let data_json = row.get_ref(4)?.as_str()?;
                            if let Ok(text) = serde_json::from_str::<TextItem>(data_json) {
                                if text.page_id != page_id {
                                    return Err(storage_error(format!(
                                        "Item testo {id} associato a pagina diversa da '{page_id_str}'"
                                    )));
                                }
                                items.push(Item {
                                    id: id as u64,
                                    z_index: z_index as u64,
                                    kind: ItemKind::Text(text),
                                });
                            }
                        }
                        _ => {}
                    }
                }
            }
        }

        // Ordine deterministico anche per z_index/id che oltrepassano i64::MAX (cast u64).
        for items in items_by_page.values_mut() {
            items.sort_by_key(|item| (item.z_index, item.id));
        }

        // Tutte le letture sono concluse: rilascia lo snapshot di lettura.
        tx.commit()?;

        let mut pages = Vec::with_capacity(raw_pages.len());
        for raw in raw_pages {
            let background = match raw.bg_type.as_str() {
                "ruled" => {
                    let margin_left = serde_json::from_str::<RuledPageStorageMeta>(&raw.bg_extra)
                        .ok()
                        .map(|meta| meta.margin_left)
                        .filter(|value| value.is_finite())
                        .unwrap_or(40.0);
                    PageBackground::Ruled {
                        line_spacing: raw.bg_spacing,
                        margin_left,
                    }
                }
                "blank" => PageBackground::Blank,
                "grid" => PageBackground::Grid {
                    grid_size: raw.bg_spacing,
                },
                "pdf_page" | "pdf" => {
                    if let Ok(meta) = serde_json::from_str::<PdfPageStorageMeta>(&raw.bg_extra) {
                        PageBackground::PdfPage {
                            source_path: meta.source_path,
                            page_index: meta.page_index,
                            original_width: meta.original_width,
                            original_height: meta.original_height,
                        }
                    } else {
                        // Fallback di sicurezza se il JSON è mancante o corrotto
                        PageBackground::PdfPage {
                            source_path: String::new(),
                            page_index: raw.bg_spacing as usize,
                            original_width: raw.width,
                            original_height: raw.height,
                        }
                    }
                }
                _ => {
                    if raw.bg_type.starts_with('{') {
                        serde_json::from_str::<PageBackground>(&raw.bg_type).unwrap_or(
                            PageBackground::Grid {
                                grid_size: raw.bg_spacing,
                            },
                        )
                    } else {
                        PageBackground::Grid {
                            grid_size: raw.bg_spacing,
                        }
                    }
                }
            };

            let items = items_by_page.remove(&raw.id).unwrap_or_default();

            let mut page = Page {
                id: raw.id,
                index: raw.index,
                width: raw.width,
                height: raw.height,
                background,
                items,
                ..Default::default()
            };
            page.rebuild_spatial_index();
            pages.push(page);
        }

        if pages.is_empty() {
            match format {
                DocumentFormat::Notebook => {
                    pages.push(Page::new_a4(0, PageBackground::default()));
                }
                DocumentFormat::Whiteboard => {
                    pages.push(Page::new_whiteboard(PageBackground::default()));
                }
            }
        }

        Ok(Document {
            id: doc_id,
            title,
            version,
            format,
            pages,
        })
    }
}
