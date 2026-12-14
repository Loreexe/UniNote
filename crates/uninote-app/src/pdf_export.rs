//! Motore di esportazione PDF vettoriale e gestione flusso documentale universitario per UniNote.
//!
//! Genera documenti PDF multi-pagina conformi agli standard tipografici accademici:
//! - Fedeltà vettoriale pura: nessun raster dei tratti; interpolazione Catmull-Rom in curve di Bézier cubiche (`cr.curve_to`).
//! - Preservazione degli spessori variabili da pressione e trasparenze native dell'evidenziatore (`alpha = 0.38`).
//! - Re-iniezione non distruttiva degli sfondi PDF originali tramite `poppler::PopplerPage::render_for_printing`.
//! - Sfondi accademici vettoriali (Bianco caldo naturale, Righe universitarie 8mm, Quadretti matematici 5mm).

use crate::pdf_source::{default_pdf_source, PdfSource};
use cairo::{Context, LineCap, LineJoin, PdfMetadata, PdfSurface, PdfVersion};
use std::f64::consts::PI;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use uninote_core::coordinates::Rect2D;
use uninote_core::model::{
    Document, DocumentFormat, Item, ItemKind, Page, PageBackground, A4_HEIGHT_PT, A4_WIDTH_PT,
    MAX_BACKGROUND_LINES,
};
use uninote_storage::DocumentStore;
use uninote_stroke::geometry::CubicBezierSegment;

/// Colore di base per fogli accademici chiari: Bianco caldo naturale (#FAF9F6).
const WARM_WHITE: (f64, f64, f64) = (0.985, 0.980, 0.965);

/// Risoluzione di rasterizzazione degli sfondi PDF su backend non vettoriali (Pdfium): 300 DPI.
const PRINT_RENDER_SCALE: f64 = 300.0 / 72.0;

static TEMP_OUTPUT_COUNTER: AtomicU64 = AtomicU64::new(0);

/// Opzioni di configurazione per l'esportazione tipografica in PDF.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct PdfExportOptions {
    /// Se true, esporta su sfondo scuro Deep Slate (#172126) con inchiostri e griglie adattati;
    /// se false, esporta su sfondo chiaro naturale accademico (#FAF9F6).
    pub is_dark: bool,
}

/// Apre lo store immagini al più una volta e solo se il file esiste già (nessuna creazione
/// di database vuoti come effetto collaterale dell'export).
struct ImageAssetStore<'a> {
    path: Option<&'a Path>,
    store: Option<DocumentStore>,
    attempted: bool,
}

impl<'a> ImageAssetStore<'a> {
    fn new(path: Option<&'a Path>) -> Self {
        Self {
            path,
            store: None,
            attempted: false,
        }
    }

    fn get_or_open(&mut self) -> Option<&DocumentStore> {
        if !self.attempted {
            self.attempted = true;
            if let Some(path) = self.path {
                if path.is_file() {
                    self.store = DocumentStore::open_or_create(path).ok();
                }
            }
        }
        self.store.as_ref()
    }
}

/// Esporta un documento UniNote in un file PDF vettoriale multi-pagina ad alta fedeltà con opzioni tematiche.
///
/// Restituisce `Ok(())` al completamento, oppure un errore esplicito se il documento
/// è privo di pagine o si verificano errori I/O o Cairo.
pub fn export_to_pdf_with_options(
    document: &Document,
    output_path: &Path,
    options: &PdfExportOptions,
) -> Result<(), Box<dyn std::error::Error>> {
    export_to_pdf_with_store(document, output_path, options, None)
}

