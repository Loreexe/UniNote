use crate::hud::DiagnosticHud;
use crate::icons::{create_icon, IconKind};
use crate::inline_text_editor::{
    InlineTextEditor, A4_MARGIN_PT, CARET_BLINK_INTERVAL_MS, CARET_THICKNESS_PT,
    MIN_TEXT_BOX_WIDTH_PT,
};
use crate::selection::{
    compute_scale_factors, compute_text_reflow_bbox, handle_resizes_text_width, HandleId,
    SelectionDragKind, SelectionHitTestResult,
};
use gtk4::gdk;
use gtk4::glib;
use gtk4::prelude::*;
use gtk4::DrawingArea;
use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::rc::Rc;
use std::time::Instant;
use uninote_core::model::{PageBackground, TextLayer, MAX_BACKGROUND_LINES};
use uninote_core::{
    CommandHistory, DocCommand, Document, DocumentFormat, Item, ItemId, ItemKind, Viewport,
};
use uninote_storage::{DocumentStore, SaveStatus, StorageWorker};
use uninote_stroke::selection::SelectionMode;
use uninote_stroke::{
    DeviceKind, InputDisposition, InputPhase, InputSample, PalmRejectionEngine, PipelineMode, Rect,
    Stroke, StrokeBuilder, StrokeConfig, StrokeStyle, TouchMode,
};

thread_local! {
    /// Registro (solo thread UI) dei Weak<CanvasState> associati ai token worker, usato
    /// per rientrare sullo stato dal callback Send+Sync del worker tramite glib idle.
    static WORKER_STATE_REGISTRY: RefCell<HashMap<u64, std::rc::Weak<RefCell<CanvasState>>>> =
        RefCell::new(HashMap::new());
}

static NEXT_WORKER_TOKEN: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);

/// Specifica dinamica procedurale della griglia Cairo in base al livello di zoom.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct DynamicGridSpec {
    pub step_pt: f64,
    pub alpha: f64,
    pub major_step_pt: f64,
}

/// Calcola i parametri ottimali della griglia procedurale in base al fattore di ingrandimento dello schermo.
/// Disegna il pattern di sfondo (righe/quadretti) di una pagina Notebook con validazione
/// difensiva dei parametri e limite massimo di linee per prevenire loop degeneri.
pub fn draw_notebook_background(
    cr: &gtk4::cairo::Context,
    background: &PageBackground,
    bounds: uninote_core::Rect2D,
    zoom: f64,
    is_dark: bool,
) {
    let sx = bounds.x;
    let sy = bounds.y;
    let sw = bounds.width;
    let sh = bounds.height;
    if !sx.is_finite()
        || !sy.is_finite()
        || !sw.is_finite()
        || !sh.is_finite()
        || sw <= 0.0
        || sh <= 0.0
    {
        return;
    }
    let safe_zoom = if zoom.is_finite() && zoom > 0.0 {
        zoom
    } else {
        1.0
    };

    match background {
        PageBackground::Blank | PageBackground::PdfPage { .. } => {}
        PageBackground::Ruled {
            line_spacing,
            margin_left,
        } => {
            let base_spacing = PageBackground::safe_line_spacing(*line_spacing);
            let raw_spacing_px = base_spacing * safe_zoom;
            let spacing_px = if raw_spacing_px.is_finite() && raw_spacing_px > 0.0 {
                raw_spacing_px
            } else {
                base_spacing
            };
            let raw_margin_px = PageBackground::safe_margin_left(*margin_left) * safe_zoom;
            let margin_px = if raw_margin_px.is_finite() {
                raw_margin_px
            } else {
                0.0
            };

            if is_dark {
                cr.set_source_rgba(1.0, 0.706, 0.670, 0.35); // #FFB4AB Corallo DMS
            } else {
                cr.set_source_rgba(0.88, 0.35, 0.35, 0.35);
            }
            cr.set_line_width(1.0);
            cr.move_to(sx + margin_px, sy);
            cr.line_to(sx + margin_px, sy + sh);
            let _ = cr.stroke();

            if is_dark {
                cr.set_source_rgba(0.427, 0.824, 1.0, 0.18);
            } else {
                cr.set_source_rgba(0.35, 0.50, 0.70, 0.35);
            }
            cr.set_line_width(0.8);
            let mut line_y = sy + spacing_px * 2.0;
            let mut drawn = 0usize;
            while line_y < sy + sh && drawn < MAX_BACKGROUND_LINES {
                cr.move_to(sx, line_y);
                cr.line_to(sx + sw, line_y);
                line_y += spacing_px;
                drawn += 1;
            }
            let _ = cr.stroke();
        }
        PageBackground::Grid { grid_size } => {
            let base_grid = PageBackground::safe_grid_size(*grid_size);
            let raw_grid_px = base_grid * safe_zoom;
            let grid_px = if raw_grid_px.is_finite() && raw_grid_px > 0.0 {
                raw_grid_px
            } else {
                base_grid
            };
            if is_dark {
                cr.set_source_rgba(0.427, 0.824, 1.0, 0.14);
            } else {
                cr.set_source_rgba(0.45, 0.60, 0.80, 0.28);
            }
            cr.set_line_width(0.7);

            let mut gx = sx + grid_px;
            let mut drawn = 0usize;
            while gx < sx + sw && drawn < MAX_BACKGROUND_LINES {
                cr.move_to(gx, sy);
                cr.line_to(gx, sy + sh);
                gx += grid_px;
                drawn += 1;
            }

            let mut gy = sy + grid_px;
            drawn = 0;
            while gy < sy + sh && drawn < MAX_BACKGROUND_LINES {
                cr.move_to(sx, gy);
                cr.line_to(sx + sw, gy);
                gy += grid_px;
                drawn += 1;
            }
            let _ = cr.stroke();
        }
    }
}

pub fn dynamic_grid_spec(zoom: f64) -> DynamicGridSpec {
    let clamped_zoom = if zoom.is_finite() {
        zoom.clamp(0.25, 10.0)
    } else {
        1.0
    };
    let base_step = 20.0;

    if clamped_zoom < 0.5 {
        let t = (clamped_zoom - 0.25) / 0.25; // 0.0 a 0.25, 1.0 a 0.5
        DynamicGridSpec {
            step_pt: base_step * 2.0, // 40.0 pt
            alpha: 0.15 + 0.15 * t,
            major_step_pt: base_step * 8.0,
        }
    } else if clamped_zoom <= 2.0 {
        DynamicGridSpec {
            step_pt: base_step, // 20.0 pt
            alpha: 0.25,
            major_step_pt: base_step * 5.0, // 100.0 pt
        }
    } else if clamped_zoom <= 5.0 {
        let t = ((clamped_zoom - 2.0) / 3.0).min(1.0); // 0.0 a 2.0, 1.0 a 5.0
        DynamicGridSpec {
            step_pt: base_step / 2.0, // 10.0 pt
            alpha: 0.15 + 0.20 * t,
            major_step_pt: base_step * 2.5,
        }
    } else {
        let t = ((clamped_zoom - 5.0) / 5.0).min(1.0); // 0.0 a 5.0, 1.0 a 10.0
        DynamicGridSpec {
            step_pt: base_step / 4.0, // 5.0 pt micro-grid
            alpha: 0.18 + 0.15 * t,
            major_step_pt: base_step * 1.25,
        }
    }
}

pub use crate::preferences::EraserMode;

/// Strumento di disegno/modifica attualmente selezionato.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ActiveTool {
    Pen,
    Eraser,
    Highlighter,
    MathUnderlay,
    Text,
    Line,
    Shapes,
    Select,
    LaserPointer,
}

/// Singolo punto campionato nella scia volatile del puntatore laser con timestamp assoluto.
#[derive(Debug, Clone)]
pub struct LaserPoint {
    pub x: f64,
    pub y: f64,
    pub timestamp_ns: u64,
}

/// Buffer volatile della scia del puntatore laser con stato di disegno attivo.
#[derive(Debug, Clone, Default)]
pub struct LaserTrail {
    pub points: Vec<LaserPoint>,
    pub is_active: bool,
}

/// Anteprima del ridimensionamento con reflow dinamico di una casella di testo.
///
/// Memorizza il bounding box precedente e quello calcolato durante il drag della maniglia,
/// così il rendering può mostrare la copia già reflowata e il rilascio può emettere un
/// unico `DocCommand::EditText` atomico (nessuna deformazione di matrice del font).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TextResizePreview {
    pub page_index: usize,
    pub item_id: ItemId,
    pub old_bbox: Rect,
    pub new_bbox: Rect,
}

/// Segmento Bézier temporaneo riutilizzabile per il rendering della scia laser.
#[derive(Debug, Clone, Copy, Default)]
pub struct LaserBezierSeg {
    pub p0: (f64, f64),
    pub cp1: (f64, f64),
    pub cp2: (f64, f64),
    pub p1: (f64, f64),
    pub alpha: f64,
}

/// Cache del `TextItem` di anteprima dell'editor inline, invalidata per confronto
/// dei campi rilevanti (buffer, geometria, stile) senza allocazioni per frame.
struct InlineDisplayCacheEntry {
    page_id: uuid::Uuid,
    target_item_id: Option<ItemId>,
    buffer: String,
    anchor_x: f64,
    anchor_y: f64,
    width: f64,
    font_size: f64,
    color: [f64; 4],
    layer: TextLayer,
    original_z_index: i64,
    item: uninote_core::model::TextItem,
}

impl InlineDisplayCacheEntry {
    fn matches(&self, editor: &InlineTextEditor) -> bool {
        self.page_id == editor.page_id
            && self.target_item_id == editor.target_item_id
            && self.buffer == editor.buffer
            && self.anchor_x.to_bits() == editor.anchor_doc_x.to_bits()
            && self.anchor_y.to_bits() == editor.anchor_doc_y.to_bits()
            && self.width.to_bits() == editor.width.to_bits()
            && self.font_size.to_bits() == editor.font_size.to_bits()
            && self.color.map(f64::to_bits) == editor.text_color.map(f64::to_bits)
            && self.layer == editor.layer
            && self.original_z_index == editor.original_z_index
    }
}

/// Cache del rettangolo del caret dell'editor inline (evita layout Pango per frame).
struct InlineCaretCacheEntry {
    buffer: String,
    cursor_byte_idx: usize,
    anchor_x: f64,
    anchor_y: f64,
    width: f64,
    font_size: f64,
    caret: Rect,
}

impl InlineCaretCacheEntry {
    fn matches(&self, editor: &InlineTextEditor) -> bool {
        self.buffer == editor.buffer
            && self.cursor_byte_idx == editor.cursor_byte_idx
            && self.anchor_x.to_bits() == editor.anchor_doc_x.to_bits()
            && self.anchor_y.to_bits() == editor.anchor_doc_y.to_bits()
            && self.width.to_bits() == editor.width.to_bits()
            && self.font_size.to_bits() == editor.font_size.to_bits()
    }
}

/// Stato della selezione interattiva su canvas (Lazo libero e Rettangolo diagonale).
#[derive(Debug, Clone)]
pub struct SelectionState {
    /// Modalità attiva (Lasso a mano libera o Rettangolo diagonale).
    pub mode: SelectionMode,
    /// Indice della pagina a cui appartengono gli elementi selezionati.
    pub page_index: Option<usize>,
    /// Identificatori degli elementi selezionati (Item::id).
    pub selected_ids: Vec<ItemId>,
    /// Bounding box complessivo dei tratti selezionati in coordinate documento.
    pub bbox: Option<Rect>,
    /// Traccia poligonale del lazo in corso di disegno (coordinate documento).
    pub active_lasso: Vec<(f64, f64)>,
    /// Punto iniziale del rettangolo di selezione in corso (coordinate documento).
    pub active_rect_start: Option<(f64, f64)>,
    /// Punto corrente del rettangolo di selezione in corso (coordinate documento).
    pub active_rect_current: Option<(f64, f64)>,
    /// Flag che indica se è in corso un'operazione di trascinamento (drag translation o scaling).
    pub is_dragging: bool,
    /// Tipologia di trascinamento attiva (None, Translate o ScaleHandle).
    pub drag_kind: SelectionDragKind,
    /// Punto iniziale del drag in coordinate documento.
    pub drag_start_doc: Option<(f64, f64)>,
    /// Offset corrente di trascinamento (delta_x, delta_y) in coordinate documento.
    pub drag_offset: (f64, f64),
    /// Punto perno opposto fisso per il ridimensionamento (in coordinate documento).
    pub scale_anchor: (f64, f64),
    /// Fattori correnti di scala (scale_x, scale_y) durante il drag della maniglia.
    pub scale_factors: (f64, f64),
    /// Indica se il rapporto d'aspetto deve essere bloccato (true di default per gli angoli).
    pub lock_aspect_ratio: bool,
    /// Anteprima attiva di reflow dinamico del testo (solo per item Text singoli).
    pub text_resize: Option<TextResizePreview>,
}

impl Default for SelectionState {
    fn default() -> Self {
        Self {
            mode: SelectionMode::Lasso,
            page_index: None,
            selected_ids: Vec::new(),
            bbox: None,
            active_lasso: Vec::new(),
            active_rect_start: None,
            active_rect_current: None,
            is_dragging: false,
            drag_kind: SelectionDragKind::None,
            drag_start_doc: None,
            drag_offset: (0.0, 0.0),
            scale_anchor: (0.0, 0.0),
            scale_factors: (1.0, 1.0),
            lock_aspect_ratio: true,
            text_resize: None,
        }
    }
}

impl SelectionState {
    pub fn has_selection(&self) -> bool {
        !self.selected_ids.is_empty() && self.bbox.is_some()
    }

    pub fn is_selecting(&self) -> bool {
        !self.active_lasso.is_empty() || self.active_rect_start.is_some()
    }

    pub fn clear(&mut self) {
        self.page_index = None;
        self.selected_ids.clear();
        self.bbox = None;
        self.active_lasso.clear();
        self.active_rect_start = None;
        self.active_rect_current = None;
        self.is_dragging = false;
        self.drag_kind = SelectionDragKind::None;
        self.drag_start_doc = None;
        self.drag_offset = (0.0, 0.0);
        self.scale_anchor = (0.0, 0.0);
        self.scale_factors = (1.0, 1.0);
        self.lock_aspect_ratio = true;
        self.text_resize = None;
    }

    /// Bounding box effettivo tenendo conto dello stato live di drag/scala.
    ///
    /// Durante `Translate` applica `drag_offset`; durante `ScaleHandle` applica
    /// `scale_factors` attorno a `scale_anchor`; altrimenti restituisce il bbox base.
    /// Il risultato è sempre normalizzato.
    pub fn live_bbox(&self) -> Option<Rect> {
        let base = self.bbox?;
        let live = match self.drag_kind {
            SelectionDragKind::ScaleHandle(_) => {
                let (ox, oy) = self.scale_anchor;
                let (sx, sy) = self.scale_factors;
                if ox.is_finite() && oy.is_finite() && sx.is_finite() && sy.is_finite() {
                    Rect::new(
                        ox + (base.min_x - ox) * sx,
                        oy + (base.min_y - oy) * sy,
                        ox + (base.max_x - ox) * sx,
                        oy + (base.max_y - oy) * sy,
                    )
                    .normalized()
                } else {
                    base.normalized()
                }
            }
            _ => {
                let (dx, dy) = self.drag_offset;
                if dx.is_finite() && dy.is_finite() {
                    base.translate(dx, dy).normalized()
                } else {
                    base.normalized()
                }
            }
        };
        Some(live)
    }

    pub fn hit_test_handle_or_bbox(&self, doc_pt: (f64, f64), tolerance: f64) -> bool {
        if let Some(bbox) = self.live_bbox() {
            let expanded = bbox.expand(tolerance);
            expanded.contains_point(doc_pt.0, doc_pt.1)
        } else {
            false
        }
    }

    /// Esegue l'hit-test gerarchico a schermo:
    /// 1. 4 angoli entro un raggio di 15px in coordinate schermo.
    /// 2. 4 pillole mediane (se la dimensione a schermo è >= 32 px).
    /// 3. Grip centrale di traslazione e corpo interno del bounding box.
    /// 4. None.
    pub fn hit_test(&self, doc_pt: (f64, f64), vp: &Viewport) -> SelectionHitTestResult {
        let bbox = match self.live_bbox() {
            Some(b) => b,
            None => return SelectionHitTestResult::None,
        };
        if !vp.zoom.is_finite() || vp.zoom <= 0.0 || !doc_pt.0.is_finite() || !doc_pt.1.is_finite()
        {
            return SelectionHitTestResult::None;
        }

        let screen_pt = vp.document_to_screen(doc_pt);
        let s_min = vp.document_to_screen((bbox.min_x, bbox.min_y));
        let s_max = vp.document_to_screen((bbox.max_x, bbox.max_y));
        let s_left = s_min.0.min(s_max.0);
        let s_right = s_min.0.max(s_max.0);
        let s_top = s_min.1.min(s_max.1);
        let s_bottom = s_min.1.max(s_max.1);
        let sw = s_right - s_left;
        let sh = s_bottom - s_top;

        // Raggi di aggancio tattili (pixel schermo). Per selezioni piccole a schermo
        // il raggio degli angoli viene ridotto in proporzione alla dimensione minore,
        // così il grip centrale e il corpo restano raggiungibili per la traslazione
        // (S01: evita che i 4 angoli da 15 px coprano l'intero box).
        const CORNER_MAX_RADIUS: f64 = 15.0;
        const CORNER_MIN_RADIUS: f64 = 4.0;
        let min_side = sw.min(sh);
        let corner_radius = if min_side.is_finite() {
            (min_side * 0.4).clamp(CORNER_MIN_RADIUS, CORNER_MAX_RADIUS)
        } else {
            CORNER_MAX_RADIUS
        };
        let corner_hit_radius_sq = corner_radius * corner_radius;
        const PILL_HIT_X: f64 = 14.0;
        const PILL_HIT_Y: f64 = 10.0;

        // 1. Priorità assoluta: i 4 vertici d'angolo (entro il raggio effettivo)
        let corners = [
            (HandleId::TopLeft, s_left, s_top),
            (HandleId::TopRight, s_right, s_top),
            (HandleId::BottomRight, s_right, s_bottom),
            (HandleId::BottomLeft, s_left, s_bottom),
        ];
        for (id, cx, cy) in corners {
            let dx = screen_pt.0 - cx;
            let dy = screen_pt.1 - cy;
            if dx * dx + dy * dy <= corner_hit_radius_sq {
                return SelectionHitTestResult::Handle(id);
            }
        }

        // 2. Se il box ha dimensioni sufficienti (>= 32 px a schermo), controlla i 4 punti mediani
        if sw >= 32.0 && sh >= 32.0 {
            let mid_x = (s_left + s_right) / 2.0;
            let mid_y = (s_top + s_bottom) / 2.0;

            // TopMiddle e BottomMiddle (pillola orizzontale)
            if (screen_pt.0 - mid_x).abs() <= PILL_HIT_X
                && (screen_pt.1 - s_top).abs() <= PILL_HIT_Y
            {
                return SelectionHitTestResult::Handle(HandleId::TopMiddle);
            }
            if (screen_pt.0 - mid_x).abs() <= PILL_HIT_X
                && (screen_pt.1 - s_bottom).abs() <= PILL_HIT_Y
            {
                return SelectionHitTestResult::Handle(HandleId::BottomMiddle);
            }

            // LeftMiddle e RightMiddle (pillola verticale)
            if (screen_pt.0 - s_left).abs() <= PILL_HIT_Y
                && (screen_pt.1 - mid_y).abs() <= PILL_HIT_X
            {
                return SelectionHitTestResult::Handle(HandleId::LeftMiddle);
            }
            if (screen_pt.0 - s_right).abs() <= PILL_HIT_Y
                && (screen_pt.1 - mid_y).abs() <= PILL_HIT_X
            {
                return SelectionHitTestResult::Handle(HandleId::RightMiddle);
            }
        }

        // 3. Controllo grip centrale di traslazione (raggio 15 px a schermo)
        let mid_x = (s_left + s_right) / 2.0;
        let mid_y = (s_top + s_bottom) / 2.0;
        let dx_grip = screen_pt.0 - mid_x;
        let dy_grip = screen_pt.1 - mid_y;
        if dx_grip * dx_grip + dy_grip * dy_grip <= 15.0 * 15.0 {
            return SelectionHitTestResult::Body;
        }

        // 4. Controllo corpo interno del bounding box con tolleranza di 8 pt doc
        let tolerance = 8.0 / vp.zoom;
        if bbox.expand(tolerance).contains_point(doc_pt.0, doc_pt.1) {
            return SelectionHitTestResult::Body;
        }

        // 5. Fuori da tutto
        SelectionHitTestResult::None
    }

    /// Helper che calcola i fattori di scala richiamando la logica geometrica authoritative di `selection.rs`.
    pub fn compute_scale_factors(
        handle: HandleId,
        bbox: &Rect,
        cur_doc_pt: (f64, f64),
        lock_aspect: bool,
    ) -> ((f64, f64), (f64, f64)) {
        compute_scale_factors(handle, bbox, cur_doc_pt, lock_aspect)
    }
}

/// Stato interno condiviso del canvas di UniNote.
pub struct CanvasState {
    pub document: Document,
    pub history: CommandHistory,
    pub storage_worker: Option<StorageWorker>,
    pub file_path: Option<PathBuf>,
    /// Generazione del worker di storage corrente: scarta callback di worker obsoleti.
    pub storage_generation: u64,
    /// Revisione attualmente in volo nel worker (coalescing coda persistenza).
    pub save_in_flight_revision: Option<u64>,
    /// Modifiche successive all'ultima revisione inviata, da spedire al termine.
    pub save_dirty: bool,
    /// Asset immagini inseriti nel documento e non ancora copiati in un file di destinazione.
    /// Conserva `(mime_type, bytes)` per hash SHA-256 per non perdere le immagini in `save_as`.
    pub pending_assets: HashMap<String, (String, Vec<u8>)>,
    pub save_status: SaveStatus,
    pub viewport: Viewport,
    pub active_tool: ActiveTool,
    pub eraser_mode: EraserMode,
    /// Raggio della gomma in pixel a schermo (default 16.0 px, clamp 4.0..=64.0).
    pub eraser_radius: f64,
    /// Posizione corrente a schermo (x, y) del puntatore della gomma per l'indicatore live.
    pub eraser_pointer: Option<(f64, f64)>,
    /// Ultima posizione documento (x, y) della gomma durante il trascinamento continuo (per interpolazione priva di salti).
    pub last_eraser_doc_pos: Option<(f64, f64)>,
    pub selection: SelectionState,
    pub active_builder: Option<StrokeBuilder>,
    /// Strumento attivo al momento dell'avvio dello stroke in corso (AC-14).
    pub active_builder_tool: Option<ActiveTool>,
    pub active_device: Option<DeviceKind>,
    pub palm_engine: PalmRejectionEngine,
    pub pipeline_mode: PipelineMode,
    pub current_style: StrokeStyle,
    /// Configurazione anti-hover/anti-blip applicata a ogni nuovo StrokeBuilder.
    pub stroke_config: StrokeConfig,
    pub next_stroke_id: u64,
    pub last_sample_time: Option<Instant>,
    pub last_stylus_time: Option<Instant>,
    pub mouse_drag_start: Option<(f64, f64)>,
    pub mouse_pan_start: Option<(f64, f64)>,
    /// Offset viewport iniziale all'inizio del pan mouse (AC-08).
    pub mouse_pan_viewport_start: Option<(f64, f64)>,
    pub tip_pressure_threshold: f64,
    pub pdf_cache: std::cell::RefCell<crate::pdf_cache::PdfCacheManager>,
    pub laser_trail: LaserTrail,
    pub laser_tick_active: bool,
    pub laser_width: f64,
    /// Editor testuale inline (stile Word per l'underlay, caselle trasparenti per il layer normal).
    pub editor: InlineTextEditor,
    /// Auto-riferimento debole allo stato condiviso: necessario ai timer GLib (blink del caret)
    /// che devono rientrare sullo stato senza possedere l'`Rc`. Vuoto nei test headless.
    pub self_weak: std::rc::Weak<RefCell<CanvasState>>,
    /// Slot touch soppressi dal palm rejection all'inizio della sequenza (AC-19).
    pub touch_suppressed_slots: HashSet<u64>,
    /// Cache negativa/asset immagine non caricabili: evita di riaprire SQLite per frame (AC-25).
    pub failed_image_assets: RefCell<HashSet<String>>,
    /// Buffer riutilizzabile per i candidati spaziali visibili nel rendering (AC-26).
    pub render_spatial_scratch: RefCell<Vec<uninote_core::spatial::SpatialItem>>,
    /// Cache del layout/item live dell'editor inline (AC-26).
    inline_display_cache: RefCell<Option<InlineDisplayCacheEntry>>,
    /// Cache del caret dell'editor inline (AC-26).
    inline_caret_cache: RefCell<Option<InlineCaretCacheEntry>>,
    /// Buffer riutilizzabile dei segmenti Bézier della scia laser (AC-26).
    pub laser_scratch: RefCell<Vec<LaserBezierSeg>>,
    /// Cache del massimo ItemId del documento per revisione/conteggio (AC-27).
    max_item_id_cache: Option<(u64, usize, u64)>,
}

impl CanvasState {
    pub fn new() -> Self {
        Self {
            document: Document::new_empty("Quaderno Senza Titolo"),
            history: CommandHistory::new(100),
            storage_worker: None,
            file_path: None,
            storage_generation: 0,
            save_in_flight_revision: None,
            save_dirty: false,
            pending_assets: HashMap::new(),
            save_status: SaveStatus::Saved(0),
            viewport: Viewport::default(),
            active_tool: ActiveTool::Pen,
            eraser_mode: EraserMode::WholeStroke,
            eraser_radius: 16.0,
            eraser_pointer: None,
            last_eraser_doc_pos: None,
            selection: SelectionState::default(),
            active_builder: None,
            active_builder_tool: None,
            active_device: None,
            palm_engine: PalmRejectionEngine::new(TouchMode::GesturesOnly),
            pipeline_mode: PipelineMode::CatmullRomSpline,
            current_style: StrokeStyle::default(),
            stroke_config: StrokeConfig::default(),
            next_stroke_id: 1,
            last_sample_time: None,
            last_stylus_time: None,
            mouse_drag_start: None,
            mouse_pan_start: None,
            mouse_pan_viewport_start: None,
            tip_pressure_threshold: 0.06,
            pdf_cache: std::cell::RefCell::new(crate::pdf_cache::PdfCacheManager::default_120hz()),
            laser_trail: LaserTrail::default(),
            laser_tick_active: false,
            laser_width: 5.0,
            editor: InlineTextEditor::inactive(),
            self_weak: std::rc::Weak::new(),
            touch_suppressed_slots: HashSet::new(),
            failed_image_assets: RefCell::new(HashSet::new()),
            render_spatial_scratch: RefCell::new(Vec::new()),
            inline_display_cache: RefCell::new(None),
            inline_caret_cache: RefCell::new(None),
            laser_scratch: RefCell::new(Vec::new()),
            max_item_id_cache: None,
        }
    }

    /// Alloca un nuovo ItemId strettamente univoco sincronizzando next_stroke_id, history e document.
    ///
    /// La scansione O(N) del documento è cache-ata per `(revisione, numero item)`:
    /// durante una raffica di allocazioni (es. frammenti gomma) paga una sola volta (AC-27).
    pub fn alloc_item_id(&mut self) -> u64 {
        let total_items: usize = self.document.pages.iter().map(|p| p.items.len()).sum();
        let revision = self.history.current_revision;
        let max_doc_id = match self.max_item_id_cache {
            Some((cached_rev, cached_count, max_id))
                if cached_rev == revision && cached_count == total_items =>
            {
                max_id
            }
            _ => {
                let max_id = self.document.max_item_id();
                self.max_item_id_cache = Some((revision, total_items, max_id));
                max_id
            }
        };
        let id = self
            .next_stroke_id
            .max(self.history.next_item_id())
            .max(max_doc_id.saturating_add(1));
        self.next_stroke_id = id + 1;
        self.history.set_next_item_id(id + 1);
        id
    }

    pub fn undo(&mut self) -> bool {
        // Un eventuale editor inline attivo viene committato prima dell'undo.
        if self.editor.is_active() {
            self.commit_inline_editor();
        }
        let res = self.history.undo(&mut self.document);
        if res {
            self.persist_changes();
            self.selection.clear();
        }
        res
    }

    pub fn redo(&mut self) -> bool {
        if self.editor.is_active() {
            self.commit_inline_editor();
        }
        let res = self.history.redo(&mut self.document);
        if res {
            self.persist_changes();
            self.selection.clear();
        }
        res
    }

    pub fn add_page(&mut self, page: uninote_core::Page) {
        self.history
            .execute(DocCommand::AddPage { page }, &mut self.document);
        self.persist_changes();
    }

    pub fn mark_saved(&mut self) {
        let rev = self.history.current_revision;
        self.history.mark_saved(rev);
        self.save_status = SaveStatus::Saved(rev);
    }

    /// Committa l'editor inline (se attivo) e invia la revisione corrente al worker.
    pub fn persist_changes(&mut self) {
        if self.editor.is_active() {
            // Il commit di un comando attivo invia già la revisione aggiornata all'interno di
            // `commit_inline_editor`; evitiamo di accodare due volte lo stesso snapshot.
            if self.commit_inline_editor() {
                return;
            }
        }
        self.persist_document_changes();
    }

    /// Snapshot e invio della revisione corrente al worker senza committare l'editor inline.
    ///
    /// Coalescing latest-wins (AC-15): al massimo una revisione è in volo nel worker e
    /// le modifiche successive sono rappresentate dal solo flag `save_dirty`; quando
    /// il worker conferma il salvataggio viene spedito lo snapshot più recente.
    /// Usato internamente da `commit_inline_editor` per evitare ricorsione.
    fn persist_document_changes(&mut self) {
        let rev = self.history.current_revision;
        if self.storage_worker.is_none() {
            self.save_status = SaveStatus::Unsaved;
            return;
        }
        self.save_status = SaveStatus::Saving(rev);
        if self.save_in_flight_revision.is_some() {
            self.save_dirty = true;
            return;
        }
        self.save_dirty = false;
        self.save_in_flight_revision = Some(rev);
        if let Some(ref worker) = self.storage_worker {
            worker.save_revision(self.document.clone(), rev);
        }
    }

    /// Applica sul thread GTK lo stato riportato dal worker, verificando la generazione
    /// (scarta callback di worker obsoleti dopo cambio documento) e la revisione (AC-16).
    pub fn apply_worker_status(&mut self, status: SaveStatus, generation: u64) {
        if generation != self.storage_generation {
            return;
        }
        match status {
            SaveStatus::Saving(_) => {
                // Lo stato Saving è già impostato in persist_document_changes.
            }
            SaveStatus::Saved(rev) => {
                if self.save_in_flight_revision != Some(rev) {
                    return;
                }
                self.save_in_flight_revision = None;
                let current_rev = self.history.current_revision;
                if self.save_dirty || current_rev > rev {
                    self.save_dirty = false;
                    self.save_in_flight_revision = Some(current_rev);
                    self.save_status = SaveStatus::Saving(current_rev);
                    if let Some(ref worker) = self.storage_worker {
                        worker.save_revision(self.document.clone(), current_rev);
                    }
                } else {
                    self.save_dirty = false;
                    self.history.mark_saved(rev);
                    self.save_status = SaveStatus::Saved(rev);
                }
            }
            SaveStatus::Error(err) => {
                self.save_in_flight_revision = None;
                self.save_dirty = false;
                self.save_status = SaveStatus::Error(err);
            }
            SaveStatus::Unsaved => {
                self.save_status = SaveStatus::Unsaved;
            }
        }
    }

    /// Sgancia il worker corrente invalidando le callback in volo e azzerando il coalescing.
    pub fn detach_storage_worker(&mut self) -> Option<StorageWorker> {
        self.storage_generation = self.storage_generation.wrapping_add(1);
        self.save_in_flight_revision = None;
        self.save_dirty = false;
        self.storage_worker.take()
    }

    /// Azzera lo stato interattivo/transitorio quando si sostituisce il documento corrente.
    /// Non modifica documento, cronologia, file_path o storage_worker (gestiti dal chiamante).
    fn reset_session_interaction_state(&mut self) {
        self.pending_assets.clear();
        self.save_status = SaveStatus::Saved(0);
        self.save_in_flight_revision = None;
        self.save_dirty = false;
        self.viewport = Viewport::default();
        self.active_tool = ActiveTool::Pen;
        self.eraser_pointer = None;
        self.last_eraser_doc_pos = None;
        self.selection.clear();
        self.active_builder = None;
        self.active_builder_tool = None;
        self.active_device = None;
        self.palm_engine = PalmRejectionEngine::new(TouchMode::GesturesOnly);
        self.touch_suppressed_slots.clear();
        self.laser_trail = LaserTrail::default();
        self.laser_tick_active = false;
        self.last_sample_time = None;
        self.last_stylus_time = None;
        self.mouse_drag_start = None;
        self.mouse_pan_start = None;
        self.mouse_pan_viewport_start = None;
        self.editor.reset();
        self.pdf_cache.borrow_mut().clear_all();
        self.failed_image_assets.borrow_mut().clear();
        self.render_spatial_scratch.borrow_mut().clear();
        *self.inline_display_cache.borrow_mut() = None;
        *self.inline_caret_cache.borrow_mut() = None;
        self.laser_scratch.borrow_mut().clear();
        self.max_item_id_cache = None;
    }

