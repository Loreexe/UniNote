//! Sorgente PDF astratta con implementazioni per piattaforma.
//!
//! Su Linux/macOS usa Poppler GLib (rendering vettoriale e `render_for_printing`).
//! Su Windows usa Pdfium (rasterizzazione; l'export disegna la pagina come immagine).
//! Il resto dell'applicazione (cache, export) dipende solo da questo trait.

use cairo::{Context, Format, ImageSurface};
use std::cell::RefCell;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

/// Limite massimo di pixel per una singola superficie raster PDF (64 MP ≈ 256 MiB ARgb32).
pub const MAX_RASTER_PIXELS: u64 = 64_000_000;

/// Impronta minima del file PDF per invalidare cache raster e documenti quando cambia.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct FileStamp {
    pub len: u64,
    pub modified_ns: Option<u128>,
}

/// Percorso canonico del file se esiste, altrimenti il percorso originale.
pub fn canonical_source_path(path: &Path) -> PathBuf {
    std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf())
}

/// Impronta (dimensione + mtime) del file per rilevare sovrascritture sul stesso path.
pub fn file_stamp(path: &Path) -> Option<FileStamp> {
    let meta = std::fs::metadata(path).ok()?;
    let modified_ns = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_nanos());
    Some(FileStamp {
        len: meta.len(),
        modified_ns,
    })
}

/// Converte le dimensioni in punti e la scala in pixel interi validando overflow e budget pixel.
pub(crate) fn checked_raster_dimensions(
    width_pt: f64,
    height_pt: f64,
    scale: f64,
) -> Result<(i32, i32), String> {
    if !scale.is_finite() || scale <= 0.0 {
        return Err("scala di rendering non valida".to_string());
    }
    if !width_pt.is_finite() || !height_pt.is_finite() || width_pt <= 0.0 || height_pt <= 0.0 {
        return Err(format!(
            "dimensioni pagina non valide: {width_pt}x{height_pt} pt"
        ));
    }
    let width_f = (width_pt * scale).ceil().max(1.0);
    let height_f = (height_pt * scale).ceil().max(1.0);
    if !width_f.is_finite()
        || !height_f.is_finite()
        || width_f > i32::MAX as f64
        || height_f > i32::MAX as f64
    {
        return Err(format!(
            "dimensioni raster non valide: {width_f}x{height_f} px"
        ));
    }
    let width_px = width_f as i32;
    let height_px = height_f as i32;
    let pixels = (width_px as u64)
        .checked_mul(height_px as u64)
        .ok_or_else(|| "overflow dimensioni raster".to_string())?;
    if pixels > MAX_RASTER_PIXELS {
        return Err(format!(
            "dimensioni raster troppo grandi: {width_px}x{height_px} px (limite {MAX_RASTER_PIXELS} px)"
        ));
    }
    Ok((width_px, height_px))
}