/// Esporta un documento UniNote in un file PDF vettoriale con supporto opzionale al database SQLite per asset immagini.
pub fn export_to_pdf_with_store(
    document: &Document,
    output_path: &Path,
    options: &PdfExportOptions,
    store_path: Option<&Path>,
) -> Result<(), Box<dyn std::error::Error>> {
    if document.pages.is_empty() {
        return Err("Impossibile esportare un documento privo di pagine".into());
    }
    if output_path.to_str().is_none() {
        return Err("Percorso di destinazione non valido (UTF-8 non conforme)".into());
    }
    if document.title.contains('\0') {
        return Err("Titolo documento non valido: contiene byte NUL".into());
    }
    ensure_output_not_source_pdf(document, output_path)?;

    let temp_path = temporary_output_path(output_path)?;
    let result: Result<(), Box<dyn std::error::Error>> = (|| {
        // Geometria calcolata una sola volta per pagina.
        let geometries: Vec<(f64, f64, f64, f64)> = document
            .pages
            .iter()
            .map(|page| calculate_page_geometry(document, page))
            .collect();
        let (first_w, first_h, _, _) = geometries[0];

        // 1. Inizializzazione della superficie PDF temporanea con le dimensioni della prima pagina
        let surface = PdfSurface::new(first_w, first_h, &temp_path)
            .map_err(|e| format!("Errore creazione cairo::PdfSurface: {:?}", e))?;
        surface
            .restrict(PdfVersion::_1_5)
            .map_err(|e| format!("Errore impostazione versione PDF: {:?}", e))?;

        if !document.title.trim().is_empty() {
            surface
                .set_metadata(PdfMetadata::Title, &document.title)
                .map_err(|e| format!("Errore metadati titolo: {:?}", e))?;
        }
        surface
            .set_metadata(
                PdfMetadata::Creator,
                concat!("UniNote Academic Suite (v", env!("CARGO_PKG_VERSION"), ")"),
            )
            .map_err(|e| format!("Errore metadati creator: {:?}", e))?;

        // Backend PDF locale creato solo se almeno una pagina ha sfondo PDF.
        let needs_pdf_source = document
            .pages
            .iter()
            .any(|page| matches!(page.background, PageBackground::PdfPage { .. }));
        let pdf_source: Option<Box<dyn PdfSource>> = if needs_pdf_source {
            Some(default_pdf_source(4))
        } else {
            None
        };
        let mut image_store = ImageAssetStore::new(store_path);

        // 2. Rendering sequenziale di ciascuna pagina
        for (idx, page) in document.pages.iter().enumerate() {
            let (page_w, page_h, shift_x, shift_y) = geometries[idx];
            if idx > 0 {
                surface
                    .set_size(page_w, page_h)
                    .map_err(|e| format!("Errore surface.set_size: {:?}", e))?;
            }

            let cr = Context::new(&surface)
                .map_err(|e| format!("Errore inizializzazione cairo::Context: {:?}", e))?;

            // 2.1. Rendering dello sfondo
            render_background(
                &cr,
                page,
                page_w,
                page_h,
                options.is_dark,
                pdf_source.as_deref(),
            )?;

            // 2.2. Rendering vettoriale dei tratti e delle immagini dello studente
            render_strokes(
                &cr,
                &page.items,
                shift_x,
                shift_y,
                options.is_dark,
                &mut image_store,
            )?;

            cr.show_page()
                .map_err(|e| format!("Errore cr.show_page: {:?}", e))?;
        }

        surface.finish();
        surface
            .status()
            .map_err(|e| format!("Errore finalizzazione PDF: {:?}", e))?;
        Ok(())
    })();

    match result {
        Ok(()) => {
            if let Err(err) = std::fs::rename(&temp_path, output_path) {
                let _ = std::fs::remove_file(&temp_path);
                return Err(format!("Errore scrittura file PDF finale: {err}").into());
            }
            Ok(())
        }
        Err(err) => {
            let _ = std::fs::remove_file(&temp_path);
            Err(err)
        }
    }
}

/// Genera un percorso temporaneo nella stessa directory del file di destinazione.
fn temporary_output_path(output_path: &Path) -> Result<PathBuf, Box<dyn std::error::Error>> {
    let parent = output_path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let file_name = output_path
        .file_name()
        .ok_or_else(|| "Percorso di destinazione non valido: manca il nome file".to_string())?;
    let id = TEMP_OUTPUT_COUNTER.fetch_add(1, Ordering::Relaxed);
    Ok(parent.join(format!(
        ".{}.tmp-{}-{}",
        file_name.to_string_lossy(),
        std::process::id(),
        id
    )))
}

/// Rifiuta l'esportazione se la destinazione coincide con un PDF sorgente usato come sfondo.
fn ensure_output_not_source_pdf(
    document: &Document,
    output_path: &Path,
) -> Result<(), Box<dyn std::error::Error>> {
    let canonical_output = std::fs::canonicalize(output_path).ok();
    for page in &document.pages {
        if let PageBackground::PdfPage { source_path, .. } = &page.background {
            let source = Path::new(source_path.as_str());
            let same = match (&canonical_output, std::fs::canonicalize(source).ok()) {
                (Some(a), Some(b)) => *a == *b,
                _ => source == output_path,
            };
            if same {
                return Err(format!(
                    "Il file di destinazione {} coincide con il PDF sorgente {}",
                    output_path.display(),
                    source.display()
                )
                .into());
            }
        }
    }
    Ok(())
}

