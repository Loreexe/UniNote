//! Editor testuale inline per il layer di fondo A4 e le caselle di testo trasparenti.
//!
//! Il modulo implementa una macchina a stati priva di widget GTK che mantiene il
//! buffer UTF-8, la posizione del cursore (in byte), la geometria del riquadro e
//! lo stile tipografico. Il canvas la consuma per l'attivazione, per il rendering
//! live (tramite [`InlineTextEditor::build_display_item`] e
//! [`InlineTextEditor::caret_rect`]) e per il commit atomico sulla cronologia.
//!
//! Il layout tipografico è delegato a Pango e l'altezza del riquadro è calcolata
//! con il reflow di [`measure_text_item_height`]: allargando o restringendo la
//! larghezza l'altezza viene ricalcolata senza deformare il font.
//!
//! Ciclo di vita tipico: `activate_*` per aprire l'editor, i metodi di mutazione
//! del buffer per la tastiera, `build_display_item`/`caret_rect` per il disegno
//! live e infine `commit_command` (preceduto da `should_prune_on_commit` per il
//! caso di svuotamento) per chiudere l'editing applicando un [`DocCommand`].

use crate::markdown_renderer::{
    measure_plain_text_height, measure_text_item_height_for_layer, plain_edit_preview_text,
    text_item_content_width,
};
use glib;
use gtk4::pango;
use pangocairo;
use uninote_core::command::DocCommand;
use uninote_core::coordinates::{Rect2D, Viewport};
use uninote_core::model::{Item, ItemId, TextItem, TextLayer, A4_WIDTH_PT};
use uninote_stroke::types::Rect;
use uuid::Uuid;

/// Margine tipografico orizzontale e verticale del foglio A4 in punti.
pub const A4_MARGIN_PT: f64 = 54.0;
/// Larghezza utile del foglio A4 al netto dei due margini: 487,28 pt.
pub const A4_USABLE_WIDTH_PT: f64 = A4_WIDTH_PT - 2.0 * A4_MARGIN_PT;
/// Larghezza predefinita di una nuova casella di testo trasparente.
pub const DEFAULT_TEXT_BOX_WIDTH_PT: f64 = 200.0;
/// Larghezza minima consentita per una casella di testo (sotto si perde la parola).
pub const MIN_TEXT_BOX_WIDTH_PT: f64 = 60.0;
/// Dimensione predefinita del font in punti.
pub const DEFAULT_FONT_SIZE_PT: f64 = 16.0;
/// Spessore del cursore di testo in punti.
pub const CARET_THICKNESS_PT: f64 = 1.5;
/// Intervallo di lampeggio del cursore in millisecondi.
pub const CARET_BLINK_INTERVAL_MS: u64 = 500;
/// Padding interno del riquadro testo, allineato a `markdown_renderer`.
pub use crate::markdown_renderer::TEXT_ITEM_PADDING_PT;

/// Altezza minima (in punti) del rettangolo del cursore.
const MIN_CARET_HEIGHT_PT: f64 = 4.0;
/// Dimensione minima del font accettata da Pango (protezione input non finiti).
const MIN_FONT_SIZE_PT: f64 = 4.0;
/// Dimensione massima del font accettata da Pango (protezione input non finiti).
const MAX_FONT_SIZE_PT: f64 = 288.0;
/// Colore di testo predefinito: alpha 0 = automatico, risolto dal renderer
/// nel colore del tema chiaro/scuro dell'app.
const DEFAULT_TEXT_COLOR: [f64; 4] = [0.0, 0.0, 0.0, 0.0];
/// Altezza di ripiego per un buffer vuoto, coerente con `measure_text_item_height`.
const EMPTY_BUFFER_HEIGHT_PT: f64 = 28.0;

/// Arrotonda un indice byte alla boundary di carattere valida immediatamente
/// precedente (mai oltre la lunghezza del buffer).
fn floor_char_boundary(text: &str, idx: usize) -> usize {
    let mut safe = idx.min(text.len());
    while safe > 0 && !text.is_char_boundary(safe) {
        safe -= 1;
    }
    safe
}

/// Restituisce la boundary di carattere che precede `idx`, oppure 0.
fn prev_char_boundary(text: &str, idx: usize) -> usize {
    let safe = floor_char_boundary(text, idx);
    text[..safe]
        .char_indices()
        .next_back()
        .map(|(i, _)| i)
        .unwrap_or(0)
}

/// Restituisce la boundary di carattere che segue `idx`, oppure la fine del buffer.
fn next_char_boundary(text: &str, idx: usize) -> usize {
    let safe = floor_char_boundary(text, idx);
    text[safe..]
        .chars()
        .next()
        .map(|c| safe + c.len_utf8())
        .unwrap_or(safe)
}

/// Verifica che tutti i componenti del rettangolo siano finiti.
fn rect_is_finite(rect: &Rect) -> bool {
    rect.min_x.is_finite()
        && rect.min_y.is_finite()
        && rect.max_x.is_finite()
        && rect.max_y.is_finite()
}

/// Normalizza una dimensione del font in un intervallo sicuro per Pango.
fn sanitize_font_size(font_size: f64) -> f64 {
    if font_size.is_finite() && font_size > 0.0 {
        font_size.clamp(MIN_FONT_SIZE_PT, MAX_FONT_SIZE_PT)
    } else {
        DEFAULT_FONT_SIZE_PT
    }
}

/// Applica il clamp minimo alla larghezza del riquadro e ripiega su un valore
/// predefinito per input non finiti.
fn sanitize_box_width(width: f64) -> f64 {
    if width.is_finite() {
        width.max(MIN_TEXT_BOX_WIDTH_PT)
    } else {
        DEFAULT_TEXT_BOX_WIDTH_PT
    }
}

/// Normalizza il rettangolo di pagina per l'editor: se non valido ripiega sulla
/// geometria A4 storica della pagina indicata.
fn safe_page_rect(page_index: usize, page: Rect2D) -> Rect2D {
    if page.x.is_finite()
        && page.y.is_finite()
        && page.width.is_finite()
        && page.height.is_finite()
        && page.width > 0.0
        && page.height > 0.0
    {
        page
    } else {
        Viewport::page_rect(page_index)
    }
}

/// Calcola ancoraggio e larghezza utile del layer Underlay sul rettangolo reale
/// della pagina (margini tipografici costanti, larghezza derivata dal foglio).
fn underlay_metrics(page: &Rect2D) -> ((f64, f64), f64) {
    let anchor = (page.x + A4_MARGIN_PT, page.y + A4_MARGIN_PT);
    let usable_width = (page.width - 2.0 * A4_MARGIN_PT).max(MIN_TEXT_BOX_WIDTH_PT);
    (anchor, usable_width)
}

/// Sostituisce con un ripiego le coordinate di ancoraggio non finite.
fn sanitize_anchor(anchor: (f64, f64), fallback: (f64, f64)) -> (f64, f64) {
    let x = if anchor.0.is_finite() {
        anchor.0
    } else {
        fallback.0
    };
    let y = if anchor.1.is_finite() {
        anchor.1
    } else {
        fallback.1
    };
    (x, y)
}

