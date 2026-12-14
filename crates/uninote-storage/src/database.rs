use crate::schema;
use rusqlite::{ffi, params, Connection, Error, Result, TransactionBehavior};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::fmt::Write as _;
use std::path::Path;
use uninote_core::{
    Document, DocumentFormat, ImageItem, Item, ItemKind, Page, PageBackground, TextItem,
};
use uninote_stroke::Stroke;
use uuid::Uuid;

/// Metadati serializzati in JSON per sfondi PDF salvati nella colonna `background_extra`.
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
    ensure_finite(image.opacity, "image.opacity")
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

    /// Salva un asset binario con deduplicazione automatica per contenuto (INSERT OR IGNORE).
    pub fn save_asset(&self, hash: &str, mime_type: &str, data: &[u8]) -> Result<()> {
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs() as i64;
        let mut stmt = self.conn.prepare_cached(
            "INSERT OR IGNORE INTO assets (hash, mime_type, data, created_at) VALUES (?1, ?2, ?3, ?4)",
        )?;
        stmt.execute(params![hash, mime_type, data, now])?;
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

    pub fn save_document(&mut self, doc: &Document) -> Result<()> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;

        // Metadata
        {
            let mut meta_stmt =
                tx.prepare_cached("INSERT OR REPLACE INTO metadata (key, value) VALUES (?1, ?2)")?;
            meta_stmt.execute(params!["doc_id", doc.id.to_string()])?;
            meta_stmt.execute(params!["title", &doc.title])?;
            meta_stmt.execute(params!["version", doc.version.to_string()])?;
            let format_str = match doc.format {
                DocumentFormat::Notebook => "notebook",
                DocumentFormat::Whiteboard => "whiteboard",
            };
            meta_stmt.execute(params!["document_format", format_str])?;
        }

        // Pagine ed elementi
        tx.execute("DELETE FROM pages", [])?;
        tx.execute("DELETE FROM items", [])?;

        let mut page_stmt = tx.prepare_cached(
            "INSERT INTO pages (id, page_index, width, height, background_type, background_spacing, background_extra)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
        )?;

        let mut item_stmt = tx.prepare_cached(
            "INSERT INTO items (id, page_id, z_index, item_type, bounding_box, data_json)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
        )?;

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
                    let meta = PdfPageStorageMeta {
                        source_path: source_path.clone(),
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

            page_stmt.execute(params![
                &page_id_buf,
                page.index as i64,
                page.width,
                page.height,
                bg_type,
                bg_spacing,
                bg_extra,
            ])?;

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
                        serialize_json_buf(&mut bbox_buf, &text.bbox, "text.bbox")?;
                        let b_str = std::str::from_utf8(&bbox_buf)
                            .map_err(|e| storage_error(format!("Bounding box non UTF-8: {e}")))?;

                        serialize_json_buf(&mut json_buf, text, "text")?;
                        let s_str = std::str::from_utf8(&json_buf)
                            .map_err(|e| storage_error(format!("Payload text non UTF-8: {e}")))?;

                        ("text", b_str, s_str)
                    }
                };

                item_stmt.execute(params![
                    item.id as i64,
                    &page_id_buf,
                    item.z_index as i64,
                    item_type,
                    bbox_str,
                    item_json,
                ])?;
            }
        }

        drop(page_stmt);
        drop(item_stmt);

        tx.commit()?;
        Ok(())
    }

    pub fn load_document(&self) -> Result<Document> {
        // Transazione di lettura DEFERRED: tutte le SELECT (metadata, pagine, item)
        // condividono lo stesso snapshot WAL ed evitano letture tornite con writer concorrenti.
        let tx = self.conn.unchecked_transaction()?;

        let doc_id_str: String = tx
            .query_row(
                "SELECT value FROM metadata WHERE key = 'doc_id'",
                [],
                |row| row.get(0),
            )
            .unwrap_or_else(|_| Uuid::new_v4().to_string());
        let doc_id = Uuid::parse_str(&doc_id_str).unwrap_or_else(|_| Uuid::new_v4());

        let title: String = tx
            .query_row(
                "SELECT value FROM metadata WHERE key = 'title'",
                [],
                |row| row.get(0),
            )
            .unwrap_or_else(|_| "Senza titolo".to_string());

        let version_str: String = tx
            .query_row(
                "SELECT value FROM metadata WHERE key = 'version'",
                [],
                |row| row.get(0),
            )
            .unwrap_or_else(|_| "1".to_string());
        let version: u32 = version_str.parse().unwrap_or(1);

        let format: DocumentFormat = tx
            .query_row(
                "SELECT value FROM metadata WHERE key = 'document_format'",
                [],
                |row| row.get::<_, String>(0),
            )
            .map(|s| match s.as_str() {
                "whiteboard" => DocumentFormat::Whiteboard,
                _ => DocumentFormat::Notebook,
            })
            .unwrap_or(DocumentFormat::Notebook);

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
            let bg_extra: String = row.get(6).unwrap_or_default();
            Ok((
                id_str,
                index as usize,
                width,
                height,
                bg_type,
                bg_spacing,
                bg_extra,
            ))
        })?;

        let raw_pages: Vec<_> = page_rows.collect::<Result<Vec<_>, _>>()?;
        drop(page_stmt);

        let mut items_by_page: HashMap<String, Vec<Item>> = HashMap::with_capacity(raw_pages.len());
        for (id_str, ..) in &raw_pages {
            items_by_page.insert(id_str.clone(), Vec::new());
        }

        if !raw_pages.is_empty() {
            let mut item_stmt = tx.prepare_cached(
                "SELECT page_id, id, z_index, item_type, data_json FROM items ORDER BY page_id, z_index ASC",
            )?;

            let mut item_rows = item_stmt.query([])?;
            while let Some(row) = item_rows.next()? {
                let page_id_str = row.get_ref(0)?.as_str()?;
                if let Some(items) = items_by_page.get_mut(page_id_str) {
                    let id: i64 = row.get(1)?;
                    let z_index: i64 = row.get(2)?;
                    let item_type = row.get_ref(3)?.as_str()?;
                    if item_type == "stroke" {
                        let data_json = row.get_ref(4)?.as_str()?;
                        if let Ok(mut stroke) = serde_json::from_str::<Stroke>(data_json) {
                            stroke.ensure_cache();
                            items.push(Item {
                                id: id as u64,
                                z_index: z_index as u64,
                                kind: ItemKind::Stroke(stroke),
                            });
                        }
                    } else if item_type == "image" {
                        let data_json = row.get_ref(4)?.as_str()?;
                        if let Ok(image) = serde_json::from_str::<ImageItem>(data_json) {
                            items.push(Item {
                                id: id as u64,
                                z_index: z_index as u64,
                                kind: ItemKind::Image(image),
                            });
                        }
                    } else if item_type == "text" {
                        let data_json = row.get_ref(4)?.as_str()?;
                        if let Ok(text) = serde_json::from_str::<TextItem>(data_json) {
                            items.push(Item {
                                id: id as u64,
                                z_index: z_index as u64,
                                kind: ItemKind::Text(text),
                            });
                        }
                    }
                }
            }
        }

        // Tutte le letture sono concluse: rilascia lo snapshot di lettura.
        tx.commit()?;

        let mut pages = Vec::with_capacity(raw_pages.len());
        for (id_str, index, width, height, bg_type, bg_spacing, bg_extra) in raw_pages {
            let page_id = Uuid::parse_str(&id_str).unwrap_or_else(|_| Uuid::new_v4());
            let background = match bg_type.as_str() {
                "ruled" => {
                    let margin_left = serde_json::from_str::<RuledPageStorageMeta>(&bg_extra)
                        .ok()
                        .map(|meta| meta.margin_left)
                        .filter(|value| value.is_finite())
                        .unwrap_or(40.0);
                    PageBackground::Ruled {
                        line_spacing: bg_spacing,
                        margin_left,
                    }
                }
                "blank" => PageBackground::Blank,
                "grid" => PageBackground::Grid {
                    grid_size: bg_spacing,
                },
                "pdf_page" | "pdf" => {
                    if let Ok(meta) = serde_json::from_str::<PdfPageStorageMeta>(&bg_extra) {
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
                            page_index: bg_spacing as usize,
                            original_width: width,
                            original_height: height,
                        }
                    }
                }
                _ => {
                    if bg_type.starts_with('{') {
                        serde_json::from_str::<PageBackground>(&bg_type).unwrap_or(
                            PageBackground::Grid {
                                grid_size: bg_spacing,
                            },
                        )
                    } else {
                        PageBackground::Grid {
                            grid_size: bg_spacing,
                        }
                    }
                }
            };

            let items = items_by_page.remove(&id_str).unwrap_or_default();

            let mut page = Page {
                id: page_id,
                index,
                width,
                height,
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