#[cfg_attr(not(windows), allow(dead_code))]
/// Copia righe BGRA/BGRx di un bitmap Pdfium in un buffer Cairo ARgb32 (BGRX in memoria little-endian),
/// verificando lunghezze e stride.
pub(crate) fn blit_bgra_rows(
    raw: &[u8],
    width: usize,
    height: usize,
    raw_stride: usize,
    has_alpha: bool,
    dst: &mut [u8],
    dst_stride: usize,
) -> Result<(), String> {
    let row_bytes = width
        .checked_mul(4)
        .ok_or_else(|| "overflow larghezza bitmap".to_string())?;
    if height == 0 || width == 0 {
        return Err("bitmap Pdfium vuota".to_string());
    }
    if raw_stride < row_bytes || dst_stride < row_bytes {
        return Err(format!(
            "stride bitmap non valido: raw={raw_stride}, dst={dst_stride}, richiesto={row_bytes}"
        ));
    }
    let raw_needed = raw_stride
        .checked_mul(height)
        .ok_or_else(|| "overflow buffer bitmap".to_string())?;
    let dst_needed = dst_stride
        .checked_mul(height)
        .ok_or_else(|| "overflow buffer Cairo".to_string())?;
    if raw.len() < raw_needed {
        return Err(format!(
            "buffer bitmap troppo corto: {} byte, attesi almeno {}",
            raw.len(),
            raw_needed
        ));
    }
    if dst.len() < dst_needed {
        return Err(format!(
            "buffer Cairo troppo corto: {} byte, attesi almeno {}",
            dst.len(),
            dst_needed
        ));
    }

    for row in 0..height {
        let src_start = row * raw_stride;
        let dst_start = row * dst_stride;
        let src_row = &raw[src_start..src_start + row_bytes];
        let dst_row = &mut dst[dst_start..dst_start + row_bytes];
        if has_alpha {
            dst_row.copy_from_slice(src_row);
        } else {
            let (src_chunks, _) = src_row.as_chunks::<4>();
            let (dst_chunks, _) = dst_row.as_chunks_mut::<4>();
            for (src_px, dst_px) in src_chunks.iter().zip(dst_chunks.iter_mut()) {
                dst_px[0] = src_px[0];
                dst_px[1] = src_px[1];
                dst_px[2] = src_px[2];
                dst_px[3] = 255;
            }
        }
    }
    Ok(())
}

/// Operazioni comuni su un documento PDF sorgente.
pub trait PdfSource {
    /// Numero totale di pagine.
    fn page_count(&self, source: &Path) -> Result<usize, String>;

    /// Dimensioni native della pagina in punti tipografici.
    fn page_size_pt(&self, source: &Path, page_index: usize) -> Result<(f64, f64), String>;

    /// Rasterizza una pagina in una superficie Cairo ARGB32, con sfondo bianco,
    /// alla scala richiesta. Restituisce anche le dimensioni native in pt.
    fn render_page_surface(
        &self,
        source: &Path,
        page_index: usize,
        scale: f64,
    ) -> Result<(ImageSurface, f64, f64), String>;

    /// Disegna la pagina nel contesto di esportazione (vettoriale su Poppler,
    /// raster su Pdfium). Il chiamante applica la scala prima della chiamata.
    fn draw_page_for_printing(
        &self,
        source: &Path,
        page_index: usize,
        cr: &Context,
    ) -> Result<(), String>;

    /// Variante con scala di rasterizzazione suggerita (usata dall'export Pdfium per
    /// evitare bitmap a 72 DPI). I backend vettoriali ignorano il parametro.
    fn draw_page_for_printing_scaled(
        &self,
        source: &Path,
        page_index: usize,
        cr: &Context,
        scale: f64,
    ) -> Result<(), String> {
        let _ = scale;
        self.draw_page_for_printing(source, page_index, cr)
    }

    /// Rilascia documenti/handle in cache.
    fn clear(&self);
}

/// Crea il backend predefinito per la piattaforma corrente.
pub fn default_pdf_source(max_cached_docs: usize) -> Box<dyn PdfSource> {
    #[cfg(not(windows))]
    {
        Box::new(poppler_backend::PopplerSource::new(max_cached_docs))
    }
    #[cfg(windows)]
    {
        Box::new(pdfium_backend::PdfiumSource::new(max_cached_docs))
    }
}

#[cfg(not(windows))]
mod poppler_backend {
    use super::*;
    use poppler::{PopplerDocument, PopplerPage};

    struct DocEntry {
        doc: PopplerDocument,
        access_seq: u64,
        file_stamp: Option<FileStamp>,
    }

    /// Backend Poppler con cache LRU leggera dei documenti aperti.
    pub struct PopplerSource {
        max_docs: usize,
        docs: RefCell<HashMap<PathBuf, DocEntry>>,
        access_counter: std::cell::Cell<u64>,
    }

    impl PopplerSource {
        pub fn new(max_docs: usize) -> Self {
            Self {
                max_docs: max_docs.max(1),
                docs: RefCell::new(HashMap::new()),
                access_counter: std::cell::Cell::new(0),
            }
        }