/// Normalizza il colore RGBA in [0,1], proteggendo Cairo/Pango da valori non finiti.
fn sanitize_color(color: [f64; 4]) -> [f64; 4] {
    let mut out = DEFAULT_TEXT_COLOR;
    for (slot, value) in out.iter_mut().zip(color.iter()) {
        if value.is_finite() {
            *slot = value.clamp(0.0, 1.0);
        }
    }
    out
}

// Font map Pango condiviso per il contesto di layout dell'editor.
//
// `pango::Context::new()` crea un contesto privo di font map: i layout
// risulterebbero vuoti (metriche 0x0 e `Pango-CRITICAL font_map != NULL`)
// finché il contesto non viene collegato a una font map reale. In GTK la font
// map arriva dal display; qui, per restare indipendenti dal widget e testabili
// in headless, si usa la font map PangoCairo (la stessa impiegata da
// `markdown_renderer`), creata una sola volta per thread.
thread_local! {
    static SHARED_FONT_MAP: pango::FontMap = pangocairo::FontMap::new();
}

/// Macchina a stati dell'editing testuale inline.
///
/// Tutti i campi sono pubblici perché il canvas li interroga direttamente per il
/// rendering (cursore, geometria, colore) e per gli aggiornamenti del lampeggio.
#[derive(Debug)]
pub struct InlineTextEditor {
    pub is_active: bool,
    pub page_index: usize,
    pub page_id: Uuid,
    pub target_item_id: Option<ItemId>,
    pub layer: TextLayer,
    pub buffer: String,
    pub cursor_byte_idx: usize,
    pub anchor_doc_x: f64,
    pub anchor_doc_y: f64,
    pub width: f64,
    pub font_size: f64,
    pub text_color: [f64; 4],
    pub caret_visible: bool,
    pub blink_source_id: Option<glib::SourceId>,
    pub original_text: String,
    pub original_bbox: Rect,
    pub original_z_index: i64,
}

impl InlineTextEditor {
    /// Costruttore inattivo: è lo stato iniziale di `CanvasState`.
    pub fn inactive() -> Self {
        Self {
            is_active: false,
            page_index: 0,
            page_id: Uuid::nil(),
            target_item_id: None,
            layer: TextLayer::Underlay,
            buffer: String::new(),
            cursor_byte_idx: 0,
            anchor_doc_x: 0.0,
            anchor_doc_y: 0.0,
            width: DEFAULT_TEXT_BOX_WIDTH_PT,
            font_size: DEFAULT_FONT_SIZE_PT,
            text_color: DEFAULT_TEXT_COLOR,
            caret_visible: false,
            blink_source_id: None,
            original_text: String::new(),
            original_bbox: Rect::new(0.0, 0.0, 0.0, 0.0),
            original_z_index: 0,
        }
    }

    /// Indica se l'editor sta catturando l'input testuale sul canvas.
    pub fn is_active(&self) -> bool {
        self.is_active
    }

    /// Costruisce lo stato attivo comune a tutte le modalità di attivazione.
    fn activate_base(
        page_index: usize,
        page_id: Uuid,
        layer: TextLayer,
        anchor: (f64, f64),
        width: f64,
        font_size: f64,
        text_color: [f64; 4],
    ) -> Self {
        let safe_width = sanitize_box_width(width);
        let mut editor = Self {
            is_active: true,
            page_index,
            page_id,
            target_item_id: None,
            layer,
            buffer: String::new(),
            cursor_byte_idx: 0,
            anchor_doc_x: anchor.0,
            anchor_doc_y: anchor.1,
            width: safe_width,
            font_size: sanitize_font_size(font_size),
            text_color: sanitize_color(text_color),
            caret_visible: true,
            blink_source_id: None,
            original_text: String::new(),
            original_bbox: Rect::new(anchor.0, anchor.1, anchor.0 + safe_width, anchor.1),
            original_z_index: 0,
        };
        editor.original_bbox = editor.current_bbox();
        editor
    }

    /// Attiva l'editor sul layer di fondo A4 in stile Word.
    ///
    /// L'ancoraggio è il margine interno del foglio (`page.x + 54`, `page.y + 54`)
    /// e la larghezza è l'intera area utile A4 (487,28 pt).
    /// Variante legacy per documenti A4 uniformi: il canvas usa
    /// [`Self::activate_underlay_on_page`] con il rettangolo reale della pagina.
    pub fn activate_underlay(page_index: usize, page_id: Uuid) -> Self {
        Self::activate_underlay_on_page(page_index, page_id, Viewport::page_rect(page_index))
    }

    /// Attiva l'editor Underlay sul rettangolo reale della pagina (anche eterogenea).
    pub fn activate_underlay_on_page(page_index: usize, page_id: Uuid, page: Rect2D) -> Self {
        let page = safe_page_rect(page_index, page);
        let (anchor, width) = underlay_metrics(&page);
        Self::activate_base(
            page_index,
            page_id,
            TextLayer::Underlay,
            anchor,
            width,
            DEFAULT_FONT_SIZE_PT,
            DEFAULT_TEXT_COLOR,
        )
    }

    /// Attiva l'editor su una nuova casella di testo trasparente nel punto cliccato.
    /// Variante legacy per documenti A4 uniformi.
    pub fn activate_text_box(page_index: usize, page_id: Uuid, click_pt: (f64, f64)) -> Self {
        Self::activate_text_box_on_page(
            page_index,
            page_id,
            click_pt,
            Viewport::page_rect(page_index),
        )
    }

    /// Attiva l'editor su una nuova casella di testo trasparente nel punto cliccato,
    /// usando la geometria reale della pagina per i fallback.
    pub fn activate_text_box_on_page(
        page_index: usize,
        page_id: Uuid,
        click_pt: (f64, f64),
        page: Rect2D,
    ) -> Self {
        let page = safe_page_rect(page_index, page);
        let fallback = (page.x + A4_MARGIN_PT, page.y + A4_MARGIN_PT);
        let anchor = sanitize_anchor(click_pt, fallback);
        Self::activate_base(
            page_index,
            page_id,
            TextLayer::Normal,
            anchor,
            DEFAULT_TEXT_BOX_WIDTH_PT,
            DEFAULT_FONT_SIZE_PT,
            DEFAULT_TEXT_COLOR,
        )
    }

