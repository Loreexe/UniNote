use gtk4::gdk;
use gtk4::gio;
use gtk4::glib;
use gtk4::prelude::*;
use serde::{Deserialize, Serialize};
use std::cell::RefCell;
use std::rc::Rc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use uninote_core::{DocumentFormat, Item, ItemKind};
use uninote_stroke::Rect;

/// Limite massimo del payload JSON accettato dagli appunti (8 MiB).
pub const MAX_CLIPBOARD_JSON_BYTES: usize = 8 * 1024 * 1024;
/// Limite massimo di elementi per payload clipboard.
pub const MAX_CLIPBOARD_ITEMS: usize = 20_000;
/// Limite massimo del contatore di incolla consecutivi.
pub const MAX_PASTE_COUNT: usize = 1_000_000;
/// Limite massimo di byte letti per un'immagine dagli appunti (32 MiB).
pub const MAX_CLIPBOARD_IMAGE_BYTES: usize = 32 * 1024 * 1024;
/// Limite massimo di pixel decodificabili da un'immagine clipboard (16 MP).
pub const MAX_CLIPBOARD_IMAGE_PIXELS: u64 = 16 * 1024 * 1024;
const IMAGE_READ_CHUNK_BYTES: usize = 64 * 1024;

/// MIME type standard per la serializzazione degli appunti di UniNote.
pub const MIME_UNINOTE_SELECTION: &str = "application/x-uninote-strokes+json";
/// MIME type di fallback per compatibilità testuale UTF-8.
pub const MIME_TEXT_PLAIN: &str = "text/plain;charset=utf-8";

/// MIME types riconosciuti per immagini raster negli appunti di sistema.
pub const IMAGE_MIME_TYPES: &[&str] = &[
    "image/png",
    "image/jpeg",
    "image/jpg",
    "image/webp",
    "image/bmp",
    "image/tiff",
    "image/x-png",
];

/// Payload immagine estratto dagli appunti di sistema normalizzato in PNG deterministico.
#[derive(Debug, Clone)]
pub struct ClipboardImage {
    /// Byte compressi in formato PNG deterministico.
    pub bytes: Vec<u8>,
    /// Larghezza originale in pixel.
    pub width: u32,
    /// Altezza originale in pixel.
    pub height: u32,
    /// MIME type standard dell'immagine (tipicamente "image/png").
    pub mime_type: String,
}

/// Dati contenuti negli appunti (in memoria e serializzabili).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ClipboardData {
    /// Formato del documento sorgente (Notebook A4 o Whiteboard).
    pub source_format: DocumentFormat,
    /// ID del documento sorgente (se disponibile).
    #[serde(default)]
    pub source_doc_id: Option<uuid::Uuid>,
    /// Indice della pagina sorgente (se disponibile).
    pub source_page_index: Option<usize>,
    /// Dimensioni (larghezza, altezza) della pagina sorgente (se applicabile).
    pub source_page_size: Option<(f64, f64)>,
    /// Bounding box complessivo originale degli elementi in coordinate documento.
    pub original_bbox: Rect,
    /// Centro geometrico del bounding box originale in coordinate documento.
    pub original_center: (f64, f64),
    /// Tratti/elementi clonati (con cache Bézier e bbox popolata).
    pub items: Vec<Item>,
    /// Conteggio delle operazioni di incolla consecutive effettuate per questo payload.
    #[serde(default)]
    pub paste_count: usize,
    /// Offset del viewport al momento della copia (per rilevamento pan/spostamento vista).
    #[serde(default)]
    pub source_viewport_offset: Option<(f64, f64)>,
}

/// Contenitore statico thread-safe globale in memoria per zero-lag synchronous access.
pub static APP_CLIPBOARD: OnceLock<Arc<Mutex<Option<ClipboardData>>>> = OnceLock::new();

/// Contatore di generazione della clipboard: invalida letture asincrone obsolete.
static CLIPBOARD_GENERATION: AtomicU64 = AtomicU64::new(0);

/// Restituisce la generazione corrente della clipboard interna.
pub fn current_clipboard_generation() -> u64 {
    CLIPBOARD_GENERATION.load(Ordering::SeqCst)
}

/// Incrementa la generazione e restituisce il nuovo valore.
fn bump_clipboard_generation() -> u64 {
    CLIPBOARD_GENERATION
        .fetch_add(1, Ordering::SeqCst)
        .saturating_add(1)
}