        fn with_doc<T>(
            &self,
            source: &Path,
            callback: impl FnOnce(&PopplerDocument) -> Result<T, String>,
        ) -> Result<T, String> {
            let canonical = canonical_source_path(source);
            if !canonical.is_file() {
                return Err(format!("File PDF non trovato: {}", source.display()));
            }
            let stamp = file_stamp(&canonical);

            let mut docs = self.docs.borrow_mut();
            let needs_open = match docs.get(&canonical) {
                Some(entry) => entry.file_stamp != stamp,
                None => true,
            };
            if needs_open {
                // Apriamo il nuovo documento PRIMA di eventuali sfratti: se il file
                // è corrotto, i documenti validi restano in cache.
                let doc = PopplerDocument::new_from_file(&canonical, None)
                    .map_err(|err| format!("Impossibile aprire il PDF: {err:?}"))?;
                if docs.len() >= self.max_docs && !docs.contains_key(&canonical) {
                    if let Some(oldest) = docs
                        .iter()
                        .min_by_key(|(_, entry)| entry.access_seq)
                        .map(|(path, _)| path.clone())
                    {
                        docs.remove(&oldest);
                    }
                }
                let access_seq = self.next_access_seq();
                docs.insert(
                    canonical.clone(),
                    DocEntry {
                        doc,
                        access_seq,
                        file_stamp: stamp,
                    },
                );
            } else {
                let access_seq = self.next_access_seq();
                if let Some(entry) = docs.get_mut(&canonical) {
                    entry.access_seq = access_seq;
                }
            }

            let entry = docs.get(&canonical).expect("documento inserito");
            callback(&entry.doc)
        }

        fn next_access_seq(&self) -> u64 {
            let next = self.access_counter.get().saturating_add(1);
            self.access_counter.set(next);
            next
        }

        fn page(&self, source: &Path, page_index: usize) -> Result<PopplerPage, String> {
            self.with_doc(source, |doc| {
                doc.get_page(page_index).ok_or_else(|| {
                    format!(
                        "Pagina {page_index} non trovata (totale: {})",
                        doc.get_n_pages()
                    )
                })
            })
        }
    }

    impl PdfSource for PopplerSource {
        fn page_count(&self, source: &Path) -> Result<usize, String> {
            self.with_doc(source, |doc| Ok(doc.get_n_pages()))
        }

        fn page_size_pt(&self, source: &Path, page_index: usize) -> Result<(f64, f64), String> {
            Ok(self.page(source, page_index)?.get_size())
        }

        fn render_page_surface(
            &self,
            source: &Path,
            page_index: usize,
            scale: f64,
        ) -> Result<(ImageSurface, f64, f64), String> {
            if !scale.is_finite() || scale <= 0.0 {
                return Err("scala di rendering non valida".to_string());
            }

            let page = self.page(source, page_index)?;
            let (width_pt, height_pt) = page.get_size();
            let (width_px, height_px) = checked_raster_dimensions(width_pt, height_pt, scale)?;
            let surface = ImageSurface::create(Format::ARgb32, width_px, height_px)
                .map_err(|err| format!("superficie Cairo: {err}"))?;

            {
                let context =
                    Context::new(&surface).map_err(|err| format!("contesto Cairo: {err}"))?;
                context.set_source_rgb(1.0, 1.0, 1.0);
                context
                    .paint()
                    .map_err(|err| format!("Errore Cairo sfondo bianco: {err:?}"))?;
                context.scale(scale, scale);
                page.render(&context);
                context
                    .status()
                    .map_err(|err| format!("Errore Cairo rendering pagina: {err:?}"))?;
            }
            surface.flush();

            Ok((surface, width_pt, height_pt))
        }

        fn draw_page_for_printing(
            &self,
            source: &Path,
            page_index: usize,
            cr: &Context,
        ) -> Result<(), String> {
            let page = self.page(source, page_index)?;
            page.render_for_printing(cr);
            cr.status()
                .map_err(|err| format!("Errore Cairo rendering sfondo PDF: {err:?}"))?;
            Ok(())
        }