    /// Riapre un elemento testuale esistente copiandone buffer, geometria e stile.
    ///
    /// Se `click_pt` è `Some`, il cursore viene posizionato nel punto cliccato
    /// tramite il layout Pango; altrimenti resta in fondo al testo.
    ///
    /// Il campo pubblico `original_z_index` va eventualmente valorizzato dal
    /// chiamante con lo z-index reale dell'elemento riaperto (non è un parametro
    /// del contratto): serve solo al rendering live di [`Self::build_display_item`].
    #[allow(clippy::too_many_arguments)]
    pub fn activate_existing(
        page_index: usize,
        page_id: Uuid,
        item_id: ItemId,
        text: &str,
        bbox: Rect,
        layer: TextLayer,
        font_size: f64,
        text_color: [f64; 4],
        click_pt: Option<(f64, f64)>,
    ) -> Self {
        Self::activate_existing_on_page(
            page_index,
            page_id,
            item_id,
            text,
            bbox,
            layer,
            font_size,
            text_color,
            click_pt,
            Viewport::page_rect(page_index),
        )
    }

    /// Riapre un elemento testuale esistente usando la geometria reale della pagina
    /// per i fallback di ancoraggio e larghezza.
    #[allow(clippy::too_many_arguments)]
    pub fn activate_existing_on_page(
        page_index: usize,
        page_id: Uuid,
        item_id: ItemId,
        text: &str,
        bbox: Rect,
        layer: TextLayer,
        font_size: f64,
        text_color: [f64; 4],
        click_pt: Option<(f64, f64)>,
        page: Rect2D,
    ) -> Self {
        let page = safe_page_rect(page_index, page);
        let fallback = (page.x + A4_MARGIN_PT, page.y + A4_MARGIN_PT);
        let normalized = bbox.normalized();
        let anchor = sanitize_anchor((normalized.min_x, normalized.min_y), fallback);
        let fallback_width = if layer == TextLayer::Underlay {
            underlay_metrics(&page).1
        } else {
            DEFAULT_TEXT_BOX_WIDTH_PT
        };
        let width = if normalized.width().is_finite() && normalized.width() > 0.0 {
            normalized.width().max(MIN_TEXT_BOX_WIDTH_PT)
        } else {
            fallback_width
        };
        let mut editor = Self {
            is_active: true,
            page_index,
            page_id,
            target_item_id: Some(item_id),
            layer,
            buffer: text.to_string(),
            cursor_byte_idx: text.len(),
            anchor_doc_x: anchor.0,
            anchor_doc_y: anchor.1,
            width,
            font_size: sanitize_font_size(font_size),
            text_color: sanitize_color(text_color),
            caret_visible: true,
            blink_source_id: None,
            original_text: text.to_string(),
            original_bbox: normalized,
            original_z_index: 0,
        };
        if !rect_is_finite(&normalized) {
            editor.original_bbox = editor.current_bbox();
        }
        if let Some(click_pt) = click_pt {
            editor.set_caret_from_doc_point(click_pt);
        }
        editor
    }

    /// Clampa il cursore a una boundary UTF-8 valida e dentro il buffer.
    fn normalized_cursor(&mut self) -> usize {
        let cursor = floor_char_boundary(&self.buffer, self.cursor_byte_idx);
        self.cursor_byte_idx = cursor;
        cursor
    }

    /// Inserisce un carattere nella posizione corrente del cursore.
    pub fn insert_char(&mut self, c: char) -> bool {
        let idx = self.normalized_cursor();
        self.buffer.insert(idx, c);
        self.cursor_byte_idx = idx + c.len_utf8();
        true
    }

    /// Inserisce una stringa nella posizione corrente del cursore.
    ///
    /// Ritorna `false` se la stringa è vuota (nessuna modifica al buffer).
    pub fn insert_str(&mut self, s: &str) -> bool {
        if s.is_empty() {
            return false;
        }
        let idx = self.normalized_cursor();
        self.buffer.insert_str(idx, s);
        self.cursor_byte_idx = idx + s.len();
        true
    }

    /// Cancella il carattere precedente al cursore (backspace).
    pub fn backspace(&mut self) -> bool {
        let idx = self.normalized_cursor();
        if idx == 0 {
            return false;
        }
        let start = prev_char_boundary(&self.buffer, idx);
        self.buffer.replace_range(start..idx, "");
        self.cursor_byte_idx = start;
        true
    }

    /// Cancella il carattere successivo al cursore (delete).
    pub fn delete_next(&mut self) -> bool {
        let idx = self.normalized_cursor();
        let end = next_char_boundary(&self.buffer, idx);
        if end == idx {
            return false;
        }
        self.buffer.replace_range(idx..end, "");
        true
    }

    /// Sposta il cursore di un carattere a sinistra.
    pub fn move_left(&mut self) -> bool {
        let idx = self.normalized_cursor();
        if idx == 0 {
            return false;
        }
        self.cursor_byte_idx = prev_char_boundary(&self.buffer, idx);
        true
    }

    /// Sposta il cursore di un carattere a destra.
    pub fn move_right(&mut self) -> bool {
        let idx = self.normalized_cursor();
        let next = next_char_boundary(&self.buffer, idx);
        if next == idx {
            return false;
        }
        self.cursor_byte_idx = next;
        true
    }

    /// Porta il cursore all'inizio del buffer.
    pub fn move_home(&mut self) -> bool {
        if self.normalized_cursor() == 0 {
            return false;
        }
        self.cursor_byte_idx = 0;
        true
    }

    /// Porta il cursore in fondo al buffer.
    pub fn move_end(&mut self) -> bool {
        let len = self.buffer.len();
        if self.normalized_cursor() == len {
            return false;
        }
        self.cursor_byte_idx = len;
        true
    }

    /// Sposta il cursore sulla riga visiva precedente (stessa colonna approssimata).
    pub fn move_up(&mut self) -> bool {
        self.move_vertical(-1)
    }

    /// Sposta il cursore sulla riga visiva successiva (stessa colonna approssimata).
    pub fn move_down(&mut self) -> bool {
        self.move_vertical(1)
    }

    /// Implementazione condivisa di [`Self::move_up`] e [`Self::move_down`].
    ///
    /// Usa il layout Pango per convertire indice byte -> posizione -> indice byte
    /// sulla riga adiacente, arrotondando sempre a una boundary UTF-8 valida.
    fn move_vertical(&mut self, direction: i32) -> bool {
        let layout = self.create_layout();
        let cursor = self.normalized_cursor();
        let cursor_pango = cursor.min(i32::MAX as usize) as i32;
        let pos = layout.index_to_pos(cursor_pango);
        let fallback_line_h = (self.safe_font_size() * 1.35 * pango::SCALE as f64).round() as i32;
        let line_h = pos
            .height()
            .max(layout.line(0).map(|line| line.height()).unwrap_or(0))
            .max(fallback_line_h)
            .max(1);
        let (_, layout_h) = layout.size();
        let x_pos = pos.x().max(0);

        let target_index = if direction < 0 {
            if pos.y() <= 0 {
                return self.move_home();
            }
            let target_y = (pos.y() - line_h / 2).max(0);
            layout.xy_to_index(x_pos, target_y).1
        } else {
            let line_bottom = pos.y().saturating_add(line_h);
            if line_bottom >= layout_h {
                return self.move_end();
            }
            let target_y = line_bottom.saturating_add(line_h / 2);
            layout
                .xy_to_index(x_pos, target_y.min(layout_h.saturating_sub(1)))
                .1
        };

        let target = (target_index.max(0) as usize).min(self.buffer.len());
        let new_cursor = floor_char_boundary(&self.buffer, target);
        if new_cursor == cursor {
            return false;
        }
        self.cursor_byte_idx = new_cursor;
        true
    }