/// Restituisce l'istanza globale condivisa degli appunti in memoria.
pub fn get_app_clipboard() -> Arc<Mutex<Option<ClipboardData>>> {
    APP_CLIPBOARD
        .get_or_init(|| Arc::new(Mutex::new(None)))
        .clone()
}

fn clipboard_validation_error(message: impl Into<String>) -> serde_json::Error {
    serde_json::Error::io(std::io::Error::new(
        std::io::ErrorKind::InvalidData,
        message.into(),
    ))
}

fn finite_pair(value: (f64, f64)) -> bool {
    value.0.is_finite() && value.1.is_finite()
}

fn valid_rect(rect: &Rect) -> bool {
    rect.min_x.is_finite()
        && rect.min_y.is_finite()
        && rect.max_x.is_finite()
        && rect.max_y.is_finite()
        && rect.min_x <= rect.max_x
        && rect.min_y <= rect.max_y
}

fn valid_color(color: (f64, f64, f64, f64)) -> bool {
    color.0.is_finite() && color.1.is_finite() && color.2.is_finite() && color.3.is_finite()
}

fn valid_color_array(color: [f64; 4]) -> bool {
    color.iter().all(|c| c.is_finite())
}

fn validate_item(item: &Item) -> Result<(), String> {
    match &item.kind {
        ItemKind::Stroke(stroke) => {
            if !valid_color(stroke.style.color)
                || !stroke.style.base_width.is_finite()
                || !stroke.style.min_width_factor.is_finite()
                || !stroke.style.max_width_factor.is_finite()
            {
                return Err("stile tratto non finito".to_string());
            }
            for point in &stroke.points {
                if !point.x.is_finite()
                    || !point.y.is_finite()
                    || !point.pressure.is_finite()
                    || !point.width.is_finite()
                {
                    return Err("punto tratto non finito".to_string());
                }
            }
            for sample in &stroke.raw_samples {
                if !finite_pair(sample.position)
                    || sample.pressure.is_some_and(|p| !p.is_finite())
                    || sample
                        .tilt
                        .is_some_and(|t| !t.0.is_finite() || !t.1.is_finite())
                {
                    return Err("campione grezzo non finito".to_string());
                }
            }
        }
        ItemKind::Image(image) => {
            if !valid_rect(&image.bbox) || !image.opacity.is_finite() {
                return Err("geometria immagine non valida".to_string());
            }
        }
        ItemKind::Text(text) => {
            if !valid_rect(&text.bbox)
                || !text.font_size.is_finite()
                || text.font_size <= 0.0
                || !valid_color_array(text.text_color)
                || text.background_fill.is_some_and(|c| !valid_color_array(c))
                || text.border_color.is_some_and(|c| !valid_color_array(c))
            {
                return Err("geometria testo non valida".to_string());
            }
        }
    }
    Ok(())
}

/// Valida il payload clipboard: limiti dimensionali, valori finiti e paste_count.
pub fn validate_clipboard_data(data: &ClipboardData) -> Result<(), String> {
    if data.items.len() > MAX_CLIPBOARD_ITEMS {
        return Err(format!(
            "troppi elementi clipboard: {} > {MAX_CLIPBOARD_ITEMS}",
            data.items.len()
        ));
    }
    if data.paste_count > MAX_PASTE_COUNT {
        return Err(format!(
            "paste_count fuori limite: {} > {MAX_PASTE_COUNT}",
            data.paste_count
        ));
    }
    if !finite_pair(data.original_center) || !valid_rect(&data.original_bbox) {
        return Err("coordinate clipboard non finite".to_string());
    }
    if let Some((w, h)) = data.source_page_size {
        if !w.is_finite() || !h.is_finite() || w <= 0.0 || h <= 0.0 {
            return Err("dimensioni pagina sorgente non valide".to_string());
        }
    }
    if let Some(offset) = data.source_viewport_offset {
        if !finite_pair(offset) {
            return Err("offset viewport non finito".to_string());
        }
    }
    for item in &data.items {
        validate_item(item)?;
    }
    Ok(())
}

/// Serializza la struttura `ClipboardData` in stringa JSON.
///
/// Rifiuta payload con valori non finiti (es. NaN/Inf), oltre i limiti o con
/// `paste_count` anomalo: evita la serializzazione silenziosa di `null`.
pub fn serialize_clipboard(data: &ClipboardData) -> Result<String, serde_json::Error> {
    validate_clipboard_data(data).map_err(clipboard_validation_error)?;
    serde_json::to_string(data)
}