    /// Gestisce dal Capture controller gli eventi touch applicando il palm rejection (AC-19).
    ///
    /// Solo una sequenza iniziata mentre la penna è attiva viene soppressa integralmente.
    /// Un gesto touch già accettato non viene interrotto se la penna entra in prossimità:
    /// i suoi eventi Update/End continuano a raggiungere `GestureZoom` evitando gesti bloccati.
    pub fn handle_capture_touch_event(
        &mut self,
        is_down: bool,
        is_up: bool,
        slot: u64,
        now_ns: u64,
    ) -> bool {
        if is_down {
            let suppress = self
                .palm_engine
                .should_suppress_raw_touch(true, slot, now_ns);
            if suppress {
                self.touch_suppressed_slots.insert(slot);
            }
            return suppress;
        }
        if is_up {
            let was_suppressed = self.touch_suppressed_slots.remove(&slot);
            if was_suppressed {
                let _ = self
                    .palm_engine
                    .should_suppress_raw_touch(false, slot, now_ns);
            }
            self.palm_engine.on_touch_release(slot);
            return was_suppressed;
        }
        if self.touch_suppressed_slots.contains(&slot) {
            let _ = self
                .palm_engine
                .should_suppress_raw_touch(false, slot, now_ns);
            return true;
        }
        false
    }

    /// Applica un aggiornamento cumulativo del GestureDrag per il pan mouse (AC-08).
    /// Ritorna `true` se un pan era attivo e il viewport è stato aggiornato.
    pub fn apply_mouse_pan_drag(&mut self, offset_x: f64, offset_y: f64) -> bool {
        if self.mouse_pan_start.is_none() {
            return false;
        }
        let (base_x, base_y) = self
            .mouse_pan_viewport_start
            .unwrap_or((self.viewport.offset_x, self.viewport.offset_y));
        if !offset_x.is_finite() || !offset_y.is_finite() {
            return false;
        }
        self.viewport.offset_x = base_x + offset_x;
        self.viewport.offset_y = base_y + offset_y;
        true
    }

    /// Decide se il GestureLongPress può aprire il menu contestuale senza confliggere
    /// con gli strumenti di disegno o un pan in corso (AC-20).
    pub fn should_trigger_long_press(&self) -> bool {
        self.active_tool == ActiveTool::Select
            && !self.palm_engine.is_pen_active()
            && self.active_builder.is_none()
            && self.mouse_pan_start.is_none()
    }

    /// Finalizza lo stroke attivo con lo strumento di partenza memorizzato (AC-14).
    pub fn finish_active_builder_with_tool(&mut self, fallback_tool: ActiveTool) {
        if let Some(builder) = self.active_builder.take() {
            let tool = self.active_builder_tool.take().unwrap_or(fallback_tool);
            let stroke = builder.finish();
            NoteCanvas::commit_finished_stroke_with_tool(self, stroke, tool);
        } else {
            self.active_builder_tool = None;
        }
    }

    /// Commit atomico dell'editor inline senza dipendere da widget GTK (testabile headless).
    ///
    /// Esegue in cronologia `EraseItems` se il target è stato svuotato, altrimenti
    /// `AddText`/`EditText`; persiste e chiude sempre l'editor (stop blink + reset).
    /// Ritorna `true` se è stato eseguito un comando sul documento.
    pub fn commit_inline_editor(&mut self) -> bool {
        if !self.editor.is_active() {
            return false;
        }

        let page_index = self.editor.page_index;
        let page_id = self.editor.page_id;

        // Guardia di coerenza: il documento potrebbe essere stato sostituito/caricato nel frattempo.
        let page_id_matches = self
            .document
            .pages
            .get(page_index)
            .is_some_and(|page| page.id == page_id);
        if !page_id_matches {
            self.stop_caret_blink();
            self.editor.reset();
            return false;
        }

        if self.editor.should_prune_on_commit() {
            let erased: Vec<Item> = match self.editor.target_item_id {
                Some(item_id) => self
                    .document
                    .pages
                    .get(page_index)
                    .map(|page| {
                        page.items
                            .iter()
                            .filter(|it| it.id == item_id)
                            .cloned()
                            .collect()
                    })
                    .unwrap_or_default(),
                None => Vec::new(),
            };

            if erased.is_empty() {
                self.stop_caret_blink();
                self.editor.reset();
                return false;
            }

            self.history.execute(
                DocCommand::EraseItems {
                    page_id,
                    erased_items: erased,
                },
                &mut self.document,
            );
            self.persist_document_changes();
            self.stop_caret_blink();
            self.editor.reset();
            return true;
        }

        if let Some(item_id) = self.editor.target_item_id {
            let still_there = self
                .document
                .pages
                .get(page_index)
                .is_some_and(|page| page.items.iter().any(|it| it.id == item_id));
            if !still_there {
                self.stop_caret_blink();
                self.editor.reset();
                return false;
            }
        }

        // AC-24: alloca un ItemId solo quando il commit crea davvero un nuovo item.
        let will_add =
            self.editor.target_item_id.is_none() && !self.editor.buffer.trim().is_empty();
        let next_item_id = if will_add { self.alloc_item_id() } else { 0 };
        let mut cmd = self.editor.commit_command(next_item_id);
        // AC-09: le nuove caselle Normal nascono sopra l'inchiostro esistente (max_z + 1),
        // non a z_index fisso 1 che le ordinerebbe sotto tratti/immagini.
        if let Some(DocCommand::AddText { page_id, item }) = cmd.as_mut() {
            let is_normal_text =
                matches!(&item.kind, ItemKind::Text(t) if t.layer == TextLayer::Normal);
            if is_normal_text {
                let max_z = self
                    .document
                    .pages
                    .iter()
                    .find(|p| p.id == *page_id)
                    .and_then(|p| p.items.iter().map(|it| it.z_index).max())
                    .unwrap_or(0);
                let new_z = max_z.saturating_add(1);
                item.z_index = new_z;
                if let ItemKind::Text(t) = &mut item.kind {
                    t.z_index = new_z as i64;
                }
            }
        }
        let committed = cmd.is_some();
        if let Some(cmd) = cmd {
            self.history.execute(cmd, &mut self.document);
            self.persist_document_changes();
        }
        self.stop_caret_blink();
        self.editor.reset();
        committed
    }

    /// Avvia il timer GLib del blink del caret (500 ms) legato a questa area di disegno.
    pub fn start_caret_blink(&mut self, area: &gtk4::DrawingArea) {
        self.stop_caret_blink();
        if !self.editor.is_active() {
            return;
        }

        self.editor.caret_visible = true;
        let weak_state = self.self_weak.clone();
        let weak_area = area.downgrade();
        let source_id = glib::timeout_add_local(
            std::time::Duration::from_millis(CARET_BLINK_INTERVAL_MS),
            move || {
                let Some(state_rc) = weak_state.upgrade() else {
                    return glib::ControlFlow::Break;
                };
                let Ok(mut st) = state_rc.try_borrow_mut() else {
                    // Rientranza durante un accesso allo stato: riprova al prossimo tick.
                    return glib::ControlFlow::Continue;
                };
                if !st.editor.is_active() {
                    st.editor.blink_source_id = None;
                    return glib::ControlFlow::Break;
                }
                st.editor.caret_visible = !st.editor.caret_visible;
                drop(st);
                if let Some(area) = weak_area.upgrade() {
                    area.queue_draw();
                }
                glib::ControlFlow::Continue
            },
        );
        self.editor.blink_source_id = Some(source_id);
    }

    /// Ferma e deregistra il timer del blink del caret, se attivo.
    pub fn stop_caret_blink(&mut self) {
        if let Some(source_id) = self.editor.blink_source_id.take() {
            // In glib 0.20 l'unica API disponibile è `SourceId::remove` (consuma l'id e
            // va invocata solo su un source ancora registrato).
            source_id.remove();
        }
    }

    /// Riavvia da zero il ciclo di blink del caret (riaccendendolo subito) al tasto (AC-23).
    pub fn restart_caret_blink(&mut self, area: &gtk4::DrawingArea) {
        self.stop_caret_blink();
        if self.editor.is_active() {
            self.start_caret_blink(area);
        }
    }
}

impl CanvasState {
    /// Se resta una modifica non ancora spedita (coalescing), inviala al worker prima
    /// dello Shutdown implicito nel Drop di StorageWorker per non perdere l'ultima revisione.
    pub fn flush_pending_save(&mut self) {
        if let Some(ref worker) = self.storage_worker {
            if self.save_dirty
                || (self.save_in_flight_revision.is_none() && self.history.is_dirty())
            {
                let rev = self.history.current_revision;
                worker.save_revision(self.document.clone(), rev);
                self.save_in_flight_revision = Some(rev);
                self.save_dirty = false;
            }
        }
    }
}

/// Adatta il colore a video in base al tema scuro/chiaro della pagina senza mutare il dato memorizzato.
pub fn adapt_ink_color(color: (f64, f64, f64, f64), is_dark_sheet: bool) -> (f64, f64, f64, f64) {
    let (r, g, b, a) = color;
    // Calcolo luminanza percettiva standard Rec. 709
    let lum = 0.2126 * r + 0.7152 * g + 0.0722 * b;
    let max_c = r.max(g).max(b);
    let min_c = r.min(g).min(b);
    let chroma = max_c - min_c;

    if is_dark_sheet {
        if lum < 0.35 {
            if chroma < 0.12 {
                // Inchiostro scuro neutro (nero, grafite) -> Bianco ghiaccio (#ECEFF4)
                (0.925, 0.937, 0.957, a)
            } else {
                // Inchiostro scuro cromatico (navy, bordeaux, verde bosco) -> Tone lift pastello
                let lift = ((0.75 - lum) / (1.0 - lum).max(0.01)).clamp(0.0, 0.85);
                (
                    (r + (1.0 - r) * lift).clamp(0.0, 1.0),
                    (g + (1.0 - g) * lift).clamp(0.0, 1.0),
                    (b + (1.0 - b) * lift).clamp(0.0, 1.0),
                    a,
                )
            }
        } else {
            // Inchiostri già vividi (ciano, menta, oro, evidenziatori fluorescenti)
            (r, g, b, a)
        }
    } else {
        // Sul foglio bianco chiaro: se un tratto era bianco (#FFFFFF / off-white), inverti a grafite scura
        if lum > 0.85 && chroma < 0.12 {
            (0.090, 0.129, 0.149, a) // #172126
        } else {
            (r, g, b, a)
        }
    }
}

/// Sanifica un nome derivato da titolo/PDF stem per uso come componente di percorso.
/// Per un titolo già valido (validato da `validate_document_title`) preserva nome e lunghezza.
pub(crate) fn sanitize_note_stem(raw: &str) -> String {
    let mut mapped = String::with_capacity(raw.len().min(200));
    for ch in raw.trim().chars() {
        let safe = if ch.is_control()
            || matches!(
                ch,
                '/' | '\\' | '\0' | ':' | '*' | '?' | '"' | '<' | '>' | '|'
            ) {
            '_'
        } else {
            ch
        };
        if mapped.len() + safe.len_utf8() > crate::dashboard::MAX_DOCUMENT_TITLE_BYTES {
            break;
        }
        mapped.push(safe);
    }
    let mut cleaned = mapped.trim().trim_matches('.').trim().to_string();
    while cleaned.starts_with('.') {
        cleaned.remove(0);
    }
    cleaned = cleaned.trim().trim_end_matches('.').trim().to_string();
    if cleaned.is_empty() || cleaned == "." || cleaned == ".." {
        "Documento".to_string()
    } else {
        cleaned
    }
}

/// Restituisce un percorso `.uninote` univoco nella directory indicata, evitando overwrite.
pub(crate) fn unique_note_path_in_dir(dir: &std::path::Path, stem: &str) -> PathBuf {
    let safe_stem = sanitize_note_stem(stem);
    let first = dir.join(format!("{safe_stem}.uninote"));
    if !first.exists() {
        return first;
    }
    let mut idx = 2usize;
    loop {
        let candidate = dir.join(format!("{safe_stem} ({idx}).uninote"));
        if !candidate.exists() {
            return candidate;
        }
        idx = idx.saturating_add(1);
    }
}

/// Costruisce i metadati recente coerenti con il documento su disco.
pub(crate) fn recent_meta_for_document(
    file_path: &std::path::Path,
    title: &str,
    format: DocumentFormat,
    page_count: usize,
) -> crate::preferences::RecentDocumentMeta {
    crate::preferences::RecentDocumentMeta {
        file_path: file_path.to_string_lossy().to_string(),
        title: title.to_string(),
        format,
        last_modified_timestamp: std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0),
        page_count: page_count.max(1),
        thumbnail_path: None,
    }
}

fn cleanup_temp_store(path: &std::path::Path) {
    let _ = std::fs::remove_file(path);
    let mut wal = path.as_os_str().to_os_string();
    wal.push("-wal");
    let _ = std::fs::remove_file(PathBuf::from(wal));
    let mut shm = path.as_os_str().to_os_string();
    shm.push("-shm");
    let _ = std::fs::remove_file(PathBuf::from(shm));
}

fn collect_image_asset_hashes(doc: &Document) -> Vec<String> {
    let mut seen = std::collections::HashSet::new();
    let mut hashes = Vec::new();
    for page in &doc.pages {
        for item in &page.items {
            if let ItemKind::Image(image) = &item.kind {
                if !image.asset_hash.is_empty() && seen.insert(image.asset_hash.clone()) {
                    hashes.push(image.asset_hash.clone());
                }
            }
        }
    }
    hashes
}

fn guess_asset_mime(bytes: &[u8]) -> &'static str {
    if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        "image/png"
    } else if bytes.starts_with(b"\xff\xd8\xff") {
        "image/jpeg"
    } else if bytes.len() >= 12 && &bytes[0..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        "image/webp"
    } else {
        "application/octet-stream"
    }
}

/// Copia nel target tutti gli asset immagine referenziati dal documento, privilegiando i
/// pending asset in memoria e poi lo store sorgente. Restituisce gli hash copiati dai pending.
fn copy_referenced_assets(
    target: &DocumentStore,
    hashes: &[String],
    pending: &HashMap<String, (String, Vec<u8>)>,
    source: Option<&DocumentStore>,
) -> Result<Vec<String>, String> {
    let mut copied_pending = Vec::new();
    for hash in hashes {
        if let Some((mime, bytes)) = pending.get(hash) {
            target
                .save_asset(hash, mime, bytes)
                .map_err(|e| format!("Impossibile salvare l'asset {hash} nel nuovo store: {e}"))?;
            copied_pending.push(hash.clone());
            continue;
        }
        if matches!(target.load_asset_with_mime(hash), Ok(Some(_))) {
            continue;
        }
        let Some(source_store) = source else {
            return Err(format!(
                "Asset immagine {hash} non disponibile per la copia nel nuovo store"
            ));
        };
        match source_store.load_asset_with_mime(hash) {
            Ok(Some((mime, bytes))) => {
                let mime = if mime.trim().is_empty() {
                    guess_asset_mime(&bytes).to_string()
                } else {
                    mime
                };
                target.save_asset(hash, &mime, &bytes).map_err(|e| {
                    format!("Impossibile copiare l'asset {hash} nel nuovo store: {e}")
                })?;
            }
            Ok(None) => {
                return Err(format!(
                    "Asset immagine {hash} non trovato nello store sorgente"
                ));
            }
            Err(e) => {
                return Err(format!(
                    "Errore caricando l'asset {hash} dallo store sorgente: {e}"
                ));
            }
        }
    }
    Ok(copied_pending)
}

/// Garantisce cache geometriche (bbox + Bézier) popolate per i tratti caricati,
/// evitando il fallback `catmull_rom_to_bezier` a ogni frame (AC-26).
fn ensure_document_stroke_caches(doc: &mut Document) {
    for page in &mut doc.pages {
        for item in &mut page.items {
            if let ItemKind::Stroke(stroke) = &mut item.kind {
                stroke.ensure_cache();
            }
        }
    }
}

/// Mantiene l'invariante di ordinamento `(z_index, item_id)` di `page.items`
/// per abilitare il lookup binario O(log N) in rendering/gomma (AC-09/AC-26).
fn sort_document_page_items(doc: &mut Document) {
    for page in &mut doc.pages {
        let sorted = page
            .items
            .windows(2)
            .all(|w| (w[0].z_index, w[0].id) <= (w[1].z_index, w[1].id));
        if !sorted {
            page.items.sort_by_key(|it| (it.z_index, it.id));
        }
    }
}

fn next_storage_generation(state: &Rc<RefCell<CanvasState>>) -> u64 {
    let mut st = state.borrow_mut();
    st.storage_generation = st.storage_generation.wrapping_add(1);
    st.storage_generation
}

fn spawn_storage_worker(
    path: PathBuf,
    state_weak: std::rc::Weak<RefCell<CanvasState>>,
    generation: u64,
) -> Result<StorageWorker, String> {
    let token = NEXT_WORKER_TOKEN.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    WORKER_STATE_REGISTRY.with(|registry| {
        let mut map = registry.borrow_mut();
        map.retain(|_, weak| weak.strong_count() > 0);
        map.insert(token, state_weak);
    });
    StorageWorker::spawn(path, move |status| {
        if let uninote_storage::SaveStatus::Error(ref err) = status {
            eprintln!("[UniNote StorageWorker ERROR]: {}", err);
        }
        // Il callback del worker è Send+Sync: inoltra solo dati Send-safe al thread UI.
        glib::idle_add_once(move || {
            let weak =
                WORKER_STATE_REGISTRY.with(|registry| registry.borrow().get(&token).cloned());
            if let Some(weak) = weak {
                if let Some(state_rc) = weak.upgrade() {
                    if let Ok(mut st) = state_rc.try_borrow_mut() {
                        st.apply_worker_status(status, generation);
                    }
                }
            }
        });
    })
    .map_err(|e| format!("Impossibile avviare il worker di storage: {e}"))
}

fn spawn_storage_worker_for_state(
    path: PathBuf,
    state: &Rc<RefCell<CanvasState>>,
) -> Result<StorageWorker, String> {
    let generation = next_storage_generation(state);
    spawn_storage_worker(path, Rc::downgrade(state), generation)
}

/// Risolve un elemento della pagina a partire dalla foglia spaziale: lookup binario
/// O(log N) quando `page.items` è ordinato `(z_index, id)`, altrimenti costruisce una
/// mappa `ItemId -> indice` una sola volta (nessun fallback lineare O(N) per candidato) (AC-26).
fn resolve_spatial_item<'a>(
    page: &'a uninote_core::model::Page,
    spatial: &uninote_core::spatial::SpatialItem,
    fallback_map: &mut Option<HashMap<ItemId, usize>>,
) -> Option<&'a Item> {
    if let Ok(idx) = page
        .items
        .binary_search_by_key(&(spatial.z_index, spatial.item_id), |it| {
            (it.z_index, it.id)
        })
    {
        return page.items.get(idx);
    }
    let map = fallback_map.get_or_insert_with(|| {
        page.items
            .iter()
            .enumerate()
            .map(|(idx, item)| (item.id, idx))
            .collect()
    });
    map.get(&spatial.item_id)
        .and_then(|&idx| page.items.get(idx))
}

/// Riempie `out` (buffer riutilizzabile) con i candidati spaziali visibili ordinati
/// per `(z_index, item_id)`, evitando allocazioni heap per frame (AC-26).
fn fill_visible_spatial(
    page: &uninote_core::model::Page,
    min_x: f64,
    min_y: f64,
    max_x: f64,
    max_y: f64,
    out: &mut Vec<uninote_core::spatial::SpatialItem>,
) {
    out.clear();
    if !min_x.is_finite()
        || !min_y.is_finite()
        || !max_x.is_finite()
        || !max_y.is_finite()
        || min_x > max_x
        || min_y > max_y
    {
        return;
    }
    let query = uninote_core::spatial::rect_to_aabb(&Rect::new(min_x, min_y, max_x, max_y));
    out.extend(
        page.spatial_index
            .tree()
            .locate_in_envelope_intersecting(query)
            .copied(),
    );
    out.sort_unstable_by_key(|it| (it.z_index, it.item_id));
}

/// Restituisce la casella di testo più in alto nel punto indicato secondo l'ordine
/// pittorico reale: layer Normal sopra Underlay, poi `(z_index, item_id)` crescenti (AC-22).
fn find_topmost_text_at(
    document: &Document,
    page_index: usize,
    point: (f64, f64),
    layer_filter: Option<TextLayer>,
) -> Option<(ItemId, uninote_core::model::TextItem)> {
    if !point.0.is_finite() || !point.1.is_finite() {
        return None;
    }
    let page = document.pages.get(page_index)?;
    page.items
        .iter()
        .filter_map(|it| match &it.kind {
            ItemKind::Text(t)
                if layer_filter.is_none_or(|l| t.layer == l)
                    && t.bbox.normalized().contains_point(point.0, point.1) =>
            {
                let layer_rank = match t.layer {
                    TextLayer::Underlay => 0u8,
                    TextLayer::Normal => 1u8,
                };
                Some((layer_rank, it.z_index, it.id, t))
            }
            _ => None,
        })
        .max_by_key(|(layer_rank, z_index, id, _)| (*layer_rank, *z_index, *id))
        .map(|(_, _, id, text)| (id, text.clone()))
}

pub type ZoomCallback = Box<dyn Fn(f64)>;
pub type ToolCallback = Box<dyn Fn(ActiveTool)>;

#[derive(Clone)]
pub struct NoteCanvas {
    area: DrawingArea,
    state: Rc<RefCell<CanvasState>>,
    hud: Rc<DiagnosticHud>,
    app_start: Instant,
    zoom_callbacks: Rc<RefCell<Vec<ZoomCallback>>>,
    tool_callbacks: Rc<RefCell<Vec<ToolCallback>>>,
}

impl Drop for NoteCanvas {
    fn drop(&mut self) {
        if let Ok(mut st) = self.state.try_borrow_mut() {
            st.flush_pending_save();
        }
    }
}

impl NoteCanvas {
    pub fn new(hud: Rc<DiagnosticHud>) -> Self {
        let area = DrawingArea::builder()
            .hexpand(true)
            .vexpand(true)
            .focusable(true)
            .build();

        let area_weak = area.downgrade();
        libadwaita::StyleManager::default().connect_dark_notify(move |_| {
            if let Some(a) = area_weak.upgrade() {
                a.queue_draw();
            }
        });

        let state = Rc::new(RefCell::new(CanvasState::new()));
        state.borrow_mut().self_weak = Rc::downgrade(&state);
        // Applica le preferenze utente anti-hover/anti-blip (FullAppSettingsModel) alla pipeline.
        {
            let settings = crate::preferences::FullAppSettingsModel::load();
            let mut st = state.borrow_mut();
            st.stroke_config = StrokeConfig {
                anti_hover_enabled: settings.anti_hover_enabled,
                anti_hover_blip_threshold: settings.anti_hover_blip_threshold,
            };
            st.tip_pressure_threshold = if settings.anti_hover_enabled {
                settings.anti_hover_blip_threshold
            } else {
                0.0
            };
        }
        let app_start = Instant::now();
        let zoom_callbacks = Rc::new(RefCell::new(Vec::new()));
        let tool_callbacks = Rc::new(RefCell::new(Vec::new()));

        let canvas = Self {
            area,
            state,
            hud,
            app_start,
            zoom_callbacks,
            tool_callbacks,
        };
        canvas.setup_drawing();
        canvas.setup_capture_controller();
        canvas.setup_stylus_controller();
        canvas.setup_mouse_controller();
        canvas.setup_key_controller();
        canvas.setup_motion_controller();
        canvas.setup_scroll_and_zoom_controllers();
        canvas.setup_touch_long_press_controller();
        canvas
    }