/// Esporta un documento UniNote in un file PDF vettoriale multi-pagina ad alta fedeltà (default chiaro accademico).
pub fn export_to_pdf(
    document: &Document,
    output_path: &Path,
) -> Result<(), Box<dyn std::error::Error>> {
    export_to_pdf_with_options(document, output_path, &PdfExportOptions::default())
}

/// Canonicalizza il percorso del PDF sorgente e lo converte in stringa UTF-8 per lo storage.
fn resolve_pdf_source_path(
    pdf_path: &Path,
) -> Result<(PathBuf, String), Box<dyn std::error::Error>> {
    let canonical =
        std::fs::canonicalize(pdf_path).map_err(|err| -> Box<dyn std::error::Error> {
            format!(
                "File PDF non trovato o non accessibile {}: {err}",
                pdf_path.display()
            )
            .into()
        })?;
    let path_str = canonical
        .to_str()
        .ok_or_else(|| "Percorso PDF non valido (UTF-8 non conforme)".to_string())?
        .to_string();
    Ok((canonical, path_str))
}

/// Crea un nuovo `Document` importando tutte le pagine di un file PDF esterno.
pub fn import_from_pdf(pdf_path: &Path) -> Result<Document, Box<dyn std::error::Error>> {
    let (canonical, path_str) = resolve_pdf_source_path(pdf_path)?;

    let pdf_source = default_pdf_source(4);
    let n_pages = pdf_source
        .page_count(&canonical)
        .map_err(|err| -> Box<dyn std::error::Error> { err.into() })?;
    if n_pages == 0 {
        return Err("Il file PDF contiene 0 pagine".into());
    }

    let title = canonical
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("Documento PDF")
        .to_string();

    let mut pages = Vec::with_capacity(n_pages);
    for i in 0..n_pages {
        let (w, h) = pdf_source.page_size_pt(&canonical, i).map_err(
            |err| -> Box<dyn std::error::Error> {
                format!("Impossibile leggere la pagina {i} del PDF: {err}").into()
            },
        )?;
        let width = if w > 0.0 { w } else { A4_WIDTH_PT };
        let height = if h > 0.0 { h } else { A4_HEIGHT_PT };

        pages.push(Page::new_pdf_page(i, &path_str, i, width, height));
    }

    Ok(Document {
        id: uuid::Uuid::new_v4(),
        title,
        version: 1,
        format: DocumentFormat::Notebook,
        pages,
    })
}

/// Accoda le pagine di un file PDF a un documento esistente, restituendo il numero di pagine aggiunte.
///
/// L'operazione è atomica: le pagine nuove vengono raccolte in un vettore temporaneo e
/// aggiunte al documento solo se tutte sono state lette con successo.
pub fn append_pdf_pages(
    document: &mut Document,
    pdf_path: &Path,
) -> Result<usize, Box<dyn std::error::Error>> {
    let (canonical, path_str) = resolve_pdf_source_path(pdf_path)?;

    let pdf_source = default_pdf_source(4);
    let n_pages = pdf_source
        .page_count(&canonical)
        .map_err(|err| -> Box<dyn std::error::Error> { err.into() })?;
    if n_pages == 0 {
        return Ok(0);
    }

    let start_idx = document.pages.len();
    let mut new_pages = Vec::with_capacity(n_pages);
    for i in 0..n_pages {
        let (w, h) = pdf_source.page_size_pt(&canonical, i).map_err(
            |err| -> Box<dyn std::error::Error> {
                format!("Impossibile leggere la pagina {i} del PDF: {err}").into()
            },
        )?;
        let width = if w > 0.0 { w } else { A4_WIDTH_PT };
        let height = if h > 0.0 { h } else { A4_HEIGHT_PT };

        new_pages.push(Page::new_pdf_page(
            start_idx + i,
            &path_str,
            i,
            width,
            height,
        ));
    }

    document.pages.extend(new_pages);
    Ok(n_pages)
}