/// Deserializza una stringa JSON in `ClipboardData` applicando limiti e validazione.
pub fn deserialize_clipboard(json: &str) -> Result<ClipboardData, serde_json::Error> {
    if json.len() > MAX_CLIPBOARD_JSON_BYTES {
        return Err(clipboard_validation_error(format!(
            "payload clipboard troppo grande: {} byte > {MAX_CLIPBOARD_JSON_BYTES}",
            json.len()
        )));
    }
    let data: ClipboardData = serde_json::from_str(json)?;
    validate_clipboard_data(&data).map_err(clipboard_validation_error)?;
    Ok(data)
}

/// Imposta i dati negli appunti in memoria ed esegue il broadcast su GdkClipboard di sistema.
pub fn set_clipboard_data(mut data: ClipboardData) {
    // La lavagna infinita usa dimensioni pagina infinite come sentinella interna:
    // non sono un payload valido da serializzare (diventerebbero `null` in JSON).
    if let Some((w, h)) = data.source_page_size {
        if !w.is_finite() || !h.is_finite() || w <= 0.0 || h <= 0.0 {
            data.source_page_size = None;
        }
    }
    let item_count = data.items.len();
    let serialized = match serialize_clipboard(&data) {
        Ok(json) => Some(json),
        Err(err) => {
            eprintln!("[UniNote] Payload clipboard non valido rifiutato: {err}");
            None
        }
    };

    // 1. Memorizzazione sincrona in-memory a latenza zero; invalida letture async in corso.
    bump_clipboard_generation();
    let cb = get_app_clipboard();
    if let Ok(mut lock) = cb.lock() {
        // In caso di payload non valido non lasciamo dati obsoleti riutilizzabili.
        *lock = serialized.as_ref().map(|_| data);
    };

    // 2. Broadcast asincrono su GdkClipboard per finestre/processi paralleli.
    // `text/plain` contiene un riepilogo leggibile, non il JSON grezzo.
    if let Some(json_str) = serialized {
        if let Some(display) = gdk::Display::default() {
            let sys_cb = display.clipboard();
            let bytes = glib::Bytes::from(json_str.as_bytes());
            let summary = format!("Selezione UniNote ({item_count} elementi)");
            let text_bytes = glib::Bytes::from(summary.as_bytes());
            let p_app = gdk::ContentProvider::for_bytes(MIME_UNINOTE_SELECTION, &bytes);
            let p_txt = gdk::ContentProvider::for_bytes(MIME_TEXT_PLAIN, &text_bytes);
            let union = gdk::ContentProvider::new_union(&[p_app, p_txt]);
            let _ = sys_cb.set_content(Some(&union));
        }
    }
}

/// Recupera i dati dagli appunti.
/// Controlla prioritariamente la cache in memoria e, se vuota,
/// tenta la deserializzazione dai payload disponibili in memoria.
pub fn get_clipboard_data() -> Option<ClipboardData> {
    let cb = get_app_clipboard();
    let lock = cb.lock().ok()?;
    (*lock).clone()
}

/// Incrementa il contatore di incolla consecutivi e restituisce il valore precedente.
pub fn advance_paste_count() -> usize {
    let cb = get_app_clipboard();
    let mut lock = match cb.lock() {
        Ok(guard) => guard,
        Err(_) => return 0,
    };
    if let Some(ref mut data) = *lock {
        let prev = data.paste_count;
        data.paste_count = prev.saturating_add(1).min(MAX_PASTE_COUNT);
        prev
    } else {
        0
    }
}

/// Resetta/svuota gli appunti in memoria.
pub fn clear_clipboard() {
    bump_clipboard_generation();
    let cb = get_app_clipboard();
    if let Ok(mut lock) = cb.lock() {
        *lock = None;
    };
}

