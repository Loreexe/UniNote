use gtk4::prelude::*;
use gtk4::{Box, Label, Orientation};
use std::cell::RefCell;
use std::rc::Rc;
use std::sync::OnceLock;
use std::time::{Duration, Instant};
use uninote_stroke::{PalmState, PipelineMode, TouchMode};

/// Dati diagnostici live per l'overlay HUD.
#[derive(Debug, Clone)]
pub struct DiagnosticMetrics {
    pub device_name: String,
    pub pipeline_mode: PipelineMode,
    pub touch_mode: TouchMode,
    pub palm_state: PalmState,
    pub live_pressure: Option<f64>,
    pub sample_rate_hz: f64,
    pub fps: f64,
    pub samples_received: u64,
    pub samples_dropped: u64,
    pub touch_suppressed: u64,
    pub render_time_us: u64,
    pub is_recording: bool,
    pub tip_threshold: f64,
    pub current_tool: String,
    pub page_count: usize,
    pub zoom_pct: usize,
    pub visible_strokes: usize,
    pub total_strokes: usize,
    pub culled_pct: f64,
}

impl Default for DiagnosticMetrics {
    fn default() -> Self {
        Self {
            device_name: "In attesa di input".to_string(),
            pipeline_mode: PipelineMode::CatmullRomSpline,
            touch_mode: TouchMode::GesturesOnly,
            palm_state: PalmState::Idle,
            live_pressure: None,
            sample_rate_hz: 0.0,
            fps: 60.0,
            samples_received: 0,
            samples_dropped: 0,
            touch_suppressed: 0,
            render_time_us: 0,
            is_recording: false,
            tip_threshold: 0.065,
            current_tool: "Penna".to_string(),
            page_count: 1,
            zoom_pct: 100,
            visible_strokes: 0,
            total_strokes: 0,
            culled_pct: 0.0,
        }
    }
}

/// Widget Overlay HUD semi-trasparente per diagnostica in tempo reale.
pub struct DiagnosticHud {
    container: Box,
    label_status: Label,
    label_perf: Label,
    label_stats: Label,
    label_strokes: Label,
    metrics: Rc<RefCell<DiagnosticMetrics>>,
    last_frame_instant: RefCell<Instant>,
    last_view_instant: RefCell<Option<Instant>>,
}

/// Frequenza massima di aggiornamento delle etichette HUD (~15 Hz).
const HUD_VIEW_INTERVAL: Duration = Duration::from_millis(66);

fn ensure_hud_style() {
    static HUD_STYLE_ONCE: OnceLock<()> = OnceLock::new();
    if let Some(display) = gtk4::gdk::Display::default() {
        HUD_STYLE_ONCE.get_or_init(|| {
            let provider = gtk4::CssProvider::new();
            provider.load_from_data(
                "#diagnostic-hud {
                    background-color: rgba(20, 24, 30, 0.85);
                    border: 1px solid rgba(255, 255, 255, 0.15);
                    border-radius: 8px;
                    padding: 10px 14px;
                    color: #e0e6ed;
                    font-family: monospace;
                    font-size: 11px;
                }",
            );
            gtk4::style_context_add_provider_for_display(
                &display,
                &provider,
                gtk4::STYLE_PROVIDER_PRIORITY_APPLICATION,
            );
        });
    }
}

impl DiagnosticHud {
    pub fn new() -> Self {
        let container = Box::builder()
            .orientation(Orientation::Vertical)
            .spacing(4)
            .margin_start(16)
            .margin_top(16)
            .halign(gtk4::Align::Start)
            .valign(gtk4::Align::Start)
            .can_target(false)
            .build();

        // Stile visivo: card scura semi-trasparente e font monospazio compatto.
        // Il provider CSS globale viene installato una sola volta e senza panic headless.
        container.set_widget_name("diagnostic-hud");
        ensure_hud_style();

        let label_status = Label::builder()
            .xalign(0.0)
            .label("Dispositivo: Inizializzazione...")
            .build();
        let label_perf = Label::builder()
            .xalign(0.0)
            .label("Frequenza: 0 Hz | FPS: 60.0")
            .build();
        let label_stats = Label::builder()
            .xalign(0.0)
            .label("Campioni: 0 rec / 0 drop")
            .build();
        let label_strokes = Label::builder()
            .xalign(0.0)
            .label("Tratti: 0/0 visibili (0.0% culled) | Render: 0 µs")
            .build();

        container.append(&label_status);
        container.append(&label_perf);
        container.append(&label_stats);
        container.append(&label_strokes);

        Self {
            container,
            label_status,
            label_perf,
            label_stats,
            label_strokes,
            metrics: Rc::new(RefCell::new(DiagnosticMetrics::default())),
            last_frame_instant: RefCell::new(Instant::now()),
            last_view_instant: RefCell::new(None),
        }
    }