    pub fn connect_zoom_changed<F: Fn(f64) + 'static>(&self, f: F) {
        self.zoom_callbacks.borrow_mut().push(Box::new(f));
    }

    fn notify_zoom_changed(&self, zoom: f64) {
        for cb in self.zoom_callbacks.borrow().iter() {
            cb(zoom);
        }
    }

    pub fn connect_tool_changed<F: Fn(ActiveTool) + 'static>(&self, f: F) {
        self.tool_callbacks.borrow_mut().push(Box::new(f));
    }

    pub fn notify_tool_changed(&self, tool: ActiveTool) {
        for cb in self.tool_callbacks.borrow().iter() {
            cb(tool);
        }
    }

    pub fn widget(&self) -> &DrawingArea {
        &self.area
    }

    pub fn state(&self) -> Rc<RefCell<CanvasState>> {
        self.state.clone()
    }

    pub fn set_active_tool(&self, tool: ActiveTool) {
        let mut st = self.state.borrow_mut();
        // Il commit dell'editor inline deve precedere qualsiasi cambio di strumento.
        if st.editor.is_active() {
            st.commit_inline_editor();
        }
        // AC-14: finalizza lo stroke in corso con lo strumento di partenza, non con
        // quello nuovo (snap linea/riconoscimento forme non devono essere alterati).
        if st.active_builder.is_some() {
            let origin_tool = st.active_tool;
            st.finish_active_builder_with_tool(origin_tool);
        }
        st.active_tool = tool;
        if tool != ActiveTool::Select {
            st.selection.clear();
        }
        if tool != ActiveTool::Eraser {
            st.eraser_pointer = None;
        }
        if tool != ActiveTool::LaserPointer {
            st.laser_trail.points.clear();
            st.laser_trail.is_active = false;
        }
        let tool_name = match tool {
            ActiveTool::Pen => "Penna",
            ActiveTool::Eraser => match st.eraser_mode {
                EraserMode::WholeStroke => "Gomma (Tratto Intero)",
                EraserMode::Segment => "Gomma (Per Segmento)",
            },
            ActiveTool::Highlighter => "Evidenziatore",
            ActiveTool::MathUnderlay => "Formula LaTeX di Fondo",
            ActiveTool::Text => "Casella di Testo",
            ActiveTool::Line => "Linea Dritta",
            ActiveTool::Shapes => "Forme",
            ActiveTool::Select => "Selezione (Lazo / Rettangolo)",
            ActiveTool::LaserPointer => "Puntatore Laser",
        };
        self.hud
            .update_metrics(|m| m.current_tool = tool_name.to_string());
        self.hud.update_view();
        drop(st);
        self.area.queue_draw();
        self.notify_tool_changed(tool);
    }

    pub fn active_tool(&self) -> ActiveTool {
        self.state.borrow().active_tool
    }

    /// AC-22: il doppio clic attiva l'editor testo solo con strumenti di selezione/testo,
    /// mai con gli strumenti di disegno (che creerebbero tratti/dot indesiderati).
    pub fn double_click_activates_text(tool: ActiveTool) -> bool {
        matches!(
            tool,
            ActiveTool::Select | ActiveTool::Text | ActiveTool::MathUnderlay
        )
    }

    /// Attiva l'editor testuale inline nel punto documento indicato, per il layer richiesto.
    ///
    /// Se un editor era già attivo, viene prima committato (chiusura atomica). Per
    /// `TextLayer::Underlay` riapre l'ultima formula di fondo colpita, altrimenti crea un
    /// editor underlay ancorato ai margini A4. Per `TextLayer::Normal` riapre la prima
    /// casella trasparente colpita, altrimenti ne crea una nuova nel punto cliccato.
    pub fn activate_inline_editor(&self, doc_pt: (f64, f64), layer: TextLayer) {
        if !doc_pt.0.is_finite() || !doc_pt.1.is_finite() {
            return;
        }

        let mut st = self.state.borrow_mut();
        if st.editor.is_active() {
            st.commit_inline_editor();
        }
        if st.document.pages.is_empty() {
            return;
        }

        let page_index = match st.document.format {
            DocumentFormat::Whiteboard => 0,
            DocumentFormat::Notebook => st.document.find_page_index_at_y(doc_pt.1).unwrap_or(0),
        }
        .min(st.document.pages.len().saturating_sub(1));

        let Some(page) = st.document.pages.get(page_index) else {
            return;
        };
        let page_id = page.id;
        let page_rect = st
            .document
            .page_rect(page_index)
            .unwrap_or_else(|| Viewport::page_rect(page_index));

        // AC-21: su Notebook rifiuta attivazioni nel gap inter-pagina o fuori foglio,
        // dove la casella verrebbe clippata/invisibile ma comunque salvata.
        if st.document.format == DocumentFormat::Notebook {
            let inside = doc_pt.0 >= page_rect.x
                && doc_pt.0 <= page_rect.x + page_rect.width
                && doc_pt.1 >= page_rect.y
                && doc_pt.1 <= page_rect.y + page_rect.height;
            if !inside {
                return;
            }
        }

        let existing = find_topmost_text_at(&st.document, page_index, doc_pt, Some(layer));

        let new_editor = match existing {
            Some((item_id, text)) => {
                let mut editor = InlineTextEditor::activate_existing_on_page(
                    page_index,
                    page_id,
                    item_id,
                    &text.raw_text,
                    text.bbox.normalized(),
                    text.layer,
                    text.font_size,
                    text.text_color,
                    Some(doc_pt),
                    page_rect,
                );
                // Lo z-index originale non fa parte della firma congelata di activate_existing,
                // ma serve al TextItem live costruito da build_display_item.
                editor.original_z_index = text.z_index;
                editor
            }
            None => match layer {
                TextLayer::Underlay => {
                    InlineTextEditor::activate_underlay_on_page(page_index, page_id, page_rect)
                }
                TextLayer::Normal => InlineTextEditor::activate_text_box_on_page(
                    page_index, page_id, doc_pt, page_rect,
                ),
            },
        };

        st.editor = new_editor;
        st.selection.clear();
        st.start_caret_blink(&self.area);
        drop(st);

        // Il focus è indispensabile perché il controller tastiera riceva gli eventi.
        self.area.grab_focus();
        self.area.queue_draw();
    }

    /// Commit atomico dell'editor inline (AddText/EditText/EraseItems) + chiusura e ridisegno.
    pub fn commit_and_close_inline_editor(&self) {
        let mut st = self.state.borrow_mut();
        st.commit_inline_editor();
        drop(st);
        self.area.queue_draw();
    }

    pub fn laser_width(&self) -> f64 {
        self.state.borrow().laser_width
    }

    pub fn set_laser_width(&self, width: f64) {
        self.state.borrow_mut().laser_width = width.clamp(1.5, 24.0);
        self.area.queue_draw();
    }

    pub fn eraser_mode(&self) -> EraserMode {
        self.state.borrow().eraser_mode
    }

    pub fn set_eraser_mode(&self, mode: EraserMode) {
        let mut st = self.state.borrow_mut();
        st.eraser_mode = mode;
        // AC-29: aggiorna la label HUD solo se lo strumento attivo è davvero la Gomma.
        if st.active_tool == ActiveTool::Eraser {
            let tool_name = match mode {
                EraserMode::WholeStroke => "Gomma (Tratto Intero)",
                EraserMode::Segment => "Gomma (Per Segmento)",
            };
            self.hud
                .update_metrics(|m| m.current_tool = tool_name.to_string());
        }
        self.hud.update_view();
        self.area.queue_draw();
    }

    /// Restituisce il raggio corrente della gomma in pixel a schermo.
    pub fn eraser_radius(&self) -> f64 {
        self.state.borrow().eraser_radius
    }

    /// Imposta il raggio della gomma in pixel a schermo, con clamping rigido in [4.0, 64.0],
    /// e richiede il ridisegno del canvas per aggiornare immediatamente l'indicatore live.
    pub fn set_eraser_radius(&self, radius: f64) {
        let clamped = if radius.is_finite() {
            radius.clamp(4.0, 64.0)
        } else {
            16.0
        };
        self.state.borrow_mut().eraser_radius = clamped;
        self.area.queue_draw();
    }

    /// Restituisce la coordinata a schermo corrente del puntatore della gomma (se attiva).
    pub fn eraser_pointer(&self) -> Option<(f64, f64)> {
        self.state.borrow().eraser_pointer
    }

    pub fn selection_mode(&self) -> SelectionMode {
        self.state.borrow().selection.mode
    }

    pub fn set_selection_mode(&self, mode: SelectionMode) {
        let mut st = self.state.borrow_mut();
        st.selection.mode = mode;
        self.area.queue_draw();
    }

    pub fn clear_selection(&self) {
        let mut st = self.state.borrow_mut();
        st.selection.clear();
        drop(st);
        self.area.queue_draw();
    }

    pub fn delete_selected(&self) -> bool {
        let mut st = self.state.borrow_mut();
        let deleted = Self::delete_selected_items(&mut st);
        drop(st);
        if deleted {
            self.area.queue_draw();
        }
        deleted
    }

    /// Centralizza il riordino z-index degli elementi selezionati.
    /// Se `to_front` è true, sposta la selezione sopra tutti gli altri elementi ("Sposta sopra").
    /// Se `to_front` è false, sposta la selezione sotto tutti gli altri elementi ("Sposta sotto").
    pub fn reorder_selected_z_index(&self, to_front: bool) -> bool {
        let mut st_guard = self.state.borrow_mut();
        let st = &mut *st_guard;
        if !st.selection.has_selection() {
            return false;
        }
        let page_idx = match st.selection.page_index {
            Some(idx) => idx,
            None => return false,
        };

        let sel_set: std::collections::HashSet<ItemId> =
            st.selection.selected_ids.iter().copied().collect();

        let page = match st.document.pages.get_mut(page_idx) {
            Some(p) => p,
            None => return false,
        };

        let mut non_selected: Vec<&Item> = Vec::new();
        let mut selected: Vec<&Item> = Vec::new();
        for item in &page.items {
            if sel_set.contains(&item.id) {
                selected.push(item);
            } else {
                non_selected.push(item);
            }
        }

        if selected.is_empty() || non_selected.is_empty() {
            return false;
        }

        let (first_group, second_group): (&[&Item], &[&Item]) = if to_front {
            (&non_selected[..], &selected[..])
        } else {
            (&selected[..], &non_selected[..])
        };

        let mut changes: Vec<(ItemId, u64, u64)> = Vec::new();
        let mut next_z: u64 = 1;
        for group in [first_group, second_group] {
            for it in group {
                if it.z_index != next_z {
                    changes.push((it.id, it.z_index, next_z));
                }
                next_z += 1;
            }
        }

        if changes.is_empty() {
            return false;
        }

        let page_id = page.id;
        let cmd = DocCommand::ReorderItemsZIndex { page_id, changes };
        st.history.execute(cmd, &mut st.document);
        sort_document_page_items(&mut st.document);
        st.persist_changes();
        drop(st_guard);
        self.area.queue_draw();
        true
    }

    /// Sposta gli elementi selezionati in cima a tutti gli altri elementi della pagina ("Sposta sopra").
    pub fn bring_to_front_selected(&self) -> bool {
        self.reorder_selected_z_index(true)
    }

    /// Sposta gli elementi selezionati sotto a tutti gli altri elementi della pagina ("Sposta sotto").
    pub fn send_to_back_selected(&self) -> bool {
        self.reorder_selected_z_index(false)
    }

    /// Duplica gli elementi selezionati creandone una copia con offset e auto-selezionandoli ("Duplica").
    pub fn duplicate_selected(&self) -> bool {
        if !self.copy_selected() {
            return false;
        }
        self.paste_from_clipboard()
    }

    /// Mostra il menu contestuale della selezione alle coordinate specificate.
    pub fn show_selection_context_menu(&self, screen_x: f64, screen_y: f64) {
        {
            let st = self.state.borrow();
            if !st.selection.has_selection() {
                return;
            }
        }

        let popover = gtk4::Popover::builder()
            .autohide(true)
            .has_arrow(true)
            .position(gtk4::PositionType::Bottom)
            .css_classes(["dms-popover", "dms-context-popover"])
            .build();
        popover.set_parent(&self.area);
        popover.set_pointing_to(Some(&gdk::Rectangle::new(
            screen_x as i32,
            screen_y as i32,
            1,
            1,
        )));

        let menu_box = gtk4::Box::builder()
            .orientation(gtk4::Orientation::Vertical)
            .spacing(2)
            .margin_start(4)
            .margin_end(4)
            .margin_top(4)
            .margin_bottom(4)
            .build();

        // 1. Sposta sopra
        let item_up = Self::create_context_menu_button("Sposta sopra", IconKind::ChevronUp, false);
        let pop_up = popover.clone();
        let canvas_up = self.clone();
        item_up.connect_clicked(move |_| {
            pop_up.popdown();
            canvas_up.bring_to_front_selected();
        });
        menu_box.append(&item_up);

        // 2. Sposta sotto
        let item_down =
            Self::create_context_menu_button("Sposta sotto", IconKind::ChevronDown, false);
        let pop_down = popover.clone();
        let canvas_down = self.clone();
        item_down.connect_clicked(move |_| {
            pop_down.popdown();
            canvas_down.send_to_back_selected();
        });
        menu_box.append(&item_down);

        // Separatore
        let sep1 = gtk4::Separator::builder()
            .orientation(gtk4::Orientation::Horizontal)
            .css_classes(["dms-menu-separator"])
            .build();
        menu_box.append(&sep1);

        // 3. Copia
        let item_copy = Self::create_context_menu_button("Copia", IconKind::Copy, false);
        let pop_copy = popover.clone();
        let canvas_copy = self.clone();
        item_copy.connect_clicked(move |_| {
            pop_copy.popdown();
            canvas_copy.copy_selected();
        });
        menu_box.append(&item_copy);

        // 4. Duplica
        let item_dup = Self::create_context_menu_button("Duplica", IconKind::Copy, false);
        let pop_dup = popover.clone();
        let canvas_dup = self.clone();
        item_dup.connect_clicked(move |_| {
            pop_dup.popdown();
            canvas_dup.duplicate_selected();
        });
        menu_box.append(&item_dup);

        // Separatore
        let sep2 = gtk4::Separator::builder()
            .orientation(gtk4::Orientation::Horizontal)
            .css_classes(["dms-menu-separator"])
            .build();
        menu_box.append(&sep2);

        // 5. Elimina
        let item_del = Self::create_context_menu_button("Elimina", IconKind::Trash, true);
        let pop_del = popover.clone();
        let canvas_del = self.clone();
        item_del.connect_clicked(move |_| {
            pop_del.popdown();
            canvas_del.delete_selected();
        });
        menu_box.append(&item_del);

        popover.set_child(Some(&menu_box));

        let area_cleanup = self.area.clone();
        popover.connect_closed(move |p| {
            p.unparent();
            area_cleanup.queue_draw();
        });

        popover.popup();
    }

    fn create_context_menu_button(
        label_text: &str,
        icon: IconKind,
        is_destructive: bool,
    ) -> gtk4::Button {
        let hbox = gtk4::Box::builder()
            .orientation(gtk4::Orientation::Horizontal)
            .spacing(8)
            .build();
        hbox.append(&create_icon(icon, 16, None));
        let lbl = gtk4::Label::builder()
            .label(label_text)
            .xalign(0.0)
            .hexpand(true)
            .build();
        hbox.append(&lbl);

        let mut classes = vec!["dms-menu-item-btn"];
        if is_destructive {
            classes.push("destructive-action");
        }

        gtk4::Button::builder()
            .child(&hbox)
            .css_classes(classes)
            .halign(gtk4::Align::Fill)
            .build()
    }

    /// Copia gli elementi selezionati negli appunti (in-memory e GdkClipboard di sistema).
    pub fn copy_selected(&self) -> bool {
        let mut st = self.state.borrow_mut();
        if !st.selection.has_selection() {
            return false;
        }

        let page_idx = match st.selection.page_index {
            Some(idx) => idx,
            None => return false,
        };

        let bbox = match st.selection.bbox {
            Some(b) => b,
            None => return false,
        };

        let id_set: std::collections::HashSet<ItemId> =
            st.selection.selected_ids.iter().copied().collect();
        let doc_id = st.document.id;
        let doc_format = st.document.format;
        let vp_offset = (st.viewport.offset_x, st.viewport.offset_y);

        let page = match st.document.pages.get_mut(page_idx) {
            Some(p) => p,
            None => return false,
        };

        let page_size = (page.width, page.height);
        let mut copied_items: Vec<uninote_core::Item> = Vec::new();

        for item in &mut page.items {
            if id_set.contains(&item.id) {
                let mut it_clone = item.clone();
                if let ItemKind::Stroke(ref mut s) = it_clone.kind {
                    s.ensure_cache();
                }
                copied_items.push(it_clone);
            }
        }

        if copied_items.is_empty() {
            return false;
        }

        let center = (
            (bbox.min_x + bbox.max_x) / 2.0,
            (bbox.min_y + bbox.max_y) / 2.0,
        );

        let data = crate::clipboard::ClipboardData {
            source_format: doc_format,
            source_doc_id: Some(doc_id),
            source_page_index: Some(page_idx),
            source_page_size: Some(page_size),
            original_bbox: bbox,
            original_center: center,
            items: copied_items,
            paste_count: 0,
            source_viewport_offset: Some(vp_offset),
        };

        crate::clipboard::set_clipboard_data(data);
        true
    }

    /// Taglia gli elementi selezionati (copia negli appunti + cancellazione atomica via DocCommand::EraseItems).
    pub fn cut_selected(&self) -> bool {
        if !self.copy_selected() {
            return false;
        }
        let mut st = self.state.borrow_mut();
        let deleted = Self::delete_selected_items(&mut st);
        drop(st);
        if deleted {
            self.area.queue_draw();
        }
        deleted
    }

    /// Inserisce un'immagine da buffer di byte (PNG, JPEG, WebP) con calcolo SHA-256,
    /// posizionamento intelligente centrato nella viewport, salvataggio asset su SQLite e auto-selezione.
    pub fn insert_image_bytes(
        &self,
        bytes: &[u8],
        mime_type: Option<&str>,
    ) -> Result<ItemId, String> {
        if bytes.is_empty() {
            return Err("Cannot insert empty image bytes".to_string());
        }

        // 1. Riconoscimento del MIME type
        let detected_mime = if let Some(m) = mime_type {
            m.to_string()
        } else if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
            "image/png".to_string()
        } else if bytes.starts_with(b"\xff\xd8\xff") {
            "image/jpeg".to_string()
        } else if bytes.len() >= 12 && &bytes[0..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
            "image/webp".to_string()
        } else {
            "image/png".to_string()
        };

        // 2. Decodifica della texture / superficie per ricavare le dimensioni originali
        let (orig_w, orig_h, png_for_cache) = {
            let glib_bytes = glib::Bytes::from(bytes);
            if let Ok(texture) = gdk::Texture::from_bytes(&glib_bytes) {
                let w = texture.width() as u32;
                let h = texture.height() as u32;
                let png = if detected_mime == "image/png" {
                    None
                } else {
                    Some(texture.save_to_png_bytes().to_vec())
                };
                (w, h, png)
            } else {
                // Fallback deterministico headless tramite Cairo PNG decoder
                let mut cursor = std::io::Cursor::new(bytes);
                let surf = cairo::ImageSurface::create_from_png(&mut cursor)
                    .map_err(|e| format!("Failed to decode image texture: {e:?}"))?;
                let w = surf.width() as u32;
                let h = surf.height() as u32;
                (w, h, None)
            }
        };

        if orig_w == 0 || orig_h == 0 {
            return Err("Decoded image has zero dimensions".to_string());
        }

        // 3. Calcolo hash crittografico SHA-256 per persistenza e deduplicazione
        let hash = glib::compute_checksum_for_data(glib::ChecksumType::Sha256, bytes)
            .map(|s| s.to_string())
            .ok_or_else(|| "Failed to compute SHA-256 checksum for image data".to_string())?;

        // Pre-popolamento ImageCacheManager globale per rendering a 120 Hz immediato
        {
            let cache_rc = crate::image_cache::get_global_image_cache();
            let mut cache = cache_rc.borrow_mut();
            if let Some(ref png_bytes) = png_for_cache {
                let _ = cache.insert_from_png_bytes(&hash, png_bytes);
            } else {
                let _ = cache.insert_from_bytes(&hash, bytes);
            }
        }

        // 4. Risoluzione centro viewport e calcolo bounding box (Whiteboard vs Notebook)
        let st_ref = self.state.borrow();
        if st_ref.document.pages.is_empty() {
            return Err("Document contains no pages".to_string());
        }

        let area_w = (self.area.width() as f64).max(800.0);
        let area_h = (self.area.height() as f64).max(600.0);
        let screen_center = (area_w / 2.0, area_h / 2.0);
        let (vp_center_x, vp_center_y) = st_ref.viewport.screen_to_document(screen_center);

        if !vp_center_x.is_finite() || !vp_center_y.is_finite() {
            return Err("Viewport center coordinate is not finite".to_string());
        }

        let (target_page_idx, target_page_id, bbox) = match st_ref.document.format {
            DocumentFormat::Whiteboard => {
                let vis_w = area_w / st_ref.viewport.zoom;
                let vis_h = area_h / st_ref.viewport.zoom;
                let max_w = (vis_w * 0.6).max(100.0);
                let max_h = (vis_h * 0.6).max(100.0);
                let mut w = orig_w as f64;
                let mut h = orig_h as f64;
                if w > max_w || h > max_h {
                    let scale = (max_w / w).min(max_h / h);
                    w *= scale;
                    h *= scale;
                }
                let page_id = st_ref.document.pages[0].id;
                let b = Rect::new(
                    vp_center_x - w / 2.0,
                    vp_center_y - h / 2.0,
                    vp_center_x + w / 2.0,
                    vp_center_y + h / 2.0,
                );
                (0, page_id, b)
            }
            DocumentFormat::Notebook => {
                let page_idx = st_ref
                    .document
                    .find_page_index_at_y(vp_center_y)
                    .unwrap_or(0)
                    .min(st_ref.document.pages.len().saturating_sub(1));
                let page = &st_ref.document.pages[page_idx];
                let page_id = page.id;
                let page_rect = st_ref
                    .document
                    .page_rect(page_idx)
                    .unwrap_or_else(|| Viewport::page_rect(page_idx));

                let max_w = (page_rect.width - 20.0).max(100.0);
                let max_h = (page_rect.height - 20.0).max(100.0);
                let mut w = orig_w as f64;
                let mut h = orig_h as f64;
                if w > max_w || h > max_h {
                    let scale = (max_w / w).min(max_h / h);
                    w *= scale;
                    h *= scale;
                }

                // Centratura orizzontale intelligente con clamping entro i margini
                let min_cx = page_rect.x + w / 2.0 + 10.0;
                let max_cx = page_rect.x + page_rect.width - w / 2.0 - 10.0;
                let cx = if min_cx <= max_cx {
                    if vp_center_x >= page_rect.x && vp_center_x <= page_rect.x + page_rect.width {
                        vp_center_x.clamp(min_cx, max_cx)
                    } else {
                        page_rect.x + page_rect.width / 2.0
                    }
                } else {
                    page_rect.x + page_rect.width / 2.0
                };

                // Centratura verticale intelligente clampata nel foglio A4
                let min_cy = page_rect.y + h / 2.0 + 10.0;
                let max_cy = page_rect.y + page_rect.height - h / 2.0 - 10.0;
                let cy = if min_cy <= max_cy {
                    vp_center_y.clamp(min_cy, max_cy)
                } else {
                    page_rect.y + page_rect.height / 2.0
                };

                let b = Rect::new(cx - w / 2.0, cy - h / 2.0, cx + w / 2.0, cy + h / 2.0);
                (page_idx, page_id, b)
            }
        };
        drop(st_ref);

        // AC-07: passa dallo strumento Selezione tramite set_active_tool così editor inline,
        // gomma, laser e stato drag/selezione precedente vengono finalizzati/puliti.
        self.set_active_tool(ActiveTool::Select);

        // 5. Modifica atomica dello stato: allocazione nuovo ID, comando DocCommand::AddImage e salvataggio asset
        let mut st_guard = self.state.borrow_mut();
        let st = &mut *st_guard;

        let new_item_id = st.alloc_item_id();
        let target_page = match st.document.pages.get(target_page_idx) {
            Some(p) => p,
            None => return Err("Target page not found".to_string()),
        };
        let max_z = target_page
            .items
            .iter()
            .map(|it| it.z_index)
            .max()
            .unwrap_or(0);
        let new_z_index = max_z + 1;

        let image_item = uninote_core::ImageItem::with_id(
            uuid::Uuid::new_v4(),
            target_page_id,
            hash.clone(),
            bbox,
            new_z_index as i64,
            1.0,
            orig_w,
            orig_h,
        );

        let cmd = DocCommand::add_image(target_page_id, new_item_id, new_z_index, image_item);
        st.history.execute(cmd, &mut st.document);

        // Conserva sempre i byte/MIME in memoria finché il documento non viene salvato altrove.
        st.pending_assets
            .insert(hash.clone(), (detected_mime.clone(), bytes.to_vec()));

        // Persistenza dell'asset su SQLite (sincrona immediata se file_path disponibile e/o asincrona via worker)
        if let Some(ref path) = st.file_path {
            if let Ok(store) = DocumentStore::open_or_create(path) {
                if let Err(err) = store.save_asset(&hash, &detected_mime, bytes) {
                    eprintln!("[UniNote] Errore salvataggio asset immagine su SQLite: {err}");
                }
            }
        }
        if let Some(ref worker) = st.storage_worker {
            worker.save_asset(hash.clone(), detected_mime.clone(), bytes.to_vec(), None);
        }
        st.failed_image_assets.borrow_mut().remove(&hash);
        st.persist_changes();

        // 6. Auto-attivazione della selezione sul nuovo elemento immagine
        st.selection.clear();
        st.selection.page_index = Some(target_page_idx);
        st.selection.selected_ids = vec![new_item_id];
        st.selection.bbox = Some(bbox);
        st.selection.is_dragging = false;
        st.selection.drag_kind = SelectionDragKind::None;
        st.selection.drag_offset = (0.0, 0.0);
        st.active_tool = ActiveTool::Select;

        drop(st_guard);
        self.hud
            .update_metrics(|m| m.current_tool = "Selezione (Lazo / Rettangolo)".into());
        self.hud.update_view();
        self.area.queue_draw();

        Ok(new_item_id)
    }

    /// Interroga in modo asincrono la clipboard GDK di sistema per texture o immagini raster,
    /// serializza il payload in PNG ed esegue l'inserimento programmato.
    pub fn paste_image(&self) -> bool {
        let display = match gdk::Display::default() {
            Some(d) => d,
            None => return false,
        };
        let clipboard = display.clipboard();
        let formats = clipboard.formats();

        let has_image = formats.contains_type(gdk::Texture::static_type())
            || crate::clipboard::IMAGE_MIME_TYPES
                .iter()
                .any(|mime| formats.contain_mime_type(mime))
            || formats.mime_types().iter().any(|m| m.starts_with("image/"));

        if !has_image {
            return false;
        }

        let canvas_clone = self.clone();
        crate::clipboard::read_clipboard_image_async(move |payload_opt| {
            if let Some(payload) = payload_opt {
                if let Err(err) =
                    canvas_clone.insert_image_bytes(&payload.bytes, Some(&payload.mime_type))
                {
                    eprintln!("[UniNote NoteCanvas] Failed to insert pasted image: {err}");
                }
            }
        });

        true
    }

    /// Collega o aggiorna il worker di storage asincrono.
    pub fn set_storage_worker(&self, worker: StorageWorker) {
        let mut st = self.state.borrow_mut();
        st.storage_generation = st.storage_generation.wrapping_add(1);
        st.save_in_flight_revision = None;
        st.save_dirty = false;
        st.storage_worker = Some(worker);
    }

    /// Incolla gli elementi dagli appunti con posizionamento intelligente e auto-attivazione della selezione.
    pub fn paste_from_clipboard(&self) -> bool {
        // 1. Se la clipboard di sistema contiene un'immagine esterna o texture GDK, delega a paste_image
        if let Some(display) = gdk::Display::default() {
            let sys_cb = display.clipboard();
            let formats = sys_cb.formats();
            let has_uninote_strokes =
                formats.contain_mime_type(crate::clipboard::MIME_UNINOTE_SELECTION);
            let has_image = formats.contains_type(gdk::Texture::static_type())
                || crate::clipboard::IMAGE_MIME_TYPES
                    .iter()
                    .any(|mime| formats.contain_mime_type(mime))
                || formats.mime_types().iter().any(|m| m.starts_with("image/"));

            if has_image && !has_uninote_strokes {
                return self.paste_image();
            }
        }

        // 2. Recupero tratti/elementi UniNote dagli appunti interni
        let clipboard_opt = crate::clipboard::get_clipboard_data();
        let clipboard = match clipboard_opt {
            Some(cb) if !cb.items.is_empty() => cb,
            _ => return self.paste_image(),
        };

        let st = self.state.borrow();
        if st.document.pages.is_empty() {
            return false;
        }

        let area_w = (self.area.width() as f64).max(800.0);
        let area_h = (self.area.height() as f64).max(600.0);
        let screen_center = (area_w / 2.0, area_h / 2.0);
        let (vp_center_x, vp_center_y) = st.viewport.screen_to_document(screen_center);

        // NaN / Finite guard per prevenire corruzione dello stato o crash Cairo
        if !clipboard.original_center.0.is_finite()
            || !clipboard.original_center.1.is_finite()
            || !vp_center_x.is_finite()
            || !vp_center_y.is_finite()
        {
            return false;
        }

        let is_same_doc = clipboard.source_doc_id == Some(st.document.id);
        let pan_moved = if let Some(src_offset) = clipboard.source_viewport_offset {
            (st.viewport.offset_x - src_offset.0).abs() > 1.0
                || (st.viewport.offset_y - src_offset.1).abs() > 1.0
        } else {
            false
        };

        // 1. Risoluzione della pagina di destinazione
        let page_at_vp_center = st
            .document
            .find_page_index_at_y(vp_center_y)
            .unwrap_or(0)
            .min(st.document.pages.len().saturating_sub(1));

        let target_page_idx = if st.document.format == DocumentFormat::Whiteboard {
            0
        } else if is_same_doc && !pan_moved {
            if let Some(sel_idx) = st.selection.page_index {
                let sel_idx = sel_idx.min(st.document.pages.len().saturating_sub(1));
                let sel_rect = st
                    .document
                    .page_rect(sel_idx)
                    .unwrap_or_else(|| Viewport::page_rect(sel_idx));
                let vp_in_sel_page = vp_center_y >= sel_rect.y
                    && vp_center_y <= sel_rect.y + sel_rect.height + uninote_core::PAGE_GAP_PT;
                if vp_in_sel_page {
                    sel_idx
                } else {
                    page_at_vp_center
                }
            } else {
                page_at_vp_center
            }
        } else {
            page_at_vp_center
        };

        let target_page_id = match st.document.pages.get(target_page_idx) {
            Some(p) => p.id,
            None => return false,
        };

        // 2. Calcolo dello spostamento (Smart Positioning)
        let is_same_format = st.document.format == clipboard.source_format;
        let is_same_page = clipboard.source_page_index == Some(target_page_idx);

        let count = clipboard.paste_count;
        let (dx, dy) = if is_same_doc && is_same_format && is_same_page && !pan_moved {
            // Stessa vista/pagina/documento: offset a cascata (+25.0 pt, +50.0 pt, +75.0 pt)
            let offset = ((count + 1) as f64) * 25.0;
            (offset, offset)
        } else {
            // Spostamento di pan, cambio pagina o cambio documento: centra nella viewport visibile corrente
            let base_dx = vp_center_x - clipboard.original_center.0;
            let base_dy = vp_center_y - clipboard.original_center.1;
            let cascade = (count as f64) * 25.0;
            (base_dx + cascade, base_dy + cascade)
        };

        if !dx.is_finite() || !dy.is_finite() {
            return false;
        }

        // AC-07: finalizza editor/stato precedente e seleziona lo strumento Selezione
        // prima di inserire gli elementi incollati.
        drop(st);
        self.set_active_tool(ActiveTool::Select);
        // Aggiorna il contatore di incolla
        crate::clipboard::advance_paste_count();
        let mut st_guard = self.state.borrow_mut();
        let st = &mut *st_guard;

        // 3. Allocazione nuovi ItemId univoci, nuovo z_index e traslazione in-place
        let target_page = match st.document.pages.get(target_page_idx) {
            Some(p) => p,
            None => return false,
        };
        let max_z = target_page
            .items
            .iter()
            .map(|it| it.z_index)
            .max()
            .unwrap_or(0);

        let mut new_items: Vec<uninote_core::Item> = Vec::with_capacity(clipboard.items.len());
        let mut new_ids: Vec<ItemId> = Vec::with_capacity(clipboard.items.len());
        let mut union_bbox: Option<Rect> = None;

        for (idx, item) in clipboard.items.iter().enumerate() {
            let new_id = st.alloc_item_id();
            let mut item_clone = item.clone();
            item_clone.id = new_id;
            item_clone.z_index = max_z + (idx as u64) + 1;

            match &mut item_clone.kind {
                ItemKind::Stroke(ref mut stroke) => {
                    stroke.id = new_id;
                    stroke.translate(dx, dy);
                }
                ItemKind::Image(ref mut image) => {
                    image.page_id = target_page_id;
                    image.z_index = item_clone.z_index as i64;
                    image.translate(dx, dy);
                }
                ItemKind::Text(ref mut text) => {
                    text.page_id = target_page_id;
                    text.z_index = item_clone.z_index as i64;
                    text.translate(dx, dy);
                }
            }
            if let Some(b) = item_clone.bounding_box() {
                union_bbox = Some(match union_bbox {
                    Some(existing) => existing.union(&b),
                    None => b,
                });
            }

            new_ids.push(new_id);
            new_items.push(item_clone);
        }

        // 4. Esecuzione comando atomico DocCommand::PasteItems
        let cmd = DocCommand::PasteItems {
            page_id: target_page_id,
            items: new_items,
        };
        st.history.execute(cmd, &mut st.document);
        st.persist_changes();

        // 5. MANDATORY: Auto-attivazione della selezione sui tratti appena incollati!
        st.selection.clear();
        st.selection.page_index = Some(target_page_idx);
        st.selection.selected_ids = new_ids;
        st.selection.bbox = union_bbox;
        st.selection.is_dragging = false;
        st.selection.drag_kind = SelectionDragKind::None;
        st.selection.drag_offset = (0.0, 0.0);
        st.active_tool = ActiveTool::Select;

        drop(st_guard);
        self.hud
            .update_metrics(|m| m.current_tool = "Selezione (Lazo / Rettangolo)".into());
        self.hud.update_view();
        self.area.queue_draw();
        true
    }

    pub fn set_pen_color(&self, color: (f64, f64, f64, f64)) {
        let mut st = self.state.borrow_mut();
        st.current_style.color = color;
    }

    pub fn set_pen_width(&self, width: f64) {
        let mut st = self.state.borrow_mut();
        st.current_style.base_width = width;
    }

    pub fn undo(&self) -> bool {
        let mut st = self.state.borrow_mut();
        let res = st.undo();
        if res {
            drop(st);
            self.area.queue_draw();
        }
        res
    }

    pub fn redo(&self) -> bool {
        let mut st = self.state.borrow_mut();
        let res = st.redo();
        if res {
            drop(st);
            self.area.queue_draw();
        }
        res
    }

    /// Calcola il bounding box complessivo (AABB) di tutti i tratti del documento.
    pub fn compute_document_bounding_box(
        doc: &Document,
    ) -> Option<uninote_core::coordinates::Rect2D> {
        let mut min_x = f64::INFINITY;
        let mut min_y = f64::INFINITY;
        let mut max_x = f64::NEG_INFINITY;
        let mut max_y = f64::NEG_INFINITY;
        let mut has_strokes = false;

        for page in &doc.pages {
            for item in &page.items {
                if let Some(bbox) = item.bounding_box() {
                    min_x = min_x.min(bbox.min_x);
                    min_y = min_y.min(bbox.min_y);
                    max_x = max_x.max(bbox.max_x);
                    max_y = max_y.max(bbox.max_y);
                    has_strokes = true;
                }
            }
        }

        if has_strokes
            && min_x.is_finite()
            && min_y.is_finite()
            && max_x.is_finite()
            && max_y.is_finite()
        {
            Some(uninote_core::coordinates::Rect2D::new(
                min_x,
                min_y,
                max_x - min_x,
                max_y - min_y,
            ))
        } else {
            None
        }
    }

    /// Inquadra e centra tutti i contenuti disegnati nella lavagna o nel quaderno.
    /// Calcola l'AABB di tutti i tratti e adatta zoom e pan del viewport.
    pub fn center_content(&self) {
        let mut st = self.state.borrow_mut();
        let win_w = self.area.width() as f64;
        let win_h = self.area.height() as f64;

        let bbox = Self::compute_document_bounding_box(&st.document);
        if let Some(rect) = bbox {
            st.viewport.center_on_rect(rect, win_w, win_h);
        } else {
            // Se non ci sono tratti, reimposta la vista al centro (0, 0)
            if st.document.format == DocumentFormat::Whiteboard {
                st.viewport.center_on_rect(
                    uninote_core::coordinates::Rect2D::new(0.0, 0.0, 0.0, 0.0),
                    win_w,
                    win_h,
                );
            } else {
                st.viewport.reset_zoom_and_center(win_w);
            }
        }

        let pct = (st.viewport.zoom * 100.0).round() as usize;
        drop(st);
        self.hud.update_metrics(|m| m.zoom_pct = pct);
        self.hud.update_view();
        self.area.queue_draw();
    }

    pub fn add_page(&self, bg: PageBackground) {
        let mut st = self.state.borrow_mut();
        if st.document.format == DocumentFormat::Whiteboard {
            return;
        }
        let idx = st.document.pages.len();
        let new_page = uninote_core::Page::new_a4(idx, bg);
        st.add_page(new_page);
        let count = st.document.pages.len();
        let page_rect = st
            .document
            .page_rect(idx)
            .unwrap_or_else(|| Viewport::page_rect(idx));
        st.viewport.offset_y = -page_rect.y * st.viewport.zoom + 40.0;
        drop(st);
        self.hud.update_metrics(|m| m.page_count = count);
        self.hud.update_view();
        self.area.queue_draw();
    }

    pub fn zoom_in(&self) {
        let mut st = self.state.borrow_mut();
        let w = self.area.width() as f64;
        let h = self.area.height() as f64;
        st.viewport.zoom_at((w / 2.0, h / 2.0), 1.25);
        let zoom = st.viewport.zoom;
        let pct = (zoom * 100.0).round() as usize;
        drop(st);
        self.hud.update_metrics(|m| m.zoom_pct = pct);
        self.hud.update_view();
        self.notify_zoom_changed(zoom);
        self.area.queue_draw();
    }

    pub fn zoom_out(&self) {
        let mut st = self.state.borrow_mut();
        let w = self.area.width() as f64;
        let h = self.area.height() as f64;
        st.viewport.zoom_at((w / 2.0, h / 2.0), 0.8);
        let zoom = st.viewport.zoom;
        let pct = (zoom * 100.0).round() as usize;
        drop(st);
        self.hud.update_metrics(|m| m.zoom_pct = pct);
        self.hud.update_view();
        self.notify_zoom_changed(zoom);
        self.area.queue_draw();
    }

    pub fn reset_zoom(&self) {
        let mut st = self.state.borrow_mut();
        let w = self.area.width() as f64;
        let h = self.area.height() as f64;
        if st.document.format == DocumentFormat::Whiteboard {
            let bbox = Self::compute_document_bounding_box(&st.document);
            if let Some(rect) = bbox {
                st.viewport.center_on_rect(rect, w, h);
            } else {
                st.viewport.center_on_rect(
                    uninote_core::coordinates::Rect2D::new(0.0, 0.0, 0.0, 0.0),
                    w,
                    h,
                );
            }
        } else {
            st.viewport.reset_zoom_and_center(w);
        }
        let zoom = st.viewport.zoom;
        let pct = (zoom * 100.0).round() as usize;
        drop(st);
        self.hud.update_metrics(|m| m.zoom_pct = pct);
        self.hud.update_view();
        self.notify_zoom_changed(zoom);
        self.area.queue_draw();
    }

    pub fn total_pages(&self) -> usize {
        let st = self.state.borrow();
        if st.document.format == DocumentFormat::Whiteboard {
            return 1;
        }
        st.document.pages.len().max(1)
    }

    pub fn current_page_index(&self) -> usize {
        let st = self.state.borrow();
        if st.document.format == DocumentFormat::Whiteboard {
            return 0;
        }
        let center_screen_y = (self.area.height() as f64) / 2.0;
        let (_doc_x, doc_y) = st.viewport.screen_to_document((0.0, center_screen_y));
        for i in 0..st.document.pages.len() {
            if let Some(rect) = st.document.page_rect(i) {
                if doc_y >= rect.y && doc_y <= rect.y + rect.height {
                    return i;
                }
            }
        }
        0
    }

    pub fn scroll_to_page(&self, page_idx: usize) {
        let mut st = self.state.borrow_mut();
        if st.document.format == DocumentFormat::Whiteboard {
            return;
        }
        let count = st.document.pages.len();
        if page_idx < count {
            let page_rect = st
                .document
                .page_rect(page_idx)
                .unwrap_or_else(|| Viewport::page_rect(page_idx));
            st.viewport.offset_y = -page_rect.y * st.viewport.zoom + 40.0;
            drop(st);
            self.area.queue_draw();
        }
    }

    /// Centra orizzontalmente e posiziona la prima pagina (A4) del quaderno nel viewport.
    pub fn center_page_1(&self) {
        let mut st = self.state.borrow_mut();
        if st.document.format == DocumentFormat::Whiteboard {
            return;
        }
        let w = (self.area.width() as f64).max(800.0);
        st.viewport.reset_zoom_and_center(w);
        st.viewport.offset_y = 40.0;
        let zoom = st.viewport.zoom;
        let pct = (zoom * 100.0).round() as usize;
        drop(st);
        self.hud.update_metrics(|m| m.zoom_pct = pct);
        self.hud.update_view();
        self.notify_zoom_changed(zoom);
        self.area.queue_draw();
    }

    pub fn set_current_page_background(&self, bg: PageBackground) {
        self.commit_and_close_inline_editor();
        let st = self.state.borrow_mut();
        let cur_idx = if st.document.format == DocumentFormat::Whiteboard {
            0
        } else {
            let center_screen_y = (self.area.height() as f64) / 2.0;
            let (_doc_x, doc_y) = st.viewport.screen_to_document((0.0, center_screen_y));
            let mut found = 0;
            for i in 0..st.document.pages.len() {
                if let Some(rect) = st.document.page_rect(i) {
                    if doc_y >= rect.y && doc_y <= rect.y + rect.height {
                        found = i;
                        break;
                    }
                }
            }
            found
        };
        let Some(page) = st.document.pages.get(cur_idx) else {
            return;
        };
        let page_id = page.id;
        let old_bg = page.background.clone();
        drop(st);
        if old_bg == bg {
            self.area.queue_draw();
            return;
        }
        let mut st_guard = self.state.borrow_mut();
        let st = &mut *st_guard;
        // AC-10: mutazione reversibile in cronologia (Undo/Redo e revisione coerenti).
        let cmd = DocCommand::ChangeBackground {
            page_id,
            old_bg,
            new_bg: bg,
        };
        st.history.execute(cmd, &mut st.document);
        st.persist_changes();
        drop(st_guard);
        self.area.queue_draw();
    }

    pub fn document_format(&self) -> DocumentFormat {
        self.state.borrow().document.format
    }

    pub fn document_title(&self) -> String {
        self.state.borrow().document.title.clone()
    }

    pub fn file_path(&self) -> Option<PathBuf> {
        self.state.borrow().file_path.clone()
    }

    pub fn persist_changes(&self) {
        // Committa prima l'eventuale editor inline così la revisione include il testo digitato.
        let had_editor = self.state.borrow().editor.is_active();
        self.state.borrow_mut().persist_changes();
        if had_editor {
            self.area.queue_draw();
        }
    }

    /// Committa l'editor inline, persiste l'ultima revisione e attende lo svuotamento della
    /// coda FIFO del `StorageWorker`, eseguendo un salvataggio sincrono di sicurezza.
    ///
    /// Pensato per il percorso di chiusura della finestra: dopo questa chiamata nessun
    /// salvataggio asincrono resta pendente e le modifiche sono su disco.
    pub fn flush_finalize(&self) {
        let had_editor = self.state.borrow().editor.is_active();
        let (worker, file_path, document, pending_assets) = {
            let mut st = self.state.borrow_mut();
            // `persist_changes` committa l'eventuale editor inline e invia una sola revisione.
            st.persist_changes();
            let worker = st.detach_storage_worker();
            (
                worker,
                st.file_path.clone(),
                st.document.clone(),
                st.pending_assets.clone(),
            )
        };
        // Il Drop del worker invia Shutdown in coda e fa join: la coda FIFO viene svuotata.
        drop(worker);
        if had_editor {
            self.area.queue_draw();
        }
        if let Some(path) = file_path {
            let mut final_error: Option<String> = None;
            match DocumentStore::open_or_create(&path) {
                Ok(mut store) => {
                    let hashes = collect_image_asset_hashes(&document);
                    if let Err(err) = copy_referenced_assets(&store, &hashes, &pending_assets, None)
                    {
                        eprintln!("[UniNote] Errore copia asset in chiusura: {err}");
                        final_error = Some(err);
                    }
                    if let Err(err) = store.save_document(&document) {
                        eprintln!(
                            "[UniNote] Errore salvataggio sincrono in chiusura {}: {err}",
                            path.display()
                        );
                        final_error = Some(format!("Errore salvataggio in chiusura: {err}"));
                    }
                }
                Err(err) => {
                    eprintln!(
                        "[UniNote] Impossibile riaprire {} in chiusura: {err}",
                        path.display()
                    );
                    final_error = Some(format!("Impossibile riaprire il file in chiusura: {err}"));
                }
            }
            let mut st = self.state.borrow_mut();
            let rev = st.history.current_revision;
            st.save_status = match final_error {
                Some(err) => SaveStatus::Error(err),
                None => SaveStatus::Saved(rev),
            };
        }
    }

    /// Aggiorna la miniatura/copertina del documento su disco.
    pub fn update_thumbnail(&self) {
        self.commit_and_close_inline_editor();
        let st = self.state.borrow();
        if let Some(ref path) = st.file_path {
            let meta = recent_meta_for_document(
                path,
                &st.document.title,
                st.document.format,
                st.document.pages.len(),
            );
            let _ = crate::dashboard::update_document_thumbnail_now(&meta, &st.document, None);
        }
    }

    pub fn new_document(&self) {
        if let Err(err) = self.create_new_autosaved_document() {
            eprintln!("[UniNote] Impossibile creare il nuovo documento: {err}");
        }
    }

    fn create_new_autosaved_document(&self) -> Result<(), String> {
        // Chiude l'editor inline sul documento precedente prima di sostituirlo.
        self.commit_and_close_inline_editor();
        let recents = crate::preferences::DashboardRecentStore::load();
        recents
            .ensure_default_notes_dir()
            .map_err(|e| format!("Impossibile creare la cartella note: {e}"))?;
        let (title, path) = recents.next_available_note_path();
        let document = Document::new_notebook(&title);

        // Crea subito il file fisico univoco: in caso di errore lo stato precedente resta intatto.
        {
            let mut store = DocumentStore::open_or_create(&path)
                .map_err(|e| format!("Impossibile creare {}: {e}", path.display()))?;
            store
                .save_document(&document)
                .map_err(|e| format!("Impossibile salvare il nuovo documento: {e}"))?;
        }
        let worker = match spawn_storage_worker_for_state(path.clone(), &self.state) {
            Ok(worker) => worker,
            Err(err) => {
                let _ = std::fs::remove_file(&path);
                return Err(err);
            }
        };

        let mut st = self.state.borrow_mut();
        st.document = document;
        st.history = CommandHistory::default();
        st.storage_worker = Some(worker);
        st.file_path = Some(path);
        st.reset_session_interaction_state();
        st.next_stroke_id = 1;
        st.mark_saved();
        drop(st);

        self.hud.update_metrics(|m| {
            m.current_tool = "Penna".into();
            m.page_count = 1;
            m.zoom_pct = 100;
            m.touch_mode = TouchMode::GesturesOnly;
        });
        self.hud.update_view();
        self.notify_tool_changed(ActiveTool::Pen);
        self.notify_zoom_changed(1.0);
        self.area.queue_draw();
        Ok(())
    }

    /// Crea un nuovo documento con titolo, formato e sfondo specificati.
    pub fn create_document(&self, title: &str, format: DocumentFormat, bg: PageBackground) {
        self.commit_and_close_inline_editor();
        let old_worker = self.state.borrow_mut().detach_storage_worker();
        drop(old_worker);
        let mut st = self.state.borrow_mut();
        st.document = match format {
            DocumentFormat::Notebook => {
                let mut doc = Document::new_notebook(title);
                if let Some(first_page) = doc.pages.first_mut() {
                    first_page.background = bg;
                }
                doc
            }
            DocumentFormat::Whiteboard => Document::new_whiteboard_with_title(title, bg),
        };
        st.history = CommandHistory::default();
        st.file_path = None;
        st.reset_session_interaction_state();
        st.next_stroke_id = 1;
        drop(st);

        self.hud.update_metrics(|m| {
            m.current_tool = "Penna".into();
            m.page_count = 1;
            m.zoom_pct = 100;
            m.touch_mode = TouchMode::GesturesOnly;
        });
        self.hud.update_view();
        self.notify_tool_changed(ActiveTool::Pen);
        self.notify_zoom_changed(1.0);
        self.area.queue_draw();
    }

    pub fn open_file(&self, path: PathBuf) -> Result<(), String> {
        self.commit_and_close_inline_editor();
        let (old_path, old_worker) = {
            let mut st = self.state.borrow_mut();
            (st.file_path.clone(), st.detach_storage_worker())
        };
        drop(old_worker);
        let restore_old_worker = || {
            if let Some(old_path) = old_path.clone() {
                if let Ok(worker) = spawn_storage_worker_for_state(old_path, &self.state) {
                    self.state.borrow_mut().storage_worker = Some(worker);
                }
            }
        };

        let loaded = (|| -> Result<(Document, u64), String> {
            // Non creare né inizializzare file inesistenti/vuoti durante l'apertura.
            let metadata = std::fs::metadata(&path).map_err(|e| {
                format!(
                    "File documento non trovato o non accessibile {}: {e}",
                    path.display()
                )
            })?;
            if !metadata.is_file() {
                return Err(format!(
                    "Il percorso non è un file documento valido: {}",
                    path.display()
                ));
            }
            if metadata.len() == 0 {
                return Err(format!(
                    "Il file documento è vuoto o corrotto: {}",
                    path.display()
                ));
            }
            let store = DocumentStore::open_or_create(&path).map_err(|e| e.to_string())?;
            let mut doc = store.load_document().map_err(|e| e.to_string())?;
            ensure_document_stroke_caches(&mut doc);
            sort_document_page_items(&mut doc);
            doc.rebuild_spatial_indices();
            let max_id = doc.max_item_id();
            Ok((doc, max_id))
        })();
        let (doc, max_id) = match loaded {
            Ok(value) => value,
            Err(err) => {
                restore_old_worker();
                return Err(err);
            }
        };
        let new_worker = match spawn_storage_worker_for_state(path.clone(), &self.state) {
            Ok(worker) => worker,
            Err(err) => {
                restore_old_worker();
                return Err(err);
            }
        };
        let mut st = self.state.borrow_mut();
        st.document = doc;
        st.history = CommandHistory::with_next_id(100, max_id + 1);
        st.next_stroke_id = max_id + 1;
        st.reset_session_interaction_state();
        st.file_path = Some(path.clone());
        st.storage_worker = Some(new_worker);
        let page_count = st.document.pages.len();
        drop(st);
        self.hud.update_metrics(|m| {
            m.current_tool = "Penna".into();
            m.page_count = page_count;
            m.zoom_pct = 100;
            m.touch_mode = TouchMode::GesturesOnly;
        });
        self.hud.update_view();
        self.notify_tool_changed(ActiveTool::Pen);
        self.notify_zoom_changed(1.0);
        self.area.queue_draw();
        Ok(())
    }

    pub fn save_as(&self, path: PathBuf) -> Result<(), String> {
        // Il testo ancora nell'editor inline deve entrare nel documento prima del salvataggio.
        self.commit_and_close_inline_editor();
        let mut st = self.state.borrow_mut();
        let old_path = st.file_path.clone();
        // Ferma e attende il worker precedente prima di aprire/scrivere lo store: evita
        // contesa SQLite WAL tra vecchio worker e scrittura sincrona del nuovo file.
        let old_worker = st.detach_storage_worker();
        drop(old_worker);

        let result = (|| -> Result<(), String> {
            let mut store = DocumentStore::open_or_create(&path).map_err(|e| e.to_string())?;

            // Copia tutti gli asset immagine referenziati: prima i pending in memoria, poi il
            // vecchio store su disco. Un asset mancante è un errore: niente riferimenti orfani.
            let source_store = match &old_path {
                Some(old_path) if old_path != &path && old_path.exists() => {
                    Some(DocumentStore::open_or_create(old_path).map_err(|e| {
                        format!(
                            "Impossibile aprire lo store sorgente {}: {e}",
                            old_path.display()
                        )
                    })?)
                }
                _ => None,
            };
            let hashes = collect_image_asset_hashes(&st.document);
            let copied_pending =
                copy_referenced_assets(&store, &hashes, &st.pending_assets, source_store.as_ref())?;

            store
                .save_document(&st.document)
                .map_err(|e| e.to_string())?;
            drop(store);
            drop(source_store);

            // Avvia il nuovo worker solo dopo che lo store è stato scritto con successo.
            st.storage_generation = st.storage_generation.wrapping_add(1);
            let generation = st.storage_generation;
            let worker =
                spawn_storage_worker(path.clone(), Rc::downgrade(&self.state), generation)?;

            // Rigenera o aggiorna la miniatura copertina in cache
            let meta = recent_meta_for_document(
                &path,
                &st.document.title,
                st.document.format,
                st.document.pages.len(),
            );
            let thumb_path = crate::dashboard::get_or_create_thumbnail_path(&meta);
            let _ = crate::dashboard::render_document_thumbnail(&st.document, &thumb_path);

            st.file_path = Some(path.clone());
            for hash in copied_pending {
                st.pending_assets.remove(&hash);
            }
            st.storage_worker = Some(worker);
            st.failed_image_assets.borrow_mut().clear();
            st.mark_saved();
            Ok(())
        })();

        if result.is_err() {
            // Il documento precedente resta aperto: ripristina il suo worker di autosave.
            if let Some(op) = old_path {
                st.storage_generation = st.storage_generation.wrapping_add(1);
                let generation = st.storage_generation;
                if let Ok(worker) = spawn_storage_worker(op, Rc::downgrade(&self.state), generation)
                {
                    st.storage_worker = Some(worker);
                }
            }
        } else {
            drop(st);
            self.area.queue_draw();
        }
        result
    }

    pub fn export_portable_copy(&self, target_path: PathBuf) -> Result<(), String> {
        self.commit_and_close_inline_editor();
        // Ferma il worker per validare/copiare gli asset e salvare lo stato coerente nello store,
        // poi lo riavvia sul file corrente (anche in caso di errore).
        let previous_worker = self.state.borrow_mut().detach_storage_worker();
        drop(previous_worker);

        let result = (|| -> Result<(), String> {
            let st = self.state.borrow();
            if let Some(ref path) = st.file_path {
                let mut store = DocumentStore::open_or_create(path).map_err(|e| e.to_string())?;
                let hashes = collect_image_asset_hashes(&st.document);
                copy_referenced_assets(&store, &hashes, &st.pending_assets, None)?;
                store
                    .save_document(&st.document)
                    .map_err(|e| e.to_string())?;
                uninote_storage::export_portable_copy(store.connection(), &target_path)
                    .map_err(|e| e.to_string())
            } else {
                let mut store =
                    DocumentStore::open_or_create(&target_path).map_err(|e| e.to_string())?;
                let hashes = collect_image_asset_hashes(&st.document);
                copy_referenced_assets(&store, &hashes, &st.pending_assets, None)?;
                store
                    .save_document(&st.document)
                    .map_err(|e| e.to_string())?;
                Ok(())
            }
        })();

        let current_path = self.state.borrow().file_path.clone();
        if let Some(path) = current_path {
            match spawn_storage_worker_for_state(path, &self.state) {
                Ok(worker) => {
                    let mut st = self.state.borrow_mut();
                    st.storage_worker = Some(worker);
                    st.failed_image_assets.borrow_mut().clear();
                }
                Err(err) if result.is_ok() => {
                    return Err(format!(
                        "Copia portabile esportata ma autosave non riavviato: {err}"
                    ));
                }
                Err(_) => {}
            }
        }
        result
    }

    /// Esporta il documento corrente in un file PDF vettoriale ad alta definizione con opzioni tematiche.
    pub fn export_pdf_with_options(
        &self,
        target_path: &std::path::Path,
        options: &crate::pdf_export::PdfExportOptions,
    ) -> Result<(), Box<dyn std::error::Error>> {
        self.commit_and_close_inline_editor();
        let st = self.state.borrow();
        if st.file_path.is_some() || st.pending_assets.is_empty() {
            return crate::pdf_export::export_to_pdf_with_store(
                &st.document,
                target_path,
                options,
                st.file_path.as_deref(),
            );
        }

        // Documento non ancora salvato su disco: materializza gli asset immagine pending in
        // uno store SQLite temporaneo così l'export PDF può caricarli anche se la cache RAM
        // non li contiene più.
        let temp_path = std::env::temp_dir().join(format!(
            "uninote_pdf_assets_{}.uninote",
            uuid::Uuid::new_v4()
        ));
        let result = (|| -> Result<(), Box<dyn std::error::Error>> {
            let mut temp_store = DocumentStore::open_or_create(&temp_path)?;
            for (hash, (mime, bytes)) in &st.pending_assets {
                temp_store.save_asset(hash, mime, bytes)?;
            }
            temp_store.save_document(&st.document)?;
            drop(temp_store);
            crate::pdf_export::export_to_pdf_with_store(
                &st.document,
                target_path,
                options,
                Some(&temp_path),
            )
        })();
        cleanup_temp_store(&temp_path);
        result
    }

    /// Esporta il documento corrente in un file PDF vettoriale ad alta definizione.
    pub fn export_pdf(
        &self,
        target_path: &std::path::Path,
    ) -> Result<(), Box<dyn std::error::Error>> {
        self.export_pdf_with_options(target_path, &crate::pdf_export::PdfExportOptions::default())
    }

    /// Carica un nuovo documento sostituendo lo stato corrente e aggiornando l'HUD e la vista.
    pub fn load_document(&self, doc: uninote_core::Document) {
        self.commit_and_close_inline_editor();
        let old_worker = self.state.borrow_mut().detach_storage_worker();
        drop(old_worker);
        let mut doc = doc;
        ensure_document_stroke_caches(&mut doc);
        sort_document_page_items(&mut doc);
        doc.rebuild_spatial_indices();
        let max_id = doc.max_item_id();
        let mut st = self.state.borrow_mut();
        st.document = doc;
        st.history = CommandHistory::with_next_id(100, max_id + 1);
        st.next_stroke_id = max_id + 1;
        st.reset_session_interaction_state();
        st.file_path = None;
        drop(st);

        let count = self.total_pages();
        self.hud.update_metrics(|m| {
            m.current_tool = "Penna".into();
            m.page_count = count;
            m.zoom_pct = 100;
            m.touch_mode = TouchMode::GesturesOnly;
        });
        self.hud.update_view();
        self.notify_tool_changed(ActiveTool::Pen);
        self.notify_zoom_changed(1.0);
        self.area.queue_draw();
    }

    /// Crea un nuovo quaderno a partire da un file PDF esterno, con file `.uninote` di backing
    /// immediato nella cartella note predefinita per garantire autosave e persistenza.
    pub fn create_from_pdf(
        &self,
        pdf_path: &std::path::Path,
    ) -> Result<(), Box<dyn std::error::Error>> {
        let mut doc = crate::pdf_export::import_from_pdf(pdf_path)?;
        let recents = crate::preferences::DashboardRecentStore::load();
        recents
            .ensure_default_notes_dir()
            .map_err(|e| format!("Impossibile creare la cartella note: {e}"))?;
        let notes_dir = PathBuf::from(&recents.default_notes_dir);
        let raw_stem = pdf_path
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("Documento PDF");
        let safe_stem = sanitize_note_stem(raw_stem);
        doc.title = safe_stem.clone();
        let note_path = unique_note_path_in_dir(&notes_dir, &safe_stem);

        // Persistenza iniziale prima di sostituire il documento aperto: in caso di errore
        // nessun documento non persistito viene mostrato all'utente.
        {
            let mut store = DocumentStore::open_or_create(&note_path).map_err(|e| {
                format!(
                    "Impossibile creare il file di backing {}: {e}",
                    note_path.display()
                )
            })?;
            store.save_document(&doc).map_err(|e| {
                format!(
                    "Impossibile salvare il documento importato in {}: {e}",
                    note_path.display()
                )
            })?;
        }

        if let Err(err) = self.open_file(note_path.clone()) {
            cleanup_temp_store(&note_path);
            return Err(err.into());
        }

        let title = self.document_title();
        let format = self.document_format();
        let page_count = self.state.borrow().document.pages.len().max(1);
        let mut updated_recents = crate::preferences::DashboardRecentStore::load();
        updated_recents.add_recent(recent_meta_for_document(
            &note_path, &title, format, page_count,
        ));
        let _ = updated_recents.save();
        Ok(())
    }

    /// Accoda le pagine di un file PDF in fondo al documento corrente.
    pub fn append_pdf(
        &self,
        pdf_path: &std::path::Path,
    ) -> Result<usize, Box<dyn std::error::Error>> {
        self.commit_and_close_inline_editor();
        let mut st_guard = self.state.borrow_mut();
        let st = &mut *st_guard;
        // AC-11: la lavagna infinita ignora le pagine PDF; rifiuta esplicitamente.
        if st.document.format == DocumentFormat::Whiteboard {
            return Err("Impossibile accodare pagine PDF a una lavagna infinita".into());
        }
        let old_len = st.document.pages.len();
        let count = match crate::pdf_export::append_pdf_pages(&mut st.document, pdf_path) {
            Ok(count) => count,
            Err(err) => {
                // Rollback difensivo in caso di errore a metà import.
                st.document.pages.truncate(old_len);
                return Err(err);
            }
        };
        if count == 0 || st.document.pages.len() <= old_len {
            drop(st_guard);
            return Ok(0);
        }
        let new_pages: Vec<uninote_core::Page> = st.document.pages.drain(old_len..).collect();
        let commands: Vec<DocCommand> = new_pages
            .into_iter()
            .map(|page| DocCommand::AddPage { page })
            .collect();
        st.history
            .execute(DocCommand::Batch { commands }, &mut st.document);
        st.persist_changes();
        drop(st_guard);
        let total = self.total_pages();
        self.hud.update_metrics(|m| {
            m.page_count = total;
        });
        self.hud.update_view();
        self.area.queue_draw();
        Ok(count)
    }

    /// Renderizza la rasterizzazione di una pagina PDF (o un segnaposto se il file/backend
    /// non è disponibile), aggiornando la scala raster ad alto zoom (AC-28/PDF-02).
    #[allow(clippy::too_many_arguments)]
    fn draw_pdf_page_background(
        cr: &gtk4::cairo::Context,
        st: &CanvasState,
        sx: f64,
        sy: f64,
        sw: f64,
        sh: f64,
        source_path: &str,
        page_index: usize,
        original_width: f64,
        original_height: f64,
        zoom: f64,
    ) {
        let path = std::path::Path::new(source_path);
        let surface_result = {
            let mut pdf_cache = st.pdf_cache.borrow_mut();
            if zoom > 2.0 {
                // Sharpness at Rest: ad alto zoom rigenera il raster alla scala corrente
                // (clampata a 10x) e riusa la cache se già >=.
                pdf_cache.update_raster_scale(path, page_index, zoom.min(10.0))
            } else {
                pdf_cache.get_or_render_raster(path, page_index)
            }
        };
        let rendered = if let Ok(surface) = surface_result {
            let _ = cr.save();
            cr.translate(sx, sy);
            let surf_w = surface.width() as f64;
            let surf_h = surface.height() as f64;
            if surf_w > 0.0 && surf_h > 0.0 {
                cr.scale(sw / surf_w, sh / surf_h);
                let _ = cr.set_source_surface(&surface, 0.0, 0.0);
                let pattern = cr.source();
                pattern.set_filter(gtk4::cairo::Filter::Bilinear);
                let _ = cr.paint();
            }
            let _ = cr.restore();
            true
        } else {
            false
        };

        if !rendered {
            // Segnaposto elegante DMS per PDF non ancora caricato o file assente
            cr.set_source_rgba(0.50, 0.54, 0.62, 0.20);
            cr.set_line_width(1.0);
            cr.rectangle(sx + 12.0, sy + 12.0, sw - 24.0, sh - 24.0);
            let _ = cr.stroke();

            cr.set_source_rgba(0.50, 0.54, 0.62, 0.75);
            cr.set_font_size(12.0);
            let label = format!(
                "PDF Slide {} ({:.0} × {:.0} pt)",
                page_index + 1,
                original_width,
                original_height
            );
            cr.move_to(sx + 24.0, sy + 40.0);
            let _ = cr.show_text(&label);

            if !path.exists() {
                cr.set_source_rgba(0.95, 0.35, 0.35, 0.85);
                cr.set_font_size(11.0);
                cr.move_to(sx + 24.0, sy + 62.0);
                let warn = format!("File non trovato: {}", source_path);
                let _ = cr.show_text(&warn);
            }
        }
    }

    fn setup_drawing(&self) {
        let state_clone = self.state.clone();
        let hud_clone = self.hud.clone();
        let app_start = self.app_start;

        self.area.set_draw_func(move |_area, cr, width, height| {
            let start_render = Instant::now();
            let st = state_clone.borrow();
            let vp = st.viewport;
            let current_mode = st.pipeline_mode;
            let is_dark = libadwaita::StyleManager::default().is_dark();
            let mut visible_strokes = 0usize;

            match st.document.format {
                DocumentFormat::Notebook => {
                    // 1. Sfondo desktop canvas per quaderno A4
                    if is_dark {
                        cr.set_source_rgb(0.039, 0.082, 0.102); // #0A151A
                    } else {
                        cr.set_source_rgb(0.910, 0.925, 0.937); // #E8ECEF
                    }
                    let _ = cr.paint();

                    // 2. Rendering di ciascuna pagina (geometria reale, anche eterogenea)
                    for (page_pos, page) in st.document.pages.iter().enumerate() {
                        let Some(doc_rect) = st.document.page_rect(page_pos) else {
                            continue;
                        };
                        let (sx, sy) = vp.document_to_screen((doc_rect.x, doc_rect.y));
                        let sw = doc_rect.width * vp.zoom;
                        let sh = doc_rect.height * vp.zoom;

                        // Culling viewport: scarta pagine completamente fuori dallo schermo
                        if sx + sw < 0.0 || sx > width as f64 || sy + sh < 0.0 || sy > height as f64
                        {
                            continue;
                        }

                        // Ombra morbida ad elevazione naturale multi-pass per foglio A4
                        let shadow_base_alpha = if is_dark { 0.20 } else { 0.05 };
                        // Pass 1: ampia e diffusa
                        cr.set_source_rgba(0.0, 0.0, 0.0, shadow_base_alpha * 0.7);
                        cr.rectangle(sx - 6.0, sy + 4.0, sw + 12.0, sh + 14.0);
                        let _ = cr.fill();
                        // Pass 2: media
                        cr.set_source_rgba(0.0, 0.0, 0.0, shadow_base_alpha * 1.3);
                        cr.rectangle(sx - 3.0, sy + 3.0, sw + 6.0, sh + 8.0);
                        let _ = cr.fill();
                        // Pass 3: contatto
                        cr.set_source_rgba(0.0, 0.0, 0.0, shadow_base_alpha * 2.2);
                        cr.rectangle(sx - 1.0, sy + 2.0, sw + 2.0, sh + 3.0);
                        let _ = cr.fill();

                        // Corpo foglio A4
                        if is_dark {
                            cr.set_source_rgb(0.090, 0.129, 0.149); // #172126 Deep Slate
                        } else {
                            cr.set_source_rgb(0.985, 0.980, 0.965); // #FAF9F6 Natural White
                        }
                        cr.rectangle(sx, sy, sw, sh);
                        let _ = cr.fill();

                        // Bordo perimetrale
                        if is_dark {
                            cr.set_source_rgba(0.243, 0.282, 0.306, 0.80); // #3E484E
                        } else {
                            cr.set_source_rgba(0.0, 0.0, 0.0, 0.09);
                        }
                        cr.set_line_width(1.0);
                        cr.rectangle(sx, sy, sw, sh);
                        let _ = cr.stroke();

                        // Ritaglio (Clip) sul perimetro del foglio
                        let _ = cr.save();
                        cr.rectangle(sx, sy, sw, sh);
                        cr.clip();

                        // Disegno del pattern di sfondo della pagina
                        draw_notebook_background(
                            cr,
                            &page.background,
                            uninote_core::Rect2D::new(sx, sy, sw, sh),
                            vp.zoom,
                            is_dark,
                        );
                        match &page.background {
                            PageBackground::Blank
                            | PageBackground::Ruled { .. }
                            | PageBackground::Grid { .. } => {}
                            PageBackground::PdfPage {
                                source_path,
                                page_index,
                                original_width,
                                original_height,
                            } => {
                                Self::draw_pdf_page_background(
                                    cr,
                                    &st,
                                    sx,
                                    sy,
                                    sw,
                                    sh,
                                    source_path,
                                    *page_index,
                                    *original_width,
                                    *original_height,
                                    vp.zoom,
                                );
                            }
                        }

                        // Tratti della pagina con Culling Spaziale R-Tree
                        let _ = cr.save();
                        cr.translate(vp.offset_x, vp.offset_y);
                        cr.scale(vp.zoom, vp.zoom);

                        let doc_left = -vp.offset_x / vp.zoom;
                        let doc_top = -vp.offset_y / vp.zoom;
                        let doc_right = (width as f64 - vp.offset_x) / vp.zoom;
                        let doc_bottom = (height as f64 - vp.offset_y) / vp.zoom;

                        let vis_min_x = doc_left.max(doc_rect.x);
                        let vis_min_y = doc_top.max(doc_rect.y);
                        let vis_max_x = doc_right.min(doc_rect.x + doc_rect.width);
                        let vis_max_y = doc_bottom.min(doc_rect.y + doc_rect.height);

                        if !page.spatial_index.is_empty() {
                            if vis_min_x <= vis_max_x && vis_min_y <= vis_max_y {
                                let mut scratch = st.render_spatial_scratch.borrow_mut();
                                fill_visible_spatial(
                                    page,
                                    vis_min_x,
                                    vis_min_y,
                                    vis_max_x,
                                    vis_max_y,
                                    &mut scratch,
                                );
                                visible_strokes += scratch.len();
                                let mut fallback_map: Option<HashMap<ItemId, usize>> = None;
                                // Passata 1: Formule LaTeX di Fondo (sotto a tutto)
                                for spatial_item in scratch.iter() {
                                    if let Some(item) =
                                        resolve_spatial_item(page, spatial_item, &mut fallback_map)
                                    {
                                        if Self::item_is_underlay(item)
                                            && !Self::is_editor_target(&st, item)
                                        {
                                            Self::draw_item_with_selection(
                                                cr,
                                                item,
                                                &st.selection,
                                                &st,
                                                current_mode,
                                                is_dark,
                                            );
                                        }
                                    }
                                }

                                // Editor inline: l'underlay live è fuso col foglio e disegnato
                                // prima della passata dell'inchiostro.
                                Self::draw_inline_editor_item(
                                    cr,
                                    &st,
                                    page_pos,
                                    TextLayer::Underlay,
                                    is_dark,
                                );

                                // Passata 2: Tratti, immagini e caselle di testo al livello ordinario
                                for spatial_item in scratch.iter() {
                                    if let Some(item) =
                                        resolve_spatial_item(page, spatial_item, &mut fallback_map)
                                    {
                                        if !Self::item_is_underlay(item)
                                            && !Self::is_editor_target(&st, item)
                                        {
                                            Self::draw_item_with_selection(
                                                cr,
                                                item,
                                                &st.selection,
                                                &st,
                                                current_mode,
                                                is_dark,
                                            );
                                        }
                                    }
                                }

                                // Editor inline: casella di testo live sopra all'inchiostro.
                                Self::draw_inline_editor_item(
                                    cr,
                                    &st,
                                    page_pos,
                                    TextLayer::Normal,
                                    is_dark,
                                );

                                if st.selection.is_dragging
                                    && st.selection.page_index == Some(page_pos)
                                {
                                    for &sel_id in &st.selection.selected_ids {
                                        if !scratch.iter().any(|si| si.item_id == sel_id) {
                                            if let Some(item) =
                                                page.items.iter().find(|it| it.id == sel_id)
                                            {
                                                visible_strokes += 1;
                                                Self::draw_item_with_selection(
                                                    cr,
                                                    item,
                                                    &st.selection,
                                                    &st,
                                                    current_mode,
                                                    is_dark,
                                                );
                                            }
                                        }
                                    }
                                }
                            }
                        } else {
                            // Fallback sicuro su scansione lineare se l'indice non è ancora popolato
                            visible_strokes += page.items.len();
                            for item in &page.items {
                                if Self::item_is_underlay(item)
                                    && !Self::is_editor_target(&st, item)
                                {
                                    Self::draw_item_with_selection(
                                        cr,
                                        item,
                                        &st.selection,
                                        &st,
                                        current_mode,
                                        is_dark,
                                    );
                                }
                            }
                            Self::draw_inline_editor_item(
                                cr,
                                &st,
                                page_pos,
                                TextLayer::Underlay,
                                is_dark,
                            );
                            for item in &page.items {
                                if !Self::item_is_underlay(item)
                                    && !Self::is_editor_target(&st, item)
                                {
                                    Self::draw_item_with_selection(
                                        cr,
                                        item,
                                        &st.selection,
                                        &st,
                                        current_mode,
                                        is_dark,
                                    );
                                }
                            }
                            Self::draw_inline_editor_item(
                                cr,
                                &st,
                                page_pos,
                                TextLayer::Normal,
                                is_dark,
                            );
                        }
                        let _ = cr.restore();

                        let _ = cr.restore(); // Fine clip pagina

                        if page_pos + 1 < st.document.pages.len() {
                            cr.set_source_rgba(0.50, 0.54, 0.62, 0.70);
                            cr.set_font_size(11.0);
                            let label = format!("— Inizio Pagina {} —", page_pos + 2);
                            let text_w = cr.text_extents(&label).map(|e| e.width()).unwrap_or(90.0);
                            cr.move_to(sx + (sw - text_w) / 2.0, sy + sh + 24.0);
                            let _ = cr.show_text(&label);
                        }
                    }
                }
                DocumentFormat::Whiteboard => {
                    // Rendering procedurale della Lavagna Infinita
                    let spec = dynamic_grid_spec(vp.zoom);
                    let bg = st
                        .document
                        .pages
                        .first()
                        .map(|p| &p.background)
                        .unwrap_or(&PageBackground::Grid { grid_size: 14.17 });

                    Self::draw_whiteboard_background(
                        cr,
                        width as f64,
                        height as f64,
                        &vp,
                        spec,
                        bg,
                        is_dark,
                    );

                    // AC-28: anche la lavagna deve mostrare lo sfondo PdfPage se presente.
                    if let PageBackground::PdfPage {
                        source_path,
                        page_index,
                        original_width,
                        original_height,
                    } = bg
                    {
                        let page_w = if original_width.is_finite() && *original_width > 0.0 {
                            *original_width
                        } else {
                            595.28
                        };
                        let page_h = if original_height.is_finite() && *original_height > 0.0 {
                            *original_height
                        } else {
                            841.89
                        };
                        let (pdf_sx, pdf_sy) = vp.document_to_screen((0.0, 0.0));
                        Self::draw_pdf_page_background(
                            cr,
                            &st,
                            pdf_sx,
                            pdf_sy,
                            page_w * vp.zoom,
                            page_h * vp.zoom,
                            source_path,
                            *page_index,
                            *original_width,
                            *original_height,
                            vp.zoom,
                        );
                    }

                    // Rendering vettoriale dei tratti con Culling Spaziale R-Tree
                    let _ = cr.save();
                    cr.translate(vp.offset_x, vp.offset_y);
                    cr.scale(vp.zoom, vp.zoom);

                    let doc_left = -vp.offset_x / vp.zoom;
                    let doc_top = -vp.offset_y / vp.zoom;
                    let doc_right = (width as f64 - vp.offset_x) / vp.zoom;
                    let doc_bottom = (height as f64 - vp.offset_y) / vp.zoom;

                    for page in &st.document.pages {
                        if !page.spatial_index.is_empty() {
                            let mut scratch = st.render_spatial_scratch.borrow_mut();
                            fill_visible_spatial(
                                page,
                                doc_left,
                                doc_top,
                                doc_right,
                                doc_bottom,
                                &mut scratch,
                            );
                            visible_strokes += scratch.len();
                            let mut fallback_map: Option<HashMap<ItemId, usize>> = None;
                            // Passata 1: Formule LaTeX di Fondo (sotto a tutto)
                            for spatial_item in scratch.iter() {
                                if let Some(item) =
                                    resolve_spatial_item(page, spatial_item, &mut fallback_map)
                                {
                                    if Self::item_is_underlay(item)
                                        && !Self::is_editor_target(&st, item)
                                    {
                                        Self::draw_item_with_selection(
                                            cr,
                                            item,
                                            &st.selection,
                                            &st,
                                            current_mode,
                                            is_dark,
                                        );
                                    }
                                }
                            }

                            // Editor inline: underlay live prima della passata dell'inchiostro.
                            Self::draw_inline_editor_item(
                                cr,
                                &st,
                                page.index,
                                TextLayer::Underlay,
                                is_dark,
                            );

                            // Passata 2: Tratti, immagini e caselle di testo al livello ordinario
                            for spatial_item in scratch.iter() {
                                if let Some(item) =
                                    resolve_spatial_item(page, spatial_item, &mut fallback_map)
                                {
                                    if !Self::item_is_underlay(item)
                                        && !Self::is_editor_target(&st, item)
                                    {
                                        Self::draw_item_with_selection(
                                            cr,
                                            item,
                                            &st.selection,
                                            &st,
                                            current_mode,
                                            is_dark,
                                        );
                                    }
                                }
                            }

                            // Editor inline: casella di testo live sopra all'inchiostro.
                            Self::draw_inline_editor_item(
                                cr,
                                &st,
                                page.index,
                                TextLayer::Normal,
                                is_dark,
                            );

                            if st.selection.is_dragging {
                                for &sel_id in &st.selection.selected_ids {
                                    if !scratch.iter().any(|si| si.item_id == sel_id) {
                                        if let Some(item) =
                                            page.items.iter().find(|it| it.id == sel_id)
                                        {
                                            visible_strokes += 1;
                                            Self::draw_item_with_selection(
                                                cr,
                                                item,
                                                &st.selection,
                                                &st,
                                                current_mode,
                                                is_dark,
                                            );
                                        }
                                    }
                                }
                            }
                        } else {
                            // Fallback sicuro su scansione lineare se l'indice è vuoto
                            for item in &page.items {
                                if let Some(bbox) = item.bounding_box() {
                                    let item_rect = uninote_core::coordinates::Rect2D::new(
                                        bbox.min_x,
                                        bbox.min_y,
                                        bbox.max_x - bbox.min_x,
                                        bbox.max_y - bbox.min_y,
                                    );
                                    let vis_rect = uninote_core::coordinates::Rect2D::new(
                                        doc_left,
                                        doc_top,
                                        doc_right - doc_left,
                                        doc_bottom - doc_top,
                                    );
                                    if !vis_rect.intersects(&item_rect) {
                                        continue;
                                    }
                                }
                                if Self::is_editor_target(&st, item) {
                                    continue;
                                }
                                visible_strokes += 1;
                                Self::draw_item_with_selection(
                                    cr,
                                    item,
                                    &st.selection,
                                    &st,
                                    current_mode,
                                    is_dark,
                                );
                            }
                            // Editor inline (fallback a scansione lineare): item live sopra a tutto.
                            Self::draw_inline_editor_item(
                                cr,
                                &st,
                                page.index,
                                st.editor.layer,
                                is_dark,
                            );
                        }
                    }
                    let _ = cr.restore();
                }
            }

            // 3. Disegno del tratto live attivo in corso di scrittura (se presente)
            if let Some(ref builder) = st.active_builder {
                let _ = cr.save();
                cr.translate(vp.offset_x, vp.offset_y);
                cr.scale(vp.zoom, vp.zoom);
                Self::draw_stroke(cr, &builder.stroke, current_mode, is_dark);
                let _ = cr.restore();
            }

            // 4. Disegno overlay di selezione (Lasso trail, rubber band, bbox tratteggiato #6DD2FF con maniglia)
            Self::draw_selection_overlay(cr, &st.selection, &vp, is_dark);

            // 4b. Caret lampeggiante dell'editor inline (overlay in coordinate documento,
            //     nessuna allocazione heap per frame: solo stack e `Rect`).
            Self::draw_inline_caret(cr, &st, &vp, is_dark);

            // 5. Disegno indicatore visivo live del raggio della gomma (overlay a schermo)
            if st.active_tool == ActiveTool::Eraser || st.eraser_pointer.is_some() {
                if let Some((px, py)) = st.eraser_pointer {
                    Self::draw_eraser_indicator(cr, px, py, st.eraser_radius, is_dark);
                }
            }

            // 6. Disegno scia effimera del puntatore laser (overlay con coordinate in spazio documento)
            if !st.laser_trail.points.is_empty() {
                let now_ns = app_start.elapsed().as_nanos() as u64;
                let _ = cr.save();
                cr.translate(vp.offset_x, vp.offset_y);
                cr.scale(vp.zoom, vp.zoom);
                let mut laser_scratch = st.laser_scratch.borrow_mut();
                Self::draw_laser_trail_with_scratch(
                    cr,
                    &st.laser_trail,
                    now_ns,
                    vp.zoom,
                    st.laser_width,
                    &mut laser_scratch,
                );
                let _ = cr.restore();
            }

            // 4. Aggiornamento metriche di rendering HUD (zero-overhead quando nascosto)
            if hud_clone.is_visible() {
                let render_duration = start_render.elapsed().as_micros() as u64;
                let total_strokes: usize = st.document.pages.iter().map(|p| p.items.len()).sum();
                let culled_pct = if total_strokes > 0 {
                    let culled_count = total_strokes.saturating_sub(visible_strokes);
                    (culled_count as f64 / total_strokes as f64) * 100.0
                } else {
                    0.0
                };

                hud_clone.record_frame_tick();
                hud_clone.update_metrics(|m| {
                    m.visible_strokes = visible_strokes;
                    m.total_strokes = total_strokes;
                    m.culled_pct = culled_pct;
                    m.render_time_us = render_duration;
                });
                hud_clone.update_view();
            }
        });
    }

    #[inline]
    fn item_is_underlay(item: &uninote_core::Item) -> bool {
        match &item.kind {
            ItemKind::Text(t) => t.is_underlay(),
            _ => false,
        }
    }

    /// `true` se l'item è il target dell'editor inline attivo (va saltato nel documento).
    #[inline]
    fn is_editor_target(st: &CanvasState, item: &uninote_core::Item) -> bool {
        st.editor.is_active() && st.editor.target_item_id == Some(item.id)
    }

    /// Disegna l'item temporaneo dell'editor inline se pagina e layer coincidono con la passata.
    #[inline]
    fn draw_inline_editor_item(
        cr: &gtk4::cairo::Context,
        st: &CanvasState,
        page_index: usize,
        layer: TextLayer,
        is_dark: bool,
    ) {
        if !st.editor.is_active() || st.editor.page_index != page_index || st.editor.layer != layer
        {
            return;
        }
        // AC-26: riusa l'item live finché i campi dell'editor non cambiano, evitando
        // Uuid/Pango/reflow a ogni frame durante blink e pan/zoom.
        {
            let cache = st.inline_display_cache.borrow();
            if let Some(entry) = cache.as_ref() {
                if entry.matches(&st.editor) {
                    crate::markdown_renderer::draw_text_item(cr, &entry.item, is_dark);
                    return;
                }
            }
        }
        let display_item = st.editor.build_display_item();
        {
            let mut cache = st.inline_display_cache.borrow_mut();
            *cache = Some(InlineDisplayCacheEntry {
                page_id: st.editor.page_id,
                target_item_id: st.editor.target_item_id,
                buffer: st.editor.buffer.clone(),
                anchor_x: st.editor.anchor_doc_x,
                anchor_y: st.editor.anchor_doc_y,
                width: st.editor.width,
                font_size: st.editor.font_size,
                color: st.editor.text_color,
                layer: st.editor.layer,
                original_z_index: st.editor.original_z_index,
                item: display_item.clone(),
            });
        }
        crate::markdown_renderer::draw_text_item(cr, &display_item, is_dark);
    }

    /// Disegna il caret dell'editor inline in overlay con transform viewport.
    ///
    /// Colore contrastante rispetto al tema (`#ECEFF4` su scuro, `#172126` su chiaro),
    /// spessore `CARET_THICKNESS_PT`; nessuna allocazione heap nel percorso per frame.
    fn draw_inline_caret(
        cr: &gtk4::cairo::Context,
        st: &CanvasState,
        vp: &Viewport,
        is_dark: bool,
    ) {
        if !st.editor.is_active() || !st.editor.caret_visible {
            return;
        }

        // AC-26: cache del rettangolo caret per evitare un layout Pango a ogni frame.
        let cached_caret = {
            let cache = st.inline_caret_cache.borrow();
            cache
                .as_ref()
                .filter(|entry| entry.matches(&st.editor))
                .map(|entry| entry.caret)
        };
        let caret = match cached_caret {
            Some(caret) => caret,
            None => {
                let caret = st.editor.caret_rect();
                *st.inline_caret_cache.borrow_mut() = Some(InlineCaretCacheEntry {
                    buffer: st.editor.buffer.clone(),
                    cursor_byte_idx: st.editor.cursor_byte_idx,
                    anchor_x: st.editor.anchor_doc_x,
                    anchor_y: st.editor.anchor_doc_y,
                    width: st.editor.width,
                    font_size: st.editor.font_size,
                    caret,
                });
                caret
            }
        };
        if !caret.min_x.is_finite()
            || !caret.min_y.is_finite()
            || !caret.max_y.is_finite()
            || !vp.zoom.is_finite()
        {
            return;
        }

        let (screen_x, screen_y) = vp.document_to_screen((caret.min_x, caret.min_y));
        let height = (caret.max_y - caret.min_y) * vp.zoom;
        let width = (CARET_THICKNESS_PT * vp.zoom).max(1.0);
        if !screen_x.is_finite()
            || !screen_y.is_finite()
            || !height.is_finite()
            || height <= 0.0
            || width <= 0.0
        {
            return;
        }

        let _ = cr.save();
        cr.set_dash(&[], 0.0);
        if is_dark {
            // #ECEFF4 ghiaccio su foglio scuro
            cr.set_source_rgb(0.925, 0.937, 0.957);
        } else {
            // #172126 grafite profondo su foglio chiaro
            cr.set_source_rgb(0.090, 0.129, 0.149);
        }
        cr.rectangle(screen_x, screen_y, width, height);
        let _ = cr.fill();
        let _ = cr.restore();
    }

    #[inline]
    pub fn draw_item_with_selection(
        cr: &gtk4::cairo::Context,
        item: &uninote_core::Item,
        selection: &SelectionState,
        st: &CanvasState,
        mode: PipelineMode,
        is_dark: bool,
    ) {
        match &item.kind {
            ItemKind::Stroke(stroke) => {
                Self::draw_stroke_with_selection(cr, stroke, item.id, selection, mode, is_dark);
            }
            ItemKind::Image(image) => {
                Self::draw_image_with_selection(cr, image, item.id, selection, st);
            }
            ItemKind::Text(text) => {
                Self::draw_text_with_selection(cr, text, item.id, selection, is_dark);
            }
        }
    }

    #[inline]
    pub fn draw_text_with_selection(
        cr: &gtk4::cairo::Context,
        text: &uninote_core::model::TextItem,
        item_id: u64,
        selection: &SelectionState,
        is_dark: bool,
    ) {
        // Anteprima live del reflow con le maniglie: copia dell'item con il nuovo bbox,
        // nessuna deformazione di matrice del font (il testo viene reimpaginato da Pango).
        if let Some(preview) = selection.text_resize {
            if preview.item_id == item_id {
                let mut resized = text.clone();
                resized.bbox = preview.new_bbox;
                crate::markdown_renderer::draw_text_item(cr, &resized, is_dark);
                return;
            }
        }

        let is_selected_drag = selection.is_dragging && selection.selected_ids.contains(&item_id);
        if is_selected_drag {
            let _ = cr.save();
            match selection.drag_kind {
                SelectionDragKind::Translate => {
                    cr.translate(selection.drag_offset.0, selection.drag_offset.1);
                }
                SelectionDragKind::ScaleHandle(_) => {
                    let (ox, oy) = selection.scale_anchor;
                    let (sx, sy) = selection.scale_factors;
                    cr.translate(ox, oy);
                    cr.scale(sx, sy);
                    cr.translate(-ox, -oy);
                }
                SelectionDragKind::None => {}
            }
            crate::markdown_renderer::draw_text_item(cr, text, is_dark);
            let _ = cr.restore();
        } else {
            crate::markdown_renderer::draw_text_item(cr, text, is_dark);
        }
    }

    #[inline]
    pub fn draw_image_with_selection(
        cr: &gtk4::cairo::Context,
        image: &uninote_core::ImageItem,
        item_id: u64,
        selection: &SelectionState,
        st: &CanvasState,
    ) {
        let is_selected_drag = selection.is_dragging && selection.selected_ids.contains(&item_id);
        if is_selected_drag {
            let _ = cr.save();
            match selection.drag_kind {
                SelectionDragKind::Translate => {
                    cr.translate(selection.drag_offset.0, selection.drag_offset.1);
                }
                SelectionDragKind::ScaleHandle(_) => {
                    let (ox, oy) = selection.scale_anchor;
                    let (sx, sy) = selection.scale_factors;
                    cr.translate(ox, oy);
                    cr.scale(sx, sy);
                    cr.translate(-ox, -oy);
                }
                SelectionDragKind::None => {}
            }
            Self::draw_image(cr, image, st);
            let _ = cr.restore();
        } else {
            Self::draw_image(cr, image, st);
        }
    }

    pub fn draw_image(
        cr: &gtk4::cairo::Context,
        image: &uninote_core::ImageItem,
        st: &CanvasState,
    ) {
        let cache_rc = crate::image_cache::get_global_image_cache();
        let mut cache = cache_rc.borrow_mut();
        let surface_opt = if let Some(surf) = cache.get(&image.asset_hash) {
            Some(surf)
        } else {
            // AC-25: cache negativa per hash: un asset mancante non deve riaprire
            // SQLite/ricaricare a ogni frame; viene ritentato solo dopo un nuovo
            // inserimento/riapertura documento o pulizia della cache negativa.
            if st.failed_image_assets.borrow().contains(&image.asset_hash) {
                return;
            }
            if cache.is_negative_cached(&image.asset_hash) {
                st.failed_image_assets
                    .borrow_mut()
                    .insert(image.asset_hash.clone());
                return;
            }
            let loaded = if let Some(ref path) = st.file_path {
                if let Ok(store) = uninote_storage::DocumentStore::open_or_create(path) {
                    cache.get_or_load_from_store(&image.asset_hash, &store)
                } else {
                    None
                }
            } else {
                None
            };
            if loaded.is_none() {
                st.failed_image_assets
                    .borrow_mut()
                    .insert(image.asset_hash.clone());
            }
            loaded
        };

        let Some(surface) = surface_opt else {
            return;
        };

        let surf_w = surface.width() as f64;
        let surf_h = surface.height() as f64;
        if surf_w <= 0.0 || surf_h <= 0.0 {
            return;
        }

        let dest_x = image.bbox.min_x;
        let dest_y = image.bbox.min_y;
        let dest_w = image.bbox.max_x - image.bbox.min_x;
        let dest_h = image.bbox.max_y - image.bbox.min_y;

        if dest_w <= 0.0 || dest_h <= 0.0 {
            return;
        }

        let _ = cr.save();
        cr.translate(dest_x, dest_y);
        cr.scale(dest_w / surf_w, dest_h / surf_h);

        let _ = cr.set_source_surface(&surface, 0.0, 0.0);
        let pattern = cr.source();
        pattern.set_filter(gtk4::cairo::Filter::Bilinear);

        let opacity = image.opacity.clamp(0.0, 1.0);
        if opacity < 0.999 {
            let _ = cr.paint_with_alpha(opacity);
        } else {
            let _ = cr.paint();
        }

        let _ = cr.restore();
    }

    #[inline]
    pub fn draw_stroke_with_selection(
        cr: &gtk4::cairo::Context,
        stroke: &Stroke,
        item_id: u64,
        selection: &SelectionState,
        mode: PipelineMode,
        is_dark: bool,
    ) {
        let is_selected_drag = selection.is_dragging && selection.selected_ids.contains(&item_id);
        if is_selected_drag {
            let _ = cr.save();
            match selection.drag_kind {
                SelectionDragKind::Translate => {
                    cr.translate(selection.drag_offset.0, selection.drag_offset.1);
                }
                SelectionDragKind::ScaleHandle(_) => {
                    let (ox, oy) = selection.scale_anchor;
                    let (sx, sy) = selection.scale_factors;
                    cr.translate(ox, oy);
                    cr.scale(sx, sy);
                    cr.translate(-ox, -oy);
                }
                SelectionDragKind::None => {}
            }
            Self::draw_stroke(cr, stroke, mode, is_dark);
            let _ = cr.restore();
        } else {
            Self::draw_stroke(cr, stroke, mode, is_dark);
        }
    }

    /// Disegna un tratto vettoriale usando sempre la modalità salvata in `stroke.mode`.
    ///
    /// Il parametro `_mode` è mantenuto solo per compatibilità dell'API pubblica
    /// (test e benchmark esistenti): la modalità globale corrente non deve deformare
    /// i tratti esistenti o le forme riconosciute (AC-05).
    pub fn draw_stroke(
        cr: &gtk4::cairo::Context,
        stroke: &Stroke,
        _mode: PipelineMode,
        is_dark: bool,
    ) {
        if stroke.points.is_empty() {
            return;
        }

        let adapted = adapt_ink_color(stroke.style.color, is_dark);
        let is_semi_transparent = adapted.3 < 0.999;
        if is_semi_transparent {
            cr.push_group_with_content(gtk4::cairo::Content::ColorAlpha);
            cr.set_source_rgb(adapted.0, adapted.1, adapted.2);
        } else {
            cr.set_source_rgba(adapted.0, adapted.1, adapted.2, adapted.3);
        }
        cr.set_line_cap(gtk4::cairo::LineCap::Round);
        cr.set_line_join(gtk4::cairo::LineJoin::Round);

        if stroke.is_dot || stroke.points.len() == 1 {
            let p = &stroke.points[0];
            let radius = (p.width / 2.0).max(0.05);
            cr.arc(p.x, p.y, radius, 0.0, 2.0 * std::f64::consts::PI);
            let _ = cr.fill();
            if is_semi_transparent {
                let _ = cr.pop_group_to_source();
                let _ = cr.paint_with_alpha(adapted.3);
            }
            return;
        }

        match stroke.mode {
            PipelineMode::Baseline => {
                for w in stroke.points.windows(2) {
                    let p0 = &w[0];
                    let p1 = &w[1];
                    let avg_width = (p0.width + p1.width) / 2.0;
                    cr.set_line_width(avg_width.max(0.05));
                    cr.move_to(p0.x, p0.y);
                    cr.line_to(p1.x, p1.y);
                    let _ = cr.stroke();
                }
            }
            PipelineMode::CatmullRomSpline | PipelineMode::OneEuroFiltered => {
                let cached = stroke.bezier_segments();
                let fallback: Vec<uninote_stroke::geometry::CubicBezierSegment>;
                let segments: &[uninote_stroke::geometry::CubicBezierSegment] =
                    if !cached.is_empty() {
                        cached
                    } else {
                        fallback = uninote_stroke::geometry::catmull_rom_to_bezier(&stroke.points);
                        &fallback
                    };

                for seg in segments {
                    let len = seg.approximate_length();
                    let width_diff = (seg.width1 - seg.width0).abs();

                    if width_diff < 0.25 || len <= 3.0 {
                        let avg_w = (seg.width0 + seg.width1) / 2.0;
                        cr.set_line_width(avg_w.max(0.05));
                        cr.move_to(seg.p0.0, seg.p0.1);
                        cr.curve_to(
                            seg.cp1.0, seg.cp1.1, seg.cp2.0, seg.cp2.1, seg.p1.0, seg.p1.1,
                        );
                        let _ = cr.stroke();
                    } else {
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
                            let _ = cr.stroke();
                            prev_pt = pt;
                            prev_w = w;
                        }
                    }
                }
            }
        }

        if is_semi_transparent {
            let _ = cr.pop_group_to_source();
            let _ = cr.paint_with_alpha(adapted.3);
        }
    }

    fn setup_key_controller(&self) {
        let key_controller = gtk4::EventControllerKey::new();
        let state_clone = self.state.clone();
        let area_clone = self.area.clone();

        key_controller.connect_key_pressed(move |_controller, keyval, _keycode, modifiers| {
            let mut st = state_clone.borrow_mut();
            if !st.editor.is_active() {
                return glib::Propagation::Proceed;
            }

            let ctrl = modifiers.contains(gdk::ModifierType::CONTROL_MASK);
            let alt = modifiers.contains(gdk::ModifierType::ALT_MASK);
            let mut handled = true;

            match keyval {
                gdk::Key::Escape => {
                    st.commit_inline_editor();
                }
                gdk::Key::Return | gdk::Key::KP_Enter => {
                    if ctrl {
                        st.commit_inline_editor();
                    } else {
                        st.editor.insert_char('\n');
                    }
                }
                gdk::Key::Tab => {
                    st.editor.insert_str("    ");
                }
                gdk::Key::BackSpace => {
                    st.editor.backspace();
                }
                gdk::Key::Delete => {
                    st.editor.delete_next();
                }
                gdk::Key::Left => {
                    st.editor.move_left();
                }
                gdk::Key::Right => {
                    st.editor.move_right();
                }
                gdk::Key::Up => {
                    st.editor.move_up();
                }
                gdk::Key::Down => {
                    st.editor.move_down();
                }
                gdk::Key::Home => {
                    st.editor.move_home();
                }
                gdk::Key::End => {
                    st.editor.move_end();
                }
                _ => {
                    if ctrl || alt {
                        // L'editing inline assorbe tutte le scorciatoie: Ctrl+Z / Ctrl+Y / Ctrl+S
                        // muterebbero il documento mentre il buffer non è ancora committato.
                        // Ctrl+Enter resta l'unico commit esplicito (gestito sopra); si esce
                        // dall'editing con Escape o cambiando strumento.
                        handled = true;
                    } else if let Some(c) = keyval.to_unicode() {
                        if c.is_control() {
                            handled = false;
                        } else {
                            st.editor.insert_char(c);
                        }
                    } else {
                        handled = false;
                    }
                }
            }

            if handled && st.editor.is_active() {
                // AC-23: ogni tasto riaccende il caret e RIAVVIA davvero il timer di blink.
                st.restart_caret_blink(&area_clone);
            }
            drop(st);

            if handled {
                area_clone.queue_draw();
                glib::Propagation::Stop
            } else {
                glib::Propagation::Proceed
            }
        });

        self.area.add_controller(key_controller);
    }

    fn setup_capture_controller(&self) {
        let legacy = gtk4::EventControllerLegacy::new();
        legacy.set_propagation_phase(gtk4::PropagationPhase::Capture);
        let state_clone = self.state.clone();
        let hud_clone = self.hud.clone();
        let app_start = self.app_start;

        legacy.connect_event(move |_controller, event| {
            let is_stylus = event.device_tool().is_some()
                || event
                    .device()
                    .is_some_and(|d| d.source() == gdk::InputSource::Pen);
            if is_stylus {
                return glib::Propagation::Proceed;
            }

            let event_type = event.event_type();
            let is_touch = matches!(
                event_type,
                gdk::EventType::TouchBegin
                    | gdk::EventType::TouchUpdate
                    | gdk::EventType::TouchEnd
                    | gdk::EventType::TouchCancel
            );

            if is_touch {
                let is_down = event_type == gdk::EventType::TouchBegin;
                let is_up = event_type == gdk::EventType::TouchEnd
                    || event_type == gdk::EventType::TouchCancel;
                let slot = if let Some(te) = event.downcast_ref::<gdk::TouchEvent>() {
                    use std::hash::{Hash, Hasher};
                    let mut hasher = std::collections::hash_map::DefaultHasher::new();
                    te.event_sequence().hash(&mut hasher);
                    hasher.finish()
                } else {
                    0
                };
                let now_ns = app_start.elapsed().as_nanos() as u64;

                let mut st = state_clone.borrow_mut();
                let suppress = st.handle_capture_touch_event(is_down, is_up, slot, now_ns);
                let suppressed_count = st.palm_engine.suppressed_touch_events;
                let palm_state = st.palm_engine.current_state();
                drop(st);

                hud_clone.update_metrics(|m| {
                    m.touch_suppressed = suppressed_count;
                    m.palm_state = palm_state;
                });

                if suppress {
                    return glib::Propagation::Stop;
                }
                return glib::Propagation::Proceed;
            }

            if event.is_pointer_emulated() {
                return glib::Propagation::Stop;
            }

            glib::Propagation::Proceed
        });

        self.area.add_controller(legacy);
    }

    fn setup_stylus_controller(&self) {
        let stylus = gtk4::GestureStylus::new();
        let state_clone = self.state.clone();
        let area_clone = self.area.clone();
        let hud_clone = self.hud.clone();
        let app_start = self.app_start;
        let canvas_clone = self.clone();

        // Down
        let state = state_clone.clone();
        let area = area_clone.clone();
        let hud = hud_clone.clone();
        let canvas_down = canvas_clone.clone();
        stylus.connect_down(move |gesture, x, y| {
            gesture.set_state(gtk4::EventSequenceState::Claimed);
            let pressure = gesture.axis(gdk::AxisUse::Pressure);
            let p_val = pressure.unwrap_or(0.0);
            let now_ns = app_start.elapsed().as_nanos() as u64;

            let mut st = state.borrow_mut();
            st.last_stylus_time = Some(Instant::now());
            st.active_device = Some(DeviceKind::Stylus);
            st.palm_engine.note_pen_activity(now_ns);

            let (doc_x, doc_y) = st.viewport.screen_to_document((x, y));

            // Gestione Strumento Puntatore Laser (Stylus Down)
            if st.active_tool == ActiveTool::LaserPointer {
                st.laser_trail.points.clear();
                st.laser_trail.points.push(LaserPoint {
                    x: doc_x,
                    y: doc_y,
                    timestamp_ns: now_ns,
                });
                st.laser_trail.is_active = true;
                drop(st);
                canvas_down.ensure_laser_tick_active();
                area.queue_draw();
                return;
            }

            // Gestione Strumento Selezione (Stylus Down)
            if st.active_tool == ActiveTool::Select {
                let is_shift = gesture
                    .current_event()
                    .is_some_and(|ev| ev.modifier_state().contains(gdk::ModifierType::SHIFT_MASK));
                Self::handle_selection_down(&mut st, (doc_x, doc_y), is_shift);
                drop(st);
                area.queue_draw();
                return;
            }

            // Gestione Strumenti Formula LaTeX di Fondo / Casella di Testo (Stylus Down):
            // editing inline diretto sul foglio, senza popover modale.
            if matches!(st.active_tool, ActiveTool::MathUnderlay | ActiveTool::Text) {
                let layer = if st.active_tool == ActiveTool::MathUnderlay {
                    TextLayer::Underlay
                } else {
                    TextLayer::Normal
                };
                drop(st);
                canvas_down.activate_inline_editor((doc_x, doc_y), layer);
                return;
            }

            // Gestione Strumento Gomma (a schermo o tramite gomma hardware / pulsante laterale penna)
            let is_eraser_hardware = gesture
                .device_tool()
                .is_some_and(|t| t.tool_type() == gdk::DeviceToolType::Eraser)
                || gesture.current_button() == 2
                || gesture.current_button() == 3
                || gesture.current_event().is_some_and(|ev| {
                    let m = ev.modifier_state();
                    m.contains(gdk::ModifierType::BUTTON2_MASK)
                        || m.contains(gdk::ModifierType::BUTTON3_MASK)
                });
            let is_eraser = st.active_tool == ActiveTool::Eraser || is_eraser_hardware;

            if is_eraser {
                if let Some(prev_builder) = st.active_builder.take() {
                    let stroke = prev_builder.finish();
                    Self::commit_finished_stroke(&mut st, stroke);
                }
                st.history.begin_batch();
                st.eraser_pointer = Some((x, y));
                st.last_eraser_doc_pos = Some((doc_x, doc_y));
                let radius = st.eraser_radius / st.viewport.zoom;
                Self::erase_strokes_at(&mut st, (doc_x, doc_y), radius);
                drop(st);
                area.queue_draw();
                return;
            }

            if let Some(prev_builder) = st.active_builder.take() {
                let stroke = prev_builder.finish();
                Self::commit_finished_stroke(&mut st, stroke);
            }

            if p_val <= st.tip_pressure_threshold {
                let palm_state = st.palm_engine.current_state();
                drop(st);
                hud.update_metrics(|m| {
                    m.live_pressure = pressure;
                    m.palm_state = palm_state;
                });
                return;
            }

            let sample = InputSample::new(
                (doc_x, doc_y),
                pressure,
                now_ns,
                DeviceKind::Stylus,
                InputPhase::Down,
            );

            if st.palm_engine.evaluate_sample(&sample) == InputDisposition::AcceptDraw {
                let id = st.next_stroke_id;
                st.next_stroke_id += 1;
                let mut style = st.current_style.clone();
                if st.active_tool == ActiveTool::Highlighter {
                    style.base_width = 14.0;
                    style.color.3 = 0.38;
                }
                let mut builder =
                    StrokeBuilder::with_config(id, style, st.pipeline_mode, st.stroke_config);
                builder.process_sample(sample);
                st.active_builder_tool = Some(st.active_tool);
                st.active_builder = Some(builder);

                let palm_state = st.palm_engine.current_state();
                drop(st);

                hud.update_metrics(|m| {
                    m.device_name = "Stilo Digitizer (Attivo)".to_string();
                    m.live_pressure = pressure;
                    m.palm_state = palm_state;
                    m.samples_received += 1;
                });
            }

            area.queue_draw();
        });

        // Motion
        let state = state_clone.clone();
        let area = area_clone.clone();
        let hud = hud_clone.clone();
        let canvas_motion = canvas_clone.clone();
        stylus.connect_motion(move |gesture, x, y| {
            gesture.set_state(gtk4::EventSequenceState::Claimed);
            let pressure = gesture.axis(gdk::AxisUse::Pressure);
            let now = Instant::now();
            let now_ns = app_start.elapsed().as_nanos() as u64;

            let mut st_guard = state.borrow_mut();
            let st = &mut *st_guard;
            st.last_stylus_time = Some(now);
            st.palm_engine.note_pen_activity(now_ns);

            let (doc_x, doc_y) = st.viewport.screen_to_document((x, y));

            // Gestione Strumento Puntatore Laser (Stylus Motion)
            if st.active_tool == ActiveTool::LaserPointer {
                if st.laser_trail.is_active {
                    let should_add = match st.laser_trail.points.last() {
                        Some(last) => {
                            let dx = doc_x - last.x;
                            let dy = doc_y - last.y;
                            dx * dx + dy * dy >= 1.44 // dist >= 1.2 pt
                        }
                        None => true,
                    };
                    if should_add {
                        st.laser_trail.points.push(LaserPoint {
                            x: doc_x,
                            y: doc_y,
                            timestamp_ns: now_ns,
                        });
                        drop(st_guard);
                        canvas_motion.ensure_laser_tick_active();
                        area.queue_draw();
                    } else {
                        drop(st_guard);
                    }
                } else {
                    drop(st_guard);
                }
                return;
            }

            // Gestione Strumento Selezione (Stylus Motion)
            if st.active_tool == ActiveTool::Select {
                let is_shift = gesture
                    .current_event()
                    .is_some_and(|ev| ev.modifier_state().contains(gdk::ModifierType::SHIFT_MASK));
                let redraw = Self::handle_selection_motion(st, (doc_x, doc_y), is_shift);
                drop(st_guard);
                if redraw {
                    area.queue_draw();
                }
                return;
            }

            // Gestione Strumento Gomma (a schermo o tramite gomma hardware / pulsante laterale penna)
            let is_eraser_hardware = gesture
                .device_tool()
                .is_some_and(|t| t.tool_type() == gdk::DeviceToolType::Eraser)
                || gesture.current_button() == 2
                || gesture.current_button() == 3
                || gesture.current_event().is_some_and(|ev| {
                    let m = ev.modifier_state();
                    m.contains(gdk::ModifierType::BUTTON2_MASK)
                        || m.contains(gdk::ModifierType::BUTTON3_MASK)
                });
            let is_eraser = st.active_tool == ActiveTool::Eraser || is_eraser_hardware;

            if is_eraser {
                if let Some(prev_builder) = st.active_builder.take() {
                    let stroke = prev_builder.finish();
                    Self::commit_finished_stroke(st, stroke);
                }
                if !st.history.is_batch_active() {
                    st.history.begin_batch();
                }
                st.eraser_pointer = Some((x, y));
                let radius = st.eraser_radius / st.viewport.zoom;
                if let Some((prev_x, prev_y)) = st.last_eraser_doc_pos {
                    let dx = doc_x - prev_x;
                    let dy = doc_y - prev_y;
                    let dist = (dx * dx + dy * dy).sqrt();
                    let step = (radius * 0.4).max(3.0);
                    if dist > step {
                        let steps = ((dist / step).ceil() as usize).min(32);
                        for i in 1..steps {
                            let t = (i as f64) / (steps as f64);
                            let inter_x = prev_x + t * dx;
                            let inter_y = prev_y + t * dy;
                            Self::erase_strokes_at(st, (inter_x, inter_y), radius);
                        }
                    }
                }
                st.last_eraser_doc_pos = Some((doc_x, doc_y));
                Self::erase_strokes_at(st, (doc_x, doc_y), radius);
                drop(st_guard);
                area.queue_draw();
                return;
            }

            let has_button1 = gesture.current_event().is_some_and(|ev| {
                ev.modifier_state()
                    .contains(gdk::ModifierType::BUTTON1_MASK)
            });
            let p_val = pressure.unwrap_or(0.0);
            let thresh = st.tip_pressure_threshold;

            if st.active_builder.is_none() {
                if has_button1 && p_val > thresh {
                    let sample = InputSample::new(
                        (doc_x, doc_y),
                        pressure,
                        now_ns,
                        DeviceKind::Stylus,
                        InputPhase::Down,
                    );
                    if st.palm_engine.evaluate_sample(&sample) == InputDisposition::AcceptDraw {
                        let id = st.next_stroke_id;
                        st.next_stroke_id += 1;
                        let mut style = st.current_style.clone();
                        if st.active_tool == ActiveTool::Highlighter {
                            style.base_width = 14.0;
                            style.color.3 = 0.38;
                        }
                        let mut builder = StrokeBuilder::with_config(
                            id,
                            style,
                            st.pipeline_mode,
                            st.stroke_config,
                        );
                        builder.process_sample(sample.clone());
                        st.active_builder_tool = Some(st.active_tool);
                        st.active_builder = Some(builder);
                        st.active_device = Some(DeviceKind::Stylus);
                        st.last_sample_time = Some(now);
                    }
                }
                let palm_state = st.palm_engine.current_state();
                drop(st_guard);
                hud.update_metrics(|m| {
                    m.live_pressure = pressure;
                    m.palm_state = palm_state;
                });
                area.queue_draw();
                return;
            }

            let (dist_from_last, speed_px_s) = if let Some(ref builder) = st.active_builder {
                if let Some(last_pt) = builder.stroke.points.last() {
                    let dist = ((last_pt.x - doc_x).powi(2) + (last_pt.y - doc_y).powi(2)).sqrt();
                    let dt = st
                        .last_sample_time
                        .map_or(0.008, |t| now.duration_since(t).as_secs_f64());
                    let speed = if dt > 0.0001 { dist / dt } else { 0.0 };
                    (dist, speed)
                } else {
                    (0.0, 0.0)
                }
            } else {
                (0.0, 0.0)
            };

            let is_kinematic_transit = speed_px_s > 300.0 && p_val < 0.12;
            let is_leap = dist_from_last > 18.0 && p_val < 0.10;
            let is_lifted = !has_button1
                || pressure.is_none()
                || p_val <= thresh
                || is_kinematic_transit
                || is_leap;

            if is_lifted {
                st.palm_engine.end_stylus_contact(now_ns);
                if let Some(b) = st.active_builder.take() {
                    let stroke = b.finish();
                    Self::commit_finished_stroke(st, stroke);
                }
                st.active_device = None;
                st.last_sample_time = None;
                let palm_state = st.palm_engine.current_state();
                drop(st_guard);
                hud.update_metrics(|m| {
                    m.live_pressure = pressure;
                    m.palm_state = palm_state;
                });
                area.queue_draw();
                return;
            }

            if let Some(ref mut builder) = st.active_builder {
                if let Some(last_time) = st.last_sample_time {
                    let dt = now.duration_since(last_time).as_secs_f64();
                    if dt > 0.0001 {
                        let hz = 1.0 / dt;
                        hud.update_metrics(|m| {
                            m.sample_rate_hz = m.sample_rate_hz * 0.85 + hz * 0.15;
                        });
                    }
                }
                st.last_sample_time = Some(now);

                let sample = InputSample::new(
                    (doc_x, doc_y),
                    pressure,
                    now_ns,
                    DeviceKind::Stylus,
                    InputPhase::Move,
                );
                builder.process_sample(sample);

                let (received, dropped) = builder.samples_stats();
                let palm_state = st.palm_engine.current_state();
                drop(st_guard);

                hud.update_metrics(|m| {
                    m.live_pressure = pressure;
                    m.samples_received = received;
                    m.samples_dropped = dropped;
                    m.palm_state = palm_state;
                });
            }

            area.queue_draw();
        });

        // Up
        let state = state_clone.clone();
        let area = area_clone.clone();
        let hud = hud_clone.clone();
        stylus.connect_up(move |gesture, x, y| {
            gesture.set_state(gtk4::EventSequenceState::Claimed);
            let pressure = gesture.axis(gdk::AxisUse::Pressure);
            let now_ns = app_start.elapsed().as_nanos() as u64;

            let mut st = state.borrow_mut();
            st.last_stylus_time = Some(Instant::now());
            st.palm_engine.note_pen_activity(now_ns);
            st.active_device = None;
            st.last_eraser_doc_pos = None;
            if st.history.is_batch_active() {
                st.history.end_batch();
                st.persist_changes();
            }
            if st.active_tool != ActiveTool::Eraser && st.eraser_pointer.is_some() {
                st.eraser_pointer = None;
            }

            let (doc_x, doc_y) = st.viewport.screen_to_document((x, y));

            // Gestione Strumento Puntatore Laser (Stylus Up)
            if st.active_tool == ActiveTool::LaserPointer {
                st.laser_trail.is_active = false;
                drop(st);
                area.queue_draw();
                return;
            }

            // Gestione Strumento Selezione (Stylus Up)
            if st.active_tool == ActiveTool::Select {
                Self::handle_selection_up(&mut st);
                drop(st);
                area.queue_draw();
                return;
            }

            let sample = InputSample::new(
                (doc_x, doc_y),
                pressure,
                now_ns,
                DeviceKind::Stylus,
                InputPhase::Up,
            );
            st.palm_engine.evaluate_sample(&sample);

            if let Some(mut builder) = st.active_builder.take() {
                builder.process_sample(sample);
                let stroke = builder.finish();
                Self::commit_finished_stroke(&mut st, stroke);
            }

            st.last_sample_time = None;
            let palm_state = st.palm_engine.current_state();
            drop(st);

            hud.update_metrics(|m| {
                m.live_pressure = None;
                m.palm_state = palm_state;
            });

            area.queue_draw();
        });

        // Proximity
        let state = state_clone.clone();
        let area = area_clone.clone();
        let hud = hud_clone.clone();
        stylus.connect_proximity(move |_gesture, _x, _y| {
            let now_ns = app_start.elapsed().as_nanos() as u64;
            let mut st = state.borrow_mut();
            st.last_stylus_time = Some(Instant::now());
            st.active_device = None;
            if st.history.is_batch_active() {
                st.history.end_batch();
                st.persist_changes();
            }
            if st.active_tool == ActiveTool::LaserPointer {
                st.laser_trail.is_active = false;
            }
            st.palm_engine.on_pen_proximity(true, now_ns);

            let closed_stroke = if let Some(builder) = st.active_builder.take() {
                let stroke = builder.finish();
                Self::commit_finished_stroke(&mut st, stroke);
                true
            } else {
                false
            };

            let palm_state = st.palm_engine.current_state();
            drop(st);

            if closed_stroke {
                area.queue_draw();
            }

            hud.update_metrics(|m| {
                m.palm_state = palm_state;
            });
        });

        self.area.add_controller(stylus);
    }

    fn setup_mouse_controller(&self) {
        let drag = gtk4::GestureDrag::new();
        drag.set_button(0);
        let state_clone = self.state.clone();
        let area_clone = self.area.clone();
        let hud_clone = self.hud.clone();
        let app_start = self.app_start;
        let canvas_clone = self.clone();

        // Drag Begin
        let state = state_clone.clone();
        let area = area_clone.clone();
        let hud = hud_clone.clone();
        let canvas_begin = canvas_clone.clone();
        drag.connect_drag_begin(move |gesture, start_x, start_y| {
            // Ignora categoricamente tocchi dal touchscreen (la mano/palmo non deve mai disegnare tratti)
            if gesture.current_sequence().is_some() {
                gesture.set_state(gtk4::EventSequenceState::Denied);
                return;
            }
            if let Some(event) = gesture.current_event() {
                if event
                    .device()
                    .is_some_and(|d| d.source() == gdk::InputSource::Touchscreen)
                {
                    gesture.set_state(gtk4::EventSequenceState::Denied);
                    return;
                }
            }

            let current_btn = gesture.current_button();
            let mut st = state.borrow_mut();

            if let Some(last_pen) = st.last_stylus_time {
                if Instant::now().duration_since(last_pen).as_millis() < 400 {
                    return;
                }
            }

            if current_btn == gdk::BUTTON_SECONDARY {
                let (doc_x, doc_y) = st.viewport.screen_to_document((start_x, start_y));

                // 1. Clic destro all'interno della selezione corrente
                let hit_selection = if st.selection.has_selection() {
                    if let Some(bbox) = st.selection.bbox {
                        doc_x >= bbox.min_x - 8.0
                            && doc_x <= bbox.max_x + 8.0
                            && doc_y >= bbox.min_y - 8.0
                            && doc_y <= bbox.max_y + 8.0
                    } else {
                        false
                    }
                } else {
                    false
                };

                // 2. Clic destro sopra un'immagine (topmost per z/layer, S13)
                let mut hit_image = false;
                if !hit_selection {
                    if let Some((page_idx, it_id, it_bbox)) =
                        Self::topmost_image_at(&st, (doc_x, doc_y))
                    {
                        st.selection.page_index = Some(page_idx);
                        st.selection.selected_ids = vec![it_id];
                        st.selection.bbox = Some(it_bbox);
                        st.active_tool = ActiveTool::Select;
                        hit_image = true;
                    }
                }

                if hit_selection || hit_image {
                    st.mouse_pan_start = None;
                    st.mouse_pan_viewport_start = None;
                    drop(st);
                    area.queue_draw();
                    if hit_image {
                        canvas_begin.notify_tool_changed(ActiveTool::Select);
                    }
                    canvas_begin.show_selection_context_menu(start_x, start_y);
                    return;
                }

                st.mouse_pan_start = Some((start_x, start_y));
                st.mouse_pan_viewport_start = Some((st.viewport.offset_x, st.viewport.offset_y));
                return;
            }

            if current_btn == gdk::BUTTON_MIDDLE {
                st.mouse_pan_start = Some((start_x, start_y));
                st.mouse_pan_viewport_start = Some((st.viewport.offset_x, st.viewport.offset_y));
                return;
            }

            if current_btn == gdk::BUTTON_PRIMARY {
                st.active_device = Some(DeviceKind::Mouse);
                st.mouse_drag_start = Some((start_x, start_y));
                // AC-20: il drag di disegno primario rivendica la sequenza così il
                // GestureLongPress non può coesistere con un tratto mouse in corso.
                if !matches!(
                    st.active_tool,
                    ActiveTool::Select | ActiveTool::Text | ActiveTool::MathUnderlay
                ) {
                    gesture.set_state(gtk4::EventSequenceState::Claimed);
                }
                let (doc_x, doc_y) = st.viewport.screen_to_document((start_x, start_y));
                let now_ns = app_start.elapsed().as_nanos() as u64;

                // Gestione Strumento Puntatore Laser (Mouse Drag Begin)
                if st.active_tool == ActiveTool::LaserPointer {
                    st.laser_trail.points.clear();
                    st.laser_trail.points.push(LaserPoint {
                        x: doc_x,
                        y: doc_y,
                        timestamp_ns: now_ns,
                    });
                    st.laser_trail.is_active = true;
                    drop(st);
                    canvas_begin.ensure_laser_tick_active();
                    area.queue_draw();
                    return;
                }

                // Gestione Strumenti Formula LaTeX di Fondo / Casella di Testo (Mouse Click):
                // editing inline diretto sul foglio, senza popover modale.
                if matches!(st.active_tool, ActiveTool::MathUnderlay | ActiveTool::Text) {
                    let layer = if st.active_tool == ActiveTool::MathUnderlay {
                        TextLayer::Underlay
                    } else {
                        TextLayer::Normal
                    };
                    drop(st);
                    canvas_begin.activate_inline_editor((doc_x, doc_y), layer);
                    return;
                }

                // Gestione Strumento Selezione (Mouse Drag Begin)
                if st.active_tool == ActiveTool::Select {
                    let is_shift = gesture.current_event().is_some_and(|ev| {
                        ev.modifier_state().contains(gdk::ModifierType::SHIFT_MASK)
                    });
                    Self::handle_selection_down(&mut st, (doc_x, doc_y), is_shift);
                    drop(st);
                    area.queue_draw();
                    return;
                }

                if st.active_tool == ActiveTool::Eraser {
                    st.history.begin_batch();
                    st.eraser_pointer = Some((start_x, start_y));
                    st.last_eraser_doc_pos = Some((doc_x, doc_y));
                    let radius = st.eraser_radius / st.viewport.zoom;
                    Self::erase_strokes_at(&mut st, (doc_x, doc_y), radius);
                    drop(st);
                    area.queue_draw();
                    return;
                }

                let sample = InputSample::new(
                    (doc_x, doc_y),
                    None,
                    now_ns,
                    DeviceKind::Mouse,
                    InputPhase::Down,
                );

                if st.palm_engine.evaluate_sample(&sample) == InputDisposition::AcceptDraw {
                    let id = st.next_stroke_id;
                    st.next_stroke_id += 1;
                    let mut style = st.current_style.clone();
                    if st.active_tool == ActiveTool::Highlighter {
                        style.base_width = 14.0;
                        style.color.3 = 0.38;
                    }
                    let mut builder =
                        StrokeBuilder::with_config(id, style, st.pipeline_mode, st.stroke_config);
                    builder.process_sample(sample);
                    st.active_builder_tool = Some(st.active_tool);
                    st.active_builder = Some(builder);

                    drop(st);
                    hud.update_metrics(|m| {
                        m.device_name = "Mouse / Touchpad".to_string();
                        m.samples_received += 1;
                    });
                }
                area.queue_draw();
            }
        });

        // Drag Update
        let state = state_clone.clone();
        let area = area_clone.clone();
        let canvas_update = canvas_clone.clone();
        drag.connect_drag_update(move |gesture, offset_x, offset_y| {
            if gesture.current_sequence().is_some() {
                return;
            }
            if let Some(event) = gesture.current_event() {
                if event
                    .device()
                    .is_some_and(|d| d.source() == gdk::InputSource::Touchscreen)
                {
                    return;
                }
            }

            let current_btn = gesture.current_button();
            let mut st_guard = state.borrow_mut();
            let st = &mut *st_guard;

            if current_btn == gdk::BUTTON_SECONDARY || current_btn == gdk::BUTTON_MIDDLE {
                if st.apply_mouse_pan_drag(offset_x, offset_y) {
                    drop(st_guard);
                    area.queue_draw();
                }
                return;
            }

            if st.active_device != Some(DeviceKind::Mouse) {
                return;
            }

            if let Some((start_x, start_y)) = st.mouse_drag_start {
                let cur_screen_x = start_x + offset_x;
                let cur_screen_y = start_y + offset_y;
                let (doc_x, doc_y) = st.viewport.screen_to_document((cur_screen_x, cur_screen_y));
                let now_ns = app_start.elapsed().as_nanos() as u64;

                // Gestione Strumento Puntatore Laser (Mouse Drag Update)
                if st.active_tool == ActiveTool::LaserPointer {
                    if st.laser_trail.is_active {
                        let should_add = match st.laser_trail.points.last() {
                            Some(last) => {
                                let dx = doc_x - last.x;
                                let dy = doc_y - last.y;
                                dx * dx + dy * dy >= 1.44 // dist >= 1.2 pt
                            }
                            None => true,
                        };
                        if should_add {
                            st.laser_trail.points.push(LaserPoint {
                                x: doc_x,
                                y: doc_y,
                                timestamp_ns: now_ns,
                            });
                            drop(st_guard);
                            canvas_update.ensure_laser_tick_active();
                            area.queue_draw();
                        } else {
                            drop(st_guard);
                        }
                    } else {
                        drop(st_guard);
                    }
                    return;
                }

                // Gestione Strumento Selezione (Mouse Drag Update)
                if st.active_tool == ActiveTool::Select {
                    let is_shift = gesture.current_event().is_some_and(|ev| {
                        ev.modifier_state().contains(gdk::ModifierType::SHIFT_MASK)
                    });
                    let redraw = Self::handle_selection_motion(st, (doc_x, doc_y), is_shift);
                    drop(st_guard);
                    if redraw {
                        area.queue_draw();
                    }
                    return;
                }

                if st.active_tool == ActiveTool::Eraser {
                    if !st.history.is_batch_active() {
                        st.history.begin_batch();
                    }
                    st.eraser_pointer = Some((cur_screen_x, cur_screen_y));
                    let radius = st.eraser_radius / st.viewport.zoom;
                    if let Some((prev_x, prev_y)) = st.last_eraser_doc_pos {
                        let dx = doc_x - prev_x;
                        let dy = doc_y - prev_y;
                        let dist = (dx * dx + dy * dy).sqrt();
                        let step = (radius * 0.4).max(3.0);
                        if dist > step {
                            let steps = ((dist / step).ceil() as usize).min(32);
                            for i in 1..steps {
                                let t = (i as f64) / (steps as f64);
                                let inter_x = prev_x + t * dx;
                                let inter_y = prev_y + t * dy;
                                Self::erase_strokes_at(st, (inter_x, inter_y), radius);
                            }
                        }
                    }
                    st.last_eraser_doc_pos = Some((doc_x, doc_y));
                    Self::erase_strokes_at(st, (doc_x, doc_y), radius);
                    drop(st_guard);
                    area.queue_draw();
                    return;
                }

                if let Some(ref mut builder) = st.active_builder {
                    let sample = InputSample::new(
                        (doc_x, doc_y),
                        None,
                        now_ns,
                        DeviceKind::Mouse,
                        InputPhase::Move,
                    );
                    builder.process_sample(sample);
                }
            }

            area.queue_draw();
        });

        // Drag End
        let state = state_clone.clone();
        let area = area_clone.clone();
        drag.connect_drag_end(move |gesture, offset_x, offset_y| {
            if gesture.current_sequence().is_some() {
                return;
            }
            if let Some(event) = gesture.current_event() {
                if event
                    .device()
                    .is_some_and(|d| d.source() == gdk::InputSource::Touchscreen)
                {
                    return;
                }
            }

            let mut st = state.borrow_mut();
            st.mouse_pan_start = None;
            st.mouse_pan_viewport_start = None;

            if st.active_device != Some(DeviceKind::Mouse) {
                st.mouse_drag_start = None;
                return;
            }
            st.active_device = None;

            if let Some((start_x, start_y)) = st.mouse_drag_start.take() {
                let cur_x = start_x + offset_x;
                let cur_y = start_y + offset_y;
                let (doc_x, doc_y) = st.viewport.screen_to_document((cur_x, cur_y));
                let now_ns = app_start.elapsed().as_nanos() as u64;

                // Gestione Strumento Puntatore Laser (Mouse Drag End)
                if st.active_tool == ActiveTool::LaserPointer {
                    st.laser_trail.is_active = false;
                    drop(st);
                    area.queue_draw();
                    return;
                }

                // Gestione Strumento Selezione (Mouse Drag End)
                if st.active_tool == ActiveTool::Select {
                    Self::handle_selection_up(&mut st);
                    drop(st);
                    area.queue_draw();
                    return;
                }

                if st.active_tool == ActiveTool::Eraser {
                    st.eraser_pointer = Some((cur_x, cur_y));
                    st.last_eraser_doc_pos = None;
                    let radius = st.eraser_radius / st.viewport.zoom;
                    Self::erase_strokes_at(&mut st, (doc_x, doc_y), radius);
                    if st.history.is_batch_active() {
                        st.history.end_batch();
                        st.persist_changes();
                    }
                    drop(st);
                    area.queue_draw();
                    return;
                }

                let sample = InputSample::new(
                    (doc_x, doc_y),
                    None,
                    now_ns,
                    DeviceKind::Mouse,
                    InputPhase::Up,
                );
                st.palm_engine.evaluate_sample(&sample);

                if let Some(mut builder) = st.active_builder.take() {
                    builder.process_sample(sample);
                    let stroke = builder.finish();
                    Self::commit_finished_stroke(&mut st, stroke);
                }
            }

            area.queue_draw();
        });

        self.area.add_controller(drag);

        // Controller Doppio Clic su Caselle di Testo o Formule LaTeX: attiva l'editor inline
        // direttamente sull'elemento colpito (nessun popover modale).
        let click = gtk4::GestureClick::new();
        click.set_button(gdk::BUTTON_PRIMARY);
        let state_click = self.state.clone();
        let canvas_click = self.clone();
        click.connect_pressed(move |_, n_press, x, y| {
            if n_press != 2 {
                return;
            }

            let hit = {
                let st = state_click.borrow();
                // AC-22: il doppio clic non deve attivare l'editor con strumenti di disegno
                // (Penna/Evidenziatore/Linea/Forme/Gomma/Laser) né riaprire un editor già attivo.
                if st.editor.is_active() || !NoteCanvas::double_click_activates_text(st.active_tool)
                {
                    return;
                }
                let (doc_x, doc_y) = st.viewport.screen_to_document((x, y));
                let page_idx = match st.document.format {
                    DocumentFormat::Whiteboard => 0,
                    DocumentFormat::Notebook => st
                        .document
                        .find_page_index_at_y(doc_y)
                        .unwrap_or(0)
                        .min(st.document.pages.len().saturating_sub(1)),
                };
                find_topmost_text_at(&st.document, page_idx, (doc_x, doc_y), None)
                    .map(|(_, text)| (doc_x, doc_y, text.layer))
            };

            if let Some((doc_x, doc_y, layer)) = hit {
                canvas_click.activate_inline_editor((doc_x, doc_y), layer);
            }
        });
        self.area.add_controller(click);
    }

    fn setup_touch_long_press_controller(&self) {
        let long_press = gtk4::GestureLongPress::new();
        long_press.set_touch_only(false);
        let state = self.state.clone();
        let area = self.area.clone();
        let canvas_clone = self.clone();

        long_press.connect_pressed(move |_gesture, x, y| {
            let mut st = state.borrow_mut();
            // AC-20: filtra long-press a strumento Selezione, fuori da penna/drag/pan attivi.
            if !st.should_trigger_long_press() {
                return;
            }
            if st.active_builder.is_some() {
                let origin_tool = st.active_tool;
                st.finish_active_builder_with_tool(origin_tool);
            }
            let (doc_x, doc_y) = st.viewport.screen_to_document((x, y));

            let hit_selection = if st.selection.has_selection() {
                if let Some(bbox) = st.selection.bbox {
                    doc_x >= bbox.min_x - 8.0
                        && doc_x <= bbox.max_x + 8.0
                        && doc_y >= bbox.min_y - 8.0
                        && doc_y <= bbox.max_y + 8.0
                } else {
                    false
                }
            } else {
                false
            };

            let mut hit_image = false;
            if !hit_selection {
                if let Some((page_idx, it_id, it_bbox)) =
                    Self::topmost_image_at(&st, (doc_x, doc_y))
                {
                    st.selection.page_index = Some(page_idx);
                    st.selection.selected_ids = vec![it_id];
                    st.selection.bbox = Some(it_bbox);
                    st.active_tool = ActiveTool::Select;
                    hit_image = true;
                }
            }

            if hit_selection || hit_image {
                st.mouse_pan_start = None;
                drop(st);
                area.queue_draw();
                if hit_image {
                    canvas_clone.notify_tool_changed(ActiveTool::Select);
                }
                canvas_clone.show_selection_context_menu(x, y);
            }
        });

        self.area.add_controller(long_press);
    }

    fn setup_motion_controller(&self) {
        let motion = gtk4::EventControllerMotion::new();
        let state_clone = self.state.clone();
        let area_clone = self.area.clone();

        // 1. Motion: tracciamento continuo a schermo
        motion.connect_motion(move |_ctrl, x, y| {
            let mut st = state_clone.borrow_mut();

            // Aggiorna il cursore del mouse su maniglie/corpo della selezione
            if st.active_tool == ActiveTool::Select {
                let doc_pt = st.viewport.screen_to_document((x, y));
                let hit_res = st.selection.hit_test(doc_pt, &st.viewport);
                let cursor_name = match hit_res {
                    SelectionHitTestResult::Handle(h) => match h {
                        crate::selection::HandleId::TopLeft
                        | crate::selection::HandleId::BottomRight => Some("nwse-resize"),
                        crate::selection::HandleId::TopRight
                        | crate::selection::HandleId::BottomLeft => Some("nesw-resize"),
                        crate::selection::HandleId::TopMiddle
                        | crate::selection::HandleId::BottomMiddle => Some("ns-resize"),
                        crate::selection::HandleId::RightMiddle
                        | crate::selection::HandleId::LeftMiddle => Some("ew-resize"),
                    },
                    SelectionHitTestResult::Body => Some("grab"),
                    SelectionHitTestResult::None => None,
                };
                area_clone.set_cursor_from_name(cursor_name);
            } else {
                area_clone.set_cursor_from_name(None);
            }

            // ZERO-OVERHEAD FAST PATH:
            // Se lo strumento attivo non è la gomma, usciamo immediatamente.
            if st.active_tool != ActiveTool::Eraser {
                if st.eraser_pointer.is_some() {
                    st.eraser_pointer = None;
                    drop(st);
                    area_clone.queue_draw();
                }
                return;
            }

            // Aggiorna le coordinate a schermo del cerchio della gomma
            st.eraser_pointer = Some((x, y));
            drop(st);
            area_clone.queue_draw();
        });

        // 2. Leave: quando il puntatore esce dal DrawingArea, rimuovi il cerchio
        let state_clone2 = self.state.clone();
        let area_clone2 = self.area.clone();
        motion.connect_leave(move |_ctrl| {
            area_clone2.set_cursor_from_name(None);
            let mut st = state_clone2.borrow_mut();
            if st.eraser_pointer.is_some() {
                st.eraser_pointer = None;
                drop(st);
                area_clone2.queue_draw();
            }
        });

        // 3. Enter: quando il puntatore entra, se la gomma è attiva, mostra il cerchio
        let state_clone3 = self.state.clone();
        let area_clone3 = self.area.clone();
        motion.connect_enter(move |_ctrl, x, y| {
            let mut st = state_clone3.borrow_mut();
            if st.active_tool == ActiveTool::Eraser {
                st.eraser_pointer = Some((x, y));
                drop(st);
                area_clone3.queue_draw();
            }
        });

        self.area.add_controller(motion);
    }

    fn setup_scroll_and_zoom_controllers(&self) {
        let scroll = gtk4::EventControllerScroll::new(
            gtk4::EventControllerScrollFlags::BOTH_AXES | gtk4::EventControllerScrollFlags::KINETIC,
        );
        let state = self.state.clone();
        let area = self.area.clone();
        let hud = self.hud.clone();
        let zoom_callbacks_scroll = self.zoom_callbacks.clone();

        scroll.connect_scroll(move |controller, dx, dy| {
            let mut st = state.borrow_mut();
            let is_ctrl = controller
                .current_event_state()
                .contains(gdk::ModifierType::CONTROL_MASK);

            if is_ctrl {
                let w = area.width() as f64;
                let h = area.height() as f64;
                let factor = if dy < 0.0 { 1.15 } else { 0.87 };
                st.viewport.zoom_at((w / 2.0, h / 2.0), factor);
                let zoom = st.viewport.zoom;
                let pct = (zoom * 100.0).round() as usize;
                drop(st);
                hud.update_metrics(|m| m.zoom_pct = pct);
                hud.update_view();
                for cb in zoom_callbacks_scroll.borrow().iter() {
                    cb(zoom);
                }
            } else {
                let (pan_x, pan_y) = match controller.unit() {
                    gdk::ScrollUnit::Surface => (-dx, -dy),
                    gdk::ScrollUnit::Wheel => (-dx * 25.0, -dy * 25.0),
                    _ => (-dx, -dy),
                };
                st.viewport.pan(pan_x, pan_y);
                drop(st);
            }

            area.queue_draw();
            glib::Propagation::Stop
        });
        self.area.add_controller(scroll);

        let zoom = gtk4::GestureZoom::new();
        let state = self.state.clone();
        let area = self.area.clone();
        let hud = self.hud.clone();
        let zoom_callbacks_pinch = self.zoom_callbacks.clone();

        let last_scale = Rc::new(std::cell::Cell::new(1.0));
        let last_center = Rc::new(std::cell::Cell::new(None));

        let ls_begin = last_scale.clone();
        let lc_begin = last_center.clone();
        zoom.connect_begin(move |gesture, _seq| {
            ls_begin.set(1.0);
            lc_begin.set(gesture.bounding_box_center());
        });

        // Pan a due dita indipendente dal pinch-to-zoom: calcolato sull'evento update
        let state_update = state.clone();
        let area_update = area.clone();
        let lc_update = last_center.clone();
        zoom.connect_update(move |gesture, _seq| {
            if let Some(current_center) = gesture.bounding_box_center() {
                if let Some(prev_center) = lc_update.get() {
                    let dx = current_center.0 - prev_center.0;
                    let dy = current_center.1 - prev_center.1;
                    if dx.abs() > 0.01 || dy.abs() > 0.01 {
                        let mut st = state_update.borrow_mut();
                        st.viewport.pan(dx, dy);
                        drop(st);
                        area_update.queue_draw();
                    }
                }
                lc_update.set(Some(current_center));
            }
        });

        // Zoom scalare (pinch): scala il canvas centrato sul bounding_box_center in tempo reale
        let ls_scale = last_scale.clone();
        let state_scale = state.clone();
        let area_scale = area.clone();
        let hud_scale = hud.clone();
        zoom.connect_scale_changed(move |gesture, scale| {
            let prev_scale = ls_scale.get();
            ls_scale.set(scale);
            let factor = if prev_scale > 0.001 {
                scale / prev_scale
            } else {
                1.0
            };

            let w = area_scale.width() as f64;
            let h = area_scale.height() as f64;
            let default_center = (w / 2.0, h / 2.0);
            let current_center = gesture.bounding_box_center().unwrap_or(default_center);

            if (factor - 1.0).abs() > 0.0001 && factor > 0.5 && factor < 2.0 {
                let mut st = state_scale.borrow_mut();
                st.viewport.zoom_at(current_center, factor);
                let zoom = st.viewport.zoom;
                let pct = (zoom * 100.0).round() as usize;
                drop(st);

                hud_scale.update_metrics(|m| m.zoom_pct = pct);
                hud_scale.update_view();
                for cb in zoom_callbacks_pinch.borrow().iter() {
                    cb(zoom);
                }
                area_scale.queue_draw();
            }
        });

        let lc_end = last_center.clone();
        let ls_end = last_scale.clone();
        zoom.connect_end(move |_gesture, _seq| {
            lc_end.set(None);
            ls_end.set(1.0);
        });
        self.area.add_controller(zoom);
    }

    /// Cancella i tratti che intersecano la coordinata del documento indicata,
    /// accelerato tramite R*-Tree PageSpatialIndex per latenza < 0.5 ms su 10.000 tratti.
    pub fn erase_strokes_at(st: &mut CanvasState, doc_pt: (f64, f64), radius: f64) {
        if !radius.is_finite() || radius <= 0.0 || !doc_pt.0.is_finite() || !doc_pt.1.is_finite() {
            return;
        }
        if st.document.pages.is_empty() {
            return;
        }

        let page_idx = if st.document.format == DocumentFormat::Whiteboard {
            0
        } else {
            st.document
                .find_page_index_at_y(doc_pt.1)
                .unwrap_or(0)
                .min(st.document.pages.len().saturating_sub(1))
        };
        let eraser_mode = st.eraser_mode;

        let page_id;
        let mut erased: Vec<Item> = Vec::new();
        let mut to_slice: Vec<(Item, Vec<Stroke>)> = Vec::new();
        {
            let Some(page) = st.document.pages.get_mut(page_idx) else {
                return;
            };
            // Auto-reidratazione difensiva se l'indice spaziale è vuoto ma ci sono elementi
            if page.spatial_index.is_empty() && !page.items.is_empty() {
                page.rebuild_spatial_index();
            }

            // 1. Pre-filtraggio R*-Tree dell'inviluppo della gomma in O(log N + K) con padding per spessore tratto
            let query_pad = 8.0;
            let min_x = doc_pt.0 - radius - query_pad;
            let min_y = doc_pt.1 - radius - query_pad;
            let max_x = doc_pt.0 + radius + query_pad;
            let max_y = doc_pt.1 + radius + query_pad;

            let candidates = page
                .spatial_index
                .locate_in_envelope(min_x, min_y, max_x, max_y);
            if candidates.is_empty() {
                return;
            }

            // 2. Controllo geometrico puntuale dettagliato ESCLUSIVAMENTE sui candidati (K << N):
            // niente scansione lineare di page.items né HashSet per chiamata (AC-27).
            page_id = page.id;
            let mut fallback_map: Option<HashMap<ItemId, usize>> = None;

            match eraser_mode {
                EraserMode::WholeStroke => {
                    for spatial_item in &candidates {
                        if let Some(item) =
                            resolve_spatial_item(page, spatial_item, &mut fallback_map)
                        {
                            if let ItemKind::Stroke(ref s) = item.kind {
                                if s.intersects_point(doc_pt, radius) {
                                    erased.push(item.clone());
                                }
                            }
                        }
                    }
                }
                EraserMode::Segment => {
                    for spatial_item in &candidates {
                        let Some(item) =
                            resolve_spatial_item(page, spatial_item, &mut fallback_map)
                        else {
                            continue;
                        };
                        let ItemKind::Stroke(ref s) = item.kind else {
                            continue;
                        };
                        let stroke_half_w =
                            (s.points.iter().map(|p| p.width).fold(0.0_f64, f64::max) / 2.0)
                                .max(s.style.base_width / 2.0);
                        let eff_cut_radius = radius + stroke_half_w;

                        // Verifica se il cerchio della gomma interseca la linea mediana (anche curvata)
                        // o include un estremo del tratto, prevenendo tagli accidentali da halo grazing.
                        let r_sq = radius * radius;
                        let any_pt_inside = s.points.iter().any(|p| {
                            let dx = p.x - doc_pt.0;
                            let dy = p.y - doc_pt.1;
                            dx * dx + dy * dy <= r_sq
                        });

                        let hits_centerline = if any_pt_inside {
                            true
                        } else {
                            let segs = s.bezier_segments();
                            if !segs.is_empty() {
                                segs.iter().any(|seg| {
                                    !uninote_stroke::slice::find_bezier_circle_intersections(
                                        seg, doc_pt, radius,
                                    )
                                    .is_empty()
                                })
                            } else {
                                s.intersects_centerline(doc_pt, radius)
                            }
                        };

                        if hits_centerline {
                            let fragments = s.slice_with_circle(doc_pt, eff_cut_radius);
                            let is_unchanged = fragments.len() == 1
                                && fragments[0].id == s.id
                                && fragments[0].points.len() == s.points.len()
                                && fragments[0].points.iter().zip(&s.points).all(|(p1, p2)| {
                                    (p1.x - p2.x).abs() < 1e-4 && (p1.y - p2.y).abs() < 1e-4
                                });
                            if !is_unchanged {
                                to_slice.push((item.clone(), fragments));
                            }
                        }
                    }
                }
            }
        }

        match eraser_mode {
            EraserMode::WholeStroke => {
                // 3. Esecuzione comando atomico EraseItems (aggiorna history, document e spatial_index)
                if !erased.is_empty() {
                    st.history.execute(
                        DocCommand::EraseItems {
                            page_id,
                            erased_items: erased,
                        },
                        &mut st.document,
                    );
                    if !st.history.is_batch_active() {
                        st.persist_changes();
                    }
                }
            }
            EraserMode::Segment => {
                if !to_slice.is_empty() {
                    // Alloca tutti gli ItemId dei frammenti PRIMA di eseguire i comandi:
                    // la cache per revisione di alloc_item_id evita scansioni O(N) ripetute.
                    let mut commands = Vec::with_capacity(to_slice.len());
                    for (orig_item, fragments) in to_slice {
                        let mut new_items = Vec::with_capacity(fragments.len());
                        for mut frag in fragments {
                            let new_id = st.alloc_item_id();
                            frag.id = new_id;
                            new_items.push(Item {
                                id: new_id,
                                z_index: orig_item.z_index,
                                kind: ItemKind::Stroke(frag),
                            });
                        }
                        commands.push(DocCommand::SliceStroke {
                            page_id,
                            original_stroke: orig_item,
                            new_strokes: new_items,
                        });
                    }
                    for cmd in commands {
                        st.history.execute(cmd, &mut st.document);
                    }
                    if !st.history.is_batch_active() {
                        st.persist_changes();
                    }
                }
            }
        }
    }
    /// Salva un tratto appena completato nella pagina corrispondente del documento.
    fn commit_finished_stroke(st: &mut CanvasState, stroke: Stroke) {
        let tool = st.active_builder_tool.take().unwrap_or(st.active_tool);
        Self::commit_finished_stroke_with_tool(st, stroke, tool);
    }

    /// Variante con strumento di partenza esplicito (AC-14) e z-index massimo + 1 (AC-09).
    fn commit_finished_stroke_with_tool(
        st: &mut CanvasState,
        mut stroke: Stroke,
        tool: ActiveTool,
    ) {
        if stroke.points.is_empty() || st.document.pages.is_empty() {
            return;
        }

        if tool == ActiveTool::Line {
            if let Some(snapped) = uninote_stroke::shape::snap_line_orthogonal(&stroke) {
                stroke = snapped;
            }
        } else if tool == ActiveTool::Shapes {
            if let Some(recognized) = uninote_stroke::shape::recognize_shape(&stroke) {
                stroke = recognized;
            }
        }

        let first_pt = &stroke.points[0];
        let page_idx = if st.document.format == DocumentFormat::Whiteboard {
            0
        } else {
            st.document.find_page_index_at_y(first_pt.y).unwrap_or(0)
        };
        let page_id = st.document.pages[page_idx].id;
        let max_z = st.document.pages[page_idx]
            .items
            .iter()
            .map(|it| it.z_index)
            .max()
            .unwrap_or(0);
        let desired_z = max_z.saturating_add(1);
        // AddStroke di core assegna items.len()+1: dopo cancellazioni può collidere o
        // finire sotto item con z maggiore. Allochiamo l'id e correggiamo lo z in un
        // unico Batch atomico quando necessario (AC-09).
        let old_z = st.document.pages[page_idx].items.len() as u64 + 1;
        let new_id = st.alloc_item_id();
        let add_cmd = DocCommand::AddStroke {
            page_id,
            stroke,
            item_id: Some(new_id),
        };
        let cmd = if old_z != desired_z {
            DocCommand::Batch {
                commands: vec![
                    add_cmd,
                    DocCommand::ReorderItemsZIndex {
                        page_id,
                        changes: vec![(new_id, old_z, desired_z)],
                    },
                ],
            }
        } else {
            add_cmd
        };
        st.history.execute(cmd, &mut st.document);
        st.persist_changes();
    }

    pub fn draw_whiteboard_background(
        cr: &gtk4::cairo::Context,
        width: f64,
        height: f64,
        vp: &Viewport,
        spec: DynamicGridSpec,
        bg: &PageBackground,
        is_dark: bool,
    ) {
        if !width.is_finite()
            || !height.is_finite()
            || width <= 0.0
            || height <= 0.0
            || !vp.zoom.is_finite()
            || vp.zoom <= 0.0
            || !vp.offset_x.is_finite()
            || !vp.offset_y.is_finite()
        {
            return;
        }
        let step_pt = if spec.step_pt.is_finite() && spec.step_pt > 0.0 {
            spec.step_pt
        } else {
            20.0
        };
        let major_step_pt = if spec.major_step_pt.is_finite() && spec.major_step_pt > 0.0 {
            spec.major_step_pt.max(step_pt)
        } else {
            step_pt
        };
        let alpha = if spec.alpha.is_finite() {
            spec.alpha.clamp(0.0, 1.0)
        } else {
            0.25
        };
        let clamp_range = |start: i64, end: i64| -> (i64, i64) {
            if end < start {
                return (0, -1);
            }
            let max_offset = MAX_BACKGROUND_LINES.saturating_sub(1) as i64;
            if end.saturating_sub(start) > max_offset {
                (start, start.saturating_add(max_offset))
            } else {
                (start, end)
            }
        };

        // 1. Desktop background flood fill
        if is_dark {
            cr.set_source_rgb(0.039, 0.082, 0.102); // #0A151A Dark OLED
        } else {
            cr.set_source_rgb(0.975, 0.978, 0.980); // #F8F9FA Natural Crisp White
        }
        let _ = cr.paint();

        // Palette cromatiche DMS per la griglia
        let (grid_r, grid_g, grid_b) = if is_dark {
            (0.475, 0.851, 0.647) // #79D8A5 Verde menta DMS
        } else {
            (0.350, 0.520, 0.650) // Ciano-ardesia soft DMS
        };

        let doc_left = -vp.offset_x / vp.zoom;
        let doc_top = -vp.offset_y / vp.zoom;
        let doc_right = (width - vp.offset_x) / vp.zoom;
        let doc_bottom = (height - vp.offset_y) / vp.zoom;

        let (start_col, end_col) = clamp_range(
            (doc_left / step_pt).floor() as i64,
            (doc_right / step_pt).ceil() as i64,
        );
        let (start_row, end_row) = clamp_range(
            (doc_top / step_pt).floor() as i64,
            (doc_bottom / step_pt).ceil() as i64,
        );

        match bg {
            PageBackground::Blank => {
                // Sfondo vuoto pulito senza artefatti o griglia
            }
            PageBackground::PdfPage { .. } => {
                // Sfondo per PDF
            }
            PageBackground::Grid { .. } => {
                // Linee di griglia minori
                cr.set_source_rgba(grid_r, grid_g, grid_b, alpha * 0.45);
                cr.set_line_width(0.7);

                for col in start_col..=end_col {
                    let sx = (col as f64 * step_pt) * vp.zoom + vp.offset_x;
                    cr.move_to(sx, 0.0);
                    cr.line_to(sx, height);
                }
                for row in start_row..=end_row {
                    let sy = (row as f64 * step_pt) * vp.zoom + vp.offset_y;
                    cr.move_to(0.0, sy);
                    cr.line_to(width, sy);
                }
                let _ = cr.stroke();

                // Linee di griglia maggiori (major_step_pt)
                let major_step = major_step_pt;
                let (major_start_col, major_end_col) = clamp_range(
                    (doc_left / major_step).floor() as i64,
                    (doc_right / major_step).ceil() as i64,
                );
                let (major_start_row, major_end_row) = clamp_range(
                    (doc_top / major_step).floor() as i64,
                    (doc_bottom / major_step).ceil() as i64,
                );

                cr.set_source_rgba(grid_r, grid_g, grid_b, (alpha * 0.9).min(0.50));
                cr.set_line_width(1.0);

                for col in major_start_col..=major_end_col {
                    let sx = (col as f64 * major_step) * vp.zoom + vp.offset_x;
                    cr.move_to(sx, 0.0);
                    cr.line_to(sx, height);
                }
                for row in major_start_row..=major_end_row {
                    let sy = (row as f64 * major_step) * vp.zoom + vp.offset_y;
                    cr.move_to(0.0, sy);
                    cr.line_to(width, sy);
                }
                let _ = cr.stroke();

                // Assi cartesiani principali di origine X = 0 e Y = 0 (se visibili a schermo)
                let origin_x = vp.offset_x;
                let origin_y = vp.offset_y;

                if origin_x >= 0.0 && origin_x <= width {
                    if is_dark {
                        cr.set_source_rgba(0.427, 0.824, 1.0, 0.45); // Ciano elettrico DMS per asse Y
                    } else {
                        cr.set_source_rgba(0.20, 0.45, 0.70, 0.45);
                    }
                    cr.set_line_width(1.2);
                    cr.move_to(origin_x, 0.0);
                    cr.line_to(origin_x, height);
                    let _ = cr.stroke();
                }

                if origin_y >= 0.0 && origin_y <= height {
                    if is_dark {
                        cr.set_source_rgba(0.427, 0.824, 1.0, 0.45); // Ciano elettrico DMS per asse X
                    } else {
                        cr.set_source_rgba(0.20, 0.45, 0.70, 0.45);
                    }
                    cr.set_line_width(1.2);
                    cr.move_to(0.0, origin_y);
                    cr.line_to(width, origin_y);
                    let _ = cr.stroke();
                }
            }
            PageBackground::Ruled { line_spacing, .. } => {
                let spacing = if *line_spacing > 5.0 {
                    PageBackground::safe_line_spacing(*line_spacing)
                } else {
                    step_pt
                };
                let (r_start, r_end) = clamp_range(
                    (doc_top / spacing).floor() as i64,
                    (doc_bottom / spacing).ceil() as i64,
                );

                cr.set_source_rgba(grid_r, grid_g, grid_b, alpha * 0.55);
                cr.set_line_width(0.8);

                for row in r_start..=r_end {
                    let sy = (row as f64 * spacing) * vp.zoom + vp.offset_y;
                    cr.move_to(0.0, sy);
                    cr.line_to(width, sy);
                }
                let _ = cr.stroke();

                // Margine verticale di riferimento all'asse X = 0 (se visibile)
                let origin_x = vp.offset_x;
                if origin_x >= 0.0 && origin_x <= width {
                    if is_dark {
                        cr.set_source_rgba(1.0, 0.706, 0.670, 0.40); // Corallo DMS
                    } else {
                        cr.set_source_rgba(0.88, 0.35, 0.35, 0.40);
                    }
                    cr.set_line_width(1.0);
                    cr.move_to(origin_x, 0.0);
                    cr.line_to(origin_x, height);
                    let _ = cr.stroke();
                }
            }
        }
    }

    /// Tenta di aggiornare l'anteprima di reflow del testo durante il drag di una maniglia.
    ///
    /// Ritorna `true` solo se la maniglia ridimensiona la larghezza e la selezione contiene
    /// esattamente un item di tipo `Text`; in tal caso aggiorna `selection.text_resize`
    /// (anteprima live) e `selection.bbox`, azzerando i fattori di scala di matrice.
    fn update_text_resize_preview(
        st: &mut CanvasState,
        handle: HandleId,
        doc_pt: (f64, f64),
    ) -> bool {
        if !handle_resizes_text_width(handle) || !doc_pt.0.is_finite() || !doc_pt.1.is_finite() {
            return false;
        }

        let (page_index, item_id) = match (
            st.selection.page_index,
            st.selection.selected_ids.as_slice(),
        ) {
            (Some(index), [id]) => (index, *id),
            _ => return false,
        };

        let (raw_text, font_size, is_underlay, old_bbox) = {
            let Some(page) = st.document.pages.get(page_index) else {
                return false;
            };
            let Some(item) = page.items.iter().find(|it| it.id == item_id) else {
                return false;
            };
            let ItemKind::Text(text) = &item.kind else {
                return false;
            };
            (
                text.raw_text.clone(),
                text.font_size,
                text.is_underlay(),
                text.bbox.normalized(),
            )
        };

        let text_layer = if is_underlay {
            TextLayer::Underlay
        } else {
            TextLayer::Normal
        };
        let Some(mut new_bbox) =
            compute_text_reflow_bbox(handle, &old_bbox, doc_pt, MIN_TEXT_BOX_WIDTH_PT, |width| {
                crate::markdown_renderer::measure_text_item_height_for_layer(
                    &raw_text, font_size, width, text_layer,
                )
            })
        else {
            return false;
        };
        new_bbox = new_bbox.normalized();
        if !new_bbox.min_x.is_finite()
            || !new_bbox.min_y.is_finite()
            || !new_bbox.max_x.is_finite()
            || !new_bbox.max_y.is_finite()
        {
            return false;
        }

        if is_underlay {
            // Clamp del bordo destro al margine destro della pagina reale, preservando
            // la larghezza minima.
            let page_rect = st
                .document
                .page_rect(page_index)
                .unwrap_or_else(|| Viewport::page_rect(page_index));
            let min_right = new_bbox.min_x + MIN_TEXT_BOX_WIDTH_PT;
            let max_right = (page_rect.x + page_rect.width - A4_MARGIN_PT).max(min_right);
            new_bbox.max_x = new_bbox.max_x.clamp(min_right, max_right);
        }

        st.selection.text_resize = Some(TextResizePreview {
            page_index,
            item_id,
            old_bbox,
            new_bbox,
        });
        st.selection.bbox = Some(new_bbox);
        st.selection.scale_factors = (1.0, 1.0);
        true
    }

    /// Committa il ridimensionamento testo in un unico `DocCommand::EditText` atomico.
    fn commit_text_resize_preview(st: &mut CanvasState, preview: TextResizePreview) {
        let Some(page) = st.document.pages.get(preview.page_index) else {
            return;
        };
        let page_id = page.id;
        let old_text = match page.items.iter().find(|it| it.id == preview.item_id) {
            Some(item) => match &item.kind {
                ItemKind::Text(text) => text.raw_text.clone(),
                _ => return,
            },
            None => return,
        };

        st.selection.bbox = Some(preview.new_bbox);
        if preview.old_bbox == preview.new_bbox {
            return;
        }

        let cmd = DocCommand::EditText {
            page_id,
            item_id: preview.item_id,
            old_text: old_text.clone(),
            new_text: old_text,
            old_bbox: preview.old_bbox,
            new_bbox: preview.new_bbox,
        };
        st.history.execute(cmd, &mut st.document);
        st.persist_changes();
    }

    /// Verifica se la selezione corrente contiene esattamente una casella di testo.
    fn selection_is_single_text(st: &CanvasState) -> bool {
        let (Some(page_index), [item_id]) = (
            st.selection.page_index,
            st.selection.selected_ids.as_slice(),
        ) else {
            return false;
        };
        st.document
            .pages
            .get(page_index)
            .and_then(|page| page.items.iter().find(|it| it.id == *item_id))
            .is_some_and(|it| matches!(it.kind, ItemKind::Text(_)))
    }

    /// Trova l'immagine topmost sotto il punto rispettando ordine z/layer e indice
    /// spaziale (AC-22/S13). Restituisce `None` se sopra l'immagine c'è un altro item.
    fn topmost_image_at(st: &CanvasState, doc_pt: (f64, f64)) -> Option<(usize, ItemId, Rect)> {
        if st.document.pages.is_empty() || !doc_pt.0.is_finite() || !doc_pt.1.is_finite() {
            return None;
        }
        let page_idx = if st.document.format == DocumentFormat::Whiteboard {
            0
        } else {
            st.document
                .find_page_index_at_y(doc_pt.1)
                .unwrap_or(0)
                .min(st.document.pages.len().saturating_sub(1))
        };
        let item = uninote_scene::pick_topmost_at(&st.document, page_idx, doc_pt)?;
        match &item.kind {
            ItemKind::Image(img) if img.bbox.normalized().contains_point(doc_pt.0, doc_pt.1) => {
                Some((page_idx, item.id, img.bbox.normalized()))
            }
            _ => None,
        }
    }

    /// Filtra dalla selezione gli item non selezionabili (segnatamente il testo Underlay,
    /// isolato nel layer di fondo) e ricalcola il bbox unione (AC-17).
    fn filter_selectable_selection(
        page: &uninote_core::model::Page,
        selected_ids: Vec<ItemId>,
    ) -> (Vec<ItemId>, Option<Rect>) {
        if selected_ids.is_empty() {
            return (Vec::new(), None);
        }
        let id_set: HashSet<ItemId> = selected_ids.into_iter().collect();
        let mut filtered_ids = Vec::new();
        let mut bbox: Option<Rect> = None;
        for item in &page.items {
            if !id_set.contains(&item.id) {
                continue;
            }
            if let ItemKind::Text(text) = &item.kind {
                if text.is_underlay() {
                    continue;
                }
            }
            filtered_ids.push(item.id);
            if let Some(item_bbox) = item.bounding_box() {
                bbox = Some(match bbox {
                    Some(existing) => existing.union(&item_bbox),
                    None => item_bbox,
                });
            }
        }
        (filtered_ids, bbox)
    }

    /// Gestisce l'inizio del contatto (Down) per lo strumento di selezione.
    pub fn handle_selection_down(st: &mut CanvasState, doc_pt: (f64, f64), is_shift: bool) {
        let hit_res = st.selection.hit_test(doc_pt, &st.viewport);
        match hit_res {
            SelectionHitTestResult::Handle(handle_id) => {
                // AC-18: per una singola casella di testo le maniglie mediane verticali
                // non sono trascinabili (l'altezza deriva dal reflow): ignorale.
                if Self::selection_is_single_text(st)
                    && matches!(handle_id, HandleId::TopMiddle | HandleId::BottomMiddle)
                {
                    return;
                }
                if let Some(ref bbox) = st.selection.bbox {
                    let (ox, oy) = handle_id.anchor_point(bbox);
                    st.selection.is_dragging = true;
                    st.selection.drag_kind = SelectionDragKind::ScaleHandle(handle_id);
                    st.selection.scale_anchor = (ox, oy);
                    st.selection.scale_factors = (1.0, 1.0);
                    st.selection.lock_aspect_ratio = !is_shift;
                    st.selection.drag_start_doc = Some(doc_pt);
                }
            }
            SelectionHitTestResult::Body => {
                st.selection.is_dragging = true;
                st.selection.drag_kind = SelectionDragKind::Translate;
                st.selection.drag_start_doc = Some(doc_pt);
                st.selection.drag_offset = (0.0, 0.0);
            }
            SelectionHitTestResult::None => {
                // S13: seleziona l'immagine topmost per `(layer, z_index, id)` tramite
                // indice spaziale, non l'ultima inserita in scansione lineare.
                let clicked_image = Self::topmost_image_at(st, doc_pt);

                if let Some((page_idx, img_id, img_bbox)) = clicked_image {
                    st.selection.clear();
                    st.selection.page_index = Some(page_idx);
                    st.selection.selected_ids = vec![img_id];
                    st.selection.bbox = Some(img_bbox);
                    st.selection.is_dragging = true;
                    st.selection.drag_kind = SelectionDragKind::Translate;
                    st.selection.drag_start_doc = Some(doc_pt);
                    st.selection.drag_offset = (0.0, 0.0);
                } else {
                    st.selection.clear();
                    match st.selection.mode {
                        SelectionMode::Lasso => {
                            st.selection.active_lasso.push(doc_pt);
                        }
                        SelectionMode::Rectangle => {
                            st.selection.active_rect_start = Some(doc_pt);
                            st.selection.active_rect_current = Some(doc_pt);
                        }
                    }
                }
            }
        }
    }

    /// Gestisce il movimento del contatto (Motion / Drag Update) per lo strumento di selezione.
    pub fn handle_selection_motion(
        st: &mut CanvasState,
        doc_pt: (f64, f64),
        is_shift: bool,
    ) -> bool {
        if st.selection.is_dragging {
            match st.selection.drag_kind {
                SelectionDragKind::Translate => {
                    if let Some(start) = st.selection.drag_start_doc {
                        st.selection.drag_offset = (doc_pt.0 - start.0, doc_pt.1 - start.1);
                    }
                }
                SelectionDragKind::ScaleHandle(handle) => {
                    // Ridimensionamento con reflow dinamico per una singola casella di testo:
                    // niente deformazione di matrice, altezza ricalcolata da Pango.
                    if Self::update_text_resize_preview(st, handle, doc_pt) {
                        // anteprima reflow aggiornata
                    } else if Self::selection_is_single_text(st)
                        && matches!(handle, HandleId::TopMiddle | HandleId::BottomMiddle)
                    {
                        // AC-18: maniglia verticale su testo singolo ignorata (niente scala matrice).
                        st.selection.scale_factors = (1.0, 1.0);
                    } else if let Some(ref bbox) = st.selection.bbox {
                        st.selection.lock_aspect_ratio = !is_shift;
                        let (anchor, factors) = SelectionState::compute_scale_factors(
                            handle,
                            bbox,
                            doc_pt,
                            st.selection.lock_aspect_ratio,
                        );
                        st.selection.scale_anchor = anchor;
                        st.selection.scale_factors = factors;
                    }
                }
                SelectionDragKind::None => {}
            }
            true
        } else if st.selection.is_selecting() {
            match st.selection.mode {
                SelectionMode::Lasso => {
                    st.selection.active_lasso.push(doc_pt);
                }
                SelectionMode::Rectangle => {
                    st.selection.active_rect_current = Some(doc_pt);
                }
            }
            true
        } else {
            false
        }
    }

    /// Gestisce il rilascio del contatto (Up / Drag End) per lo strumento di selezione.
    pub fn handle_selection_up(st: &mut CanvasState) {
        // Commit prioritario del reflow testo (una sola EditText atomica, nessuna scala).
        if let Some(preview) = st.selection.text_resize.take() {
            st.selection.is_dragging = false;
            st.selection.drag_kind = SelectionDragKind::None;
            st.selection.drag_start_doc = None;
            st.selection.scale_factors = (1.0, 1.0);
            Self::commit_text_resize_preview(st, preview);
            return;
        }

        if st.selection.is_dragging {
            match st.selection.drag_kind {
                SelectionDragKind::Translate => {
                    let (dx, dy) = st.selection.drag_offset;
                    st.selection.is_dragging = false;
                    st.selection.drag_kind = SelectionDragKind::None;
                    st.selection.drag_start_doc = None;
                    st.selection.drag_offset = (0.0, 0.0);

                    if (dx.abs() > 0.001 || dy.abs() > 0.001)
                        && !st.selection.selected_ids.is_empty()
                    {
                        if let Some(page_idx) = st.selection.page_index {
                            if let Some(page) = st.document.pages.get(page_idx) {
                                let page_id = page.id;
                                let item_ids = st.selection.selected_ids.clone();
                                let cmd = DocCommand::MoveItems {
                                    page_id,
                                    item_ids,
                                    delta_x: dx,
                                    delta_y: dy,
                                };
                                st.history.execute(cmd, &mut st.document);
                                st.persist_changes();
                                if let Some(bbox) = st.selection.bbox.as_mut() {
                                    *bbox = bbox.translate(dx, dy);
                                }
                            }
                        }
                    }
                }
                SelectionDragKind::ScaleHandle(_handle) => {
                    let (ox, oy) = st.selection.scale_anchor;
                    let (sx, sy) = st.selection.scale_factors;
                    st.selection.is_dragging = false;
                    st.selection.drag_kind = SelectionDragKind::None;
                    st.selection.drag_start_doc = None;
                    st.selection.scale_factors = (1.0, 1.0);

                    if ((sx - 1.0).abs() > 0.001 || (sy - 1.0).abs() > 0.001)
                        && !st.selection.selected_ids.is_empty()
                    {
                        if let Some(page_idx) = st.selection.page_index {
                            if let Some(page) = st.document.pages.get(page_idx) {
                                let page_id = page.id;
                                let item_ids = st.selection.selected_ids.clone();
                                let cmd = DocCommand::TransformItems {
                                    page_id,
                                    item_ids,
                                    origin_x: ox,
                                    origin_y: oy,
                                    scale_x: sx,
                                    scale_y: sy,
                                    rotation_rad: 0.0,
                                };
                                st.history.execute(cmd, &mut st.document);
                                st.persist_changes();
                                if let Some(bbox) = st.selection.bbox.as_mut() {
                                    *bbox = Rect::new(
                                        ox + (bbox.min_x - ox) * sx,
                                        oy + (bbox.min_y - oy) * sy,
                                        ox + (bbox.max_x - ox) * sx,
                                        oy + (bbox.max_y - oy) * sy,
                                    )
                                    .normalized();
                                }
                            }
                        }
                    }
                }
                SelectionDragKind::None => {
                    st.selection.is_dragging = false;
                }
            }
        } else if st.selection.is_selecting() {
            Self::finalize_selection_gesture(st);
        }
    }

    /// Conclude il gesto di selezione poligonale o rettangolare e rileva i tratti selezionati.
    pub fn finalize_selection_gesture(st: &mut CanvasState) {
        if st.document.pages.is_empty() {
            st.selection.clear();
            return;
        }

        match st.selection.mode {
            SelectionMode::Lasso => {
                let poly = std::mem::take(&mut st.selection.active_lasso);
                if poly.len() < 3 {
                    st.selection.clear();
                    return;
                }

                let min_y = poly.iter().map(|p| p.1).fold(f64::INFINITY, f64::min);
                let max_y = poly.iter().map(|p| p.1).fold(f64::NEG_INFINITY, f64::max);
                let center_y = (min_y + max_y) / 2.0;

                let page_idx = if st.document.format == DocumentFormat::Whiteboard {
                    0
                } else {
                    st.document
                        .find_page_index_at_y(center_y)
                        .unwrap_or(0)
                        .min(st.document.pages.len().saturating_sub(1))
                };
                let page = &st.document.pages[page_idx];

                let (raw_ids, _) = crate::selection::AppSelectionEngine::select_lasso(page, &poly);
                let (selected_ids, bbox) = Self::filter_selectable_selection(page, raw_ids);
                if !selected_ids.is_empty() {
                    st.selection.page_index = Some(page_idx);
                    st.selection.selected_ids = selected_ids;
                    st.selection.bbox = bbox;
                } else {
                    st.selection.clear();
                }
            }
            SelectionMode::Rectangle => {
                let start = st.selection.active_rect_start.take();
                let current = st.selection.active_rect_current.take();
                let (p1, p2) = match (start, current) {
                    (Some(a), Some(b)) => (a, b),
                    _ => {
                        st.selection.clear();
                        return;
                    }
                };

                let rect = Rect::new(p1.0, p1.1, p2.0, p2.1).normalized();
                if rect.width() < 2.0 && rect.height() < 2.0 {
                    st.selection.clear();
                    return;
                }

                let center_y = (rect.min_y + rect.max_y) / 2.0;
                let page_idx = if st.document.format == DocumentFormat::Whiteboard {
                    0
                } else {
                    st.document
                        .find_page_index_at_y(center_y)
                        .unwrap_or(0)
                        .min(st.document.pages.len().saturating_sub(1))
                };
                let page = &st.document.pages[page_idx];

                let (raw_ids, _) = crate::selection::AppSelectionEngine::select_rect(page, &rect);
                let (selected_ids, bbox) = Self::filter_selectable_selection(page, raw_ids);
                if !selected_ids.is_empty() {
                    st.selection.page_index = Some(page_idx);
                    st.selection.selected_ids = selected_ids;
                    st.selection.bbox = bbox;
                } else {
                    st.selection.clear();
                }
            }
        }
    }

    /// Elimina in blocco gli elementi attualmente selezionati tramite DocCommand::EraseItems.
    pub fn delete_selected_items(st: &mut CanvasState) -> bool {
        if !st.selection.has_selection() {
            return false;
        }

        let page_idx = match st.selection.page_index {
            Some(idx) => idx,
            None => return false,
        };

        let page = match st.document.pages.get_mut(page_idx) {
            Some(p) => p,
            None => return false,
        };

        let page_id = page.id;
        let id_set: std::collections::HashSet<ItemId> =
            st.selection.selected_ids.iter().copied().collect();
        let erased: Vec<uninote_core::model::Item> = page
            .items
            .iter()
            .filter(|it| id_set.contains(&it.id))
            .cloned()
            .collect();

        if !erased.is_empty() {
            st.history.execute(
                DocCommand::EraseItems {
                    page_id,
                    erased_items: erased,
                },
                &mut st.document,
            );
            st.persist_changes();
            st.selection.clear();
            true
        } else {
            false
        }
    }

    /// Disegna l'overlay visivo della selezione (traccia lazo, rubber band, bbox tratteggiato #6DD2FF con maniglia).
    fn draw_selection_overlay(
        cr: &gtk4::cairo::Context,
        selection: &SelectionState,
        vp: &Viewport,
        is_dark: bool,
    ) {
        let cyan = if is_dark {
            (0.427, 0.824, 1.0) // #6DD2FF UniNote Electric Cyan
        } else {
            (0.0, 0.40, 0.545) // #00668B WCAG AA 6.2:1 contrast su carta chiara
        };

        // 1. Traccia attiva durante il disegno del gesto
        if selection.is_selecting() {
            match selection.mode {
                SelectionMode::Lasso => {
                    if selection.active_lasso.len() >= 2 {
                        let _ = cr.save();
                        cr.set_source_rgba(cyan.0, cyan.1, cyan.2, 0.85);
                        cr.set_line_width(1.5);
                        cr.set_dash(&[5.0, 4.0], 0.0);

                        let first = vp.document_to_screen(selection.active_lasso[0]);
                        cr.move_to(first.0, first.1);
                        for &pt in &selection.active_lasso[1..] {
                            let (sx, sy) = vp.document_to_screen(pt);
                            cr.line_to(sx, sy);
                        }
                        let _ = cr.stroke_preserve();

                        cr.set_source_rgba(cyan.0, cyan.1, cyan.2, 0.06);
                        let _ = cr.fill();
                        let _ = cr.restore();
                    }
                }
                SelectionMode::Rectangle => {
                    if let (Some(start), Some(curr)) =
                        (selection.active_rect_start, selection.active_rect_current)
                    {
                        let r = Rect::new(start.0, start.1, curr.0, curr.1).normalized();
                        let (s_min_x, s_min_y) = vp.document_to_screen((r.min_x, r.min_y));
                        let (s_max_x, s_max_y) = vp.document_to_screen((r.max_x, r.max_y));
                        let sw = s_max_x - s_min_x;
                        let sh = s_max_y - s_min_y;

                        let _ = cr.save();
                        cr.set_source_rgba(cyan.0, cyan.1, cyan.2, 0.08);
                        cr.rectangle(s_min_x, s_min_y, sw, sh);
                        let _ = cr.fill();

                        cr.set_source_rgba(cyan.0, cyan.1, cyan.2, 0.90);
                        cr.set_line_width(1.5);
                        cr.set_dash(&[6.0, 4.0], 0.0);
                        cr.rectangle(s_min_x, s_min_y, sw, sh);
                        let _ = cr.stroke();
                        let _ = cr.restore();
                    }
                }
            }
        }

        // 2. Bounding box e 8 maniglie perimetrali DMS
        if let Some(ref base_bbox) = selection.bbox {
            // Calcola l'AABB live trasformato durante il drag
            let live_bbox = match selection.drag_kind {
                SelectionDragKind::Translate => {
                    base_bbox.translate(selection.drag_offset.0, selection.drag_offset.1)
                }
                SelectionDragKind::ScaleHandle(_) => {
                    let (ox, oy) = selection.scale_anchor;
                    let (sx, sy) = selection.scale_factors;
                    Rect::new(
                        ox + (base_bbox.min_x - ox) * sx,
                        oy + (base_bbox.min_y - oy) * sy,
                        ox + (base_bbox.max_x - ox) * sx,
                        oy + (base_bbox.max_y - oy) * sy,
                    )
                    .normalized()
                }
                SelectionDragKind::None => *base_bbox,
            };

            let (s_min_x, s_min_y) = vp.document_to_screen((live_bbox.min_x, live_bbox.min_y));
            let (s_max_x, s_max_y) = vp.document_to_screen((live_bbox.max_x, live_bbox.max_y));
            let sw = (s_max_x - s_min_x).max(1.0);
            let sh = (s_max_y - s_min_y).max(1.0);

            let _ = cr.save();

            // 2.1 Riempimento ciano trasparente
            cr.set_source_rgba(cyan.0, cyan.1, cyan.2, 0.05);
            cr.rectangle(s_min_x, s_min_y, sw, sh);
            let _ = cr.fill();

            // 2.2 Bordo tratteggiato Electric Cyan
            cr.set_source_rgba(cyan.0, cyan.1, cyan.2, 0.95);
            cr.set_line_width(1.8);
            cr.set_dash(&[6.0, 4.0], 0.0);
            cr.rectangle(s_min_x, s_min_y, sw, sh);
            let _ = cr.stroke();
            cr.set_dash(&[], 0.0);

            // 2.3 Grip centrale per la presa di spostamento
            let center_x = s_min_x + sw / 2.0;
            let center_y = s_min_y + sh / 2.0;
            let grip_r = 7.5;

            cr.set_source_rgba(0.0, 0.0, 0.0, 0.28);
            cr.arc(
                center_x,
                center_y + 1.0,
                grip_r + 1.0,
                0.0,
                2.0 * std::f64::consts::PI,
            );
            let _ = cr.fill();

            cr.set_source_rgb(cyan.0, cyan.1, cyan.2);
            cr.arc(center_x, center_y, grip_r, 0.0, 2.0 * std::f64::consts::PI);
            let _ = cr.fill();

            if is_dark {
                cr.set_source_rgb(0.039, 0.082, 0.102);
            } else {
                cr.set_source_rgb(1.0, 1.0, 1.0);
            }
            cr.set_line_width(2.0);
            cr.arc(center_x, center_y, grip_r, 0.0, 2.0 * std::f64::consts::PI);
            let _ = cr.stroke();

            cr.arc(center_x, center_y, 2.2, 0.0, 2.0 * std::f64::consts::PI);
            let _ = cr.fill();

            // 2.4 Le 4 Maniglie d'Angolo (Nodi Circolari DMS con Pinpoint)
            let corner_radius = 5.5;
            let corners = [
                (s_min_x, s_min_y),
                (s_max_x, s_min_y),
                (s_max_x, s_max_y),
                (s_min_x, s_max_y),
            ];

            for (cx, cy) in corners {
                // Ombra sottile
                cr.set_source_rgba(0.0, 0.0, 0.0, 0.30);
                cr.arc(
                    cx,
                    cy + 1.0,
                    corner_radius + 0.8,
                    0.0,
                    2.0 * std::f64::consts::PI,
                );
                let _ = cr.fill();

                // Riempimento a contrasto
                if is_dark {
                    cr.set_source_rgb(0.92, 0.95, 0.98);
                } else {
                    cr.set_source_rgb(1.0, 1.0, 1.0);
                }
                cr.arc(cx, cy, corner_radius, 0.0, 2.0 * std::f64::consts::PI);
                let _ = cr.fill();

                // Anello Electric Cyan
                cr.set_source_rgb(cyan.0, cyan.1, cyan.2);
                cr.set_line_width(1.8);
                cr.arc(cx, cy, corner_radius, 0.0, 2.0 * std::f64::consts::PI);
                let _ = cr.stroke();

                // Punto centrale
                cr.arc(cx, cy, 1.5, 0.0, 2.0 * std::f64::consts::PI);
                let _ = cr.fill();
            }

            // 2.5 I 4 Punti Mediani (Pillole Arrotondate DMS) se lo spazio è >= 32 px
            if sw >= 32.0 && sh >= 32.0 {
                let mid_x = s_min_x + sw / 2.0;
                let mid_y = s_min_y + sh / 2.0;

                // Pillola orizzontale (Top e Bottom): 14x6 px
                draw_dms_pill(cr, mid_x, s_min_y, 14.0, 6.0, cyan, is_dark);
                draw_dms_pill(cr, mid_x, s_max_y, 14.0, 6.0, cyan, is_dark);

                // Pillola verticale (Left e Right): 6x14 px
                draw_dms_pill(cr, s_min_x, mid_y, 6.0, 14.0, cyan, is_dark);
                draw_dms_pill(cr, s_max_x, mid_y, 6.0, 14.0, cyan, is_dark);
            }

            let _ = cr.restore();
        }
    }

    /// Disegna l'indicatore circolare semitrasparente che segue il puntatore della gomma.
    pub fn draw_eraser_indicator(
        cr: &gtk4::cairo::Context,
        screen_x: f64,
        screen_y: f64,
        radius: f64,
        is_dark: bool,
    ) {
        if !radius.is_finite() || radius <= 0.0 || !screen_x.is_finite() || !screen_y.is_finite() {
            return;
        }

        let _ = cr.save();
        cr.new_path();
        cr.set_dash(&[], 0.0);
        cr.arc(screen_x, screen_y, radius, 0.0, 2.0 * std::f64::consts::PI);

        if is_dark {
            // Tema scuro: campitura ciano DMS delicata con perimetro netto brillante
            cr.set_source_rgba(0.427, 0.824, 1.0, 0.12);
            let _ = cr.fill_preserve();
            cr.set_source_rgba(0.427, 0.824, 1.0, 0.85);
            cr.set_line_width(1.5);
            let _ = cr.stroke();
        } else {
            // Tema chiaro: campitura neutra ombreggiata con perimetro scuro ad alto contrasto
            cr.set_source_rgba(0.15, 0.18, 0.22, 0.08);
            let _ = cr.fill_preserve();
            cr.set_source_rgba(0.15, 0.18, 0.22, 0.70);
            cr.set_line_width(1.5);
            let _ = cr.stroke();
        }

        let _ = cr.restore();
    }

    /// Attiva il tick callback a 60/120 Hz solo fintanto che ci sono punti laser da dissolvere o lo strumento è attivo.
    pub fn ensure_laser_tick_active(&self) {
        let mut st = self.state.borrow_mut();
        if st.laser_tick_active {
            return;
        }
        st.laser_tick_active = true;

        let state_clone = self.state.clone();
        let app_start = self.app_start;
        let area = self.area.clone();

        self.area.add_tick_callback(move |_widget, _frame_clock| {
            let mut st = state_clone.borrow_mut();
            let now_ns = app_start.elapsed().as_nanos() as u64;
            const LIFESPAN_NS: u64 = 1_200_000_000;

            // Pruning dei punti laser la cui durata ha superato 1.2s
            st.laser_trail
                .points
                .retain(|p| now_ns.saturating_sub(p.timestamp_ns) < LIFESPAN_NS);

            if st.laser_trail.points.is_empty() && !st.laser_trail.is_active {
                st.laser_tick_active = false;
                area.queue_draw();
                return glib::ControlFlow::Break;
            }

            area.queue_draw();
            glib::ControlFlow::Continue
        });
    }

    /// Disegna la scia volatile del puntatore laser con effetto neon glow a passate separate e spline Catmull-Rom continua.
    pub fn draw_laser_trail(
        cr: &gtk4::cairo::Context,
        trail: &LaserTrail,
        now_ns: u64,
        zoom: f64,
        base_laser_width: f64,
    ) {
        let mut scratch = Vec::new();
        Self::draw_laser_trail_with_scratch(
            cr,
            trail,
            now_ns,
            zoom,
            base_laser_width,
            &mut scratch,
        );
    }

    /// Variante che riusa il buffer scratch fornito dal chiamante (zero allocazioni per frame).
    pub fn draw_laser_trail_with_scratch(
        cr: &gtk4::cairo::Context,
        trail: &LaserTrail,
        now_ns: u64,
        zoom: f64,
        base_laser_width: f64,
        segs: &mut Vec<LaserBezierSeg>,
    ) {
        if trail.points.is_empty() {
            return;
        }

        const LIFESPAN_NS: u64 = 1_200_000_000;
        // Salta in O(log P) i punti già scaduti: la scia è ordinata per timestamp crescente.
        let start_idx = match now_ns.checked_sub(LIFESPAN_NS) {
            Some(cutoff) => trail.points.partition_point(|p| p.timestamp_ns <= cutoff),
            None => 0,
        };
        let points = &trail.points[start_idx..];
        let n = points.len();
        if n == 0 {
            return;
        }

        let core_width = (base_laser_width / zoom).clamp(1.2, 32.0);

        // 4 layer continui di diffusione ottica (Point Spread Function coerente):
        // Nessun filo sottile staccato o gradino brusco; il fascio è un raggio laser
        // compatto, potente, rosso fuoco brillante al centro e morbidamente diffuso all'esterno.
        let layers = [
            (core_width * 1.85, 1.0, 0.02, 0.05, 0.18),
            (core_width * 1.40, 1.0, 0.02, 0.05, 0.38),
            (core_width, 1.0, 0.04, 0.06, 0.88),
            (core_width * 0.65, 1.0, 0.20, 0.16, 0.96),
        ];

        if n == 1 {
            let p = &points[0];
            let age_ns = now_ns.saturating_sub(p.timestamp_ns);
            if age_ns < LIFESPAN_NS {
                let alpha = (1.0 - (age_ns as f64 / LIFESPAN_NS as f64)).clamp(0.0, 1.0);
                let _ = cr.save();
                for &(w, r, g, b, alpha_mult) in &layers {
                    cr.set_source_rgba(r, g, b, alpha * alpha_mult);
                    cr.arc(p.x, p.y, w * 0.5, 0.0, 2.0 * std::f64::consts::PI);
                    let _ = cr.fill();
                }
                let _ = cr.restore();
            }
            return;
        }

        // Calcola in anticipo i punti di controllo di Bézier cubica centripeta per tutti i segmenti (continuità C^1 fluida)
        segs.clear();
        if segs.capacity() < n - 1 {
            segs.reserve(n - 1 - segs.capacity());
        }
        for i in 0..(n - 1) {
            let p_i = (points[i].x, points[i].y);
            let p_ip1 = (points[i + 1].x, points[i + 1].y);

            let age0 = now_ns.saturating_sub(points[i].timestamp_ns);
            let age1 = now_ns.saturating_sub(points[i + 1].timestamp_ns);
            let avg_age = (age0 + age1) / 2;

            if avg_age >= LIFESPAN_NS {
                continue;
            }

            let alpha = (1.0 - (avg_age as f64 / LIFESPAN_NS as f64)).clamp(0.0, 1.0);

            let p_prev = if i == 0 {
                (2.0 * p_i.0 - p_ip1.0, 2.0 * p_i.1 - p_ip1.1)
            } else {
                (points[i - 1].x, points[i - 1].y)
            };

            let p_next = if i + 1 == n - 1 {
                (2.0 * p_ip1.0 - p_i.0, 2.0 * p_ip1.1 - p_i.1)
            } else {
                (points[i + 2].x, points[i + 2].y)
            };

            let cp1 = (
                p_i.0 + (p_ip1.0 - p_prev.0) / 6.0,
                p_i.1 + (p_ip1.1 - p_prev.1) / 6.0,
            );
            let cp2 = (
                p_ip1.0 - (p_next.0 - p_i.0) / 6.0,
                p_ip1.1 - (p_next.1 - p_i.1) / 6.0,
            );

            segs.push(LaserBezierSeg {
                p0: p_i,
                cp1,
                cp2,
                p1: p_ip1,
                alpha,
            });
        }

        if segs.is_empty() {
            return;
        }

        let first_p0 = segs[0].p0;
        let first_alpha = segs[0].alpha;
        let last_p1 = segs.last().unwrap().p1;
        let last_alpha = segs.last().unwrap().alpha;

        let _ = cr.save();
        cr.set_line_cap(gtk4::cairo::LineCap::Butt);
        cr.set_line_join(gtk4::cairo::LineJoin::Round);

        for &(width, r, g, b, alpha_mult) in &layers {
            cr.set_line_width(width);
            for seg in segs.iter() {
                if seg.alpha <= 0.01 {
                    continue;
                }
                cr.set_source_rgba(r, g, b, seg.alpha * alpha_mult);
                cr.move_to(seg.p0.0, seg.p0.1);
                cr.curve_to(
                    seg.cp1.0, seg.cp1.1, seg.cp2.0, seg.cp2.1, seg.p1.0, seg.p1.1,
                );
                let _ = cr.stroke();
            }

            // Cap arrotondato naturale SOLO alla punta attiva dello stilo/laser
            let cap_radius = width * 0.5;
            cr.set_source_rgba(r, g, b, last_alpha * alpha_mult);
            cr.arc(
                last_p1.0,
                last_p1.1,
                cap_radius,
                0.0,
                2.0 * std::f64::consts::PI,
            );
            let _ = cr.fill();

            // Cap arrotondato alla coda solo se la coda è ancora visibile (non svanita)
            if first_alpha > 0.05 {
                cr.set_source_rgba(r, g, b, first_alpha * alpha_mult);
                cr.arc(
                    first_p0.0,
                    first_p0.1,
                    cap_radius,
                    0.0,
                    2.0 * std::f64::consts::PI,
                );
                let _ = cr.fill();
            }
        }

        let _ = cr.restore();
    }
}