/// Applica il testo proveniente dalla clipboard esterna solo se la generazione è ancora valida.
///
/// Un testo non riconosciuto come payload UniNote svuota la cache interna per evitare di
/// riutilizzare tratti obsoleti. Restituisce `true` solo se il payload è stato applicato.
pub fn apply_external_clipboard_text(text: Option<&str>, expected_generation: u64) -> bool {
    if current_clipboard_generation() != expected_generation {
        return false;
    }
    let Some(text) = text else {
        clear_clipboard();
        return false;
    };
    match deserialize_clipboard(text) {
        Ok(data) => {
            if current_clipboard_generation() != expected_generation {
                return false;
            }
            let in_mem = get_app_clipboard();
            let applied = if let Ok(mut lock) = in_mem.lock() {
                *lock = Some(data);
                true
            } else {
                false
            };
            applied
        }
        Err(_) => {
            clear_clipboard();
            false
        }
    }
}

/// Legge in modo asincrono un'immagine o texture da `gdk::Clipboard`.
///
/// Workflow:
/// 1. Tenta prioritariamente `gdk::Clipboard::read_texture_async`. Se disponibile,
///    controlla il budget pixel e normalizza i pixel in PNG tramite `save_to_png_bytes()`.
/// 2. In caso di fallimento o assenza di texture diretta, esegue il fallback su stream
///    binario tramite `gdk::Clipboard::read_async` + `read_bytes_async` incrementale
///    (nessuna lettura bloccante sul thread UI) con limite byte/pixel.
/// 3. Converte i byte ricevuti in `gdk::Texture` tramite `Texture::from_bytes` e
///    successivamente in PNG tramite `save_to_png_bytes()`.
/// 4. Se nessun formato valido è presente o se l'ambiente è headless, invoca `callback(None)`.
pub fn read_clipboard_image_async<F>(callback: F)
where
    F: FnOnce(Option<ClipboardImage>) + 'static,
{
    let Some(display) = gdk::Display::default() else {
        callback(None);
        return;
    };

    let clipboard = display.clipboard();
    let generation = current_clipboard_generation();
    let callback_slot: Rc<RefCell<Option<F>>> = Rc::new(RefCell::new(Some(callback)));
    let invoke: Rc<dyn Fn(Option<ClipboardImage>)> = Rc::new(move |image| {
        if let Some(cb) = callback_slot.borrow_mut().take() {
            cb(image);
        }
    });

    let invoke_texture = invoke.clone();
    let clipboard_for_texture = clipboard.clone();
    // 1. Tenta prioritariamente la lettura diretta come texture GDK
    clipboard.read_texture_async(gio::Cancellable::NONE, move |res| {
        if current_clipboard_generation() != generation {
            invoke_texture(None);
            return;
        }
        match res {
            Ok(Some(texture)) => {
                let converted = texture_to_clipboard_image(&texture);
                invoke_texture(converted);
            }
            _ => {
                // 2. Fallback: lettura stream asincrona per formati raster alternativi
                let fallback_clipboard = clipboard_for_texture.clone();
                let invoke_stream = invoke_texture.clone();
                let fallback_clipboard_check = fallback_clipboard.clone();
                fallback_clipboard.read_async(
                    IMAGE_MIME_TYPES,
                    glib::Priority::DEFAULT,
                    gio::Cancellable::NONE,
                    move |stream_res| {
                        if current_clipboard_generation() != generation
                            || !formats_have_image(&fallback_clipboard_check.formats())
                        {
                            invoke_stream(None);
                            return;
                        }
                        match stream_res {
                            Ok((stream, _out_mime)) => {
                                let buffer = Rc::new(RefCell::new(Vec::new()));
                                let done_invoke = invoke_stream.clone();
                                let done: Rc<dyn Fn(Option<Vec<u8>>)> = Rc::new(move |raw| {
                                    let Some(raw_data) = raw else {
                                        done_invoke(None);
                                        return;
                                    };
                                    let glib_bytes = glib::Bytes::from(&raw_data);
                                    let converted = gdk::Texture::from_bytes(&glib_bytes)
                                        .ok()
                                        .and_then(|texture| texture_to_clipboard_image(&texture));
                                    done_invoke(converted);
                                });
                                read_stream_limited_async(stream, buffer, generation, done);
                            }
                            Err(_) => {
                                invoke_stream(None);
                            }
                        }
                    },
                );
            }
        }
    });
}

