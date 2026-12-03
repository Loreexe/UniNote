//! Sorgente PDF astratta con implementazioni per piattaforma.
//!
//! Su Linux/macOS usa Poppler GLib (rendering vettoriale e `render_for_printing`).
//! Su Windows usa Pdfium (rasterizzazione; l'export disegna la pagina come immagine).
//! Il resto dell'applicazione (cache, export) dipende solo da questo trait.

use cairo::{Context, Format, ImageSurface};
#[cfg(not(windows))]
use std::cell::RefCell;
#[cfg(not(windows))]
use std::collections::HashMap;
use std::path::{Path, PathBuf};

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
        let _ = max_cached_docs;
        Box::new(pdfium_backend::PdfiumSource)
    }
}

#[cfg(not(windows))]
mod poppler_backend {
    use super::*;
    use poppler::{PopplerDocument, PopplerPage};

    struct DocEntry {
        doc: PopplerDocument,
        num_pages: usize,
        access_seq: u64,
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
            if !source.exists() {
                return Err(format!("File PDF non trovato: {}", source.display()));
            }

            let mut docs = self.docs.borrow_mut();
            if !docs.contains_key(source) {
                if docs.len() >= self.max_docs {
                    if let Some(oldest) = docs
                        .iter()
                        .min_by_key(|(_, entry)| entry.access_seq)
                        .map(|(path, _)| path.clone())
                    {
                        docs.remove(&oldest);
                    }
                }
                let doc = PopplerDocument::new_from_file(source, None)
                    .map_err(|err| format!("Impossibile aprire il PDF: {err:?}"))?;
                let num_pages = doc.get_n_pages();
                let access_seq = self.next_access_seq();
                docs.insert(
                    source.to_path_buf(),
                    DocEntry {
                        doc,
                        num_pages,
                        access_seq,
                    },
                );
            } else {
                let access_seq = self.next_access_seq();
                if let Some(entry) = docs.get_mut(source) {
                    entry.access_seq = access_seq;
                }
            }

            let entry = docs.get(source).expect("documento inserito");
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
            if !width_pt.is_finite()
                || !height_pt.is_finite()
                || width_pt <= 0.0
                || height_pt <= 0.0
            {
                return Err(format!(
                    "dimensioni pagina non valide: {width_pt}x{height_pt} pt"
                ));
            }

            let width_px = (width_pt * scale).ceil().max(1.0) as i32;
            let height_px = (height_pt * scale).ceil().max(1.0) as i32;
            let surface = ImageSurface::create(Format::ARgb32, width_px, height_px)
                .map_err(|err| format!("superficie Cairo: {err}"))?;

            {
                let context =
                    Context::new(&surface).map_err(|err| format!("contesto Cairo: {err}"))?;
                context.set_source_rgb(1.0, 1.0, 1.0);
                let _ = context.paint();
                context.scale(scale, scale);
                page.render(&context);
            }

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
            Ok(())
        }

        fn clear(&self) {
            self.docs.borrow_mut().clear();
        }
    }
}

#[cfg(windows)]
mod pdfium_backend {
    use super::*;
    use pdfium_render::prelude::{PdfRenderConfig, Pdfium};
    use std::cell::RefCell;

    thread_local! {
        static PDFIUM: RefCell<Option<Result<Pdfium, String>>> = const { RefCell::new(None) };
    }

    fn with_pdfium<T>(callback: impl FnOnce(&Pdfium) -> Result<T, String>) -> Result<T, String> {
        PDFIUM.with(|slot| {
            let mut slot = slot.borrow_mut();
            if slot.is_none() {
                *slot = Some(bind_pdfium());
            }
            match slot.as_ref().expect("inizializzato") {
                Ok(pdfium) => callback(pdfium),
                Err(err) => Err(err.clone()),
            }
        })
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

    /// Backend Pdfium: apre il documento per ogni operazione.
    pub struct PdfiumSource;

    impl PdfSource for PdfiumSource {
        fn page_count(&self, source: &Path) -> Result<usize, String> {
            with_pdfium(|pdfium| {
                let document = pdfium
                    .load_pdf_from_file(source, None)
                    .map_err(|err| format!("Pdfium: {err:?}"))?;
                Ok(document.pages().len().max(0) as usize)
            })
        }

        fn page_size_pt(&self, source: &Path, page_index: usize) -> Result<(f64, f64), String> {
            with_pdfium(|pdfium| {
                let document = pdfium
                    .load_pdf_from_file(source, None)
                    .map_err(|err| format!("Pdfium: {err:?}"))?;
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
            if !scale.is_finite() || scale <= 0.0 {
                return Err("scala di rendering non valida".to_string());
            }

            with_pdfium(|pdfium| {
                let document = pdfium
                    .load_pdf_from_file(source, None)
                    .map_err(|err| format!("Pdfium: {err:?}"))?;
                let pages = document.pages();
                let page = pages
                    .get(page_index as i32)
                    .map_err(|err| format!("Pdfium pagina {page_index}: {err:?}"))?;

                let width_pt = page.width().value as f64;
                let height_pt = page.height().value as f64;
                if !width_pt.is_finite()
                    || !height_pt.is_finite()
                    || width_pt <= 0.0
                    || height_pt <= 0.0
                {
                    return Err(format!(
                        "dimensioni pagina non valide: {width_pt}x{height_pt} pt"
                    ));
                }

                let width_px = (width_pt * scale).ceil().max(1.0) as i32;
                let height_px = (height_pt * scale).ceil().max(1.0) as i32;
                let config = PdfRenderConfig::new()
                    .set_target_width(width_px)
                    .set_target_height(height_px);
                let bitmap = page
                    .render_with_config(&config)
                    .map_err(|err| format!("Pdfium render: {err:?}"))?;

                let bitmap_width = bitmap.width().max(1) as i32;
                let bitmap_height = bitmap.height().max(1) as i32;
                let rgba = bitmap.as_rgba_bytes();

                let mut surface = ImageSurface::create(Format::ARgb32, bitmap_width, bitmap_height)
                    .map_err(|err| format!("superficie Cairo: {err}"))?;
                {
                    let stride = surface.stride() as usize;
                    let mut data = surface
                        .data()
                        .map_err(|err| format!("lettura superficie Cairo: {err}"))?;
                    for row in 0..bitmap_height as usize {
                        for column in 0..bitmap_width as usize {
                            let src = (row * bitmap_width as usize + column) * 4;
                            let dst = row * stride + column * 4;
                            data[dst] = rgba[src + 2];
                            data[dst + 1] = rgba[src + 1];
                            data[dst + 2] = rgba[src];
                            data[dst + 3] = rgba[src + 3];
                        }
                    }
                }

                Ok((surface, width_pt, height_pt))
            })
        }

        fn draw_page_for_printing(
            &self,
            source: &Path,
            page_index: usize,
            cr: &Context,
        ) -> Result<(), String> {
            let (surface, _, _) = self.render_page_surface(source, page_index, 1.0)?;
            cr.set_source_surface(&surface, 0.0, 0.0)
                .map_err(|err| format!("Cairo source surface: {err}"))?;
            cr.paint()
                .map_err(|err| format!("Cairo paint pagina PDF: {err}"))?;
            Ok(())
        }

        fn clear(&self) {}
    }
}