    /// Larghezza del riquadro normalizzata (clamp minimo e protezione non finiti).
    fn safe_width(&self) -> f64 {
        sanitize_box_width(self.width)
    }

    /// Dimensione del font normalizzata in un intervallo sicuro per Pango.
    fn safe_font_size(&self) -> f64 {
        sanitize_font_size(self.font_size)
    }

    /// Larghezza utile per il testo, al netto dei due padding interni (minimo 20 pt).
    fn layout_width_pt(&self) -> f64 {
        text_item_content_width(self.safe_width())
    }

    /// Crea un layout Pango configurato come il rendering di `markdown_renderer`:
    /// font sans-serif alla dimensione corrente, larghezza utile e wrap `WordChar`.
    pub fn create_layout(&self) -> pango::Layout {
        SHARED_FONT_MAP.with(|font_map| {
            let context = pango::Context::new();
            context.set_font_map(Some(font_map));
            let layout = pango::Layout::new(&context);
            let mut desc = pango::FontDescription::new();
            desc.set_family("sans-serif");
            desc.set_size((self.safe_font_size() * pango::SCALE as f64).round() as i32);
            layout.set_font_description(Some(&desc));
            layout.set_text(&self.buffer);
            layout.set_width((self.layout_width_pt() * pango::SCALE as f64).round() as i32);
            layout.set_wrap(pango::WrapMode::WordChar);
            layout
        })
    }

    /// Rettangolo del cursore in coordinate documento, calcolato sul layout corrente.
    pub fn caret_rect(&self) -> Rect {
        self.caret_rect_in_layout(&self.create_layout())
    }

    /// Rettangolo del cursore in coordinate documento dato un layout già costruito.
    ///
    /// La x è `anchor + 8 + pos.x`, la y è `anchor + 8 + pos.y`; l'altezza è quella
    /// della riga corrente (con un minimo di 4 pt) e la larghezza è lo spessore
    /// costante del cursore.
    pub fn caret_rect_in_layout(&self, layout: &pango::Layout) -> Rect {
        let cursor = floor_char_boundary(&self.buffer, self.cursor_byte_idx);
        let cursor_pango = cursor.min(i32::MAX as usize) as i32;
        let pos = layout.index_to_pos(cursor_pango);
        let fallback_line_h = (self.safe_font_size() * 1.35 * pango::SCALE as f64).round() as i32;
        let line_h = pos
            .height()
            .max(layout.line(0).map(|line| line.height()).unwrap_or(0))
            .max(fallback_line_h)
            .max(1) as f64
            / pango::SCALE as f64;

        let base_x = if self.anchor_doc_x.is_finite() {
            self.anchor_doc_x
        } else {
            0.0
        };
        let base_y = if self.anchor_doc_y.is_finite() {
            self.anchor_doc_y
        } else {
            0.0
        };
        let x = base_x + TEXT_ITEM_PADDING_PT + pos.x() as f64 / pango::SCALE as f64;
        let y = base_y + TEXT_ITEM_PADDING_PT + pos.y() as f64 / pango::SCALE as f64;
        let height = line_h.max(MIN_CARET_HEIGHT_PT);
        Rect::new(x, y, x + CARET_THICKNESS_PT, y + height)
    }

    /// Posiziona il cursore nel punto documento cliccato.
    ///
    /// Il punto viene convertito in coordinate locali del layout, clampato ai bordi
    /// utili e trasformato con `xy_to_index`; l'indice risultante viene sempre
    /// arrotondato a una boundary di carattere valida del buffer.
    pub fn set_caret_from_doc_point(&mut self, doc_pt: (f64, f64)) {
        if !doc_pt.0.is_finite() || !doc_pt.1.is_finite() {
            return;
        }
        let layout = self.create_layout();
        let base_x = if self.anchor_doc_x.is_finite() {
            self.anchor_doc_x
        } else {
            0.0
        };
        let base_y = if self.anchor_doc_y.is_finite() {
            self.anchor_doc_y
        } else {
            0.0
        };
        let local_x_pt = doc_pt.0 - base_x - TEXT_ITEM_PADDING_PT;
        let local_y_pt = doc_pt.1 - base_y - TEXT_ITEM_PADDING_PT;
        let (layout_w, layout_h) = layout.size();
        let max_x = layout_w.max(0) as f64;
        let max_y = layout_h.max(0) as f64;
        let local_x = (local_x_pt * pango::SCALE as f64).round().clamp(0.0, max_x) as i32;
        let local_y = (local_y_pt * pango::SCALE as f64).round().clamp(0.0, max_y) as i32;

        // Individua la riga visiva sotto il punto cliccato, clampando su prima/ultima riga.
        let line_count = layout.line_count().max(1);
        let mut line_index = line_count - 1;
        for idx in 0..line_count {
            if let Some(line) = layout.line(idx) {
                let (logical, _) = line.extents();
                if local_y < logical.y() + logical.height() {
                    line_index = idx;
                    break;
                }
            }
        }

        let Some(line) = layout.line(line_index) else {
            // Fallback difensivo: nessuna riga disponibile nel layout.
            let index = layout.xy_to_index(local_x, local_y).1;
            let target = (index.max(0) as usize).min(self.buffer.len());
            self.cursor_byte_idx = floor_char_boundary(&self.buffer, target);
            return;
        };

        let line_start = (line.start_index().max(0) as usize).min(self.buffer.len());
        let line_end =
            ((line.start_index().max(0) + line.length().max(0)) as usize).min(self.buffer.len());
        // Estensioni in unità Pango: confrontabili con `local_x` (anche lui in unità Pango).
        let (logical, _) = line.extents();
        let line_right = logical.x() + logical.width();

        // Clic oltre la fine visiva della riga: il cursore va a fine riga (fine buffer
        // sull'ultima riga), come in un word processor. Altrimenti usa `xy_to_index`
        // limitato alla riga individuata.
        let target = if local_x >= line_right {
            line_end
        } else {
            let index = layout.xy_to_index(local_x, local_y).1;
            (index.max(0) as usize).clamp(line_start, line_end)
        };
        self.cursor_byte_idx = floor_char_boundary(&self.buffer, target);
    }

    /// Altezza naturale del riquadro per la larghezza corrente (reflow tipografico).
    ///
    /// Durante l'editing il testo è mostrato letteralmente (nessuna trasformazione
    /// Markdown/LaTeX), quindi l'altezza segue lo stesso layout Pango del caret.
    pub fn reflow_height(&self) -> f64 {
        let height =
            measure_plain_text_height(&self.buffer, self.safe_font_size(), self.safe_width());
        if height.is_finite() && height > 0.0 {
            height
        } else {
            EMPTY_BUFFER_HEIGHT_PT
        }
    }