/// Calcola le dimensioni geometriche di esportazione di una pagina e i relativi shift di coordinate.
fn calculate_page_geometry(document: &Document, page: &Page) -> (f64, f64, f64, f64) {
    if document.format == DocumentFormat::Notebook
        && page.width.is_finite()
        && page.width > 0.0
        && page.height.is_finite()
        && page.height > 0.0
    {
        let page_rect = document.page_rect(page.index).unwrap_or(Rect2D::new(
            0.0,
            0.0,
            page.width,
            page.height,
        ));
        return (page.width, page.height, -page_rect.x, -page_rect.y);
    }

    // Modalità Lavagna Infinita: calcola il bounding box effettivo di tutti gli
    // elementi (tratti, immagini e caselle di testo), non solo dei tratti.
    if document.format == DocumentFormat::Whiteboard
        || page.width.is_infinite()
        || page.height.is_infinite()
    {
        let mut min_x = f64::INFINITY;
        let mut min_y = f64::INFINITY;
        let mut max_x = f64::NEG_INFINITY;
        let mut max_y = f64::NEG_INFINITY;

        for item in &page.items {
            // `Item::bounding_box` gestisce Stroke, Image e Text; normalizziamo
            // il rettangolo e scartiamo i valori non finiti.
            let Some(bounds) = item.bounding_box() else {
                continue;
            };
            let bounds = bounds.normalized();
            if !bounds.min_x.is_finite()
                || !bounds.min_y.is_finite()
                || !bounds.max_x.is_finite()
                || !bounds.max_y.is_finite()
            {
                continue;
            }

            // I tratti possono estendersi oltre i punti per lo spessore: il
            // bounding box include già i raggi dei punti, ma non il fallback
            // `base_width` (usato ad esempio per i dot con larghezza nulla).
            let mut bounds = bounds;
            if let ItemKind::Stroke(ref stroke) = item.kind {
                let mut radius = if stroke.style.base_width.is_finite() {
                    stroke.style.base_width.abs() / 2.0
                } else {
                    0.0
                };
                for point in &stroke.points {
                    if point.width.is_finite() {
                        radius = radius.max(point.width.abs() / 2.0);
                    }
                }
                bounds = bounds.expand(radius.max(0.5));
            }

            min_x = min_x.min(bounds.min_x);
            min_y = min_y.min(bounds.min_y);
            max_x = max_x.max(bounds.max_x);
            max_y = max_y.max(bounds.max_y);
        }

        if min_x.is_finite() && max_x.is_finite() && min_y.is_finite() && max_y.is_finite() {
            let margin = 40.0;
            let shift_x = margin - min_x;
            let shift_y = margin - min_y;
            let w = (max_x - min_x + margin * 2.0).max(A4_WIDTH_PT);
            let h = (max_y - min_y + margin * 2.0).max(A4_HEIGHT_PT);
            return (w, h, shift_x, shift_y);
        }
    }

    (A4_WIDTH_PT, A4_HEIGHT_PT, 0.0, 0.0)
}

/// Disegna il segnaposto per un PDF sorgente mancante o non apribile.
fn draw_pdf_placeholder(cr: &Context, w: f64, h: f64) -> Result<(), Box<dyn std::error::Error>> {
    cr.set_line_width(1.0);
    cr.set_source_rgba(0.90, 0.40, 0.40, 0.5);
    cr.rectangle(10.0, 10.0, w - 20.0, h - 20.0);
    cr.stroke()?;
    Ok(())
}