/// Helper per il disegno di pillole/squircle arrotondati con Cairo.
fn draw_dms_pill(
    cr: &gtk4::cairo::Context,
    cx: f64,
    cy: f64,
    w: f64,
    h: f64,
    cyan: (f64, f64, f64),
    is_dark: bool,
) {
    let r = (w.min(h)) / 2.0;
    let x = cx - w / 2.0;
    let y = cy - h / 2.0;

    // Ombra
    cr.set_source_rgba(0.0, 0.0, 0.0, 0.25);
    draw_rounded_rect_path(cr, x, y + 1.0, w, h, r);
    let _ = cr.fill();

    // Riempimento
    if is_dark {
        cr.set_source_rgb(0.92, 0.95, 0.98);
    } else {
        cr.set_source_rgb(1.0, 1.0, 1.0);
    }
    draw_rounded_rect_path(cr, x, y, w, h, r);
    let _ = cr.fill();

    // Bordo Electric Cyan
    cr.set_source_rgb(cyan.0, cyan.1, cyan.2);
    cr.set_line_width(1.5);
    draw_rounded_rect_path(cr, x, y, w, h, r);
    let _ = cr.stroke();
}

fn draw_rounded_rect_path(cr: &gtk4::cairo::Context, x: f64, y: f64, w: f64, h: f64, r: f64) {
    cr.new_sub_path();
    cr.arc(x + w - r, y + r, r, -std::f64::consts::FRAC_PI_2, 0.0);
    cr.arc(x + w - r, y + h - r, r, 0.0, std::f64::consts::FRAC_PI_2);
    cr.arc(
        x + r,
        y + h - r,
        r,
        std::f64::consts::FRAC_PI_2,
        std::f64::consts::PI,
    );
    cr.arc(
        x + r,
        y + r,
        r,
        std::f64::consts::PI,
        3.0 * std::f64::consts::FRAC_PI_2,
    );
    cr.close_path();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_adapt_ink_color_dark_neutral_on_dark_sheet() {
        let black = (0.0, 0.0, 0.0, 1.0);
        let adapted = adapt_ink_color(black, true);
        assert_eq!(adapted, (0.925, 0.937, 0.957, 1.0));

        let dark_gray = (0.15, 0.15, 0.15, 0.85);
        let adapted_gray = adapt_ink_color(dark_gray, true);
        assert_eq!(adapted_gray, (0.925, 0.937, 0.957, 0.85));
    }

    #[test]
    fn test_adapt_ink_color_dark_saturated_tone_lift_on_dark_sheet() {
        // Dark navy: (0.0, 0.0, 0.5, 1.0) -> lum ~ 0.0361 < 0.35, chroma = 0.5 >= 0.12
        let navy = (0.0, 0.0, 0.5, 1.0);
        let adapted = adapt_ink_color(navy, true);
        let adapted_lum = 0.2126 * adapted.0 + 0.7152 * adapted.1 + 0.0722 * adapted.2;
        assert!(
            adapted_lum > 0.65,
            "Adapted navy luminance must be lifted to pastel contrast: got {}",
            adapted_lum
        );
        assert!(
            adapted.2 > adapted.0 && adapted.2 > adapted.1,
            "Blue hue must be preserved"
        );
        assert_eq!(adapted.3, 1.0);

        // Dark maroon: (0.4, 0.0, 0.0, 0.9) -> lum ~ 0.085 < 0.35, chroma = 0.4 >= 0.12
        let maroon = (0.4, 0.0, 0.0, 0.9);
        let adapted_maroon = adapt_ink_color(maroon, true);
        let maroon_lum =
            0.2126 * adapted_maroon.0 + 0.7152 * adapted_maroon.1 + 0.0722 * adapted_maroon.2;
        assert!(
            maroon_lum > 0.65,
            "Maroon luminance must be lifted: got {}",
            maroon_lum
        );
        assert!(
            adapted_maroon.0 > adapted_maroon.1 && adapted_maroon.0 > adapted_maroon.2,
            "Red hue preserved"
        );
        assert_eq!(adapted_maroon.3, 0.9);
    }

    #[test]
    fn test_adapt_ink_color_vibrant_preserved_on_dark_sheet() {
        // Cyan: lum ~ 0.644 >= 0.35
        let cyan = (0.0, 0.8, 1.0, 1.0);
        assert_eq!(adapt_ink_color(cyan, true), cyan);

        // Yellow: lum ~ 0.928 >= 0.35
        let yellow = (1.0, 1.0, 0.0, 0.75);
        assert_eq!(adapt_ink_color(yellow, true), yellow);

        // White: lum 1.0 >= 0.35
        let white = (1.0, 1.0, 1.0, 1.0);
        assert_eq!(adapt_ink_color(white, true), white);
    }

    #[test]
    fn test_adapt_ink_color_pure_white_on_light_sheet() {
        // Pure white: lum 1.0 > 0.85, chroma 0.0 < 0.12 -> mapped to graphite #172126
        let white = (1.0, 1.0, 1.0, 1.0);
        let adapted = adapt_ink_color(white, false);
        assert_eq!(adapted, (0.090, 0.129, 0.149, 1.0));

        let off_white = (0.95, 0.95, 0.95, 0.6);
        let adapted_off = adapt_ink_color(off_white, false);
        assert_eq!(adapted_off, (0.090, 0.129, 0.149, 0.6));
    }

    #[test]
    fn test_adapt_ink_color_standard_colors_on_light_sheet_preserved() {
        // Black on light sheet
        let black = (0.0, 0.0, 0.0, 1.0);
        assert_eq!(adapt_ink_color(black, false), black);

        // Navy on light sheet
        let navy = (0.0, 0.0, 0.5, 1.0);
        assert_eq!(adapt_ink_color(navy, false), navy);

        // Cyan on light sheet
        let cyan = (0.0, 0.8, 1.0, 1.0);
        assert_eq!(adapt_ink_color(cyan, false), cyan);

        // Pale saturated yellow (lum > 0.85, but chroma >= 0.12)
        let pale_yellow = (1.0, 1.0, 0.5, 1.0);
        assert_eq!(adapt_ink_color(pale_yellow, false), pale_yellow);
    }

    #[test]
    fn test_adapt_ink_color_alpha_strictly_preserved() {
        for alpha in [0.0, 0.15, 0.5, 0.85, 1.0] {
            let col = (0.0, 0.0, 0.0, alpha);
            assert_eq!(adapt_ink_color(col, true).3, alpha);
            let white = (1.0, 1.0, 1.0, alpha);
            assert_eq!(adapt_ink_color(white, false).3, alpha);
        }
    }

    /// Stato canvas minimale con un singolo quaderno A4, per i test headless dell'editor inline.
    fn inline_test_state() -> CanvasState {
        let mut st = CanvasState::new();
        st.document = Document::new_notebook("Test Editor Inline");
        st
    }

    /// Inserisce un item di testo direttamente nel documento (senza passare dai comandi).
    fn push_text_item(
        st: &mut CanvasState,
        raw_text: &str,
        bbox: Rect,
        layer: TextLayer,
    ) -> ItemId {
        let page_id = st.document.pages[0].id;
        let id = st.alloc_item_id();
        let text = uninote_core::model::TextItem::new(page_id, raw_text, bbox, layer);
        st.document.pages[0].items.push(Item::new_text(id, 1, text));
        id
    }

    fn approx_eq(a: f64, b: f64) -> bool {
        (a - b).abs() < 1e-3
    }

    fn text_item_of(st: &CanvasState, item_id: ItemId) -> uninote_core::model::TextItem {
        st.document.pages[0]
            .items
            .iter()
            .find(|it| it.id == item_id)
            .and_then(|it| match &it.kind {
                ItemKind::Text(t) => Some(t.clone()),
                _ => None,
            })
            .expect("item di testo presente nel documento")
    }

    #[test]
    fn commit_inline_editor_add_text_box_su_documento() {
        let mut st = inline_test_state();
        let page_id = st.document.pages[0].id;
        let initial_items = st.document.pages[0].items.len();

        st.editor = InlineTextEditor::activate_text_box(0, page_id, (120.0, 240.0));
        assert!(st.editor.insert_str("Ciao è"));
        assert!(st.commit_inline_editor());

        assert!(!st.editor.is_active());
        assert_eq!(st.document.pages[0].items.len(), initial_items + 1);
        let added = st.document.pages[0]
            .items
            .iter()
            .find_map(|it| match &it.kind {
                ItemKind::Text(t) => Some(t.clone()),
                _ => None,
            })
            .expect("item di testo aggiunto");
        assert_eq!(added.raw_text, "Ciao è");
        assert_eq!(st.history.current_revision, 1);
    }

    #[test]
    fn commit_inline_editor_modifica_testo_esistente() {
        let mut st = inline_test_state();
        let page_id = st.document.pages[0].id;
        let bbox = Rect::new(100.0, 100.0, 300.0, 180.0);
        let item_id = push_text_item(&mut st, "abc", bbox, TextLayer::Normal);

        st.editor = InlineTextEditor::activate_existing(
            0,
            page_id,
            item_id,
            "abc",
            bbox,
            TextLayer::Normal,
            16.0,
            [0.0, 0.0, 0.0, 1.0],
            None,
        );
        assert!(st.editor.insert_str("!"));
        assert!(st.commit_inline_editor());

        assert_eq!(text_item_of(&st, item_id).raw_text, "abc!");
        assert_eq!(st.history.current_revision, 1);
        assert!(!st.editor.is_active());
    }

    #[test]
    fn commit_inline_editor_elimina_target_svuotato() {
        let mut st = inline_test_state();
        let page_id = st.document.pages[0].id;
        let bbox = Rect::new(100.0, 100.0, 300.0, 180.0);
        let item_id = push_text_item(&mut st, "abc", bbox, TextLayer::Normal);

        st.editor = InlineTextEditor::activate_existing(
            0,
            page_id,
            item_id,
            "abc",
            bbox,
            TextLayer::Normal,
            16.0,
            [0.0, 0.0, 0.0, 1.0],
            None,
        );
        st.editor.buffer.clear();
        st.editor.cursor_byte_idx = 0;
        assert!(st.editor.should_prune_on_commit());
        assert!(st.commit_inline_editor());

        assert!(st.document.pages[0].items.iter().all(|it| it.id != item_id));
        assert_eq!(st.history.current_revision, 1);
        assert!(!st.editor.is_active());
    }

    #[test]
    fn commit_inline_editor_senza_modifiche_non_tocca_il_documento() {
        let mut st = inline_test_state();
        let page_id = st.document.pages[0].id;
        let bbox = Rect::new(100.0, 100.0, 300.0, 180.0);
        let item_id = push_text_item(&mut st, "abc", bbox, TextLayer::Normal);

        st.editor = InlineTextEditor::activate_existing(
            0,
            page_id,
            item_id,
            "abc",
            bbox,
            TextLayer::Normal,
            16.0,
            [0.0, 0.0, 0.0, 1.0],
            None,
        );
        assert!(!st.commit_inline_editor());

        assert_eq!(st.document.pages[0].items.len(), 1);
        assert_eq!(text_item_of(&st, item_id).raw_text, "abc");
        assert_eq!(st.history.current_revision, 0);
        assert!(!st.editor.is_active());
    }

    #[test]
    fn commit_inline_editor_ignora_documento_sostituito() {
        let mut st = inline_test_state();
        st.editor = InlineTextEditor::activate_text_box(0, uuid::Uuid::new_v4(), (10.0, 10.0));
        assert!(st.editor.insert_str("x"));

        assert!(!st.commit_inline_editor());

        assert!(!st.editor.is_active());
        assert_eq!(st.history.current_revision, 0);
        assert!(st.document.pages[0].items.is_empty());
    }

    #[test]
    fn text_resize_maniglia_destra_committa_edit_text_atomico() {
        let mut st = inline_test_state();
        let bbox = Rect::new(100.0, 100.0, 300.0, 180.0);
        let item_id = push_text_item(&mut st, "Testo che va a capo", bbox, TextLayer::Normal);
        st.selection.page_index = Some(0);
        st.selection.selected_ids = vec![item_id];
        st.selection.bbox = Some(bbox);
        st.selection.is_dragging = true;
        st.selection.drag_kind = SelectionDragKind::ScaleHandle(HandleId::RightMiddle);
        st.selection.drag_start_doc = Some((300.0, 140.0));

        assert!(NoteCanvas::handle_selection_motion(
            &mut st,
            (400.0, 140.0),
            false
        ));

        let preview = st
            .selection
            .text_resize
            .expect("anteprima di reflow attiva durante il drag");
        assert_eq!(preview.item_id, item_id);
        assert!(approx_eq(preview.new_bbox.min_x, 100.0));
        assert!(approx_eq(preview.new_bbox.width(), 300.0));
        assert_eq!(st.selection.scale_factors, (1.0, 1.0));
        assert!(approx_eq(
            st.selection.bbox.expect("bbox aggiornata").max_x,
            400.0
        ));

        NoteCanvas::handle_selection_up(&mut st);

        assert!(st.selection.text_resize.is_none());
        let resized = text_item_of(&st, item_id);
        assert_eq!(resized.raw_text, "Testo che va a capo");
        assert!(approx_eq(resized.bbox.width(), 300.0));
        assert!(approx_eq(resized.bbox.max_x, 400.0));
        assert_eq!(st.history.current_revision, 1);
    }

    #[test]
    fn text_resize_underlay_clampa_al_margine_a4() {
        let mut st = inline_test_state();
        let page_rect = st.document.page_rect(0).expect("pagina A4 di test");
        let anchor_x = page_rect.x + A4_MARGIN_PT;
        let anchor_y = page_rect.y + A4_MARGIN_PT;
        let bbox = Rect::new(anchor_x, anchor_y, anchor_x + 200.0, anchor_y + 40.0);
        let item_id = push_text_item(&mut st, "Formula", bbox, TextLayer::Underlay);
        st.selection.page_index = Some(0);
        st.selection.selected_ids = vec![item_id];
        st.selection.bbox = Some(bbox);
        st.selection.is_dragging = true;
        st.selection.drag_kind = SelectionDragKind::ScaleHandle(HandleId::RightMiddle);
        st.selection.drag_start_doc = Some((anchor_x + 200.0, anchor_y + 20.0));

        assert!(NoteCanvas::handle_selection_motion(
            &mut st,
            (page_rect.x + page_rect.width + 500.0, anchor_y + 20.0),
            false
        ));

        let preview = st
            .selection
            .text_resize
            .expect("anteprima di reflow underlay");
        let expected_right = page_rect.x + page_rect.width - A4_MARGIN_PT;
        assert!(approx_eq(preview.new_bbox.max_x, expected_right));
        assert!(preview.new_bbox.width() >= MIN_TEXT_BOX_WIDTH_PT - 1e-3);

        NoteCanvas::handle_selection_up(&mut st);
        assert_eq!(
            text_item_of(&st, item_id).raw_text,
            "Formula",
            "il reflow non deve mai modificare il testo"
        );
    }
}