    /// Bounding box corrente dell'editor in coordinate documento.
    ///
    /// Il minimo coincide con l'ancoraggio e il massimo con ancoraggio + larghezza
    /// e ancoraggio + altezza di reflow.
    pub fn current_bbox(&self) -> Rect {
        let x = if self.anchor_doc_x.is_finite() {
            self.anchor_doc_x
        } else {
            0.0
        };
        let y = if self.anchor_doc_y.is_finite() {
            self.anchor_doc_y
        } else {
            0.0
        };
        let width = self.safe_width();
        let height = self.reflow_height();
        Rect::new(x, y, x + width, y + height)
    }

    /// Bounding box da persistere al commit, calcolata con la stessa misura del rendering
    /// finale (Markdown/LaTeX) del layer di appartenenza, non con l'anteprima in testo semplice.
    fn commit_bbox(&self) -> Rect {
        let x = if self.anchor_doc_x.is_finite() {
            self.anchor_doc_x
        } else {
            0.0
        };
        let y = if self.anchor_doc_y.is_finite() {
            self.anchor_doc_y
        } else {
            0.0
        };
        let width = self.safe_width();
        let measured = measure_text_item_height_for_layer(
            &self.buffer,
            self.safe_font_size(),
            width,
            self.layer,
        );
        let height = if measured.is_finite() && measured > 0.0 {
            measured
        } else {
            EMPTY_BUFFER_HEIGHT_PT
        };
        Rect::new(x, y, x + width, y + height)
    }

    /// Item temporaneo usato dal canvas per il rendering live del testo editato.
    ///
    /// Durante l'editing il buffer viene anteposto al marcatore di anteprima in testo
    /// semplice: `draw_text_item` lo disegna letteralmente con lo stesso layout Pango
    /// di caret e click, evitando disallineamenti con Markdown/LaTeX. Il marcatore
    /// non viene mai salvato nei comandi di commit.
    pub fn build_display_item(&self) -> TextItem {
        let z_index = match self.target_item_id {
            Some(_) => self.original_z_index,
            None => self.new_item_z_index() as i64,
        };
        TextItem::with_id(
            Uuid::new_v4(),
            self.page_id,
            plain_edit_preview_text(&self.buffer),
            self.current_bbox(),
            z_index,
            self.layer,
            self.safe_font_size(),
            self.text_color,
            None,
            None,
        )
    }

    /// z-index di un nuovo elemento: 0 per il layer di fondo, 1 per le caselle normali.
    fn new_item_z_index(&self) -> u64 {
        if self.layer == TextLayer::Underlay {
            0
        } else {
            1
        }
    }

    /// Indica se il buffer è vuoto (considerando vuoto anche il solo whitespace).
    fn buffer_is_blank(&self) -> bool {
        self.buffer.trim().is_empty()
    }

    /// Costruisce il comando di commit, oppure `None` se non c'è nulla da salvare.
    ///
    /// - nuovo elemento (`target_item_id == None`) e buffer non vuoto -> `AddText`;
    /// - elemento esistente con buffer modificato -> `EditText`;
    /// - buffer vuoto o identico all'originale -> `None`.
    pub fn commit_command(&self, next_item_id: ItemId) -> Option<DocCommand> {
        if self.buffer_is_blank() {
            return None;
        }
        if let Some(item_id) = self.target_item_id {
            if self.buffer == self.original_text {
                return None;
            }
            return Some(DocCommand::EditText {
                page_id: self.page_id,
                item_id,
                old_text: self.original_text.clone(),
                new_text: self.buffer.clone(),
                old_bbox: self.original_bbox,
                new_bbox: self.commit_bbox(),
            });
        }
        let z_index = self.new_item_z_index();
        let mut text_item = self.build_display_item();
        // Il comando persistito deve contenere il testo reale, senza il marcatore
        // di anteprima dell'editor.
        text_item.raw_text = self.buffer.clone();
        text_item.bbox = self.commit_bbox();
        text_item.z_index = z_index as i64;
        Some(DocCommand::AddText {
            page_id: self.page_id,
            item: Item::new_text(next_item_id, z_index, text_item),
        })
    }

    /// Indica se l'editor va chiuso eliminando l'elemento target (buffer svuotato).
    ///
    /// Il canvas deve controllare questo caso prima di `commit_command` e usare
    /// `DocCommand::EraseItems` con lo snapshot dell'elemento originale.
    pub fn should_prune_on_commit(&self) -> bool {
        self.target_item_id.is_some() && self.buffer_is_blank()
    }