/// Renderizza lo sfondo della pagina (vettoriale Poppler, righe, quadretti, tema chiaro o scuro).
fn render_background(
    cr: &Context,
    page: &Page,
    w: f64,
    h: f64,
    is_dark: bool,
    pdf_source: Option<&dyn PdfSource>,
) -> Result<(), Box<dyn std::error::Error>> {
    cr.save()?;

    match &page.background {
        PageBackground::PdfPage {
            source_path,
            page_index,
            ..
        } => {
            // Per le slide e dispense PDF, riempimento base bianco ottico puro (#FFFFFF)
            cr.set_source_rgb(1.0, 1.0, 1.0);
            cr.rectangle(0.0, 0.0, w, h);
            cr.fill()?;

            let pdf_path = Path::new(source_path.as_str());
            match pdf_source {
                Some(source) => match source.page_size_pt(pdf_path, *page_index) {
                    Ok((pw, ph)) => {
                        if pw > 0.0 && ph > 0.0 && ((pw - w).abs() > 0.1 || (ph - h).abs() > 0.1) {
                            cr.scale(w / pw, h / ph);
                        }
                        source
                            .draw_page_for_printing_scaled(
                                pdf_path,
                                *page_index,
                                cr,
                                PRINT_RENDER_SCALE,
                            )
                            .map_err(|err| {
                                format!(
                                    "Errore rendering sfondo PDF '{}' pagina {}: {err}",
                                    pdf_path.display(),
                                    page_index
                                )
                            })?;
                    }
                    Err(_) => {
                        // Segnaposto se il file PDF originale non è reperibile su disco
                        draw_pdf_placeholder(cr, w, h)?;
                    }
                },
                None => {
                    draw_pdf_placeholder(cr, w, h)?;
                }
            }
        }
        _ => {
            if is_dark {
                // Tema scuro DMS Deep Slate (#172126)
                cr.set_source_rgb(0.090, 0.129, 0.149);
                cr.rectangle(0.0, 0.0, w, h);
                cr.fill()?;

                match &page.background {
                    PageBackground::Blank => {}
                    PageBackground::Ruled {
                        line_spacing,
                        margin_left,
                    } => {
                        let line_spacing = PageBackground::safe_line_spacing(*line_spacing);
                        let margin_left = PageBackground::safe_margin_left(*margin_left);
                        // Righe orizzontali DMS in tema scuro
                        cr.set_line_width(0.8);
                        cr.set_source_rgba(0.427, 0.824, 1.0, 0.18);
                        let mut y = 60.0;
                        let mut drawn = 0usize;
                        while y < h - 40.0 && drawn < MAX_BACKGROUND_LINES {
                            cr.move_to(0.0, y);
                            cr.line_to(w, y);
                            y += line_spacing;
                            drawn += 1;
                        }
                        cr.stroke()?;

                        // Margine sinistro Corallo DMS
                        cr.set_line_width(1.0);
                        cr.set_source_rgba(1.0, 0.706, 0.670, 0.35);
                        cr.move_to(margin_left, 0.0);
                        cr.line_to(margin_left, h);
                        cr.stroke()?;
                    }
                    PageBackground::Grid { grid_size } => {
                        let grid_size = PageBackground::safe_grid_size(*grid_size);
                        // Quadrettatura DMS in tema scuro
                        cr.set_line_width(0.7);
                        cr.set_source_rgba(0.427, 0.824, 1.0, 0.14);
                        let mut x = grid_size;
                        let mut drawn = 0usize;
                        while x < w && drawn < MAX_BACKGROUND_LINES {
                            cr.move_to(x, 0.0);
                            cr.line_to(x, h);
                            x += grid_size;
                            drawn += 1;
                        }
                        let mut y = grid_size;
                        drawn = 0;
                        while y < h && drawn < MAX_BACKGROUND_LINES {
                            cr.move_to(0.0, y);
                            cr.line_to(w, y);
                            y += grid_size;
                            drawn += 1;
                        }
                        cr.stroke()?;
                    }
                    PageBackground::PdfPage { .. } => unreachable!(),
                }
            } else {
                // Tema chiaro accademico: Bianco naturale (#FAF9F6)
                cr.set_source_rgb(WARM_WHITE.0, WARM_WHITE.1, WARM_WHITE.2);
                cr.rectangle(0.0, 0.0, w, h);
                cr.fill()?;

                match &page.background {
                    PageBackground::Blank => {}
                    PageBackground::Ruled {
                        line_spacing,
                        margin_left,
                    } => {
                        let line_spacing = PageBackground::safe_line_spacing(*line_spacing);
                        let margin_left = PageBackground::safe_margin_left(*margin_left);
                        // Righe orizzontali universitarie azzurro tenue
                        cr.set_line_width(0.8);
                        cr.set_source_rgba(0.35, 0.50, 0.70, 0.35);
                        let mut y = 60.0;
                        let mut drawn = 0usize;
                        while y < h - 40.0 && drawn < MAX_BACKGROUND_LINES {
                            cr.move_to(0.0, y);
                            cr.line_to(w, y);
                            y += line_spacing;
                            drawn += 1;
                        }
                        cr.stroke()?;

                        // Margine verticale sinistro accademico
                        cr.set_line_width(1.0);
                        cr.set_source_rgba(0.88, 0.35, 0.35, 0.35);
                        cr.move_to(margin_left, 0.0);
                        cr.line_to(margin_left, h);
                        cr.stroke()?;
                    }
                    PageBackground::Grid { grid_size } => {
                        let grid_size = PageBackground::safe_grid_size(*grid_size);
                        // Quadrettatura matematica ortogonale
                        cr.set_line_width(0.7);
                        cr.set_source_rgba(0.45, 0.60, 0.80, 0.28);
                        let mut x = grid_size;
                        let mut drawn = 0usize;
                        while x < w && drawn < MAX_BACKGROUND_LINES {
                            cr.move_to(x, 0.0);
                            cr.line_to(x, h);
                            x += grid_size;
                            drawn += 1;
                        }
                        let mut y = grid_size;
                        drawn = 0;
                        while y < h && drawn < MAX_BACKGROUND_LINES {
                            cr.move_to(0.0, y);
                            cr.line_to(w, y);
                            y += grid_size;
                            drawn += 1;
                        }
                        cr.stroke()?;
                    }
                    PageBackground::PdfPage { .. } => unreachable!(),
                }
            }
        }
    }

    cr.restore()?;
    Ok(())
}