fn texture_to_clipboard_image(texture: &gdk::Texture) -> Option<ClipboardImage> {
    let w = texture.width();
    let h = texture.height();
    if w <= 0 || h <= 0 {
        return None;
    }
    let pixels = (w as u64).checked_mul(h as u64)?;
    if pixels > MAX_CLIPBOARD_IMAGE_PIXELS {
        return None;
    }
    let png_bytes = texture.save_to_png_bytes();
    if png_bytes.is_empty() || png_bytes.len() > MAX_CLIPBOARD_IMAGE_BYTES {
        return None;
    }
    Some(ClipboardImage {
        bytes: png_bytes.to_vec(),
        width: w as u32,
        height: h as u32,
        mime_type: "image/png".to_string(),
    })
}

fn read_stream_limited_async(
    stream: gio::InputStream,
    buffer: Rc<RefCell<Vec<u8>>>,
    generation: u64,
    done: Rc<dyn Fn(Option<Vec<u8>>)>,
) {
    let next_stream = stream.clone();
    let next_buffer = buffer.clone();
    let next_done = done.clone();
    stream.read_bytes_async(
        IMAGE_READ_CHUNK_BYTES,
        glib::Priority::DEFAULT,
        gio::Cancellable::NONE,
        move |res| {
            if current_clipboard_generation() != generation {
                next_done(None);
                return;
            }
            match res {
                Ok(bytes) => {
                    let len = bytes.len();
                    if len == 0 {
                        let data = std::mem::take(&mut *next_buffer.borrow_mut());
                        next_done(if data.is_empty() { None } else { Some(data) });
                        return;
                    }
                    {
                        let mut buf = next_buffer.borrow_mut();
                        if buf.len().saturating_add(len) > MAX_CLIPBOARD_IMAGE_BYTES {
                            drop(buf);
                            next_done(None);
                            return;
                        }
                        buf.extend_from_slice(&bytes);
                    }
                    read_stream_limited_async(
                        next_stream.clone(),
                        next_buffer.clone(),
                        generation,
                        next_done.clone(),
                    );
                }
                Err(_) => next_done(None),
            }
        },
    );
}

/// Verifica se i formati della clipboard contengono un'immagine raster.
fn formats_have_image(formats: &gdk::ContentFormats) -> bool {
    formats.contains_type(gdk::Texture::static_type())
        || IMAGE_MIME_TYPES
            .iter()
            .any(|mime| formats.contain_mime_type(mime))
}

/// Gestisce una variazione della clipboard di sistema: valida i formati e scarta
/// eventuali callback asincroni obsoleti tramite il contatore di generazione.
fn handle_system_clipboard_change(cb: &gdk::Clipboard) {
    let generation = bump_clipboard_generation();
    let formats = cb.formats();
    let has_image = formats_have_image(&formats);
    let has_uninote = formats.contain_mime_type(MIME_UNINOTE_SELECTION);

    if cb.is_local() {
        // set_clipboard_data pubblica sempre MIME_UNINOTE_SELECTION: un contenuto locale
        // privo di questo formato (es. testo copiato da un campo della stessa app) non deve
        // lasciare in cache vecchi tratti UniNote.
        if has_image || !has_uninote {
            clear_clipboard();
        }
        return;
    }

    if has_image || !has_uninote {
        clear_clipboard();
        return;
    }

    let cb_for_read = cb.clone();
    cb.read_text_async(gtk4::gio::Cancellable::NONE, move |res| {
        if current_clipboard_generation() != generation {
            return;
        }
        let current_formats = cb_for_read.formats();
        if formats_have_image(&current_formats)
            || !current_formats.contain_mime_type(MIME_UNINOTE_SELECTION)
        {
            clear_clipboard();
            return;
        }
        let text = match res {
            Ok(Some(text)) => Some(text),
            _ => None,
        };
        let _ = apply_external_clipboard_text(text.as_deref(), generation);
    });
}

/// Inizializza l'ascoltatore di cambio clipboard di sistema per sincronizzazione tra processi.
/// L'inizializzazione (sync iniziale inclusa) è idempotente e avviene una sola volta.
pub fn init_system_clipboard_sync() {
    static INIT_ONCE: std::sync::Once = std::sync::Once::new();
    INIT_ONCE.call_once(|| {
        if let Some(display) = gdk::Display::default() {
            let sys_cb = display.clipboard();
            // 1. Sincronizzazione iniziale immediata se la clipboard contiene dati esterni.
            handle_system_clipboard_change(&sys_cb);
            // 2. Ascoltatore reattivo per futuri aggiornamenti esterni.
            sys_cb.connect_changed(handle_system_clipboard_change);
        }
    });
}