        fn clear(&self) {
            self.docs.borrow_mut().clear();
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        fn write_minimal_pdf(path: &Path, extra_page: bool) {
            // PDF 1.4 minimo valido con una o due pagine vuote A4.
            let kids = if extra_page { "2 0 R 3 0 R" } else { "2 0 R" };
            let objects = if extra_page {
                vec![
                    "1 0 obj\n<< /Type /Catalog /Pages 4 0 R >>\nendobj\n".to_string(),
                    "2 0 obj\n<< /Type /Page /Parent 4 0 R /MediaBox [0 0 595 842] >>\nendobj\n"
                        .to_string(),
                    "3 0 obj\n<< /Type /Page /Parent 4 0 R /MediaBox [0 0 595 842] >>\nendobj\n"
                        .to_string(),
                    format!("4 0 obj\n<< /Type /Pages /Kids [{kids}] /Count 2 >>\nendobj\n"),
                ]
            } else {
                vec![
                    "1 0 obj\n<< /Type /Catalog /Pages 4 0 R >>\nendobj\n".to_string(),
                    "2 0 obj\n<< /Type /Page /Parent 4 0 R /MediaBox [0 0 595 842] >>\nendobj\n"
                        .to_string(),
                    "3 0 obj\n<< /Type /Pages /Kids [] /Count 0 >>\nendobj\n".to_string(),
                    format!("4 0 obj\n<< /Type /Pages /Kids [{kids}] /Count 1 >>\nendobj\n"),
                ]
            };
            let mut body = String::from("%PDF-1.4\n");
            let mut offsets = Vec::new();
            for obj in &objects {
                offsets.push(body.len());
                body.push_str(obj);
            }
            let xref_pos = body.len();
            body.push_str(&format!("xref\n0 {}\n", objects.len() + 1));
            body.push_str("0000000000 65535 f \n");
            for off in offsets {
                body.push_str(&format!("{off:010} 00000 n \n"));
            }
            body.push_str(&format!(
                "trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref_pos}\n%%EOF\n",
                objects.len() + 1
            ));
            std::fs::write(path, body).expect("write fixture PDF");
        }

        #[test]
        fn test_poppler_eviction_keeps_valid_docs_on_open_failure() {
            let dir =
                std::env::temp_dir().join(format!("uninote_poppler_cache_{}", std::process::id()));
            let _ = std::fs::create_dir_all(&dir);
            let valid = dir.join("valid.pdf");
            let corrupt = dir.join("corrupt.pdf");
            write_minimal_pdf(&valid, false);
            std::fs::write(&corrupt, b"not a pdf at all").unwrap();

            let source = PopplerSource::new(1);
            assert_eq!(source.page_count(&valid).unwrap(), 1);
            assert_eq!(source.docs.borrow().len(), 1);
            assert!(source.page_count(&corrupt).is_err());
            assert_eq!(
                source.docs.borrow().len(),
                1,
                "PDF-23: il documento valido non deve essere espulso se l'apertura fallisce"
            );
            assert!(source
                .docs
                .borrow()
                .contains_key(&canonical_source_path(&valid)));

            let _ = std::fs::remove_dir_all(&dir);
        }

        #[test]
        fn test_poppler_doc_cache_invalidated_on_file_change() {
            let dir =
                std::env::temp_dir().join(format!("uninote_poppler_stale_{}", std::process::id()));
            let _ = std::fs::create_dir_all(&dir);
            let path = dir.join("changing.pdf");
            write_minimal_pdf(&path, false);
            let source = PopplerSource::new(2);
            assert_eq!(source.page_count(&path).unwrap(), 1);
            std::thread::sleep(std::time::Duration::from_millis(5));
            write_minimal_pdf(&path, true);
            assert_eq!(source.page_count(&path).unwrap(), 2);

            let _ = std::fs::remove_dir_all(&dir);
        }
    }
}

#[cfg(windows)]
mod pdfium_backend {
    use super::*;
    use pdfium_render::prelude::{PdfBitmapFormat, PdfDocument, PdfRenderConfig, Pdfium};
    use std::cell::Cell;