    /// Riporta l'editor allo stato inattivo iniziale.
    ///
    /// Non rimuove l'eventuale sorgente di blink: il canvas deve arrestare il timer
    /// con `stop_caret_blink` (o `glib::source_remove`) prima di chiamare `reset`.
    pub fn reset(&mut self) {
        *self = Self::inactive();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use uninote_core::coordinates::{PAGE_GAP_PT, PAGE_TOP_MARGIN_PT};
    use uninote_core::model::A4_HEIGHT_PT;

    /// Tolleranza per i confronti in virgola mobile.
    const EPS: f64 = 1e-6;

    fn page_id() -> Uuid {
        Uuid::new_v4()
    }

    fn underlay_editor() -> InlineTextEditor {
        InlineTextEditor::activate_underlay(0, page_id())
    }

    fn text_box_editor() -> InlineTextEditor {
        InlineTextEditor::activate_text_box(0, page_id(), (120.0, 240.0))
    }

    fn approx(a: f64, b: f64) -> bool {
        (a - b).abs() < EPS
    }

    #[test]
    fn inactive_e_reset() {
        let editor = InlineTextEditor::inactive();
        assert!(!editor.is_active());
        assert_eq!(editor.layer, TextLayer::Underlay);
        assert!(editor.buffer.is_empty());
        assert_eq!(editor.cursor_byte_idx, 0);
        assert!(editor.target_item_id.is_none());
        assert!(editor.blink_source_id.is_none());
        assert!(editor.commit_command(1).is_none());
        assert!(editor.caret_rect().min_x.is_finite());

        let mut active = underlay_editor();
        active.insert_str("testo");
        active.caret_visible = true;
        assert!(active.is_active());
        active.reset();
        assert!(!active.is_active());
        assert!(active.buffer.is_empty());
        assert_eq!(active.cursor_byte_idx, 0);
        assert!(active.target_item_id.is_none());
        assert!(active.blink_source_id.is_none());
    }

    #[test]
    fn attivazione_underlay_geometria_a4() {
        let editor = underlay_editor();
        assert!(editor.is_active());
        assert_eq!(editor.layer, TextLayer::Underlay);
        assert!(editor.target_item_id.is_none());
        assert!(approx(editor.anchor_doc_x, A4_MARGIN_PT));
        assert!(approx(
            editor.anchor_doc_y,
            PAGE_TOP_MARGIN_PT + A4_MARGIN_PT
        ));
        assert!(approx(editor.width, 487.28));
        assert!(approx(editor.width, A4_USABLE_WIDTH_PT));
        assert!(approx(editor.font_size, DEFAULT_FONT_SIZE_PT));
        assert_eq!(editor.buffer, "");
        assert!(editor.caret_visible);
        assert!(approx(editor.reflow_height(), EMPTY_BUFFER_HEIGHT_PT));

        let bbox = editor.current_bbox();
        assert!(approx(bbox.min_x, A4_MARGIN_PT));
        assert!(approx(bbox.min_y, PAGE_TOP_MARGIN_PT + A4_MARGIN_PT));
        assert!(approx(bbox.max_x, bbox.min_x + A4_USABLE_WIDTH_PT));
        assert!(approx(bbox.max_y, bbox.min_y + EMPTY_BUFFER_HEIGHT_PT));
    }

    #[test]
    fn attivazione_underlay_pagine_successive() {
        let editor = InlineTextEditor::activate_underlay(2, page_id());
        let expected_y = PAGE_TOP_MARGIN_PT + 2.0 * (A4_HEIGHT_PT + PAGE_GAP_PT) + A4_MARGIN_PT;
        assert!(approx(editor.anchor_doc_y, expected_y));
        assert!(approx(editor.anchor_doc_x, A4_MARGIN_PT));
        assert!(approx(editor.width, A4_USABLE_WIDTH_PT));
    }

    #[test]
    fn attivazione_text_box_nuova() {
        let editor = InlineTextEditor::activate_text_box(1, page_id(), (210.0, 320.0));
        assert!(editor.is_active());
        assert_eq!(editor.layer, TextLayer::Normal);
        assert!(approx(editor.anchor_doc_x, 210.0));
        assert!(approx(editor.anchor_doc_y, 320.0));
        assert!(approx(editor.width, DEFAULT_TEXT_BOX_WIDTH_PT));
        assert!(approx(editor.font_size, DEFAULT_FONT_SIZE_PT));
        assert_eq!(editor.original_text, "");
    }

    #[test]
    fn attivazione_text_box_protegge_input_non_finiti() {
        let editor = InlineTextEditor::activate_text_box(0, page_id(), (f64::NAN, f64::INFINITY));
        assert!(editor.anchor_doc_x.is_finite());
        assert!(editor.anchor_doc_y.is_finite());
        assert!(approx(editor.anchor_doc_x, A4_MARGIN_PT));
        assert!(approx(
            editor.anchor_doc_y,
            PAGE_TOP_MARGIN_PT + A4_MARGIN_PT
        ));
        assert!(editor.width.is_finite());
        assert!(editor.current_bbox().max_x.is_finite());
    }

    #[test]
    fn attivazione_esistente_copia_stato() {
        let pid = page_id();
        let bbox = Rect::new(100.0, 200.0, 300.0, 250.0);
        let editor = InlineTextEditor::activate_existing(
            0,
            pid,
            42,
            "Esistente",
            bbox,
            TextLayer::Normal,
            20.0,
            [0.5, 0.2, 0.1, 1.0],
            None,
        );
        assert!(editor.is_active());
        assert_eq!(editor.target_item_id, Some(42));
        assert_eq!(editor.page_id, pid);
        assert_eq!(editor.layer, TextLayer::Normal);
        assert_eq!(editor.buffer, "Esistente");
        assert_eq!(editor.original_text, "Esistente");
        assert_eq!(editor.cursor_byte_idx, "Esistente".len());
        assert!(approx(editor.anchor_doc_x, 100.0));
        assert!(approx(editor.anchor_doc_y, 200.0));
        assert!(approx(editor.width, 200.0));
        assert!(approx(editor.font_size, 20.0));
        assert!(approx(editor.original_bbox.min_x, 100.0));
        assert!(approx(editor.original_bbox.max_y, 250.0));
        assert!(approx(editor.text_color[0], 0.5));
    }

    #[test]
    fn attivazione_esistente_clampa_geometria_non_valida() {
        let bbox = Rect::new(f64::NAN, f64::NAN, f64::INFINITY, f64::INFINITY);
        let editor = InlineTextEditor::activate_existing(
            0,
            page_id(),
            7,
            "testo",
            bbox,
            TextLayer::Normal,
            f64::NAN,
            [f64::NAN; 4],
            None,
        );
        assert!(editor.anchor_doc_x.is_finite());
        assert!(editor.anchor_doc_y.is_finite());
        assert!(approx(editor.width, DEFAULT_TEXT_BOX_WIDTH_PT));
        assert!(approx(editor.font_size, DEFAULT_FONT_SIZE_PT));
        assert!(editor.text_color.iter().all(|c| c.is_finite()));

        let stretta = InlineTextEditor::activate_existing(
            0,
            page_id(),
            8,
            "x",
            Rect::new(50.0, 60.0, 60.0, 80.0),
            TextLayer::Normal,
            16.0,
            [0.0, 0.0, 0.0, 1.0],
            None,
        );
        assert!(approx(stretta.width, MIN_TEXT_BOX_WIDTH_PT));
    }

    #[test]
    fn attivazione_esistente_posiziona_cursore_dal_click() {
        let editor = InlineTextEditor::activate_existing(
            0,
            page_id(),
            9,
            "Ciao mondo",
            Rect::new(100.0, 200.0, 300.0, 240.0),
            TextLayer::Normal,
            16.0,
            [0.0, 0.0, 0.0, 1.0],
            Some((100.0, 200.0)),
        );
        assert_eq!(editor.cursor_byte_idx, 0);
    }

    #[test]
    fn inserimento_utf8_multibyte() {
        let mut editor = text_box_editor();
        assert!(editor.insert_char('è'));
        assert!(editor.insert_char('à'));
        assert_eq!(editor.buffer, "èà");
        assert_eq!(editor.buffer.len(), 4);
        assert_eq!(editor.cursor_byte_idx, 4);
        assert!(editor.buffer.is_char_boundary(editor.cursor_byte_idx));
    }

    #[test]
    fn backspace_utf8_multibyte() {
        let mut editor = text_box_editor();
        editor.insert_str("città");
        assert_eq!(editor.buffer.len(), 6);
        assert!(editor.backspace());
        assert_eq!(editor.buffer, "citt");
        assert_eq!(editor.cursor_byte_idx, 4);
        assert!(editor.backspace());
        assert_eq!(editor.buffer, "cit");
        assert_eq!(editor.cursor_byte_idx, 3);
    }

    #[test]
    fn delete_next_utf8_multibyte() {
        let mut editor = text_box_editor();
        editor.insert_str("èàò");
        editor.move_home();
        assert_eq!(editor.cursor_byte_idx, 0);
        assert!(editor.delete_next());
        assert_eq!(editor.buffer, "àò");
        assert_eq!(editor.cursor_byte_idx, 0);
        assert!(editor.delete_next());
        assert_eq!(editor.buffer, "ò");
        assert!(editor.delete_next());
        assert_eq!(editor.buffer, "");
        assert!(!editor.delete_next());
    }

    #[test]
    fn bordi_backspace_e_delete_ritornano_false() {
        let mut editor = text_box_editor();
        assert!(!editor.backspace());
        assert!(!editor.delete_next());
        editor.insert_str("abc");
        editor.move_home();
        assert!(!editor.backspace());
        assert!(editor.delete_next());
        assert_eq!(editor.buffer, "bc");
        editor.move_end();
        assert!(!editor.delete_next());
        assert!(editor.backspace());
        assert_eq!(editor.buffer, "b");
    }

    #[test]
    fn inserimento_in_mezzo() {
        let mut editor = text_box_editor();
        editor.insert_str("ac");
        editor.move_home();
        editor.move_right();
        assert_eq!(editor.cursor_byte_idx, 1);
        assert!(editor.insert_char('b'));
        assert_eq!(editor.buffer, "abc");
        assert_eq!(editor.cursor_byte_idx, 2);
        assert!(editor.insert_str("XY"));
        assert_eq!(editor.buffer, "abXYc");
        assert_eq!(editor.cursor_byte_idx, 4);
        assert!(!editor.insert_str(""));
    }

    #[test]
    fn cursore_oltre_la_lunghezza_viene_clampato() {
        let mut editor = text_box_editor();
        editor.insert_str("ciao");
        editor.cursor_byte_idx = 999;
        assert!(editor.insert_char('!'));
        assert_eq!(editor.buffer, "ciao!");
        assert_eq!(editor.cursor_byte_idx, 5);
    }

    #[test]
    fn spostamenti_orizzontali_e_home_end() {
        let mut editor = text_box_editor();
        editor.insert_str("abc");
        assert_eq!(editor.cursor_byte_idx, 3);
        assert!(!editor.move_right());
        assert!(editor.move_left());
        assert_eq!(editor.cursor_byte_idx, 2);
        assert!(editor.move_home());
        assert_eq!(editor.cursor_byte_idx, 0);
        assert!(!editor.move_home());
        assert!(!editor.move_left());
        assert!(editor.move_end());
        assert_eq!(editor.cursor_byte_idx, 3);
        assert!(!editor.move_end());
    }

    #[test]
    fn spostamenti_orizzontali_utf8_multibyte() {
        let mut editor = text_box_editor();
        editor.insert_str("èà");
        assert_eq!(editor.cursor_byte_idx, 4);
        assert!(editor.move_left());
        assert_eq!(editor.cursor_byte_idx, 2);
        assert!(editor.move_left());
        assert_eq!(editor.cursor_byte_idx, 0);
        assert!(editor.move_right());
        assert_eq!(editor.cursor_byte_idx, 2);
        assert!(editor.buffer.is_char_boundary(editor.cursor_byte_idx));
    }

    #[test]
    fn spostamenti_verticali_multilinea() {
        let mut editor = underlay_editor();
        editor.insert_str("prima\nseconda");
        let len = editor.buffer.len();
        assert_eq!(editor.cursor_byte_idx, len);

        // Dalla seconda riga la freccia su deve portare nella prima riga.
        assert!(editor.move_up());
        assert!(editor.cursor_byte_idx > 0);
        assert!(editor.cursor_byte_idx <= 6);
        assert!(editor.cursor_byte_idx < len);

        // Dalla prima riga la freccia giu' torna nella seconda.
        assert!(editor.move_down());
        assert!(editor.cursor_byte_idx >= 6);

        // Sulla prima riga la freccia su porta all'inizio.
        editor.move_home();
        editor.cursor_byte_idx = 3;
        assert!(editor.move_up());
        assert_eq!(editor.cursor_byte_idx, 0);
        assert!(!editor.move_up());
    }

    #[test]
    fn reflow_height_cresce_al_decrescere_della_larghezza() {
        let mut editor = underlay_editor();
        editor.insert_str(
            "Lorem ipsum dolor sit amet, consectetur adipiscing elit, sed do eiusmod tempor \
             incididunt ut labore et dolore magna aliqua.",
        );

        editor.width = A4_USABLE_WIDTH_PT;
        let h_wide = editor.reflow_height();
        editor.width = 300.0;
        let h_mid = editor.reflow_height();
        editor.width = 200.0;
        let h_narrow = editor.reflow_height();
        editor.width = MIN_TEXT_BOX_WIDTH_PT;
        let h_min = editor.reflow_height();

        assert!(h_wide >= EMPTY_BUFFER_HEIGHT_PT);
        assert!(h_mid > h_wide);
        assert!(h_narrow > h_mid);
        assert!(h_min > h_narrow);
        assert!(h_min.is_finite());
    }

    #[test]
    fn reflow_height_protegge_larghezza_non_valida() {
        let mut editor = underlay_editor();
        editor.insert_str("testo di prova");
        editor.width = f64::NAN;
        assert!(editor.reflow_height().is_finite());
        assert!(editor.current_bbox().max_x.is_finite());
        editor.width = 0.0;
        assert!(approx(editor.safe_width(), MIN_TEXT_BOX_WIDTH_PT));
    }

    #[test]
    fn caret_rect_finito_e_stabile() {
        let mut editor = underlay_editor();
        editor.insert_str("Ciao mondo");
        editor.move_home();
        let first = editor.caret_rect();
        let second = editor.caret_rect();

        for value in [
            first.min_x,
            first.min_y,
            first.max_x,
            first.max_y,
            second.min_x,
            second.min_y,
            second.max_x,
            second.max_y,
        ] {
            assert!(value.is_finite());
        }
        assert!(approx(first.min_x, second.min_x));
        assert!(approx(first.min_y, second.min_y));
        assert!(approx(first.max_x, second.max_x));
        assert!(approx(first.max_y, second.max_y));
        assert!(approx(first.max_x - first.min_x, CARET_THICKNESS_PT));
        assert!(first.max_y - first.min_y >= MIN_CARET_HEIGHT_PT);
        assert!(approx(
            first.min_x,
            editor.anchor_doc_x + TEXT_ITEM_PADDING_PT
        ));
        assert!(approx(
            first.min_y,
            editor.anchor_doc_y + TEXT_ITEM_PADDING_PT
        ));

        // Il cursore in fondo resta dentro il riquadro corrente.
        editor.move_end();
        let end_rect = editor.caret_rect();
        let bbox = editor.current_bbox();
        assert!(end_rect.min_x >= bbox.min_x);
        assert!(end_rect.min_x <= bbox.max_x + 1.0);
        assert!(end_rect.min_y >= bbox.min_y);
        assert!(end_rect.max_y <= bbox.max_y + 1.0);
    }

    #[test]
    fn caret_rect_su_buffer_vuoto() {
        let editor = underlay_editor();
        let rect = editor.caret_rect();
        assert!(rect.min_x.is_finite());
        assert!(rect.min_y.is_finite());
        assert!(rect.max_y - rect.min_y >= MIN_CARET_HEIGHT_PT);
        assert!(approx(
            rect.min_x,
            editor.anchor_doc_x + TEXT_ITEM_PADDING_PT
        ));
        assert!(approx(
            rect.min_y,
            editor.anchor_doc_y + TEXT_ITEM_PADDING_PT
        ));
    }

    #[test]
    fn set_caret_from_doc_point_roundtrip() {
        let mut editor = underlay_editor();
        editor.insert_str("Ciao mondo");
        let layout = editor.create_layout();
        // Clic al centro del carattere in posizione `target`: il roundtrip deve
        // restituire esattamente la stessa boundary di carattere.
        let target = 4usize;
        let pos_start = layout.index_to_pos(target as i32);
        let pos_next = layout.index_to_pos((target + 1) as i32);
        let scale = pango::SCALE as f64;
        let center_x = (pos_start.x() as f64 + pos_next.x() as f64) * 0.5 / scale;
        let center_y = pos_start.y() as f64 / scale + (pos_start.height() as f64 / scale) * 0.5;
        let doc_pt = (
            editor.anchor_doc_x + TEXT_ITEM_PADDING_PT + center_x,
            editor.anchor_doc_y + TEXT_ITEM_PADDING_PT + center_y,
        );
        editor.set_caret_from_doc_point(doc_pt);
        assert_eq!(editor.cursor_byte_idx, target);
    }

    #[test]
    fn set_caret_from_doc_point_gestisce_bordi_e_input_non_finiti() {
        let mut editor = underlay_editor();
        editor.insert_str("Ciao");
        editor.set_caret_from_doc_point((f64::NEG_INFINITY, f64::NAN));
        assert_eq!(editor.cursor_byte_idx, editor.buffer.len());
        editor.set_caret_from_doc_point((editor.anchor_doc_x - 500.0, editor.anchor_doc_y - 500.0));
        assert_eq!(editor.cursor_byte_idx, 0);
    }

    #[test]
    fn build_display_item_rispecchia_lo_stato() {
        let mut editor = underlay_editor();
        editor.insert_str("display");
        let item = editor.build_display_item();
        assert_eq!(
            crate::markdown_renderer::plain_edit_preview_content(&item.raw_text),
            Some("display")
        );
        assert_eq!(item.page_id, editor.page_id);
        assert_eq!(item.layer, TextLayer::Underlay);
        assert_eq!(item.bbox, editor.current_bbox());
        assert_eq!(item.z_index, 0);
        assert!(approx(item.font_size, DEFAULT_FONT_SIZE_PT));
        assert!(item.background_fill.is_none());
        assert!(item.border_color.is_none());
    }

    #[test]
    fn commit_add_text_per_nuovo_non_vuoto() {
        let mut editor = underlay_editor();
        editor.insert_str("Formula $x^2$");
        let page_id = editor.page_id;
        let bbox = editor.commit_bbox();
        match editor.commit_command(9) {
            Some(DocCommand::AddText { page_id: pid, item }) => {
                assert_eq!(pid, page_id);
                assert_eq!(item.id, 9);
                assert_eq!(item.z_index, 0);
                let text = item.as_text().expect("il nuovo item deve essere di testo");
                assert_eq!(text.raw_text, "Formula $x^2$");
                assert_eq!(text.layer, TextLayer::Underlay);
                assert_eq!(text.bbox, bbox);
            }
            other => panic!("atteso AddText, ottenuto {other:?}"),
        }
    }

    #[test]
    fn commit_add_text_per_casella_normale() {
        let mut editor = text_box_editor();
        editor.insert_str("Ciao");
        match editor.commit_command(5) {
            Some(DocCommand::AddText { item, .. }) => {
                assert_eq!(item.id, 5);
                assert_eq!(item.z_index, 1);
                assert_eq!(item.as_text().map(|t| t.layer), Some(TextLayer::Normal));
            }
            other => panic!("atteso AddText, ottenuto {other:?}"),
        }
    }

    #[test]
    fn commit_edit_text_per_esistente_modificato() {
        let bbox = Rect::new(100.0, 200.0, 300.0, 250.0);
        let mut editor = InlineTextEditor::activate_existing(
            0,
            page_id(),
            42,
            "abc",
            bbox,
            TextLayer::Normal,
            16.0,
            [0.0, 0.0, 0.0, 1.0],
            None,
        );
        editor.insert_char('d');
        let new_bbox = editor.commit_bbox();
        match editor.commit_command(99) {
            Some(DocCommand::EditText {
                item_id,
                old_text,
                new_text,
                old_bbox,
                new_bbox: nb,
                ..
            }) => {
                assert_eq!(item_id, 42);
                assert_eq!(old_text, "abc");
                assert_eq!(new_text, "abcd");
                assert_eq!(old_bbox, bbox);
                assert_eq!(nb, new_bbox);
            }
            other => panic!("atteso EditText, ottenuto {other:?}"),
        }
    }

    #[test]
    fn commit_nessuno_se_invariato_o_vuoto() {
        let mut nuovo = underlay_editor();
        assert!(nuovo.commit_command(1).is_none());
        nuovo.insert_str("   \n  ");
        assert!(nuovo.commit_command(1).is_none());

        let esistente = InlineTextEditor::activate_existing(
            0,
            page_id(),
            3,
            "immutato",
            Rect::new(0.0, 0.0, 200.0, 100.0),
            TextLayer::Normal,
            16.0,
            [0.0, 0.0, 0.0, 1.0],
            None,
        );
        assert!(esistente.commit_command(4).is_none());
    }

    #[test]
    fn should_prune_solo_per_target_svuotato() {
        let nuovo = underlay_editor();
        assert!(!nuovo.should_prune_on_commit());

        let mut esistente = InlineTextEditor::activate_existing(
            0,
            page_id(),
            21,
            "abc",
            Rect::new(0.0, 0.0, 200.0, 100.0),
            TextLayer::Normal,
            16.0,
            [0.0, 0.0, 0.0, 1.0],
            None,
        );
        assert!(!esistente.should_prune_on_commit());
        esistente.move_end();
        assert!(esistente.backspace());
        assert!(esistente.backspace());
        assert!(esistente.backspace());
        assert!(esistente.buffer.is_empty());
        assert!(esistente.should_prune_on_commit());
        assert!(esistente.commit_command(22).is_none());

        esistente.insert_str("   ");
        assert!(esistente.should_prune_on_commit());
    }

    #[test]
    fn commit_edit_text_per_target_svuotato_non_emette_comandi() {
        let mut esistente = InlineTextEditor::activate_existing(
            0,
            page_id(),
            31,
            "x",
            Rect::new(0.0, 0.0, 200.0, 100.0),
            TextLayer::Normal,
            16.0,
            [0.0, 0.0, 0.0, 1.0],
            None,
        );
        esistente.move_end();
        assert!(esistente.backspace());
        assert!(esistente.commit_command(32).is_none());
    }
}