    pub fn widget(&self) -> &Box {
        &self.container
    }

    pub fn is_visible(&self) -> bool {
        self.container.is_visible()
    }

    /// Mostra/nasconde l'HUD resettando il riferimento temporale dei frame e
    /// aggiornando subito le etichette quando torna visibile.
    pub fn set_visible(&self, visible: bool) {
        self.container.set_visible(visible);
        if visible {
            *self.last_frame_instant.borrow_mut() = Instant::now();
            *self.last_view_instant.borrow_mut() = None;
            self.update_view_internal(true);
        }
    }

    pub fn update_metrics<F, R>(&self, f: F) -> R
    where
        F: FnOnce(&mut DiagnosticMetrics) -> R,
    {
        let mut m = self.metrics.borrow_mut();
        f(&mut m)
    }

    pub fn update_view(&self) {
        self.update_view_internal(false);
    }

    /// Forza l'aggiornamento immediato ignorando il throttle (~15 Hz).
    pub fn refresh_view(&self) {
        self.update_view_internal(true);
    }

    fn update_view_internal(&self, force: bool) {
        if !self.container.is_visible() {
            return;
        }
        let now = Instant::now();
        if !force {
            if let Some(last) = *self.last_view_instant.borrow() {
                if now.duration_since(last) < HUD_VIEW_INTERVAL {
                    return;
                }
            }
        }
        *self.last_view_instant.borrow_mut() = Some(now);

        let m = self.metrics.borrow();

        let pressure_str = match m.live_pressure {
            Some(p) => {
                let bars = (p * 10.0).round() as usize;
                let bar_str: String =
                    "█".repeat(bars.min(10)) + &"░".repeat(10usize.saturating_sub(bars));
                format!("[{}] {:.2} (Soglia: {:.2})", bar_str, p, m.tip_threshold)
            }
            None => format!("[N/D (Mouse/NoPres)] (Soglia: {:.2})", m.tip_threshold),
        };

        let mode_str = match m.pipeline_mode {
            PipelineMode::CatmullRomSpline => "Spline Naturale (Zero lag)",
            PipelineMode::OneEuroFiltered => "One Euro (Filtrato + Spline)",
            PipelineMode::Baseline => "Baseline (Poligonale Off)",
        };

        let touch_str = match m.touch_mode {
            TouchMode::Off => "Touch OFF",
            TouchMode::GesturesOnly => "Touch Gesti",
        };

        let palm_str = match m.palm_state {
            PalmState::Idle => "Idle",
            PalmState::PenDrawing => "Penna Scrive",
            PalmState::PenProximity => "Prossimità",
            PalmState::PenCooldown => "Cooldown",
        };

        let rec_str = if m.is_recording { " ● REC" } else { "" };

        let set_if_changed = |label: &Label, text: &str| {
            if label.label() != text {
                label.set_label(text);
            }
        };

        let status = format!(
            "Strumento: {} | Pagine: {} | Zoom: {}%\nSorgente: {} | {}\nModalità: {} | {}\nStato Palmo: {}{}",
            m.current_tool, m.page_count, m.zoom_pct, m.device_name, pressure_str, mode_str, touch_str, palm_str, rec_str
        );
        set_if_changed(&self.label_status, &status);

        let perf = format!(
            "Input Rate: {:.1} Hz | Frame Rate: {:.1} FPS",
            m.sample_rate_hz, m.fps
        );
        set_if_changed(&self.label_perf, &perf);

        let stats = format!(
            "Campioni: {} ric / {} scartati | Palmo soppressi: {}",
            m.samples_received, m.samples_dropped, m.touch_suppressed
        );
        set_if_changed(&self.label_stats, &stats);

        let strokes = format!(
            "Tratti: {}/{} visibili ({:.1}% culled) | Render: {} µs",
            m.visible_strokes, m.total_strokes, m.culled_pct, m.render_time_us
        );
        set_if_changed(&self.label_strokes, &strokes);
    }

    pub fn record_frame_tick(&self) {
        let now = Instant::now();
        let mut last = self.last_frame_instant.borrow_mut();
        let dt = now.duration_since(*last).as_secs_f64();
        *last = now;

        // Scarta il primo intervallo dopo una lunga invisibilità (o pausa): non deve
        // far collassare la media FPS.
        if !(0.001..=0.5).contains(&dt) {
            return;
        }
        let instant_fps = 1.0 / dt;
        let mut m = self.metrics.borrow_mut();
        m.fps = m.fps * 0.9 + instant_fps * 0.1; // Media mobile esponenziale dolce
    }
}