    thread_local! {
        static PDFIUM: RefCell<Option<&'static Pdfium>> = const { RefCell::new(None) };
    }

    fn with_pdfium<T>(
        callback: impl FnOnce(&'static Pdfium) -> Result<T, String>,
    ) -> Result<T, String> {
        let existing = PDFIUM.with(|slot| *slot.borrow());
        let pdfium = match existing {
            Some(pdfium) => pdfium,
            None => {
                // L'errore di bind non viene memorizzato: se il DLL compare in un
                // secondo momento, la chiamata successiva ritenta.
                let bound = bind_pdfium()?;
                let leaked: &'static Pdfium = Box::leak(Box::new(bound));
                PDFIUM.with(|slot| {
                    *slot.borrow_mut() = Some(leaked);
                });
                leaked
            }
        };
        // Nessun borrow RefCell attivo durante callback o bind.
        callback(pdfium)
    }

    fn bind_pdfium() -> Result<Pdfium, String> {
        let mut candidates: Vec<PathBuf> = Vec::new();
        if let Ok(path) = std::env::var("UNINOTE_PDFIUM_DLL") {
            if !path.trim().is_empty() {
                candidates.push(PathBuf::from(path));
            }
        }
        if let Ok(exe) = std::env::current_exe() {
            if let Some(dir) = exe.parent() {
                candidates.push(dir.join("pdfium.dll"));
            }
        }
        for candidate in candidates {
            if candidate.exists() {
                let bindings = Pdfium::bind_to_library(&candidate).map_err(|err| {
                    format!("Pdfium non caricabile da {}: {err:?}", candidate.display())
                })?;
                return Ok(Pdfium::new(bindings));
            }
        }
        let bindings = Pdfium::bind_to_system_library().map_err(|err| {
            format!(
                "Pdfium non trovato: imposta UNINOTE_PDFIUM_DLL o copia pdfium.dll accanto all'eseguibile ({err:?})"
            )
        })?;
        Ok(Pdfium::new(bindings))
    }

    struct DocEntry {
        doc: PdfDocument<'static>,
        access_seq: u64,
        file_stamp: Option<FileStamp>,
    }

    /// Backend Pdfium con cache LRU dei documenti aperti (evita N+1 aperture).
    pub struct PdfiumSource {
        max_docs: usize,
        docs: RefCell<HashMap<PathBuf, DocEntry>>,
        access_counter: Cell<u64>,
    }

    impl PdfiumSource {
        pub fn new(max_docs: usize) -> Self {
            Self {
                max_docs: max_docs.max(1),
                docs: RefCell::new(HashMap::new()),
                access_counter: Cell::new(0),
            }
        }

        fn next_access_seq(&self) -> u64 {
            let next = self.access_counter.get().saturating_add(1);
            self.access_counter.set(next);
            next
        }

        fn with_doc<T>(
            &self,
            source: &Path,
            callback: impl FnOnce(&PdfDocument<'static>) -> Result<T, String>,
        ) -> Result<T, String> {
            let canonical = canonical_source_path(source);
            if !canonical.is_file() {
                return Err(format!("File PDF non trovato: {}", source.display()));
            }
            let stamp = file_stamp(&canonical);

            let mut docs = self.docs.borrow_mut();
            let needs_open = match docs.get(&canonical) {
                Some(entry) => entry.file_stamp != stamp,
                None => true,
            };
            if needs_open {
                let doc = with_pdfium(|pdfium| {
                    pdfium
                        .load_pdf_from_file(&canonical, None)
                        .map_err(|err| format!("Pdfium: {err:?}"))
                })?;
                if docs.len() >= self.max_docs && !docs.contains_key(&canonical) {
                    if let Some(oldest) = docs
                        .iter()
                        .min_by_key(|(_, entry)| entry.access_seq)
                        .map(|(path, _)| path.clone())
                    {
                        docs.remove(&oldest);
                    }
                }
                let access_seq = self.next_access_seq();
                docs.insert(
                    canonical.clone(),
                    DocEntry {
                        doc,
                        access_seq,
                        file_stamp: stamp,
                    },
                );
            } else {
                let access_seq = self.next_access_seq();
                if let Some(entry) = docs.get_mut(&canonical) {
                    entry.access_seq = access_seq;
                }
            }

            let entry = docs.get(&canonical).expect("documento inserito");
            callback(&entry.doc)
        }

        fn render_doc_page(
            document: &PdfDocument<'static>,
            page_index: usize,
            scale: f64,
        ) -> Result<(ImageSurface, f64, f64), String> {
            if !scale.is_finite() || scale <= 0.0 {
                return Err("scala di rendering non valida".to_string());
            }
            let pages = document.pages();
            let page = pages
                .get(page_index as i32)
                .map_err(|err| format!("Pdfium pagina {page_index}: {err:?}"))?;
            let width_pt = page.width().value as f64;
            let height_pt = page.height().value as f64;
            let (width_px, height_px) = checked_raster_dimensions(width_pt, height_pt, scale)?;

            let config = PdfRenderConfig::new()
                .set_target_width(width_px)
                .set_target_height(height_px)
                .set_format(PdfBitmapFormat::BGRA);
            let bitmap = page
                .render_with_config(&config)
                .map_err(|err| format!("Pdfium render: {err:?}"))?;

            let bitmap_width = bitmap.width().max(1) as usize;
            let bitmap_height = bitmap.height().max(1) as usize;
            let format = bitmap
                .format()
                .map_err(|err| format!("Pdfium formato bitmap: {err:?}"))?;
            let has_alpha = match format {
                PdfBitmapFormat::BGRA => true,
                PdfBitmapFormat::BGRx => false,
                other => return Err(format!("Pdfium: formato bitmap non supportato: {other:?}")),
            };
            let raw = bitmap.as_raw_bytes();
            if bitmap_height == 0 {
                return Err("Pdfium: bitmap vuota".to_string());
            }
            let raw_stride = raw.len() / bitmap_height;

            let mut surface =
                ImageSurface::create(Format::ARgb32, bitmap_width as i32, bitmap_height as i32)
                    .map_err(|err| format!("superficie Cairo: {err}"))?;
            {
                let dst_stride = surface.stride().max(0) as usize;
                let data = surface
                    .data()
                    .map_err(|err| format!("lettura superficie Cairo: {err}"))?;
                blit_bgra_rows(
                    &raw,
                    bitmap_width,
                    bitmap_height,
                    raw_stride,
                    has_alpha,
                    data,
                    dst_stride,
                )?;
            }

            Ok((surface, width_pt, height_pt))
        }
    }

    impl PdfSource for PdfiumSource {
        fn page_count(&self, source: &Path) -> Result<usize, String> {
            self.with_doc(
                source,
                |document| Ok(document.pages().len().max(0) as usize),
            )
        }

        fn page_size_pt(&self, source: &Path, page_index: usize) -> Result<(f64, f64), String> {
            self.with_doc(source, |document| {
                let pages = document.pages();
                let page = pages
                    .get(page_index as i32)
                    .map_err(|err| format!("Pdfium pagina {page_index}: {err:?}"))?;
                Ok((page.width().value as f64, page.height().value as f64))
            })
        }

        fn render_page_surface(
            &self,
            source: &Path,
            page_index: usize,
            scale: f64,
        ) -> Result<(ImageSurface, f64, f64), String> {
            self.with_doc(source, |document| {
                Self::render_doc_page(document, page_index, scale)
            })
        }

        fn draw_page_for_printing(
            &self,
            source: &Path,
            page_index: usize,
            cr: &Context,
        ) -> Result<(), String> {
            self.draw_page_for_printing_scaled(source, page_index, cr, 1.0)
        }

        fn draw_page_for_printing_scaled(
            &self,
            source: &Path,
            page_index: usize,
            cr: &Context,
            scale: f64,
        ) -> Result<(), String> {
            let requested = if scale.is_finite() && scale > 0.0 {
                scale
            } else {
                1.0
            };
            self.with_doc(source, |document| {
                let (width_pt, height_pt) = {
                    let pages = document.pages();
                    let page = pages
                        .get(page_index as i32)
                        .map_err(|err| format!("Pdfium pagina {page_index}: {err:?}"))?;
                    (page.width().value as f64, page.height().value as f64)
                };
                let max_scale = if width_pt.is_finite()
                    && height_pt.is_finite()
                    && width_pt > 0.0
                    && height_pt > 0.0
                {
                    ((MAX_RASTER_PIXELS as f64) / (width_pt * height_pt))
                        .sqrt()
                        .max(0.01)
                } else {
                    requested
                };
                let effective = requested.min(max_scale).clamp(0.01, 16.0);
                let (surface, _, _) = Self::render_doc_page(document, page_index, effective)?;
                cr.save()
                    .map_err(|err| format!("Cairo save pagina PDF: {err}"))?;
                cr.scale(1.0 / effective, 1.0 / effective);
                cr.set_source_surface(&surface, 0.0, 0.0)
                    .map_err(|err| format!("Cairo source surface: {err}"))?;
                cr.paint()
                    .map_err(|err| format!("Cairo paint pagina PDF: {err}"))?;
                cr.restore()
                    .map_err(|err| format!("Cairo restore pagina PDF: {err}"))?;
                cr.status()
                    .map_err(|err| format!("Cairo rendering sfondo PDF: {err:?}"))?;
                Ok(())
            })
        }

        fn clear(&self) {
            self.docs.borrow_mut().clear();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_checked_raster_dimensions_rejects_oversized() {
        let err = checked_raster_dimensions(10_000.0, 10_000.0, 2.0).unwrap_err();
        assert!(err.contains("troppo grandi"), "errore inatteso: {err}");
        assert!(checked_raster_dimensions(100.0, 100.0, 0.0).is_err());
        assert_eq!(
            checked_raster_dimensions(100.0, 50.0, 2.0).unwrap(),
            (200, 100)
        );
    }

    #[test]
    fn test_blit_bgra_rows_respects_stride_and_alpha() {
        // Due righe con stride 12 (8 byte utili + 4 di padding).
        let raw = vec![
            1, 2, 3, 4, 5, 6, 7, 8, 99, 99, 99, 99, // riga 0
            9, 10, 11, 12, 13, 14, 15, 16, 99, 99, 99, 99, // riga 1
        ];
        let mut dst = vec![0u8; 2 * 8];
        blit_bgra_rows(&raw, 2, 2, 12, true, &mut dst, 8).unwrap();
        assert_eq!(&dst[0..8], &[1, 2, 3, 4, 5, 6, 7, 8]);
        assert_eq!(&dst[8..16], &[9, 10, 11, 12, 13, 14, 15, 16]);

        // Senza alpha (BGRx) il canale alpha viene forzato a 255.
        let raw_x = vec![1, 2, 3, 0, 5, 6, 7, 0];
        let mut dst_x = vec![0u8; 8];
        blit_bgra_rows(&raw_x, 2, 1, 8, false, &mut dst_x, 8).unwrap();
        assert_eq!(&dst_x[0..4], &[1, 2, 3, 255]);
        assert_eq!(&dst_x[4..8], &[5, 6, 7, 255]);

        // Lunghezze/stride errati restituiscono errore senza panic.
        assert!(blit_bgra_rows(&raw_x, 2, 1, 4, false, &mut dst_x, 8).is_err());
        assert!(blit_bgra_rows(&raw_x, 2, 2, 8, true, &mut dst_x, 8).is_err());
    }
}