#[inline]
fn item_is_underlay(item: &Item) -> bool {
    match &item.kind {
        ItemKind::Text(text) => text.is_underlay(),
        _ => false,
    }
}

/// Renderizza i tratti a mano libera e le immagini inserite dello studente
fn render_strokes(
    cr: &Context,
    items: &[Item],
    shift_x: f64,
    shift_y: f64,
    is_dark: bool,
    image_store: &mut ImageAssetStore<'_>,
) -> Result<(), Box<dyn std::error::Error>> {
    cr.save()?;
    if shift_x != 0.0 || shift_y != 0.0 {
        cr.translate(shift_x, shift_y);
    }

    let mut ordered: Vec<&Item> = items.iter().collect();
    ordered.sort_by_key(|item| (item.z_index, item.id));

    // Due passate coerenti con il canvas: prima gli Underlay, poi il livello Normal.
    for underlay_pass in [true, false] {
        for item in ordered.iter().copied() {
            if item_is_underlay(item) != underlay_pass {
                continue;
            }
            render_item(cr, item, is_dark, image_store)?;
        }
    }

    cr.restore()?;
    Ok(())
}

/// Renderizza un singolo elemento (tratto, immagine o testo) con la stessa semantica del canvas.
fn render_item(
    cr: &Context,
    item: &Item,
    is_dark: bool,
    image_store: &mut ImageAssetStore<'_>,
) -> Result<(), Box<dyn std::error::Error>> {
    match &item.kind {
        ItemKind::Stroke(ref stroke) => {
            if stroke.points.is_empty() {
                return Ok(());
            }

            cr.save()?;
            let adapted = crate::canvas::adapt_ink_color(stroke.style.color, is_dark);
            let is_semi_transparent = adapted.3 < 0.999;

            if is_semi_transparent {
                cr.push_group_with_content(cairo::Content::ColorAlpha);
                cr.set_source_rgb(adapted.0, adapted.1, adapted.2);
            } else {
                cr.set_source_rgba(adapted.0, adapted.1, adapted.2, adapted.3);
            }

            cr.set_line_cap(LineCap::Round);
            cr.set_line_join(LineJoin::Round);

            if stroke.points.len() == 1 || stroke.is_dot {
                // Punto singolo isolato (dot), stessa formula del canvas (PDF-18)
                let p = &stroke.points[0];
                let radius = (p.width / 2.0).max(0.05);
                cr.arc(p.x, p.y, radius, 0.0, 2.0 * PI);
                cr.fill()?;
            } else {
                match stroke.mode {
                    uninote_stroke::PipelineMode::Baseline => {
                        // Poligonale pura, coerente con il canvas (PDF-12)
                        for window in stroke.points.windows(2) {
                            let p0 = &window[0];
                            let p1 = &window[1];
                            let avg_w = ((p0.width + p1.width) / 2.0).max(0.05);
                            cr.set_line_width(avg_w);
                            cr.move_to(p0.x, p0.y);
                            cr.line_to(p1.x, p1.y);
                            cr.stroke()?;
                        }
                    }
                    uninote_stroke::PipelineMode::CatmullRomSpline
                    | uninote_stroke::PipelineMode::OneEuroFiltered => {
                        // Usa la cache Bézier se presente, altrimenti ricalcola (PDF-12)
                        let cached = stroke.bezier_segments();
                        let fallback: Vec<CubicBezierSegment>;
                        let segments: &[CubicBezierSegment] = if !cached.is_empty() {
                            cached
                        } else {
                            fallback =
                                uninote_stroke::geometry::catmull_rom_to_bezier(&stroke.points);
                            &fallback
                        };

                        if segments.is_empty() {
                            // Fallback di congiunzione diretta per sequenze degenerate
                            for window in stroke.points.windows(2) {
                                let p0 = &window[0];
                                let p1 = &window[1];
                                let avg_w = ((p0.width + p1.width) / 2.0).max(0.05);
                                cr.set_line_width(avg_w);
                                cr.move_to(p0.x, p0.y);
                                cr.line_to(p1.x, p1.y);
                                cr.stroke()?;
                            }
                        } else {
                            for seg in segments {
                                let len = seg.approximate_length();
                                let width_diff = (seg.width1 - seg.width0).abs();
                                if width_diff < 0.25 || len <= 3.0 {
                                    let avg_w = (seg.width0 + seg.width1) / 2.0;
                                    cr.set_line_width(avg_w.max(0.05));
                                    cr.move_to(seg.p0.0, seg.p0.1);
                                    cr.curve_to(
                                        seg.cp1.0, seg.cp1.1, seg.cp2.0, seg.cp2.1, seg.p1.0,
                                        seg.p1.1,
                                    );
                                    cr.stroke()?;
                                } else {
                                    // Spessore variabile da pressione: suddivisione come sul canvas (PDF-13)
                                    let steps = ((len / 2.0).ceil() as usize).clamp(2, 16);
                                    let mut prev_pt = seg.p0;
                                    let mut prev_w = seg.width0;
                                    for s in 1..=steps {
                                        let t = (s as f64) / (steps as f64);
                                        let pt = seg.evaluate(t);
                                        let w = seg.evaluate_width(t);
                                        cr.set_line_width(((prev_w + w) / 2.0).max(0.05));
                                        cr.move_to(prev_pt.0, prev_pt.1);
                                        cr.line_to(pt.0, pt.1);
                                        cr.stroke()?;
                                        prev_pt = pt;
                                        prev_w = w;
                                    }
                                }
                            }
                        }
                    }
                }
            }

            if is_semi_transparent {
                let _ = cr.pop_group_to_source();
                let _ = cr.paint_with_alpha(adapted.3);
            }

            cr.restore()?;
        }
        ItemKind::Image(ref img) => {
            // Il borrow della cache resta confinato al lookup: nessun prestito RefCell durante il paint.
            let surface_opt = {
                let cache_rc = crate::image_cache::get_global_image_cache();
                let mut cache = cache_rc.borrow_mut();
                if let Some(surf) = cache.get(&img.asset_hash) {
                    Some(surf)
                } else if let Some(store) = image_store.get_or_open() {
                    cache.get_or_load_from_store(&img.asset_hash, store)
                } else {
                    None
                }
            };

            let Some(surface) = surface_opt else {
                return Err(format!(
                    "Asset immagine mancante per l'esportazione: {}",
                    img.asset_hash
                )
                .into());
            };

            let surf_w = surface.width() as f64;
            let surf_h = surface.height() as f64;
            if surf_w > 0.0 && surf_h > 0.0 {
                let dest_x = img.bbox.min_x;
                let dest_y = img.bbox.min_y;
                let dest_w = img.bbox.width();
                let dest_h = img.bbox.height();
                if dest_w > 0.0 && dest_h > 0.0 {
                    cr.save()?;
                    cr.translate(dest_x, dest_y);
                    cr.scale(dest_w / surf_w, dest_h / surf_h);
                    cr.set_source_surface(&surface, 0.0, 0.0)?;
                    let pattern = cr.source();
                    pattern.set_filter(cairo::Filter::Bilinear);
                    let opacity = img.opacity.clamp(0.0, 1.0);
                    if opacity < 0.999 {
                        cr.paint_with_alpha(opacity)?;
                    } else {
                        cr.paint()?;
                    }
                    cr.restore()?;
                }
            }
        }
        ItemKind::Text(ref text) => {
            crate::markdown_renderer::draw_text_item(cr, text, is_dark);
        }
    }
    Ok(())
}
