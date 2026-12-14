use crate::canvas::{ActiveTool, EraserMode, NoteCanvas};
use crate::hud::DiagnosticHud;
use crate::icons::{create_icon, IconKind};
use crate::preferences::{AppPreferences, PenSlotConfig};
use gtk4::cairo;
use gtk4::gdk;
use gtk4::gio;
use gtk4::prelude::*;
use gtk4::{
    Align, Box as GtkBox, Button, ColorDialog, DrawingArea, DropDown, EventControllerKey,
    FileDialog, GestureClick, GestureDrag, GestureLongPress, Label, Orientation, Overlay, Popover,
    PositionType, Scale,
};
use libadwaita::prelude::*;
use libadwaita::{Application, ApplicationWindow};
use std::cell::{Cell, RefCell};
use std::f64::consts::PI;
use std::rc::Rc;
use std::time::Duration;
use uninote_core::{DocumentFormat, PageBackground};
use uninote_stroke::{PipelineMode, TouchMode};

type PageDockSyncSlot = Rc<RefCell<Option<Rc<dyn Fn()>>>>;

pub struct UniNoteWindow {
    window: ApplicationWindow,
    canvas: Rc<NoteCanvas>,
    notebook_dock_box: GtkBox,
    whiteboard_dock_box: GtkBox,
    stack: gtk4::Stack,
    dashboard: Rc<crate::dashboard::UniNoteDashboard>,
    sync_page_dock: Rc<dyn Fn()>,
}

/// Normalizza un colore RGBA in [0,1] proteggendo Cairo da valori non finiti.
pub fn sanitize_rgba(rgba: (f64, f64, f64, f64)) -> (f64, f64, f64, f64) {
    let sanitize = |v: f64, fallback: f64| {
        if v.is_finite() {
            v.clamp(0.0, 1.0)
        } else {
            fallback
        }
    };
    (
        sanitize(rgba.0, 0.0),
        sanitize(rgba.1, 0.0),
        sanitize(rgba.2, 0.0),
        sanitize(rgba.3, 1.0),
    )
}

/// Riconduce un colore esadecimale a `#RRGGBB` sicuro per Pango markup.
pub fn sanitize_hex_color(hex: &str, fallback_rgba: (f64, f64, f64, f64)) -> String {
    let trimmed = hex.trim();
    if trimmed.len() == 7
        && trimmed.starts_with('#')
        && trimmed[1..].chars().all(|c| c.is_ascii_hexdigit())
    {
        return trimmed.to_ascii_uppercase();
    }
    let (r, g, b, _) = sanitize_rgba(fallback_rgba);
    format!(
        "#{:02X}{:02X}{:02X}",
        (r * 255.0).round() as u8,
        (g * 255.0).round() as u8,
        (b * 255.0).round() as u8
    )
}

/// Clampa lo spessore tratto in un intervallo sicuro per canvas e slider.
pub fn sanitize_stroke_width(width: f64) -> f64 {
    if width.is_finite() {
        width.clamp(0.25, 12.0)
    } else {
        2.8
    }
}

/// Calcola una coordinata verticale del dock penne sempre visibile entro la finestra.
pub fn clamp_dock_y(y: f64, window_height: f64, dock_height: f64) -> f64 {
    let effective_window_h = if window_height.is_finite() && window_height > 0.0 {
        window_height
    } else {
        860.0
    };
    let effective_dock_h = if dock_height.is_finite() && dock_height > 0.0 {
        dock_height
    } else {
        0.0
    };
    let max_y = (effective_window_h - effective_dock_h - 60.0).max(72.0);
    if y.is_finite() {
        y.clamp(72.0, max_y)
    } else {
        72.0
    }
}

/// Indica se una scorciatoia deve essere gestita dal canvas (editor visibile,
/// nessun campo editabile focalizzato, nessun editor inline attivo).
pub fn canvas_shortcuts_enabled(
    stack_on_editor: bool,
    editable_focused: bool,
    inline_editor_active: bool,
) -> bool {
    stack_on_editor && !editable_focused && !inline_editor_active
}

fn schedule_debounced<F: FnOnce() + 'static>(
    pending: &Rc<RefCell<Option<glib::SourceId>>>,
    delay: Duration,
    action: F,
) {
    if let Some(id) = pending.borrow_mut().take() {
        id.remove();
    }
    let pending_weak = Rc::downgrade(pending);
    let id = glib::timeout_add_local_once(delay, move || {
        if let Some(pending) = pending_weak.upgrade() {
            *pending.borrow_mut() = None;
        }
        action();
    });
    *pending.borrow_mut() = Some(id);
}

fn schedule_pref_save(
    prefs: &Rc<RefCell<AppPreferences>>,
    pending: &Rc<RefCell<Option<glib::SourceId>>>,
) {
    let prefs = prefs.clone();
    schedule_debounced(pending, Duration::from_millis(250), move || {
        let _ = prefs.borrow().save();
    });
}

fn append_markup_dot(label: &Label, rgba: (f64, f64, f64, f64), hex: &str) {
    let safe_hex = sanitize_hex_color(hex, rgba);
    label.set_markup(&format!(
        "<span foreground='{}' font_desc='11'>●</span>",
        safe_hex
    ));
}

impl UniNoteWindow {
    pub fn new(app: &Application) -> Self {
        // 1. Inizializzazione Stile CSS personalizzato DMS / Material You (provider unico globale)
        crate::init_application_style();

        // Inizializza sincronizzazione clipboard di sistema (GdkClipboard IPC)
        crate::clipboard::init_system_clipboard_sync();

        // Finestra principale senza decorazioni rigide di sistema
        let window = ApplicationWindow::builder()
            .application(app)
            .title("UniNote — Hub Accademico")
            .default_width(1320)
            .default_height(860)
            .css_classes(["uninote-window"])
            .build();

        let hud = Rc::new(DiagnosticHud::new());
        hud.widget().set_visible(false); // Nascosto di default, attivabile con F12 o da Settings

        let canvas = Rc::new(NoteCanvas::new(hud.clone()));
        let prefs = Rc::new(RefCell::new(AppPreferences::load()));

        let dashboard = Rc::new(crate::dashboard::UniNoteDashboard::new());
        let stack = gtk4::Stack::builder()
            .transition_type(gtk4::StackTransitionType::Crossfade)
            .transition_duration(150)
            .build();
        let sync_page_dock_slot: PageDockSyncSlot = Rc::new(RefCell::new(None));

        // Applica preferenze persistite al canvas all'avvio (sanitizzate contro valori
        // non finiti/out-of-range da preferences.json manomesso).
        let initial_stroke_w = sanitize_stroke_width(prefs.borrow().stroke_width);
        canvas.set_pen_width(initial_stroke_w);
        let initial_eraser_mode = prefs.borrow().eraser_mode;
        canvas.set_eraser_mode(initial_eraser_mode);
        let initial_eraser_radius = {
            let r = prefs.borrow().eraser_radius;
            if r.is_finite() {
                r.clamp(4.0, 64.0)
            } else {
                16.0
            }
        };
        canvas.set_eraser_radius(initial_eraser_radius);
        let initial_laser_width = {
            let w = prefs.borrow().laser_width;
            if w.is_finite() {
                w.clamp(1.5, 24.0)
            } else {
                5.0
            }
        };
        canvas.set_laser_width(initial_laser_width);

        let initial_slot_idx = prefs.borrow().active_slot_index;
        let initial_hex = if let Some(slot) = prefs.borrow().slots.get(initial_slot_idx) {
            let rgba = sanitize_rgba(slot.rgba);
            canvas.set_pen_color(rgba);
            sanitize_hex_color(&slot.hex, rgba)
        } else {
            "#6DD2FF".to_string()
        };

        // Allinea subito le metriche HUD allo stato reale del canvas.
        {
            let state_rc = canvas.state();
            let st = state_rc.borrow();
            hud.update_metrics(|m| {
                m.touch_mode = st.palm_engine.touch_mode();
                m.pipeline_mode = st.pipeline_mode;
                m.tip_threshold = st.tip_pressure_threshold;
                m.page_count = st.document.pages.len().max(1);
            });
        }

        // Contenitore Overlay a tutto schermo (Full-Bleed)
        let overlay = Overlay::builder().child(canvas.widget()).build();

        // =========================================================================
        // 1. BRAND BADGE IN ALTO A SINISTRA (x: 22, y: 16)
        // =========================================================================
        let badge_btn = Button::builder()
            .valign(Align::Start)
            .halign(Align::Start)
            .margin_start(22)
            .margin_top(16)
            .tooltip_text("Torna alla Dashboard")
            .css_classes(["dms-brand-badge"])
            .build();

        let badge_box = GtkBox::builder()
            .orientation(Orientation::Horizontal)
            .spacing(8)
            .valign(Align::Center)
            .build();

        let app_logo = create_icon(IconKind::AppLogo, 35, None);
        badge_box.append(&app_logo);

        let title_label = Label::builder()
            .label("UniNote")
            .valign(Align::Center)
            .css_classes(["brand-title"])
            .build();
        badge_box.append(&title_label);

        let dot_label = Label::builder()
            .label("•")
            .valign(Align::Center)
            .css_classes(["brand-dot"])
            .build();
        badge_box.append(&dot_label);

        let ver_label = Label::builder()
            .label(concat!("v", env!("CARGO_PKG_VERSION")))
            .valign(Align::Center)
            .css_classes(["brand-ver"])
            .build();
        badge_box.append(&ver_label);

        badge_btn.set_child(Some(&badge_box));

        let win_nav = window.downgrade();
        let c_nav = Rc::downgrade(&canvas);
        let d_nav = Rc::downgrade(&dashboard);
        let s_nav = stack.downgrade();
        badge_btn.connect_clicked(move |_| {
            let Some(win_nav) = win_nav.upgrade() else {
                return;
            };
            let Some(c_nav) = c_nav.upgrade() else {
                return;
            };
            let Some(d_nav) = d_nav.upgrade() else {
                return;
            };
            let Some(s_nav) = s_nav.upgrade() else {
                return;
            };
            let doc_title = c_nav.document_title();
            let file_path = c_nav.file_path();
            let is_auto_named = is_auto_named_document(&doc_title, file_path.as_deref());

            if is_auto_named {
                let w_discard = win_nav.downgrade();
                let w_save = win_nav.downgrade();
                let c_discard = Rc::downgrade(&c_nav);
                let c_save = Rc::downgrade(&c_nav);
                let d_discard = Rc::downgrade(&d_nav);
                let d_save = Rc::downgrade(&d_nav);
                let s_discard = s_nav.downgrade();
                let s_save = s_nav.downgrade();
                let path_to_remove = file_path.clone();

                let dlg = gtk4::Window::builder()
                    .title("Salvare il documento? — UniNote")
                    .transient_for(&win_nav)
                    .modal(true)
                    .default_width(440)
                    .default_height(220)
                    .css_classes(["uninote-dialog", "dms-dialog"])
                    .build();

                if !libadwaita::StyleManager::default().is_dark() {
                    dlg.add_css_class("light-theme");
                }

                let box_content = GtkBox::builder()
                    .orientation(Orientation::Vertical)
                    .spacing(16)
                    .margin_start(24)
                    .margin_end(24)
                    .margin_top(20)
                    .margin_bottom(20)
                    .build();

                let lbl_head = Label::builder()
                    .label("Salvare il documento?")
                    .xalign(0.0)
                    .css_classes(["title-2", "brand-title"])
                    .build();

                let lbl_body = Label::builder()
                    .label(format!(
                        "Il documento \"{}\" non ha un nome personalizzato.\nVuoi conservarlo nella cartella delle note?",
                        doc_title
                    ))
                    .xalign(0.0)
                    .wrap(true)
                    .css_classes(["dim-label"])
                    .build();

                let act_box = GtkBox::builder()
                    .orientation(Orientation::Horizontal)
                    .spacing(12)
                    .halign(Align::End)
                    .margin_top(12)
                    .build();

                let btn_cancel = Button::builder()
                    .label("Annulla")
                    .css_classes(["dms-dialog-btn"])
                    .build();

                let btn_discard = Button::builder()
                    .label("Elimina")
                    .css_classes(["destructive-action", "dms-dialog-btn"])
                    .build();

                let btn_save = Button::builder()
                    .label("Conserva ed Esci")
                    .css_classes(["suggested-action", "dms-btn-primary"])
                    .build();

                let dlg_cancel = dlg.downgrade();
                btn_cancel.connect_clicked(move |_| {
                    if let Some(dlg_cancel) = dlg_cancel.upgrade() {
                        dlg_cancel.close();
                    }
                });

                act_box.append(&btn_cancel);
                act_box.append(&btn_discard);
                act_box.append(&btn_save);

                box_content.append(&lbl_head);
                box_content.append(&lbl_body);
                box_content.append(&act_box);
                dlg.set_child(Some(&box_content));

                let dlg_d = dlg.downgrade();
                let path_d = path_to_remove.clone();
                btn_discard.connect_clicked(move |_| {
                    let Some(dlg_d) = dlg_d.upgrade() else {
                        return;
                    };
                    let Some(w_d) = w_discard.upgrade() else {
                        dlg_d.close();
                        return;
                    };
                    let Some(c_d) = c_discard.upgrade() else {
                        dlg_d.close();
                        return;
                    };
                    let Some(d_d) = d_discard.upgrade() else {
                        dlg_d.close();
                        return;
                    };
                    let Some(s_d) = s_discard.upgrade() else {
                        dlg_d.close();
                        return;
                    };
                    if let Some(ref p) = path_d {
                        if let Err(err) = delete_auto_named_document(&c_d, p) {
                            eprintln!("[UniNote] Impossibile eliminare la nota: {err}");
                            show_error_dialog(
                                &dlg_d,
                                "Impossibile eliminare il documento",
                                &err,
                            );
                            return;
                        }
                        d_d.store().borrow_mut().sanitize_existing_files();
                        let _ = d_d.store().borrow().save();
                    }
                    dlg_d.close();
                    d_d.refresh();
                    w_d.set_title(Some("UniNote — Hub Accademico"));
                    s_d.set_visible_child_name("dashboard");
                });

                let dlg_s = dlg.downgrade();
                btn_save.connect_clicked(move |_| {
                    let Some(dlg_s) = dlg_s.upgrade() else {
                        return;
                    };
                    let Some(c_s) = c_save.upgrade() else {
                        dlg_s.close();
                        return;
                    };
                    let Some(d_s) = d_save.upgrade() else {
                        dlg_s.close();
                        return;
                    };
                    let Some(w_s) = w_save.upgrade() else {
                        dlg_s.close();
                        return;
                    };
                    let Some(s_s) = s_save.upgrade() else {
                        dlg_s.close();
                        return;
                    };
                    c_s.persist_changes();
                    c_s.update_thumbnail();
                    dlg_s.close();
                    d_s.refresh();
                    w_s.set_title(Some("UniNote — Hub Accademico"));
                    s_s.set_visible_child_name("dashboard");
                });

                dlg.present();
            } else {
                c_nav.persist_changes();
                c_nav.update_thumbnail();
                d_nav.refresh();
                win_nav.set_title(Some("UniNote — Hub Accademico"));
                s_nav.set_visible_child_name("dashboard");
            }
        });

        overlay.add_overlay(&badge_btn);

        // =========================================================================
        // 2. ISOLA CENTRALE STRUMENTI (Top-Center, y: 16)
        // =========================================================================
        let island_box = GtkBox::builder()
            .orientation(Orientation::Horizontal)
            .spacing(4)
            .valign(Align::Start)
            .halign(Align::Center)
            .margin_top(16)
            .css_classes(["dms-pill"])
            .build();

        // --- Undo / Redo ---
        let btn_undo = Button::builder()
            .child(&create_icon(IconKind::Undo, 16, None))
            .tooltip_text("Annulla (Ctrl+Z)")
            .css_classes(["dms-tool-btn"])
            .build();
        let c_undo = Rc::downgrade(&canvas);
        btn_undo.connect_clicked(move |_| {
            if let Some(c_undo) = c_undo.upgrade() {
                c_undo.undo();
            }
        });
        island_box.append(&btn_undo);

        let btn_redo = Button::builder()
            .child(&create_icon(IconKind::Redo, 16, None))
            .tooltip_text("Ripeti (Ctrl+Y)")
            .css_classes(["dms-tool-btn"])
            .build();
        let c_redo = Rc::downgrade(&canvas);
        btn_redo.connect_clicked(move |_| {
            if let Some(c_redo) = c_redo.upgrade() {
                c_redo.redo();
            }
        });
        island_box.append(&btn_redo);

        // Separatore 1
        let sep1 = GtkBox::builder().css_classes(["dms-dock-divider"]).build();
        island_box.append(&sep1);

        // --- Chip Selettore Spessore (Calibro 2.8 ▾) ---
        let thick_chip_box = GtkBox::builder()
            .orientation(Orientation::Horizontal)
            .spacing(6)
            .build();

        let caliber_dot = Label::builder()
            .use_markup(true)
            .label(format!(
                "<span foreground='{}' font_desc='11'>●</span>",
                initial_hex
            ))
            .build();
        thick_chip_box.append(&caliber_dot);

        let caliber_val = Label::builder()
            .label(format!("{:.1}", initial_stroke_w))
            .css_classes(["thick-value"])
            .build();
        thick_chip_box.append(&caliber_val);

        let caliber_down = create_icon(IconKind::ChevronDown, 10, None);
        thick_chip_box.append(&caliber_down);

        let btn_thick_chip = Button::builder()
            .child(&thick_chip_box)
            .tooltip_text("Regola Spessore Tratto")
            .css_classes(["dms-thick-chip"])
            .build();

        let thick_popover = Popover::builder().css_classes(["dms-popover"]).build();
        thick_popover.set_parent(&btn_thick_chip);

        let thick_pop_box = GtkBox::builder()
            .orientation(Orientation::Vertical)
            .spacing(10)
            .margin_start(10)
            .margin_end(10)
            .margin_top(8)
            .margin_bottom(8)
            .build();

        let thick_pop_title = Label::builder()
            .label("Calibro Tratto (pt)")
            .xalign(0.0)
            .css_classes(["brand-title"])
            .build();
        thick_pop_box.append(&thick_pop_title);

        // Anteprima Cairo live del tratto
        let stroke_preview = DrawingArea::builder()
            .content_height(40)
            .content_width(220)
            .css_classes(["dms-stroke-preview-area"])
            .build();

        let thick_scale = Scale::with_range(Orientation::Horizontal, 0.25, 12.0, 0.05);
        thick_scale.set_value(initial_stroke_w);
        thick_scale.set_width_request(220);
        thick_scale.set_css_classes(&["dms-pill-scale"]);

        let canvas_prev = Rc::downgrade(&canvas);
        let scale_prev = thick_scale.downgrade();
        stroke_preview.set_draw_func(move |_area, cr, width, height| {
            let (Some(canvas_prev), Some(scale_prev)) =
                (canvas_prev.upgrade(), scale_prev.upgrade())
            else {
                return;
            };
            let w = width as f64;
            let h = height as f64;
            let stroke_w = scale_prev.value();
            let (r, g, b, a) = canvas_prev.state().borrow().current_style.color;

            cr.set_source_rgba(r, g, b, a);
            cr.set_line_cap(cairo::LineCap::Round);
            cr.set_line_width(stroke_w);
            let pad_x = 28.0;
            let y = h / 2.0;
            cr.move_to(pad_x, y);
            cr.line_to(w - pad_x, y);
            let _ = cr.stroke();
        });
        thick_pop_box.append(&stroke_preview);
        thick_pop_box.append(&thick_scale);

        // 6 Chip semantici di preset rapido
        let presets_box = GtkBox::builder()
            .orientation(Orientation::Horizontal)
            .spacing(6)
            .build();

        let preset_chips_data: [(&str, f64); 6] = [
            ("Micro", 0.3),
            ("Fine", 1.0),
            ("Normale", 2.0),
            ("Medio", 2.8),
            ("Spesso", 4.0),
            ("Calligrafico", 6.0),
        ];

        let preset_buttons: Rc<RefCell<Vec<(Button, f64)>>> = Rc::new(RefCell::new(Vec::new()));
        let thick_preset_anchor = preset_buttons.clone();

        for (name, preset_val) in preset_chips_data {
            let p_btn = Button::builder()
                .label(name)
                .tooltip_text(format!("{:.1} pt", preset_val))
                .css_classes(["dms-preset-chip"])
                .build();
            if (initial_stroke_w - preset_val).abs() < 0.15 {
                p_btn.add_css_class("active");
            }
            let s_ref = thick_scale.clone();
            p_btn.connect_clicked(move |_| {
                s_ref.set_value(preset_val);
            });
            presets_box.append(&p_btn);
            preset_buttons.borrow_mut().push((p_btn, preset_val));
        }
        thick_pop_box.append(&presets_box);

        let c_scale = Rc::downgrade(&canvas);
        let val_lbl_clone = caliber_val.clone();
        let stroke_prev_clone = stroke_preview.clone();
        let preset_btns_clone = Rc::downgrade(&preset_buttons);
        let prefs_scale = prefs.clone();
        let save_debounce_stroke = Rc::new(RefCell::new(None));
        let save_debounce_stroke_cb = save_debounce_stroke.clone();

        thick_scale.connect_value_changed(move |scale| {
            let val = sanitize_stroke_width(scale.value());
            if let Some(c_scale) = c_scale.upgrade() {
                c_scale.set_pen_width(val);
            }
            val_lbl_clone.set_label(&format!("{:.1}", val));
            stroke_prev_clone.queue_draw();

            if let Some(preset_btns_clone) = preset_btns_clone.upgrade() {
                for (btn, preset_val) in preset_btns_clone.borrow().iter() {
                    if (val - preset_val).abs() < 0.15 {
                        btn.add_css_class("active");
                    } else {
                        btn.remove_css_class("active");
                    }
                }
            }

            prefs_scale.borrow_mut().stroke_width = val;
            schedule_pref_save(&prefs_scale, &save_debounce_stroke_cb);
        });

        thick_popover.set_child(Some(&thick_pop_box));

        let t_pop_ref = thick_popover.downgrade();
        btn_thick_chip.connect_clicked(move |_| {
            if let Some(pop) = t_pop_ref.upgrade() {
                pop.popup();
            }
        });
        island_box.append(&btn_thick_chip);

        // Separatore 2
        let sep2 = GtkBox::builder().css_classes(["dms-dock-divider"]).build();
        island_box.append(&sep2);

        // --- Gruppo Strumenti di Disegno ---
        let tools: [(IconKind, ActiveTool, &str); 9] = [
            (IconKind::PenTool, ActiveTool::Pen, "Penna Stilografica"),
            (
                IconKind::Eraser,
                ActiveTool::Eraser,
                "Gomma (Tratto Intero)",
            ),
            (
                IconKind::Highlighter,
                ActiveTool::Highlighter,
                "Evidenziatore Fluido",
            ),
            (
                IconKind::Math,
                ActiveTool::MathUnderlay,
                "Formula LaTeX di Fondo (sotto a tutto per annotarvi sopra)",
            ),
            (
                IconKind::Type,
                ActiveTool::Text,
                "Casella di Testo (Markdown & Formule a livello del tratto)",
            ),
            (
                IconKind::Select,
                ActiveTool::Select,
                "Selezione: Lazo Libero (clicca per Rettangolo)",
            ),
            (IconKind::Line, ActiveTool::Line, "Linea Dritta"),
            (
                IconKind::Shapes,
                ActiveTool::Shapes,
                "Forme Geometriche (Rettangolo/Cerchio)",
            ),
            (
                IconKind::LaserPointer,
                ActiveTool::LaserPointer,
                "Puntatore Laser (Scia Effimera)",
            ),
        ];

        let tool_buttons: Rc<RefCell<Vec<Button>>> = Rc::new(RefCell::new(Vec::new()));
        let tool_buttons_anchor = tool_buttons.clone();
        let eraser_popover = Popover::builder().css_classes(["dms-popover"]).build();
        let mut eraser_btn_opt: Option<Button> = None;
        let laser_popover = Popover::builder().css_classes(["dms-popover"]).build();
        let mut laser_btn_opt: Option<Button> = None;

        for (i, (icon_kind, tool_kind, tooltip)) in tools.into_iter().enumerate() {
            let initial_tip = if tool_kind == ActiveTool::Eraser {
                match initial_eraser_mode {
                    EraserMode::WholeStroke => "Gomma (Tratto Intero)",
                    EraserMode::Segment => "Gomma (Per Segmento)",
                }
            } else {
                tooltip
            };

            let btn = Button::builder()
                .child(&create_icon(icon_kind, 16, None))
                .tooltip_text(initial_tip)
                .css_classes(["dms-tool-btn"])
                .build();

            if tool_kind == ActiveTool::Eraser {
                eraser_btn_opt = Some(btn.clone());
            }
            if tool_kind == ActiveTool::LaserPointer {
                laser_btn_opt = Some(btn.clone());
            }

            if i == 0 {
                btn.add_css_class("active");
            }

            let c_tool = Rc::downgrade(&canvas);
            let all_tools = Rc::downgrade(&tool_buttons);
            let btn_self = btn.downgrade();
            let pop_click = eraser_popover.downgrade();
            let laser_pop_click = laser_popover.downgrade();

            btn.connect_clicked(move |_| {
                let Some(c_tool) = c_tool.upgrade() else {
                    return;
                };
                let Some(btn_self) = btn_self.upgrade() else {
                    return;
                };
                let Some(all_tools) = all_tools.upgrade() else {
                    return;
                };
                let is_already_active = btn_self.has_css_class("active");
                for b in all_tools.borrow().iter() {
                    b.remove_css_class("active");
                }
                btn_self.add_css_class("active");
                if tool_kind == ActiveTool::Select && is_already_active {
                    let cur_mode = c_tool.selection_mode();
                    let new_mode = match cur_mode {
                        uninote_stroke::selection::SelectionMode::Lasso => {
                            uninote_stroke::selection::SelectionMode::Rectangle
                        }
                        uninote_stroke::selection::SelectionMode::Rectangle => {
                            uninote_stroke::selection::SelectionMode::Lasso
                        }
                    };
                    c_tool.set_selection_mode(new_mode);
                    let (tip, sel_icon) = match new_mode {
                        uninote_stroke::selection::SelectionMode::Lasso => (
                            "Selezione: Lazo Libero (clicca per Rettangolo)",
                            IconKind::Select,
                        ),
                        uninote_stroke::selection::SelectionMode::Rectangle => (
                            "Selezione: Rettangolare (clicca per Lazo)",
                            IconKind::SelectRect,
                        ),
                    };
                    btn_self.set_tooltip_text(Some(tip));
                    btn_self.set_child(Some(&create_icon(sel_icon, 16, None)));
                } else if tool_kind == ActiveTool::Eraser && is_already_active {
                    if let Some(pop) = pop_click.upgrade() {
                        pop.popup();
                    }
                } else if tool_kind == ActiveTool::LaserPointer && is_already_active {
                    if let Some(pop) = laser_pop_click.upgrade() {
                        pop.popup();
                    }
                } else {
                    c_tool.set_active_tool(tool_kind);
                }
            });

            island_box.append(&btn);
            tool_buttons.borrow_mut().push(btn);
        }

        // Sincronizzazione automatica dell'isola degli strumenti quando lo strumento attivo cambia nel canvas
        let all_tools_sync = Rc::downgrade(&tool_buttons);
        canvas.connect_tool_changed(move |active_tool| {
            let target_idx = match active_tool {
                ActiveTool::Pen => 0,
                ActiveTool::Eraser => 1,
                ActiveTool::Highlighter => 2,
                ActiveTool::MathUnderlay => 3,
                ActiveTool::Text => 4,
                ActiveTool::Select => 5,
                ActiveTool::Line => 6,
                ActiveTool::Shapes => 7,
                ActiveTool::LaserPointer => 8,
            };
            if let Some(all_tools_sync) = all_tools_sync.upgrade() {
                for (idx, b) in all_tools_sync.borrow().iter().enumerate() {
                    if idx == target_idx {
                        b.add_css_class("active");
                    } else {
                        b.remove_css_class("active");
                    }
                }
            }
        });

        let eraser_btn = eraser_btn_opt.expect("eraser button must exist");
        eraser_popover.set_parent(&eraser_btn);

        // Controller gesture click destro e long-press su eraser_btn
        let right_click = GestureClick::builder()
            .button(gdk::BUTTON_SECONDARY)
            .build();
        let pop_rc = eraser_popover.downgrade();
        let tools_rc = Rc::downgrade(&tool_buttons);
        let btn_rc = eraser_btn.downgrade();
        let canvas_rc = Rc::downgrade(&canvas);
        right_click.connect_pressed(move |gesture, _n, _x, _y| {
            gesture.set_state(gtk4::EventSequenceState::Claimed);
            if let Some(tools_rc) = tools_rc.upgrade() {
                for b in tools_rc.borrow().iter() {
                    b.remove_css_class("active");
                }
            }
            if let Some(btn_rc) = btn_rc.upgrade() {
                btn_rc.add_css_class("active");
            }
            if let Some(canvas_rc) = canvas_rc.upgrade() {
                canvas_rc.set_active_tool(ActiveTool::Eraser);
            }
            if let Some(pop_rc) = pop_rc.upgrade() {
                pop_rc.popup();
            }
        });
        eraser_btn.add_controller(right_click);

        let long_press = GestureLongPress::new();
        long_press.set_touch_only(false);
        let pop_lp = eraser_popover.downgrade();
        let tools_lp = Rc::downgrade(&tool_buttons);
        let btn_lp = eraser_btn.downgrade();
        let canvas_lp = Rc::downgrade(&canvas);
        long_press.connect_pressed(move |_gesture, _x, _y| {
            if let Some(tools_lp) = tools_lp.upgrade() {
                for b in tools_lp.borrow().iter() {
                    b.remove_css_class("active");
                }
            }
            if let Some(btn_lp) = btn_lp.upgrade() {
                btn_lp.add_css_class("active");
            }
            if let Some(canvas_lp) = canvas_lp.upgrade() {
                canvas_lp.set_active_tool(ActiveTool::Eraser);
            }
            if let Some(pop_lp) = pop_lp.upgrade() {
                pop_lp.popup();
            }
        });
        eraser_btn.add_controller(long_press);

        // Popolamento contenuti del Popover Gomma
        let eraser_pop_box = GtkBox::builder()
            .orientation(Orientation::Vertical)
            .spacing(10)
            .margin_start(10)
            .margin_end(10)
            .margin_top(8)
            .margin_bottom(8)
            .build();

        // Header con titolo e valore numerico raggio
        let title_box = GtkBox::builder()
            .orientation(Orientation::Horizontal)
            .spacing(8)
            .build();
        let lbl_eraser_title = Label::builder()
            .label("Strumento Gomma")
            .xalign(0.0)
            .hexpand(true)
            .css_classes(["brand-title"])
            .build();
        title_box.append(&lbl_eraser_title);

        let lbl_radius_val = Label::builder()
            .label(format!("{:.0} px", initial_eraser_radius))
            .xalign(1.0)
            .css_classes(["thick-value"])
            .build();
        title_box.append(&lbl_radius_val);
        eraser_pop_box.append(&title_box);

        // Selettore a pillola modalità (WholeStroke vs Segment)
        let mode_box = GtkBox::builder()
            .orientation(Orientation::Horizontal)
            .spacing(4)
            .homogeneous(true)
            .css_classes(["dms-theme-slider"])
            .build();

        let btn_mode_whole = Button::builder()
            .label("Tratto Intero")
            .tooltip_text("Cancella l'intero tratto Bézier toccato")
            .css_classes(["dms-theme-btn"])
            .build();

        let btn_mode_segment = Button::builder()
            .label("Per Segmento")
            .tooltip_text("Taglia chirurgicamente il tratto nel punto toccato")
            .css_classes(["dms-theme-btn"])
            .build();

        let update_mode_ui = {
            let b_whole = btn_mode_whole.downgrade();
            let b_seg = btn_mode_segment.downgrade();
            let btn_eraser_ref = eraser_btn.downgrade();
            move |mode: EraserMode| {
                if let Some(b_whole) = b_whole.upgrade() {
                    b_whole.remove_css_class("active");
                }
                if let Some(b_seg) = b_seg.upgrade() {
                    b_seg.remove_css_class("active");
                }
                match mode {
                    EraserMode::WholeStroke => {
                        if let Some(b_whole) = b_whole.upgrade() {
                            b_whole.add_css_class("active");
                        }
                        if let Some(btn_eraser_ref) = btn_eraser_ref.upgrade() {
                            btn_eraser_ref.set_tooltip_text(Some("Gomma (Tratto Intero)"));
                        }
                    }
                    EraserMode::Segment => {
                        if let Some(b_seg) = b_seg.upgrade() {
                            b_seg.add_css_class("active");
                        }
                        if let Some(btn_eraser_ref) = btn_eraser_ref.upgrade() {
                            btn_eraser_ref.set_tooltip_text(Some("Gomma (Per Segmento)"));
                        }
                    }
                }
            }
        };
        update_mode_ui(initial_eraser_mode);

        let c_mode_w = Rc::downgrade(&canvas);
        let p_mode_w = prefs.clone();
        let u_mode_w = update_mode_ui.clone();
        btn_mode_whole.connect_clicked(move |_| {
            if let Some(c_mode_w) = c_mode_w.upgrade() {
                c_mode_w.set_eraser_mode(EraserMode::WholeStroke);
            }
            u_mode_w(EraserMode::WholeStroke);
            p_mode_w.borrow_mut().eraser_mode = EraserMode::WholeStroke;
            let _ = p_mode_w.borrow().save();
        });

        let c_mode_s = Rc::downgrade(&canvas);
        let p_mode_s = prefs.clone();
        let u_mode_s = update_mode_ui.clone();
        btn_mode_segment.connect_clicked(move |_| {
            if let Some(c_mode_s) = c_mode_s.upgrade() {
                c_mode_s.set_eraser_mode(EraserMode::Segment);
            }
            u_mode_s(EraserMode::Segment);
            p_mode_s.borrow_mut().eraser_mode = EraserMode::Segment;
            let _ = p_mode_s.borrow().save();
        });

        mode_box.append(&btn_mode_whole);
        mode_box.append(&btn_mode_segment);
        eraser_pop_box.append(&mode_box);

        // Etichetta sezione raggio
        let lbl_radius_section = Label::builder()
            .label("RAGGIO D'AZIONE")
            .xalign(0.0)
            .css_classes(["dms-popover-section-title"])
            .build();
        eraser_pop_box.append(&lbl_radius_section);

        // Slider raggio (4.0..=64.0 px)
        let radius_scale = Scale::with_range(Orientation::Horizontal, 4.0, 64.0, 1.0);
        radius_scale.set_value(initial_eraser_radius);
        radius_scale.set_width_request(220);
        radius_scale.set_css_classes(&["dms-pill-scale"]);
        eraser_pop_box.append(&radius_scale);

        // Chip preset rapidi (Fine 8px, Medio 16px, Grande 32px)
        let presets_box = GtkBox::builder()
            .orientation(Orientation::Horizontal)
            .spacing(6)
            .homogeneous(true)
            .build();

        let presets_data: [(&str, f64); 3] = [("Fine", 8.0), ("Medio", 16.0), ("Grande", 32.0)];

        let preset_buttons: Rc<RefCell<Vec<(Button, f64)>>> = Rc::new(RefCell::new(Vec::new()));
        let radius_preset_anchor = preset_buttons.clone();

        for (name, preset_val) in presets_data {
            let p_btn = Button::builder()
                .label(name)
                .tooltip_text(format!("{:.0} px", preset_val))
                .css_classes(["dms-preset-chip"])
                .build();
            if (initial_eraser_radius - preset_val).abs() < 0.5 {
                p_btn.add_css_class("active");
            }
            let s_ref = radius_scale.clone();
            p_btn.connect_clicked(move |_| {
                s_ref.set_value(preset_val);
            });
            presets_box.append(&p_btn);
            preset_buttons.borrow_mut().push((p_btn, preset_val));
        }
        eraser_pop_box.append(&presets_box);

        let c_scale = Rc::downgrade(&canvas);
        let val_lbl_clone = lbl_radius_val.clone();
        let preset_btns_clone = Rc::downgrade(&preset_buttons);
        let prefs_scale = prefs.clone();
        let save_debounce_eraser = Rc::new(RefCell::new(None));
        let save_debounce_eraser_cb = save_debounce_eraser.clone();

        radius_scale.connect_value_changed(move |scale| {
            let val = scale.value().round().clamp(4.0, 64.0);
            if let Some(c_scale) = c_scale.upgrade() {
                c_scale.set_eraser_radius(val);
            }
            val_lbl_clone.set_label(&format!("{:.0} px", val));

            if let Some(preset_btns_clone) = preset_btns_clone.upgrade() {
                for (btn, preset_val) in preset_btns_clone.borrow().iter() {
                    if (val - preset_val).abs() < 0.5 {
                        btn.add_css_class("active");
                    } else {
                        btn.remove_css_class("active");
                    }
                }
            }

            prefs_scale.borrow_mut().eraser_radius = val;
            schedule_pref_save(&prefs_scale, &save_debounce_eraser_cb);
        });

        eraser_popover.set_child(Some(&eraser_pop_box));

        // --- Popover Puntatore Laser (Regolazione Spessore e Preset) ---
        let laser_btn = laser_btn_opt.expect("laser pointer button must exist");
        laser_popover.set_parent(&laser_btn);

        let right_click_laser = GestureClick::builder()
            .button(gdk::BUTTON_SECONDARY)
            .build();
        let pop_rc_laser = laser_popover.downgrade();
        let tools_rc_laser = Rc::downgrade(&tool_buttons);
        let btn_rc_laser = laser_btn.downgrade();
        let canvas_rc_laser = Rc::downgrade(&canvas);
        right_click_laser.connect_pressed(move |gesture, _n, _x, _y| {
            gesture.set_state(gtk4::EventSequenceState::Claimed);
            if let Some(tools_rc_laser) = tools_rc_laser.upgrade() {
                for b in tools_rc_laser.borrow().iter() {
                    b.remove_css_class("active");
                }
            }
            if let Some(btn_rc_laser) = btn_rc_laser.upgrade() {
                btn_rc_laser.add_css_class("active");
            }
            if let Some(canvas_rc_laser) = canvas_rc_laser.upgrade() {
                canvas_rc_laser.set_active_tool(ActiveTool::LaserPointer);
            }
            if let Some(pop_rc_laser) = pop_rc_laser.upgrade() {
                pop_rc_laser.popup();
            }
        });
        laser_btn.add_controller(right_click_laser);

        let long_press_laser = GestureLongPress::new();
        long_press_laser.set_touch_only(false);
        let pop_lp_laser = laser_popover.downgrade();
        let tools_lp_laser = Rc::downgrade(&tool_buttons);
        let btn_lp_laser = laser_btn.downgrade();
        let canvas_lp_laser = Rc::downgrade(&canvas);
        long_press_laser.connect_pressed(move |_gesture, _x, _y| {
            if let Some(tools_lp_laser) = tools_lp_laser.upgrade() {
                for b in tools_lp_laser.borrow().iter() {
                    b.remove_css_class("active");
                }
            }
            if let Some(btn_lp_laser) = btn_lp_laser.upgrade() {
                btn_lp_laser.add_css_class("active");
            }
            if let Some(canvas_lp_laser) = canvas_lp_laser.upgrade() {
                canvas_lp_laser.set_active_tool(ActiveTool::LaserPointer);
            }
            if let Some(pop_lp_laser) = pop_lp_laser.upgrade() {
                pop_lp_laser.popup();
            }
        });
        laser_btn.add_controller(long_press_laser);

        let laser_pop_box = GtkBox::builder()
            .orientation(Orientation::Vertical)
            .spacing(10)
            .margin_start(10)
            .margin_end(10)
            .margin_top(8)
            .margin_bottom(8)
            .build();

        let laser_title_box = GtkBox::builder()
            .orientation(Orientation::Horizontal)
            .spacing(8)
            .build();
        let lbl_laser_title = Label::builder()
            .label("Puntatore Laser")
            .xalign(0.0)
            .hexpand(true)
            .css_classes(["brand-title"])
            .build();
        laser_title_box.append(&lbl_laser_title);

        let lbl_laser_val = Label::builder()
            .label(format!("{:.1} pt", initial_laser_width))
            .xalign(1.0)
            .css_classes(["thick-value"])
            .build();
        laser_title_box.append(&lbl_laser_val);
        laser_pop_box.append(&laser_title_box);

        let lbl_laser_section = Label::builder()
            .label("SPESSORE FASCIO")
            .xalign(0.0)
            .css_classes(["dms-popover-section-title"])
            .build();
        laser_pop_box.append(&lbl_laser_section);

        let laser_scale = Scale::with_range(Orientation::Horizontal, 1.5, 20.0, 0.5);
        laser_scale.set_value(initial_laser_width);
        laser_scale.set_width_request(220);
        laser_scale.set_css_classes(&["dms-pill-scale"]);

        // Preview live del raggio laser con Cairo
        let laser_preview = DrawingArea::builder()
            .content_width(220)
            .content_height(28)
            .css_classes(["caliber-preview"])
            .build();

        let scale_prev_clone = laser_scale.downgrade();
        laser_preview.set_draw_func(move |_area, cr, width, height| {
            let Some(scale_prev_clone) = scale_prev_clone.upgrade() else {
                return;
            };
            let w = width as f64;
            let h = height as f64;
            let width_pt = scale_prev_clone.value();
            let cy = h / 2.0;
            let pad_x = 24.0;

            cr.set_line_cap(cairo::LineCap::Round);

            // Glow rosso rubino saturo
            let glow_w = (width_pt * 2.8).clamp(3.0, 32.0);
            cr.set_line_width(glow_w);
            cr.set_source_rgba(1.0, 0.0, 0.05, 0.50);
            cr.move_to(pad_x, cy);
            cr.line_to(w - pad_x, cy);
            let _ = cr.stroke();

            // Fascio principale rosso fuoco intenso
            let core_w = width_pt.clamp(1.5, 20.0);
            cr.set_line_width(core_w);
            cr.set_source_rgba(1.0, 0.03, 0.07, 0.95);
            cr.move_to(pad_x, cy);
            cr.line_to(w - pad_x, cy);
            let _ = cr.stroke();

            // Anima calda
            if core_w >= 2.5 {
                cr.set_line_width(core_w * 0.40);
                cr.set_source_rgba(1.0, 0.32, 0.28, 0.98);
                cr.move_to(pad_x, cy);
                cr.line_to(w - pad_x, cy);
                let _ = cr.stroke();
            }
        });
        laser_pop_box.append(&laser_preview);
        laser_pop_box.append(&laser_scale);

        // Chip preset rapidi: Fine (2.5), Normale (5.0), Spesso (8.0), Largo (14.0)
        let laser_presets_box = GtkBox::builder()
            .orientation(Orientation::Horizontal)
            .spacing(6)
            .homogeneous(true)
            .build();

        let laser_presets_data: [(&str, f64); 4] = [
            ("Fine", 2.5),
            ("Normale", 5.0),
            ("Spesso", 8.0),
            ("Largo", 14.0),
        ];

        let laser_preset_buttons: Rc<RefCell<Vec<(Button, f64)>>> =
            Rc::new(RefCell::new(Vec::new()));
        let laser_preset_anchor = laser_preset_buttons.clone();

        for (name, preset_val) in laser_presets_data {
            let p_btn = Button::builder()
                .label(name)
                .tooltip_text(format!("{:.1} pt", preset_val))
                .css_classes(["dms-preset-chip"])
                .build();
            if (initial_laser_width - preset_val).abs() < 0.25 {
                p_btn.add_css_class("active");
            }
            let s_ref = laser_scale.clone();
            p_btn.connect_clicked(move |_| {
                s_ref.set_value(preset_val);
            });
            laser_presets_box.append(&p_btn);
            laser_preset_buttons.borrow_mut().push((p_btn, preset_val));
        }
        laser_pop_box.append(&laser_presets_box);

        let c_scale_laser = Rc::downgrade(&canvas);
        let val_lbl_laser = lbl_laser_val.clone();
        let laser_prev_clone = laser_preview.clone();
        let preset_btns_laser = Rc::downgrade(&laser_preset_buttons);
        let prefs_scale_laser = prefs.clone();
        let save_debounce_laser = Rc::new(RefCell::new(None));
        let save_debounce_laser_cb = save_debounce_laser.clone();

        laser_scale.connect_value_changed(move |scale| {
            let val = scale.value().clamp(1.5, 24.0);
            if let Some(c_scale_laser) = c_scale_laser.upgrade() {
                c_scale_laser.set_laser_width(val);
            }
            val_lbl_laser.set_label(&format!("{:.1} pt", val));
            laser_prev_clone.queue_draw();

            if let Some(preset_btns_laser) = preset_btns_laser.upgrade() {
                for (btn, preset_val) in preset_btns_laser.borrow().iter() {
                    if (val - preset_val).abs() < 0.25 {
                        btn.add_css_class("active");
                    } else {
                        btn.remove_css_class("active");
                    }
                }
            }

            prefs_scale_laser.borrow_mut().laser_width = val;
            schedule_pref_save(&prefs_scale_laser, &save_debounce_laser_cb);
        });

        laser_popover.set_child(Some(&laser_pop_box));

        overlay.add_overlay(&island_box);

        // =========================================================================
        // 3. AZIONI RAPIDE IN ALTO A DESTRA (y: 16)
        // =========================================================================
        let right_actions_box = GtkBox::builder()
            .orientation(Orientation::Horizontal)
            .spacing(10)
            .valign(Align::Start)
            .halign(Align::End)
            .margin_end(22)
            .margin_top(16)
            .build();

        // Pulsante Esporta / Salva
        let btn_export = Button::builder()
            .child(&create_icon(IconKind::Export, 18, None))
            .tooltip_text("Esporta & Salvataggio (Ctrl+S)")
            .css_classes(["dms-action-btn"])
            .build();

        let export_popover = Popover::builder()
            .css_classes(["dms-popover", "dms-context-popover"])
            .build();
        export_popover.set_parent(&btn_export);

        let export_box = GtkBox::builder()
            .orientation(Orientation::Vertical)
            .spacing(2)
            .margin_start(4)
            .margin_end(4)
            .margin_top(4)
            .margin_bottom(4)
            .build();

        let lbl_group1 = Label::builder()
            .label("Documento")
            .xalign(0.0)
            .css_classes(["dms-popover-section-title"])
            .build();
        export_box.append(&lbl_group1);

        let make_export_item = |icon_kind: IconKind, title: &str, badge_text: &str| -> Button {
            let row = GtkBox::builder()
                .orientation(Orientation::Horizontal)
                .spacing(10)
                .valign(Align::Center)
                .build();

            let icon = create_icon(icon_kind, 16, None);
            let lbl = Label::builder()
                .label(title)
                .xalign(0.0)
                .hexpand(true)
                .build();
            let badge = Label::builder()
                .label(badge_text)
                .valign(Align::Center)
                .css_classes(["dms-shortcut-badge"])
                .build();

            row.append(&icon);
            row.append(&lbl);
            row.append(&badge);

            Button::builder()
                .child(&row)
                .css_classes(["dms-menu-item-btn", "dms-action-card"])
                .build()
        };

        // Salva (.uninote)
        let card_save = make_export_item(IconKind::Export, "Salva", "Ctrl+S");
        let c_save = Rc::downgrade(&canvas);
        let win_save = window.downgrade();
        let exp_pop_ref = export_popover.downgrade();
        card_save.connect_clicked(move |_| {
            if let Some(pop) = exp_pop_ref.upgrade() {
                pop.popdown();
            }
            let Some(c_save) = c_save.upgrade() else {
                return;
            };
            let Some(win_save) = win_save.upgrade() else {
                return;
            };
            let state_rc = c_save.state();
            let st = state_rc.borrow();
            if let Some(ref path) = st.file_path {
                let path_clone = path.clone();
                drop(st);
                if let Err(err) = c_save.save_as(path_clone) {
                    eprintln!("[UniNote] Errore salvataggio documento: {err}");
                    show_error_dialog(
                        &win_save,
                        "Errore salvataggio documento",
                        &format!("Impossibile salvare il documento: {err}"),
                    );
                }
            } else {
                drop(st);
                let dialog = FileDialog::builder()
                    .title("Salva Quaderno UniNote")
                    .initial_name("quaderno.uninote")
                    .modal(true)
                    .build();
                let c_ref = c_save.clone();
                let win_save_err = win_save.downgrade();
                dialog.save(Some(&win_save), gio::Cancellable::NONE, move |res| {
                    if let Ok(file) = res {
                        if let Some(path) = file.path() {
                            if let Err(err) = c_ref.save_as(path) {
                                eprintln!("[UniNote] Errore salvataggio documento: {err}");
                                if let Some(win) = win_save_err.upgrade() {
                                    show_error_dialog(
                                        &win,
                                        "Errore salvataggio documento",
                                        &format!("Impossibile salvare il documento: {err}"),
                                    );
                                }
                            }
                        }
                    }
                });
            }
        });
        export_box.append(&card_save);

        // Nuovo Quaderno
        let card_new = make_export_item(IconKind::Add, "Nuovo quaderno", "Ctrl+N");
        let c_new = Rc::downgrade(&canvas);
        let d_new = Rc::downgrade(&dashboard);
        let win_new = window.downgrade();
        let sync_new = sync_page_dock_slot.clone();
        let exp_pop_ref2 = export_popover.downgrade();
        card_new.connect_clicked(move |_| {
            if let Some(pop) = exp_pop_ref2.upgrade() {
                pop.popdown();
            }
            let Some(win_new) = win_new.upgrade() else {
                return;
            };
            let Some(c_new) = c_new.upgrade() else {
                return;
            };
            let Some(d_new) = d_new.upgrade() else {
                return;
            };
            let previous_path = c_new.file_path();
            c_new.new_document();
            if c_new.file_path() == previous_path {
                show_error_dialog(
                    &win_new,
                    "Errore creazione documento",
                    "Impossibile creare un nuovo quaderno con autosave. Verifica i permessi della cartella note.",
                );
                return;
            }
            register_recent_from_canvas(&c_new, &d_new);
            if let Some(sync) = sync_new.borrow().as_ref() {
                sync();
            }
            let title = c_new.document_title();
            win_new.set_title(Some(&format!("UniNote — {}", title)));
        });
        export_box.append(&card_new);

        // Separatore orizzontale
        let sep = gtk4::Separator::new(Orientation::Horizontal);
        sep.add_css_class("dms-menu-separator");
        export_box.append(&sep);

        // Group 2: Esporta
        let lbl_group2 = Label::builder()
            .label("Esporta")
            .xalign(0.0)
            .css_classes(["dms-popover-section-title"])
            .build();
        export_box.append(&lbl_group2);

        let make_pdf_export_item = |is_dark: bool| -> Button {
            let (label, suffix, dialog_title, log_label) = if is_dark {
                (
                    "Esporta in PDF (Scuro)",
                    "_scuro",
                    "Esporta Documento PDF (Scuro / Come a schermo)",
                    "Scuro",
                )
            } else {
                (
                    "Esporta in PDF (Chiaro)",
                    "",
                    "Esporta Documento PDF (Chiaro / Stampa)",
                    "Chiaro",
                )
            };

            let card = make_export_item(IconKind::Page, label, ".pdf");
            let c_pdf = Rc::downgrade(&canvas);
            let win_pdf = window.downgrade();
            let exp_pop_ref = export_popover.downgrade();
            card.connect_clicked(move |_| {
                if let Some(pop) = exp_pop_ref.upgrade() {
                    pop.popdown();
                }
                let Some(win_pdf) = win_pdf.upgrade() else {
                    return;
                };
                let Some(c_pdf) = c_pdf.upgrade() else {
                    return;
                };
                let doc_title = c_pdf.state().borrow().document.title.clone();
                let initial_file = if doc_title.trim().is_empty() {
                    if is_dark {
                        "quaderno_scuro.pdf".to_string()
                    } else {
                        "quaderno.pdf".to_string()
                    }
                } else {
                    format!("{}{}.pdf", doc_title, suffix)
                };

                let dialog = FileDialog::builder()
                    .title(dialog_title)
                    .initial_name(&initial_file)
                    .modal(true)
                    .build();

                let filter = gtk4::FileFilter::new();
                filter.set_name(Some("Documento PDF (*.pdf)"));
                filter.add_pattern("*.pdf");
                filter.add_mime_type("application/pdf");
                let filters = gio::ListStore::new::<gtk4::FileFilter>();
                filters.append(&filter);
                dialog.set_filters(Some(&filters));

                let c_ref = c_pdf.clone();
                let win_pdf_err = win_pdf.downgrade();
                dialog.save(Some(&win_pdf), gio::Cancellable::NONE, move |res| {
                    if let Ok(file) = res {
                        if let Some(path) = file.path() {
                            let mut export_path = path;
                            if export_path.extension().is_none() {
                                export_path.set_extension("pdf");
                            }
                            let options = crate::pdf_export::PdfExportOptions { is_dark };
                            if let Err(e) = c_ref.export_pdf_with_options(&export_path, &options) {
                                eprintln!(
                                    "Errore durante l'esportazione PDF ({}): {}",
                                    log_label, e
                                );
                                if let Some(win) = win_pdf_err.upgrade() {
                                    show_error_dialog(
                                        &win,
                                        "Errore esportazione PDF",
                                        &format!(
                                            "Impossibile esportare il PDF ({}): {}",
                                            log_label, e
                                        ),
                                    );
                                }
                            }
                        }
                    }
                });
            });
            card
        };

        // Documento PDF (.pdf) - Chiaro / Stampa
        let card_pdf = make_pdf_export_item(false);
        export_box.append(&card_pdf);

        // Documento PDF (.pdf) - Scuro / Come a schermo
        let card_pdf_dark = make_pdf_export_item(true);
        export_box.append(&card_pdf_dark);

        // Pacchetto Portabile (.uninote)
        let card_portable = make_export_item(IconKind::Copy, "Copia portabile", ".uninote");
        let c_port = Rc::downgrade(&canvas);
        let win_port = window.downgrade();
        let exp_pop_ref3 = export_popover.downgrade();
        card_portable.connect_clicked(move |_| {
            if let Some(pop) = exp_pop_ref3.upgrade() {
                pop.popdown();
            }
            let Some(win_port) = win_port.upgrade() else {
                return;
            };
            let Some(c_port) = c_port.upgrade() else {
                return;
            };
            let dialog = FileDialog::builder()
                .title("Esporta Pacchetto Portabile UniNote")
                .initial_name("quaderno_portabile.uninote")
                .modal(true)
                .build();
            let c_ref = c_port.clone();
            let win_port_err = win_port.downgrade();
            dialog.save(Some(&win_port), gio::Cancellable::NONE, move |res| {
                if let Ok(file) = res {
                    if let Some(path) = file.path() {
                        if let Err(err) = c_ref.export_portable_copy(path) {
                            eprintln!("[UniNote] Errore copia portabile: {err}");
                            if let Some(win) = win_port_err.upgrade() {
                                show_error_dialog(
                                    &win,
                                    "Errore esportazione copia portabile",
                                    &format!("Impossibile esportare il pacchetto portabile: {err}"),
                                );
                            }
                        }
                    }
                }
            });
        });
        export_box.append(&card_portable);

        export_popover.set_child(Some(&export_box));
        let exp_ref = export_popover.downgrade();
        btn_export.connect_clicked(move |_| {
            if let Some(pop) = exp_ref.upgrade() {
                pop.popup();
            }
        });
        right_actions_box.append(&btn_export);

        // Pulsante Impostazioni & Control Center DMS
        let btn_settings = Button::builder()
            .child(&create_icon(IconKind::Settings, 18, None))
            .tooltip_text("Pannello Hardware DMS & Telemetria")
            .css_classes(["dms-action-btn"])
            .build();

        let settings_popover = Popover::builder().css_classes(["dms-popover"]).build();
        settings_popover.set_parent(&btn_settings);

        let settings_box = GtkBox::builder()
            .orientation(Orientation::Vertical)
            .spacing(10)
            .margin_start(12)
            .margin_end(12)
            .margin_top(10)
            .margin_bottom(10)
            .build();

        let lbl_settings_title = Label::builder()
            .label("Control Center UniNote DMS")
            .xalign(0.0)
            .css_classes(["brand-title"])
            .build();
        settings_box.append(&lbl_settings_title);

        // Toggle Overlay HUD Diagnostico
        let hud_ref_toggle = hud.clone();
        let btn_hud_toggle = Button::builder()
            .label("Overlay Telemetria HUD (F12)")
            .css_classes(["dms-tool-btn-neutral"])
            .build();
        btn_hud_toggle.connect_clicked(move |_| {
            let vis = hud_ref_toggle.is_visible();
            hud_ref_toggle.set_visible(!vis);
        });
        settings_box.append(&btn_hud_toggle);

        // Sezione Rifiuto Palmo
        let lbl_palm = Label::builder()
            .label("Riconoscimento Palmo:")
            .xalign(0.0)
            .build();
        settings_box.append(&lbl_palm);

        let touch_strings = [
            "Solo Gesti Pan/Zoom (Consigliato)",
            "Touch Totalmente Bloccato (OFF)",
        ];
        let dropdown_touch = DropDown::from_strings(&touch_strings);
        let initial_touch_mode = canvas.state().borrow().palm_engine.touch_mode();
        dropdown_touch.set_selected(if initial_touch_mode == TouchMode::Off {
            1
        } else {
            0
        });
        let canvas_touch = Rc::downgrade(&canvas);
        let hud_touch = hud.clone();
        dropdown_touch.connect_selected_notify(move |dd| {
            let mode = match dd.selected() {
                0 => TouchMode::GesturesOnly,
                _ => TouchMode::Off,
            };
            if let Some(canvas_touch) = canvas_touch.upgrade() {
                canvas_touch
                    .state()
                    .borrow_mut()
                    .palm_engine
                    .set_touch_mode(mode);
            }
            hud_touch.update_metrics(|m| m.touch_mode = mode);
            hud_touch.refresh_view();
        });
        settings_box.append(&dropdown_touch);

        // Sezione Soglia Pressione Punta (Anti-Hover)
        let lbl_thresh = Label::builder()
            .label("Soglia Punta Anti-Hover:")
            .xalign(0.0)
            .build();
        settings_box.append(&lbl_thresh);

        let thresh_strings = [
            "0.065 (Ottimale MPP Prova 7)",
            "0.080 (Pressione Decisa)",
            "0.120 (Alta Resistenza)",
            "0.040 (Sensibile)",
            "0.020 (Ultra Sensibile)",
        ];
        let dropdown_thresh = DropDown::from_strings(&thresh_strings);
        let initial_thresh = canvas.state().borrow().tip_pressure_threshold;
        let initial_thresh_idx = if (initial_thresh - 0.065).abs() < 0.01 {
            0
        } else if (initial_thresh - 0.080).abs() < 0.005 {
            1
        } else if (initial_thresh - 0.120).abs() < 0.005 {
            2
        } else if (initial_thresh - 0.040).abs() < 0.005 {
            3
        } else if (initial_thresh - 0.020).abs() < 0.005 {
            4
        } else {
            0
        };
        dropdown_thresh.set_selected(initial_thresh_idx);
        let canvas_thresh = Rc::downgrade(&canvas);
        let hud_thresh = hud.clone();
        dropdown_thresh.connect_selected_notify(move |dd| {
            let new_thresh = match dd.selected() {
                0 => 0.065,
                1 => 0.080,
                2 => 0.120,
                3 => 0.040,
                _ => 0.020,
            };
            if let Some(canvas_thresh) = canvas_thresh.upgrade() {
                canvas_thresh.state().borrow_mut().tip_pressure_threshold = new_thresh;
            }
            hud_thresh.update_metrics(|m| m.tip_threshold = new_thresh);
            hud_thresh.refresh_view();
        });
        settings_box.append(&dropdown_thresh);

        // Sezione Pipeline Smoothing
        let lbl_mode = Label::builder()
            .label("Algoritmo Tratto:")
            .xalign(0.0)
            .build();
        settings_box.append(&lbl_mode);

        let mode_strings = [
            "Spline Catmull-Rom (Naturale)",
            "One Euro Filter + Spline",
            "Baseline Diretto",
        ];
        let dropdown_mode = DropDown::from_strings(&mode_strings);
        let initial_pipeline = canvas.state().borrow().pipeline_mode;
        dropdown_mode.set_selected(match initial_pipeline {
            PipelineMode::CatmullRomSpline => 0,
            PipelineMode::OneEuroFiltered => 1,
            PipelineMode::Baseline => 2,
        });
        let canvas_smooth = Rc::downgrade(&canvas);
        let hud_smooth = hud.clone();
        dropdown_mode.connect_selected_notify(move |dd| {
            let new_mode = match dd.selected() {
                0 => PipelineMode::CatmullRomSpline,
                1 => PipelineMode::OneEuroFiltered,
                _ => PipelineMode::Baseline,
            };
            let Some(canvas_smooth) = canvas_smooth.upgrade() else {
                return;
            };
            canvas_smooth.state().borrow_mut().pipeline_mode = new_mode;
            hud_smooth.update_metrics(|m| m.pipeline_mode = new_mode);
            hud_smooth.refresh_view();
            canvas_smooth.widget().queue_draw();
        });
        settings_box.append(&dropdown_mode);

        let btn_full_settings = Button::builder()
            .label("Tutte le impostazioni...")
            .css_classes(["dms-tool-btn-neutral"])
            .build();
        let win_full_settings = window.downgrade();
        let pop_full_settings = settings_popover.downgrade();
        btn_full_settings.connect_clicked(move |_| {
            if let Some(pop) = pop_full_settings.upgrade() {
                pop.popdown();
            }
            let Some(win_full_settings) = win_full_settings.upgrade() else {
                return;
            };
            let settings_win = crate::settings::UniNoteSettingsWindow::new();
            settings_win.set_transient_for(Some(&win_full_settings));
            settings_win.set_modal(true);
            settings_win.present();
        });
        settings_box.append(&btn_full_settings);

        settings_popover.set_child(Some(&settings_box));
        let pop_settings_click = settings_popover.downgrade();
        btn_settings.connect_clicked(move |_| {
            if let Some(pop) = pop_settings_click.upgrade() {
                pop.popup();
            }
        });
        right_actions_box.append(&btn_settings);

        overlay.add_overlay(&right_actions_box);

        // =========================================================================
        // 4. DOCK PENNE A SINISTRA (x: 22, y: draggable, larghezza 54px)
        // =========================================================================
        let dock_initial_y = clamp_dock_y(prefs.borrow().dock_y, window.height() as f64, 0.0);
        let left_dock = GtkBox::builder()
            .orientation(Orientation::Vertical)
            .spacing(6)
            .valign(Align::Start)
            .halign(Align::Start)
            .margin_start(22)
            .margin_top(dock_initial_y as i32)
            .css_classes(["dms-left-dock"])
            .build();

        let reclamp_dock = {
            let dock = left_dock.clone();
            let win = window.downgrade();
            Rc::new(move || {
                let win_h = win.upgrade().map(|w| w.height() as f64).unwrap_or(0.0);
                let dock_h = dock.height() as f64;
                let current = dock.margin_top() as f64;
                let clamped = clamp_dock_y(current, win_h, dock_h);
                if (clamped - current).abs() > 0.5 {
                    dock.set_margin_top(clamped as i32);
                }
            })
        };
        {
            let reclamp_timer = reclamp_dock.clone();
            let win_timer = window.downgrade();
            glib::timeout_add_local(Duration::from_millis(250), move || {
                if win_timer.upgrade().is_none() {
                    return glib::ControlFlow::Break;
                }
                reclamp_timer();
                glib::ControlFlow::Continue
            });
        }

        // Maniglia dock interattiva con GestureDrag
        let handle_area = GtkBox::builder()
            .halign(Align::Center)
            .css_classes(["dms-dock-handle-area"])
            .build();

        let handle_bar = GtkBox::builder()
            .halign(Align::Center)
            .valign(Align::Center)
            .css_classes(["dms-dock-handle"])
            .build();
        handle_area.append(&handle_bar);

        let gesture_drag = GestureDrag::new();
        let start_top = Rc::new(Cell::new(0.0f64));
        let max_drag_y = Rc::new(Cell::new(72.0f64));

        let start_top_begin = start_top.clone();
        let max_drag_y_begin = max_drag_y.clone();
        let dock_begin = left_dock.clone();
        let win_begin = window.downgrade();
        gesture_drag.connect_drag_begin(move |_, _, _| {
            let init_y = dock_begin.margin_top() as f64;
            start_top_begin.set(init_y);
            let win_h = win_begin
                .upgrade()
                .map(|w| w.height() as f64)
                .unwrap_or(720.0);
            let dock_h = dock_begin.height() as f64;
            let max_y = (win_h - dock_h - 60.0).max(72.0);
            max_drag_y_begin.set(max_y);
        });

        let start_top_update = start_top.clone();
        let max_drag_y_update = max_drag_y.clone();
        let dock_update = left_dock.clone();
        gesture_drag.connect_drag_update(move |_, _, offset_y| {
            let init_y = start_top_update.get();
            let max_y = max_drag_y_update.get().max(72.0);
            let new_y = (init_y + offset_y).clamp(72.0, max_y);
            dock_update.set_margin_top(new_y as i32);
        });

        let dock_end = left_dock.clone();
        let prefs_drag_end = prefs.clone();
        gesture_drag.connect_drag_end(move |_, _, _| {
            let final_y = dock_end.margin_top() as f64;
            prefs_drag_end.borrow_mut().dock_y = final_y;
            let _ = prefs_drag_end.borrow().save();
        });
        handle_area.add_controller(gesture_drag);
        left_dock.append(&handle_area);

        // Contenitore verticale per i bottoni degli slot di inchiostro
        let slots_box = GtkBox::builder()
            .orientation(Orientation::Vertical)
            .spacing(6)
            .build();
        left_dock.append(&slots_box);

        let slot_buttons: Rc<RefCell<Vec<Button>>> = Rc::new(RefCell::new(Vec::new()));
        let slot_buttons_anchor = slot_buttons.clone();
        let dynamic_popovers: Rc<RefCell<Vec<glib::WeakRef<Popover>>>> =
            Rc::new(RefCell::new(Vec::new()));
        let dynamic_popovers_anchor = dynamic_popovers.clone();

        let create_slot_btn = {
            let slot_buttons = slot_buttons.clone();
            let prefs = prefs.clone();
            let canvas = Rc::downgrade(&canvas);
            let caliber_dot = caliber_dot.clone();
            let tool_buttons = tool_buttons.clone();
            let stroke_preview = stroke_preview.clone();
            let window = window.downgrade();
            let slots_box = slots_box.clone();
            let dynamic_popovers_reg = dynamic_popovers.clone();
            let reclamp_dock = reclamp_dock.clone();

            Rc::new(move |slot_cfg: PenSlotConfig| -> Button {
                let rgba = sanitize_rgba(slot_cfg.rgba);
                let pen_icon = create_icon(
                    IconKind::PenLine,
                    18,
                    Some(gdk::RGBA::new(
                        rgba.0 as f32,
                        rgba.1 as f32,
                        rgba.2 as f32,
                        rgba.3 as f32,
                    )),
                );

                let slot_btn = Button::builder()
                    .child(&pen_icon)
                    .tooltip_text(&slot_cfg.name)
                    .css_classes(["dms-pen-slot"])
                    .build();

                // Clic singolo: attiva lo slot
                let c_color = canvas.clone();
                let all_slots = Rc::downgrade(&slot_buttons);
                let slot_self = slot_btn.downgrade();
                let cal_dot_ref = caliber_dot.clone();
                let tool_btns_ref = tool_buttons.clone();
                let stroke_prev_ref = stroke_preview.clone();
                let prefs_click = prefs.clone();

                slot_btn.connect_clicked(move |_| {
                    let Some(slot_self) = slot_self.upgrade() else {
                        return;
                    };
                    let Some(all_slots) = all_slots.upgrade() else {
                        return;
                    };
                    let Some(c_color) = c_color.upgrade() else {
                        return;
                    };
                    let mut active_idx = 0;
                    for (idx, s) in all_slots.borrow().iter().enumerate() {
                        if s == &slot_self {
                            s.add_css_class("active");
                            active_idx = idx;
                        } else {
                            s.remove_css_class("active");
                        }
                    }

                    prefs_click.borrow_mut().active_slot_index = active_idx;
                    let _ = prefs_click.borrow().save();

                    let maybe_cfg = prefs_click.borrow().slots.get(active_idx).cloned();
                    if let Some(cfg) = maybe_cfg {
                        let cfg_rgba = sanitize_rgba(cfg.rgba);
                        c_color.set_pen_color(cfg_rgba);
                        c_color.set_active_tool(ActiveTool::Pen);

                        let tb = tool_btns_ref.borrow();
                        for (idx, b) in tb.iter().enumerate() {
                            if idx == 0 {
                                b.add_css_class("active");
                            } else {
                                b.remove_css_class("active");
                            }
                        }

                        append_markup_dot(&cal_dot_ref, cfg_rgba, &cfg.hex);
                    }

                    stroke_prev_ref.queue_draw();
                });

                // Clic secondario e Long press per aprire il menu contestuale (Modifica Colore / Elimina Penna)
                let slot_context_popover: Rc<RefCell<Option<glib::WeakRef<Popover>>>> =
                    Rc::new(RefCell::new(None));
                let open_context_menu = {
                    let slot_self = slot_btn.downgrade();
                    let all_slots = Rc::downgrade(&slot_buttons);
                    let prefs_edit = prefs.clone();
                    let c_color = canvas.clone();
                    let cal_dot_ref = caliber_dot.clone();
                    let stroke_prev_ref = stroke_preview.clone();
                    let win = window.clone();
                    let slots_box_ref = slots_box.downgrade();
                    let context_popover_cell = slot_context_popover.clone();
                    let dynamic_popovers_reg = dynamic_popovers_reg.clone();
                    let reclamp_dock = reclamp_dock.clone();

                    Rc::new(move || {
                        let Some(slot_self) = slot_self.upgrade() else {
                            return;
                        };
                        let Some(all_slots) = all_slots.upgrade() else {
                            return;
                        };
                        let idx = all_slots.borrow().iter().position(|b| b == &slot_self);
                        if idx.is_none() {
                            return;
                        };

                        if let Some(existing) = context_popover_cell
                            .borrow_mut()
                            .take()
                            .and_then(|weak| weak.upgrade())
                        {
                            if existing.is_visible() {
                                existing.popup();
                                *context_popover_cell.borrow_mut() = Some(existing.downgrade());
                                return;
                            }
                        }
                        let popover = Popover::builder()
                            .autohide(true)
                            .has_arrow(true)
                            .position(PositionType::Right)
                            .css_classes(["dms-popover"])
                            .build();
                        if !libadwaita::StyleManager::default().is_dark() {
                            popover.add_css_class("light-theme");
                        }
                        popover.set_parent(&slot_self);
                        let pop_weak = popover.downgrade();
                        popover.connect_closed(move |_| {
                            if let Some(pop) = pop_weak.upgrade() {
                                pop.unparent();
                            }
                        });
                        {
                            let mut registry = dynamic_popovers_reg.borrow_mut();
                            registry.retain(|weak| weak.upgrade().is_some());
                            registry.push(popover.downgrade());
                        }
                        *context_popover_cell.borrow_mut() = Some(popover.downgrade());

                        let menu_box = GtkBox::builder()
                            .orientation(Orientation::Vertical)
                            .spacing(4)
                            .margin_top(6)
                            .margin_bottom(6)
                            .margin_start(6)
                            .margin_end(6)
                            .build();

                        // 1. Modifica Colore
                        let edit_content = GtkBox::builder()
                            .orientation(Orientation::Horizontal)
                            .spacing(8)
                            .build();
                        edit_content.append(&create_icon(IconKind::Edit, 16, None));
                        edit_content.append(
                            &Label::builder()
                                .label("Modifica Colore...")
                                .xalign(0.0)
                                .build(),
                        );
                        let btn_edit = Button::builder()
                            .child(&edit_content)
                            .css_classes(["dms-menu-item-btn"])
                            .build();

                        let pop_edit = popover.downgrade();
                        let all_slots_edit = Rc::downgrade(&all_slots);
                        let slot_self_edit = slot_self.downgrade();
                        let prefs_edit_cb = prefs_edit.clone();
                        let win_edit = win.clone();
                        let c_color_edit = c_color.clone();
                        let cal_dot_edit = cal_dot_ref.clone();
                        let stroke_prev_edit = stroke_prev_ref.clone();

                        btn_edit.connect_clicked(move |_| {
                            if let Some(pop) = pop_edit.upgrade() {
                                pop.popdown();
                            }
                            let Some(win_edit_up) = win_edit.upgrade() else {
                                return;
                            };
                            let Some(all_slots_edit) = all_slots_edit.upgrade() else {
                                return;
                            };
                            let Some(slot_self_edit) = slot_self_edit.upgrade() else {
                                return;
                            };
                            let Some(c_color_edit) = c_color_edit.upgrade() else {
                                return;
                            };
                            let current_idx = all_slots_edit
                                .borrow()
                                .iter()
                                .position(|b| b == &slot_self_edit);
                            let Some(cur_slot_idx) = current_idx else {
                                return;
                            };

                            let current_rgba = prefs_edit_cb
                                .borrow()
                                .slots
                                .get(cur_slot_idx)
                                .map(|s| s.rgba)
                                .unwrap_or((0.0, 0.0, 0.0, 1.0));

                            let dialog = ColorDialog::builder()
                                .title("Modifica Colore Inchiostro")
                                .modal(true)
                                .build();

                            let initial = gdk::RGBA::new(
                                current_rgba.0 as f32,
                                current_rgba.1 as f32,
                                current_rgba.2 as f32,
                                current_rgba.3 as f32,
                            );

                            let slot_btn_inner = slot_self_edit.downgrade();
                            let prefs_cb = prefs_edit_cb.clone();
                            let c_color_cb = c_color_edit.clone();
                            let cal_dot_cb = cal_dot_edit.clone();
                            let stroke_prev_cb = stroke_prev_edit.clone();

                            dialog.choose_rgba(
                                Some(&win_edit_up),
                                Some(&initial),
                                gio::Cancellable::NONE,
                                move |res| {
                                    if let Ok(rgba) = res {
                                        let tuple = sanitize_rgba((
                                            rgba.red() as f64,
                                            rgba.green() as f64,
                                            rgba.blue() as f64,
                                            rgba.alpha() as f64,
                                        ));
                                        let hex = format!(
                                            "#{:02X}{:02X}{:02X}",
                                            (tuple.0 * 255.0) as u8,
                                            (tuple.1 * 255.0) as u8,
                                            (tuple.2 * 255.0) as u8
                                        );
                                        let name = format!("Personalizzato {}", hex);

                                        if let Some(slot) =
                                            prefs_cb.borrow_mut().slots.get_mut(cur_slot_idx)
                                        {
                                            slot.hex = hex.clone();
                                            slot.rgba = tuple;
                                            slot.name = name.clone();
                                        }
                                        let _ = prefs_cb.borrow().save();

                                        let new_icon =
                                            create_icon(IconKind::PenLine, 18, Some(rgba));
                                        if let Some(slot_btn_inner) = slot_btn_inner.upgrade() {
                                            slot_btn_inner.set_child(Some(&new_icon));
                                            slot_btn_inner.set_tooltip_text(Some(&name));
                                        }

                                        if prefs_cb.borrow().active_slot_index == cur_slot_idx {
                                            c_color_cb.set_pen_color(tuple);
                                            append_markup_dot(&cal_dot_cb, tuple, &hex);
                                            stroke_prev_cb.queue_draw();
                                        }
                                    }
                                },
                            );
                        });
                        menu_box.append(&btn_edit);

                        // 2. Elimina Penna (disabilitato se rimane un solo slot)
                        let del_content = GtkBox::builder()
                            .orientation(Orientation::Horizontal)
                            .spacing(8)
                            .build();
                        del_content.append(&create_icon(IconKind::Trash, 16, None));
                        del_content
                            .append(&Label::builder().label("Elimina Penna").xalign(0.0).build());
                        let btn_del = Button::builder()
                            .child(&del_content)
                            .css_classes(["dms-menu-item-btn", "destructive-action"])
                            .build();

                        let can_delete = prefs_edit.borrow().slots.len() > 1;
                        if !can_delete {
                            btn_del.set_sensitive(false);
                            btn_del.set_tooltip_text(Some(
                                "Impossibile eliminare l'unica penna rimasta",
                            ));
                        }

                        let pop_del = popover.downgrade();
                        let all_slots_del = Rc::downgrade(&all_slots);
                        let slot_self_del = slot_self.downgrade();
                        let prefs_del_cb = prefs_edit.clone();
                        let slots_box_del = slots_box_ref.clone();
                        let c_color_del = c_color.clone();
                        let cal_dot_del = cal_dot_ref.clone();
                        let stroke_prev_del = stroke_prev_ref.clone();
                        let reclamp_del = reclamp_dock.clone();

                        btn_del.connect_clicked(move |_| {
                            if let Some(pop) = pop_del.upgrade() {
                                pop.popdown();
                            }
                            let Some(all_slots_del) = all_slots_del.upgrade() else {
                                return;
                            };
                            let Some(slot_self_del) = slot_self_del.upgrade() else {
                                return;
                            };
                            let Some(c_color_del) = c_color_del.upgrade() else {
                                return;
                            };
                            let current_idx = all_slots_del
                                .borrow()
                                .iter()
                                .position(|b| b == &slot_self_del);
                            let Some(cur_slot_idx) = current_idx else {
                                return;
                            };

                            if prefs_del_cb.borrow_mut().remove_slot(cur_slot_idx) {
                                let _ = prefs_del_cb.borrow().save();
                                if let Some(slots_box_del) = slots_box_del.upgrade() {
                                    slots_box_del.remove(&slot_self_del);
                                }
                                all_slots_del.borrow_mut().remove(cur_slot_idx);

                                let active_idx = prefs_del_cb.borrow().active_slot_index;
                                for (i, btn) in all_slots_del.borrow().iter().enumerate() {
                                    if i == active_idx {
                                        btn.add_css_class("active");
                                    } else {
                                        btn.remove_css_class("active");
                                    }
                                }

                                let maybe_cfg =
                                    prefs_del_cb.borrow().slots.get(active_idx).cloned();
                                if let Some(cfg) = maybe_cfg {
                                    let cfg_rgba = sanitize_rgba(cfg.rgba);
                                    c_color_del.set_pen_color(cfg_rgba);
                                    append_markup_dot(&cal_dot_del, cfg_rgba, &cfg.hex);
                                    stroke_prev_del.queue_draw();
                                }
                                reclamp_del();
                            }
                        });
                        menu_box.append(&btn_del);

                        popover.set_child(Some(&menu_box));
                        popover.popup();
                    })
                };

                let right_click = GestureClick::builder()
                    .button(gdk::BUTTON_SECONDARY)
                    .build();
                let editor_rc = open_context_menu.clone();
                right_click.connect_pressed(move |_, _, _, _| {
                    editor_rc();
                });
                slot_btn.add_controller(right_click);

                let long_press = GestureLongPress::new();
                long_press.set_touch_only(false);
                let editor_lp = open_context_menu.clone();
                long_press.connect_pressed(move |_, _, _| {
                    editor_lp();
                });
                slot_btn.add_controller(long_press);

                slot_btn
            })
        };

        let create_slot_anchor = create_slot_btn.clone();

        // Renderizza slot iniziali da preferences
        let active_slot = prefs.borrow().active_slot_index;
        for (i, slot_cfg) in prefs.borrow().slots.iter().enumerate() {
            let btn = create_slot_btn(slot_cfg.clone());
            if i == active_slot {
                btn.add_css_class("active");
            }
            slots_box.append(&btn);
            slot_buttons.borrow_mut().push(btn);
        }

        // Tasto [+] Aggiungi colore
        let btn_add_color = Button::builder()
            .child(&create_icon(IconKind::Add, 14, None))
            .tooltip_text("Aggiungi Nuovo Colore Inchiostro")
            .css_classes(["dms-add-pen-btn"])
            .build();

        let win_color = window.downgrade();
        let prefs_add = prefs.clone();
        let slots_box_ref = slots_box.clone();
        let slot_buttons_ref = slot_buttons.clone();
        let create_slot_btn_ref = create_slot_btn.clone();
        let c_color_add = Rc::downgrade(&canvas);
        let cal_dot_add = caliber_dot.clone();
        let tool_btns_add = tool_buttons.clone();
        let stroke_prev_add = stroke_preview.clone();
        let reclamp_add = reclamp_dock.clone();

        btn_add_color.connect_clicked(move |_| {
            let dialog = ColorDialog::builder()
                .title("Aggiungi Nuovo Colore Inchiostro")
                .modal(true)
                .build();

            let prefs_cb = prefs_add.clone();
            let slots_box_cb = slots_box_ref.clone();
            let slot_buttons_cb = slot_buttons_ref.clone();
            let create_slot_btn_cb = create_slot_btn_ref.clone();
            let c_color_cb = c_color_add.clone();
            let cal_dot_cb = cal_dot_add.clone();
            let tool_btns_cb = tool_btns_add.clone();
            let stroke_prev_cb = stroke_prev_add.clone();
            let reclamp_cb = reclamp_add.clone();

            let Some(win_color) = win_color.upgrade() else {
                return;
            };
            dialog.choose_rgba(
                Some(&win_color),
                None::<&gdk::RGBA>,
                gio::Cancellable::NONE,
                move |res| {
                    if let Ok(rgba) = res {
                        let Some(c_color_cb) = c_color_cb.upgrade() else {
                            return;
                        };
                        let tuple = sanitize_rgba((
                            rgba.red() as f64,
                            rgba.green() as f64,
                            rgba.blue() as f64,
                            rgba.alpha() as f64,
                        ));
                        let hex = format!(
                            "#{:02X}{:02X}{:02X}",
                            (tuple.0 * 255.0) as u8,
                            (tuple.1 * 255.0) as u8,
                            (tuple.2 * 255.0) as u8
                        );
                        let name = format!("Personalizzato {}", hex);
                        let slot_cfg = PenSlotConfig::new(hex.clone(), tuple, name);

                        let new_idx = prefs_cb.borrow().slots.len();
                        prefs_cb.borrow_mut().slots.push(slot_cfg.clone());
                        prefs_cb.borrow_mut().active_slot_index = new_idx;
                        let _ = prefs_cb.borrow().save();

                        let new_btn = create_slot_btn_cb(slot_cfg);
                        new_btn.add_css_class("active");

                        for s in slot_buttons_cb.borrow().iter() {
                            s.remove_css_class("active");
                        }

                        slots_box_cb.append(&new_btn);
                        slot_buttons_cb.borrow_mut().push(new_btn);
                        reclamp_cb();

                        c_color_cb.set_pen_color(tuple);
                        c_color_cb.set_active_tool(ActiveTool::Pen);

                        let tb = tool_btns_cb.borrow();
                        for (idx, b) in tb.iter().enumerate() {
                            if idx == 0 {
                                b.add_css_class("active");
                            } else {
                                b.remove_css_class("active");
                            }
                        }

                        append_markup_dot(&cal_dot_cb, tuple, &hex);
                        stroke_prev_cb.queue_draw();
                    }
                },
            );
        });
        left_dock.append(&btn_add_color);
        reclamp_dock();

        overlay.add_overlay(&left_dock);

        // =========================================================================
        // 5. DOCK PAGINE E ZOOM INFERIORE (y: 794, larghezza 486px)
        // =========================================================================
        let bottom_dock = GtkBox::builder()
            .orientation(Orientation::Horizontal)
            .spacing(4)
            .valign(Align::End)
            .halign(Align::Center)
            .margin_bottom(16)
            .css_classes(["dms-pill-dense"])
            .build();

        // Navigazione Pagine: ‹ Pagina X di Y ›
        let btn_prev_page = Button::builder()
            .child(&create_icon(IconKind::ChevronLeft, 14, None))
            .tooltip_text("Pagina Precedente")
            .css_classes(["dms-zoom-btn"])
            .build();

        let page_icon = create_icon(IconKind::Page, 16, None);

        let lbl_page = Label::builder()
            .label("Pagina 1 di 1")
            .css_classes(["dock-page-text"])
            .build();

        let btn_next_page = Button::builder()
            .child(&create_icon(IconKind::ChevronRight, 14, None))
            .tooltip_text("Pagina Successiva")
            .css_classes(["dms-zoom-btn"])
            .build();

        let refresh_page_dock: Rc<dyn Fn()> = {
            let slot = sync_page_dock_slot.clone();
            Rc::new(move || {
                if let Some(sync) = slot.borrow().as_ref() {
                    sync();
                }
            })
        };

        let c_prev = Rc::downgrade(&canvas);
        let upd_prev = refresh_page_dock.clone();
        btn_prev_page.connect_clicked(move |_| {
            let Some(c_prev) = c_prev.upgrade() else {
                return;
            };
            let cur = c_prev.current_page_index();
            if cur > 0 {
                c_prev.scroll_to_page(cur - 1);
                upd_prev();
            }
        });

        let c_next = Rc::downgrade(&canvas);
        let upd_next = refresh_page_dock.clone();
        btn_next_page.connect_clicked(move |_| {
            let Some(c_next) = c_next.upgrade() else {
                return;
            };
            let cur = c_next.current_page_index();
            if cur + 1 < c_next.total_pages() {
                c_next.scroll_to_page(cur + 1);
                upd_next();
            }
        });

        let notebook_dock_box = GtkBox::builder()
            .orientation(Orientation::Horizontal)
            .spacing(4)
            .build();
        notebook_dock_box.append(&btn_prev_page);
        notebook_dock_box.append(&page_icon);
        notebook_dock_box.append(&lbl_page);
        notebook_dock_box.append(&btn_next_page);

        // Separatore 1
        let div_dock1 = GtkBox::builder().css_classes(["dms-dock-divider"]).build();
        notebook_dock_box.append(&div_dock1);

        // Tasto [+ Pagina] (Aggiunge una nuova pagina A4)
        let btn_add_page = Button::builder()
            .label("+ Pagina")
            .tooltip_text("Aggiungi Nuova Pagina A4")
            .css_classes(["dms-btn-add-page"])
            .build();
        let c_add = Rc::downgrade(&canvas);
        let upd_add = refresh_page_dock.clone();
        btn_add_page.connect_clicked(move |_| {
            if let Some(c_add) = c_add.upgrade() {
                let bg = {
                    let current_idx = c_add.current_page_index();
                    let state_rc = c_add.state();
                    let st = state_rc.borrow();
                    let pick = |bg: &PageBackground| match bg {
                        PageBackground::PdfPage { .. } => None,
                        other => Some(other.clone()),
                    };
                    st.document
                        .pages
                        .get(current_idx)
                        .and_then(|p| pick(&p.background))
                        .or_else(|| st.document.pages.last().and_then(|p| pick(&p.background)))
                        .unwrap_or(PageBackground::Grid { grid_size: 14.17 })
                };
                c_add.add_page(bg);
            }
            upd_add();
        });
        notebook_dock_box.append(&btn_add_page);

        // Separatore 2
        let div_dock2 = GtkBox::builder().css_classes(["dms-dock-divider"]).build();
        notebook_dock_box.append(&div_dock2);
        bottom_dock.append(&notebook_dock_box);

        // In modalità Lavagna Infinita: Tasto "Torna al centro"
        let whiteboard_dock_box = GtkBox::builder()
            .orientation(Orientation::Horizontal)
            .spacing(4)
            .build();
        let btn_recenter = Button::builder()
            .label("Torna al centro")
            .tooltip_text("Ripristina la vista all'origine della lavagna")
            .css_classes(["dms-btn-recenter"])
            .build();
        let c_recenter = Rc::downgrade(&canvas);
        btn_recenter.connect_clicked(move |_| {
            if let Some(c_recenter) = c_recenter.upgrade() {
                c_recenter.reset_zoom();
            }
        });
        whiteboard_dock_box.append(&btn_recenter);

        let div_dock_wb = GtkBox::builder().css_classes(["dms-dock-divider"]).build();
        whiteboard_dock_box.append(&div_dock_wb);
        bottom_dock.append(&whiteboard_dock_box);

        // Selettore Sfondo: Quadretti ▾
        let btn_grid_select = Button::builder()
            .label("Quadretti ▾")
            .tooltip_text("Scegli Sfondo Foglio")
            .css_classes(["dms-btn-grid-select"])
            .build();

        let grid_popover = Popover::builder().css_classes(["dms-popover"]).build();
        grid_popover.set_parent(&btn_grid_select);

        let grid_pop_box = GtkBox::builder()
            .orientation(Orientation::Vertical)
            .spacing(6)
            .margin_start(8)
            .margin_end(8)
            .margin_top(6)
            .margin_bottom(6)
            .build();

        let grid_options: [(&str, &str, PageBackground, &str); 3] = [
            (
                "Quadretti",
                "Quadretti ▾",
                PageBackground::Grid { grid_size: 14.17 },
                "grid",
            ),
            (
                "Righe",
                "Righe ▾",
                PageBackground::Ruled {
                    line_spacing: 22.68,
                    margin_left: 56.7,
                },
                "ruled",
            ),
            ("Bianco", "Bianco ▾", PageBackground::Blank, "blank"),
        ];

        let lbl_grid_title = Label::builder()
            .label("Tipo di Foglio")
            .xalign(0.0)
            .css_classes(["brand-title"])
            .build();
        grid_pop_box.append(&lbl_grid_title);

        let cards_row = GtkBox::builder()
            .orientation(Orientation::Horizontal)
            .spacing(10)
            .build();

        let paper_cards: Rc<RefCell<Vec<Button>>> = Rc::new(RefCell::new(Vec::new()));
        let paper_cards_anchor = paper_cards.clone();

        for (i, (card_title, label_text, bg_kind, kind_id)) in grid_options.into_iter().enumerate()
        {
            let card_box = GtkBox::builder()
                .orientation(Orientation::Vertical)
                .spacing(6)
                .halign(Align::Center)
                .valign(Align::Center)
                .build();

            let preview_area = DrawingArea::builder()
                .content_width(68)
                .content_height(80)
                .build();

            let kind_str = kind_id.to_string();
            preview_area.set_draw_func(move |_area, cr, width, height| {
                let w = width as f64;
                let h = height as f64;

                let r = 4.0;
                cr.save().expect("cairo save");
                cr.new_sub_path();
                cr.arc(w - r, r, r, -PI / 2.0, 0.0);
                cr.arc(w - r, h - r, r, 0.0, PI / 2.0);
                cr.arc(r, h - r, r, PI / 2.0, PI);
                cr.arc(r, r, r, PI, 3.0 * PI / 2.0);
                cr.close_path();

                // Foglio bianco caldo naturale
                cr.set_source_rgb(0.98, 0.98, 0.97);
                let _ = cr.fill_preserve();

                // Bordo foglio
                cr.set_source_rgba(0.70, 0.75, 0.78, 0.8);
                cr.set_line_width(0.8);
                let _ = cr.stroke();

                // Pattern interno con clip
                cr.new_sub_path();
                cr.arc(w - r, r, r, -PI / 2.0, 0.0);
                cr.arc(w - r, h - r, r, 0.0, PI / 2.0);
                cr.arc(r, h - r, r, PI / 2.0, PI);
                cr.arc(r, r, r, PI, 3.0 * PI / 2.0);
                cr.close_path();
                cr.clip();

                match kind_str.as_str() {
                    "grid" => {
                        // Griglia miniaturizzata da 5mm
                        cr.set_source_rgba(0.68, 0.78, 0.85, 0.75);
                        cr.set_line_width(0.6);
                        let step = 7.0;
                        let mut x = step;
                        while x < w {
                            cr.move_to(x, 0.0);
                            cr.line_to(x, h);
                            x += step;
                        }
                        let mut y = step;
                        while y < h {
                            cr.move_to(0.0, y);
                            cr.line_to(w, y);
                            y += step;
                        }
                        let _ = cr.stroke();
                    }
                    "ruled" => {
                        // Righe miniaturizzate
                        cr.set_source_rgba(0.68, 0.78, 0.85, 0.75);
                        cr.set_line_width(0.6);
                        let step = 9.0;
                        let mut y = 14.0;
                        while y < h {
                            cr.move_to(0.0, y);
                            cr.line_to(w, y);
                            y += step;
                        }
                        let _ = cr.stroke();

                        // Margine sinistro rosso/corallo
                        cr.set_source_rgba(1.0, 0.45, 0.42, 0.85);
                        cr.set_line_width(0.8);
                        cr.move_to(16.0, 0.0);
                        cr.line_to(16.0, h);
                        let _ = cr.stroke();
                    }
                    "blank" => {
                        // Foglio bianco naturale
                        cr.set_source_rgba(0.80, 0.85, 0.88, 0.35);
                        cr.set_line_width(0.5);
                        cr.move_to(8.0, 12.0);
                        cr.line_to(w - 8.0, 12.0);
                        let _ = cr.stroke();
                    }
                    _ => {}
                }

                cr.restore().expect("cairo restore");
            });

            card_box.append(&preview_area);

            let title_lbl = Label::builder()
                .label(card_title)
                .css_classes(["dms-paper-card-title"])
                .build();
            card_box.append(&title_lbl);

            let card_btn = Button::builder()
                .child(&card_box)
                .tooltip_text(card_title)
                .css_classes(["dms-paper-card"])
                .build();

            if i == 0 {
                card_btn.add_css_class("active");
            }

            let c_bg = Rc::downgrade(&canvas);
            let btn_grid_lbl = btn_grid_select.downgrade();
            let pop_close = grid_popover.downgrade();
            let all_cards = Rc::downgrade(&paper_cards);
            let this_card = card_btn.downgrade();

            card_btn.connect_clicked(move |_| {
                let Some(c_bg) = c_bg.upgrade() else {
                    return;
                };
                let Some(this_card) = this_card.upgrade() else {
                    return;
                };
                if let Some(all_cards) = all_cards.upgrade() {
                    for c in all_cards.borrow().iter() {
                        c.remove_css_class("active");
                    }
                }
                this_card.add_css_class("active");
                if let Some(pop_close) = pop_close.upgrade() {
                    pop_close.popdown();
                }
                c_bg.set_current_page_background(bg_kind.clone());
                if let Some(btn_grid_lbl) = btn_grid_lbl.upgrade() {
                    btn_grid_lbl.set_label(label_text);
                }
            });

            cards_row.append(&card_btn);
            paper_cards.borrow_mut().push(card_btn);
        }

        grid_pop_box.append(&cards_row);

        grid_popover.set_child(Some(&grid_pop_box));
        let grid_pop_ref = grid_popover.downgrade();
        btn_grid_select.connect_clicked(move |_| {
            if let Some(pop) = grid_pop_ref.upgrade() {
                pop.popup();
            }
        });
        bottom_dock.append(&btn_grid_select);

        // Sincronizza etichetta pagine, sensibilità frecce, sfondo selezionato e card attiva.
        let sync_page_dock: Rc<dyn Fn()> = {
            let c = Rc::downgrade(&canvas);
            let lbl = lbl_page.downgrade();
            let bp = btn_prev_page.downgrade();
            let bn = btn_next_page.downgrade();
            let grid_btn = btn_grid_select.downgrade();
            let cards = Rc::downgrade(&paper_cards);
            Rc::new(move || {
                let Some(c) = c.upgrade() else {
                    return;
                };
                let cur = c.current_page_index();
                let tot = c.total_pages();
                if let Some(lbl) = lbl.upgrade() {
                    lbl.set_label(&format!("Pagina {} di {}", cur + 1, tot));
                }
                if let Some(bp) = bp.upgrade() {
                    bp.set_sensitive(cur > 0);
                }
                if let Some(bn) = bn.upgrade() {
                    bn.set_sensitive(cur + 1 < tot);
                }
                let bg = {
                    let state_rc = c.state();
                    let st = state_rc.borrow();
                    st.document.pages.get(cur).map(|p| p.background.clone())
                };
                if let Some(bg) = bg {
                    let info = match bg {
                        PageBackground::Grid { .. } => Some((0usize, "Quadretti ▾")),
                        PageBackground::Ruled { .. } => Some((1usize, "Righe ▾")),
                        PageBackground::Blank => Some((2usize, "Bianco ▾")),
                        PageBackground::PdfPage { .. } => None,
                    };
                    if let Some((active_idx, label)) = info {
                        if let Some(grid_btn) = grid_btn.upgrade() {
                            grid_btn.set_label(label);
                        }
                        if let Some(cards) = cards.upgrade() {
                            for (idx, card) in cards.borrow().iter().enumerate() {
                                if idx == active_idx {
                                    card.add_css_class("active");
                                } else {
                                    card.remove_css_class("active");
                                }
                            }
                        }
                    }
                }
            })
        };
        *sync_page_dock_slot.borrow_mut() = Some(sync_page_dock.clone());
        sync_page_dock();

        // Aggiorna il paginatore allo scroll/pan (rotellina e touch) schedulando un refresh
        // dopo che il canvas ha applicato l'offset di viewport.
        {
            let scroll_pending = Rc::new(Cell::new(false));
            let refresh_scroll = refresh_page_dock.clone();
            let pending = scroll_pending.clone();
            let scroll_ctrl =
                gtk4::EventControllerScroll::new(gtk4::EventControllerScrollFlags::VERTICAL);
            scroll_ctrl.set_propagation_phase(gtk4::PropagationPhase::Capture);
            scroll_ctrl.connect_scroll(move |_, _dx, _dy| {
                if !pending.replace(true) {
                    let refresh = refresh_scroll.clone();
                    let pending_cb = pending.clone();
                    glib::timeout_add_local_once(Duration::from_millis(16), move || {
                        pending_cb.set(false);
                        refresh();
                    });
                }
                glib::Propagation::Proceed
            });
            canvas.widget().add_controller(scroll_ctrl);
        }

        // Separatore 3
        let div_dock3 = GtkBox::builder().css_classes(["dms-dock-divider"]).build();
        bottom_dock.append(&div_dock3);

        // Segmento Zoom: − 100% +
        let zoom_segment = GtkBox::builder()
            .orientation(Orientation::Horizontal)
            .spacing(2)
            .css_classes(["dms-zoom-segment"])
            .build();

        let btn_zoom_out = Button::builder()
            .child(&create_icon(IconKind::Minus, 12, None))
            .tooltip_text("Rimpicciolisci")
            .css_classes(["dms-zoom-btn"])
            .build();

        let lbl_zoom = Label::builder()
            .label("100%")
            .tooltip_text("Doppio clic per ripristinare 100%")
            .css_classes(["zoom-value"])
            .build();

        let btn_zoom_in = Button::builder()
            .child(&create_icon(IconKind::Add, 12, None))
            .tooltip_text("Ingrandisci")
            .css_classes(["dms-zoom-btn"])
            .build();

        let c_z_out = Rc::downgrade(&canvas);
        let lbl_z1 = lbl_zoom.clone();
        btn_zoom_out.connect_clicked(move |_| {
            let Some(c_z_out) = c_z_out.upgrade() else {
                return;
            };
            c_z_out.zoom_out();
            let z = (c_z_out.state().borrow().viewport.zoom * 100.0).round() as usize;
            lbl_z1.set_label(&format!("{}%", z));
        });

        let c_z_in = Rc::downgrade(&canvas);
        let lbl_z2 = lbl_zoom.clone();
        btn_zoom_in.connect_clicked(move |_| {
            let Some(c_z_in) = c_z_in.upgrade() else {
                return;
            };
            c_z_in.zoom_in();
            let z = (c_z_in.state().borrow().viewport.zoom * 100.0).round() as usize;
            lbl_z2.set_label(&format!("{}%", z));
        });

        let c_z_reset = Rc::downgrade(&canvas);
        let lbl_z3 = lbl_zoom.downgrade();
        let click_gesture = GestureClick::new();
        click_gesture.connect_pressed(move |_, n_press, _, _| {
            if n_press == 2 {
                let Some(c_z_reset) = c_z_reset.upgrade() else {
                    return;
                };
                let is_wb =
                    c_z_reset.state().borrow().document.format == DocumentFormat::Whiteboard;
                if is_wb {
                    c_z_reset.center_content();
                } else {
                    c_z_reset.reset_zoom();
                }
                let z = (c_z_reset.state().borrow().viewport.zoom * 100.0).round() as usize;
                if let Some(lbl_z3) = lbl_z3.upgrade() {
                    lbl_z3.set_label(&format!("{}%", z));
                }
            }
        });
        lbl_zoom.add_controller(click_gesture);

        // Sincronizzazione fluida continua con GestureZoom / pinch touch
        let lbl_zoom_live = lbl_zoom.downgrade();
        let refresh_zoom_page = refresh_page_dock.clone();
        canvas.connect_zoom_changed(move |zoom| {
            let pct = (zoom * 100.0).round() as usize;
            if let Some(lbl_zoom_live) = lbl_zoom_live.upgrade() {
                lbl_zoom_live.set_label(&format!("{}%", pct));
            }
            refresh_zoom_page();
        });

        zoom_segment.append(&btn_zoom_out);
        zoom_segment.append(&lbl_zoom);
        zoom_segment.append(&btn_zoom_in);
        bottom_dock.append(&zoom_segment);

        overlay.add_overlay(&bottom_dock);

        // =========================================================================
        // 6. OVERLAY DIAGNOSTICO HUD (Posizionato in basso a destra, attivabile con F12)
        // =========================================================================
        let hud_widget = hud.widget();
        hud_widget.set_halign(Align::End);
        hud_widget.set_valign(Align::End);
        hud_widget.set_margin_end(20);
        hud_widget.set_margin_bottom(80);
        overlay.add_overlay(hud_widget);

        // =========================================================================
        // 7. SCORCIATOIE DA TASTIERA GLOBALI
        // =========================================================================
        let key_controller = EventControllerKey::new();
        let c_keys = Rc::downgrade(&canvas);
        let win_keys = window.downgrade();
        let s_keys = stack.downgrade();
        let d_keys = dashboard.clone();
        let hud_keys = hud.clone();
        let lbl_zoom_sync = lbl_zoom.clone();
        let sync_keys = refresh_page_dock.clone();
        key_controller.connect_key_pressed(move |_ctrl, keyval, _keycode, modifier| {
            let Some(c_keys) = c_keys.upgrade() else {
                return glib::Propagation::Proceed;
            };
            let Some(win_keys) = win_keys.upgrade() else {
                return glib::Propagation::Proceed;
            };
            let is_ctrl = modifier.contains(gdk::ModifierType::CONTROL_MASK);
            let is_shift = modifier.contains(gdk::ModifierType::SHIFT_MASK);
            let stack_on_editor = s_keys
                .upgrade()
                .is_some_and(|s| s.visible_child_name().is_some_and(|n| n == "editor"));
            let editable_focused = gtk4::prelude::GtkWindowExt::focus(&win_keys)
                .is_some_and(|w| w.is::<gtk4::Editable>());
            let inline_active = c_keys.state().borrow().editor.is_active();
            let shortcuts_enabled =
                canvas_shortcuts_enabled(stack_on_editor, editable_focused, inline_active);

            if keyval == gdk::Key::F12 && stack_on_editor {
                let vis = hud_keys.is_visible();
                hud_keys.set_visible(!vis);
                if !vis {
                    c_keys.widget().queue_draw();
                }
                return glib::Propagation::Stop;
            }

            // Cancellazione selezione con Delete o BackSpace (solo nell'editor e senza focus editabile)
            if (keyval == gdk::Key::Delete || keyval == gdk::Key::BackSpace)
                && shortcuts_enabled
                && c_keys.delete_selected()
            {
                return glib::Propagation::Stop;
            }

            if is_ctrl && shortcuts_enabled {
                match keyval {
                        gdk::Key::c | gdk::Key::C => {
                            if c_keys.copy_selected() {
                                return glib::Propagation::Stop;
                            }
                        }
                        gdk::Key::x | gdk::Key::X => {
                            if c_keys.cut_selected() {
                                return glib::Propagation::Stop;
                            }
                        }
                        gdk::Key::v | gdk::Key::V => {
                            if c_keys.paste_from_clipboard() || c_keys.paste_image() {
                                return glib::Propagation::Stop;
                            }
                        }
                        gdk::Key::z | gdk::Key::Z => {
                            if is_shift {
                                c_keys.redo();
                            } else {
                                c_keys.undo();
                            }
                            return glib::Propagation::Stop;
                        }
                        gdk::Key::y | gdk::Key::Y => {
                            c_keys.redo();
                            return glib::Propagation::Stop;
                        }
                        gdk::Key::_0 | gdk::Key::KP_0 => {
                            let is_wb = c_keys.state().borrow().document.format
                                == DocumentFormat::Whiteboard;
                            if is_wb {
                                c_keys.center_content();
                            } else {
                                c_keys.reset_zoom();
                            }
                            let z =
                                (c_keys.state().borrow().viewport.zoom * 100.0).round() as usize;
                            lbl_zoom_sync.set_label(&format!("{}%", z));
                            return glib::Propagation::Stop;
                        }
                        gdk::Key::plus | gdk::Key::equal | gdk::Key::KP_Add => {
                            c_keys.zoom_in();
                            let z =
                                (c_keys.state().borrow().viewport.zoom * 100.0).round() as usize;
                            lbl_zoom_sync.set_label(&format!("{}%", z));
                            return glib::Propagation::Stop;
                        }
                        gdk::Key::minus | gdk::Key::underscore | gdk::Key::KP_Subtract => {
                            c_keys.zoom_out();
                            let z =
                                (c_keys.state().borrow().viewport.zoom * 100.0).round() as usize;
                            lbl_zoom_sync.set_label(&format!("{}%", z));
                            return glib::Propagation::Stop;
                        }
                        gdk::Key::s | gdk::Key::S => {
                            let state_rc = c_keys.state();
                            let st = state_rc.borrow();
                            if let Some(ref path) = st.file_path {
                                let path_clone = path.clone();
                                drop(st);
                                if let Err(err) = c_keys.save_as(path_clone) {
                                    eprintln!("[UniNote] Errore salvataggio documento: {err}");
                                    show_error_dialog(
                                        &win_keys,
                                        "Errore salvataggio documento",
                                        &format!("Impossibile salvare il documento: {err}"),
                                    );
                                }
                            } else {
                                drop(st);
                                let dialog = FileDialog::builder()
                                    .title("Salva Quaderno UniNote")
                                    .initial_name("quaderno.uninote")
                                    .modal(true)
                                    .build();
                                let c_ref = c_keys.clone();
                                let win_keys_err = win_keys.downgrade();
                                dialog.save(Some(&win_keys), gio::Cancellable::NONE, move |res| {
                                    if let Ok(file) = res {
                                        if let Some(path) = file.path() {
                                            if let Err(err) = c_ref.save_as(path) {
                                                eprintln!(
                                                    "[UniNote] Errore salvataggio documento: {err}"
                                                );
                                                if let Some(win) = win_keys_err.upgrade() {
                                                    show_error_dialog(
                                                        &win,
                                                        "Errore salvataggio documento",
                                                        &format!(
                                                            "Impossibile salvare il documento: {err}"
                                                        ),
                                                    );
                                                }
                                            }
                                        }
                                    }
                                });
                            }
                            return glib::Propagation::Stop;
                        }
                        gdk::Key::n | gdk::Key::N => {
                            let previous_path = c_keys.file_path();
                            c_keys.new_document();
                            if c_keys.file_path() == previous_path {
                                show_error_dialog(
                                    &win_keys,
                                    "Errore creazione documento",
                                    "Impossibile creare un nuovo quaderno con autosave. Verifica i permessi della cartella note.",
                                );
                                return glib::Propagation::Stop;
                            }
                            register_recent_from_canvas(&c_keys, &d_keys);
                            sync_keys();
                            let title = c_keys.document_title();
                            win_keys.set_title(Some(&format!("UniNote — {}", title)));
                            return glib::Propagation::Stop;
                        }
                        _ => {}
                    }
            }
            glib::Propagation::Proceed
        });
        window.add_controller(key_controller);

        // =========================================================================
        // 8. SINCRONIZZAZIONE DINAMICA TEMA CHIARO/SCURO DMS (libadwaita StyleManager)
        // =========================================================================
        let win_init = window.clone();
        let p1_init = thick_popover.clone();
        let p2_init = export_popover.clone();
        let p3_init = settings_popover.clone();
        let p4_init = grid_popover.clone();
        let p5_init = eraser_popover.clone();
        let p6_init = laser_popover.clone();
        let is_dark_init = libadwaita::StyleManager::default().is_dark();
        if !is_dark_init {
            win_init.add_css_class("light-theme");
            p1_init.add_css_class("light-theme");
            p2_init.add_css_class("light-theme");
            p3_init.add_css_class("light-theme");
            p4_init.add_css_class("light-theme");
            p5_init.add_css_class("light-theme");
            p6_init.add_css_class("light-theme");
        }

        // Listener debole: nessun riferimento forte alla finestra, ai popover o alla dashboard.
        let win_sm = window.downgrade();
        let p1_sm = thick_popover.downgrade();
        let p2_sm = export_popover.downgrade();
        let p3_sm = settings_popover.downgrade();
        let p4_sm = grid_popover.downgrade();
        let p5_sm = eraser_popover.downgrade();
        let p6_sm = laser_popover.downgrade();
        let d_sm = Rc::downgrade(&dashboard);
        let sm_handler_slot: Rc<RefCell<Option<glib::SignalHandlerId>>> =
            Rc::new(RefCell::new(None));
        let sm = libadwaita::StyleManager::default();
        let sm_handler = sm.connect_dark_notify(move |sm| {
            let is_dark = sm.is_dark();
            let update = |widget: &gtk4::Widget| {
                if is_dark {
                    widget.remove_css_class("light-theme");
                } else {
                    widget.add_css_class("light-theme");
                }
            };
            if let Some(win_sm) = win_sm.upgrade() {
                update(win_sm.upcast_ref::<gtk4::Widget>());
            }
            for pop in [&p1_sm, &p2_sm, &p3_sm, &p4_sm, &p5_sm, &p6_sm] {
                if let Some(pop) = pop.upgrade() {
                    update(pop.upcast_ref::<gtk4::Widget>());
                }
            }
            if let Some(d_sm) = d_sm.upgrade() {
                d_sm.refresh();
            }
        });
        *sm_handler_slot.borrow_mut() = Some(sm_handler);

        // Connessione dei segnali della Dashboard (riferimenti deboli a finestra/stack/canvas/dashboard)
        let c_open = Rc::downgrade(&canvas);
        let s_open = stack.downgrade();
        let w_open = window.downgrade();
        let d_open = Rc::downgrade(&dashboard);
        let nb_open = notebook_dock_box.downgrade();
        let wb_open = whiteboard_dock_box.downgrade();
        let sync_open = refresh_page_dock.clone();
        dashboard.connect_open_document(move |path| {
            let (
                Some(c_open),
                Some(s_open),
                Some(w_open),
                Some(d_open),
                Some(nb_open),
                Some(wb_open),
            ) = (
                c_open.upgrade(),
                s_open.upgrade(),
                w_open.upgrade(),
                d_open.upgrade(),
                nb_open.upgrade(),
                wb_open.upgrade(),
            )
            else {
                return;
            };
            let is_pdf = path
                .extension()
                .and_then(|ext| ext.to_str())
                .map(|ext| ext.eq_ignore_ascii_case("pdf"))
                .unwrap_or(false);

            if is_pdf {
                if let Err(e) = c_open.create_from_pdf(&path) {
                    eprintln!(
                        "Errore durante l'apertura del PDF {}: {}",
                        path.display(),
                        e
                    );
                    show_error_dialog(
                        &w_open,
                        "Errore apertura PDF",
                        &format!("Impossibile aprire {}: {}", path.display(), e),
                    );
                    return;
                }
                register_recent_from_canvas(&c_open, &d_open);
            } else if let Err(e) = c_open.open_file(path.clone()) {
                eprintln!(
                    "Errore durante l'apertura del documento {}: {}",
                    path.display(),
                    e
                );
                show_error_dialog(
                    &w_open,
                    "Errore apertura documento",
                    &format!("Impossibile aprire {}: {}", path.display(), e),
                );
                return;
            }
            let is_wb = c_open.document_format() == DocumentFormat::Whiteboard;
            nb_open.set_visible(!is_wb);
            wb_open.set_visible(is_wb);
            c_open.center_page_1();
            let title = c_open.document_title();
            w_open.set_title(Some(&format!("UniNote — {}", title)));
            s_open.set_visible_child_name("editor");
            sync_open();
        });

        let c_create = Rc::downgrade(&canvas);
        let s_create = stack.downgrade();
        let w_create = window.downgrade();
        let nb_create = notebook_dock_box.downgrade();
        let wb_create = whiteboard_dock_box.downgrade();
        let d_create = Rc::downgrade(&dashboard);
        let sync_create = refresh_page_dock.clone();
        dashboard.connect_create_document(move |title, format, bg| {
            let (
                Some(c_create),
                Some(s_create),
                Some(w_create),
                Some(nb_create),
                Some(wb_create),
                Some(d_create),
            ) = (
                c_create.upgrade(),
                s_create.upgrade(),
                w_create.upgrade(),
                nb_create.upgrade(),
                wb_create.upgrade(),
                d_create.upgrade(),
            )
            else {
                return;
            };
            let store = d_create.store();
            let active_dir = d_create.current_folder();
            if !active_dir.exists() {
                if let Err(e) = std::fs::create_dir_all(&active_dir) {
                    eprintln!(
                        "Attenzione: impossibile creare la cartella documento {}: {}",
                        active_dir.display(),
                        e
                    );
                    show_error_dialog(
                        &w_create,
                        "Errore creazione documento",
                        &format!(
                            "Impossibile creare la cartella documento {}: {e}",
                            active_dir.display()
                        ),
                    );
                    return;
                }
            }
            let (safe_title, note_path) =
                match crate::dashboard::safe_new_document_path(&active_dir, &title) {
                    Ok(pair) => pair,
                    Err(e) => {
                        eprintln!("Attenzione: titolo documento non valido: {}", e);
                        show_error_dialog(
                            &w_create,
                            "Errore creazione documento",
                            &format!("Titolo documento non valido: {e}"),
                        );
                        return;
                    }
                };
            if note_path.parent() != Some(active_dir.as_path()) {
                eprintln!(
                    "Attenzione: percorso documento non valido nella cartella attiva: {}",
                    note_path.display()
                );
                show_error_dialog(
                    &w_create,
                    "Errore creazione documento",
                    &format!(
                        "Percorso documento non valido nella cartella attiva: {}",
                        note_path.display()
                    ),
                );
                return;
            }

            c_create.create_document(&safe_title, format, bg);
            let is_wb = c_create.document_format() == DocumentFormat::Whiteboard;
            nb_create.set_visible(!is_wb);
            wb_create.set_visible(is_wb);
            c_create.center_page_1();

            if let Err(e) = c_create.save_as(note_path.clone()) {
                eprintln!(
                    "Attenzione: impossibile inizializzare autosave {}: {}",
                    note_path.display(),
                    e
                );
                show_error_dialog(
                    &w_create,
                    "Errore salvataggio documento",
                    &format!(
                        "Impossibile inizializzare l'autosave {}: {e}",
                        note_path.display()
                    ),
                );
            } else {
                let meta = crate::preferences::RecentDocumentMeta {
                    file_path: note_path.to_string_lossy().to_string(),
                    title: safe_title.clone(),
                    format,
                    last_modified_timestamp: std::time::SystemTime::now()
                        .duration_since(std::time::UNIX_EPOCH)
                        .map(|d| d.as_secs())
                        .unwrap_or(0),
                    page_count: 1,
                    thumbnail_path: None,
                };
                store.borrow_mut().add_recent(meta);
                let _ = store.borrow().save();
            }

            w_create.set_title(Some(&format!("UniNote — {}", safe_title)));
            s_create.set_visible_child_name("editor");
            sync_create();
        });

        let c_import = Rc::downgrade(&canvas);
        let s_import = stack.downgrade();
        let w_import = window.downgrade();
        let d_import = Rc::downgrade(&dashboard);
        let nb_import = notebook_dock_box.downgrade();
        let wb_import = whiteboard_dock_box.downgrade();
        let sync_import = refresh_page_dock.clone();
        dashboard.connect_import_pdf(move |path| {
            let (
                Some(c_import),
                Some(s_import),
                Some(w_import),
                Some(d_import),
                Some(nb_import),
                Some(wb_import),
            ) = (
                c_import.upgrade(),
                s_import.upgrade(),
                w_import.upgrade(),
                d_import.upgrade(),
                nb_import.upgrade(),
                wb_import.upgrade(),
            )
            else {
                return;
            };
            match c_import.create_from_pdf(&path) {
                Ok(_) => {
                    register_recent_from_canvas(&c_import, &d_import);
                    let is_wb = c_import.document_format() == DocumentFormat::Whiteboard;
                    nb_import.set_visible(!is_wb);
                    wb_import.set_visible(is_wb);
                    c_import.center_page_1();
                    let title = c_import.document_title();
                    w_import.set_title(Some(&format!("UniNote — {}", title)));
                    s_import.set_visible_child_name("editor");
                    sync_import();
                }
                Err(e) => {
                    eprintln!(
                        "Errore durante l'importazione del PDF {}: {}",
                        path.display(),
                        e
                    );
                    show_error_dialog(
                        &w_import,
                        "Errore importazione PDF",
                        &format!("Impossibile importare {}: {}", path.display(), e),
                    );
                }
            }
        });

        let win_settings_dash = window.downgrade();
        dashboard.connect_open_settings(move || {
            let Some(win_settings_dash) = win_settings_dash.upgrade() else {
                return;
            };
            let settings_win = crate::settings::UniNoteSettingsWindow::new();
            settings_win.set_transient_for(Some(&win_settings_dash));
            settings_win.set_modal(true);
            settings_win.present();
        });

        stack.add_named(dashboard.widget(), Some("dashboard"));
        stack.add_named(&overlay, Some("editor"));
        stack.set_visible_child_name("dashboard");

        window.set_content(Some(&stack));

        // Salvataggio garantito prima della chiusura della finestra: committa l'editor inline
        // e attende lo svuotamento della coda FIFO del worker di storage.
        let c_close = Rc::downgrade(&canvas);
        let sm_close = libadwaita::StyleManager::default();
        let sm_slot_close = sm_handler_slot.clone();
        let prefs_close = prefs.clone();
        let save_debounce_stroke_close = save_debounce_stroke.clone();
        let save_debounce_eraser_close = save_debounce_eraser.clone();
        let save_debounce_laser_close = save_debounce_laser.clone();
        window.connect_close_request(move |_| {
            if let Some(handler) = sm_slot_close.borrow_mut().take() {
                sm_close.disconnect(handler);
            }
            let mut had_pending_prefs = false;
            for pending in [
                &save_debounce_stroke_close,
                &save_debounce_eraser_close,
                &save_debounce_laser_close,
            ] {
                if let Some(id) = pending.borrow_mut().take() {
                    id.remove();
                    had_pending_prefs = true;
                }
            }
            if had_pending_prefs {
                let _ = prefs_close.borrow().save();
            }
            if let Some(c_close) = c_close.upgrade() {
                c_close.flush_finalize();
            }
            glib::Propagation::Proceed
        });

        // Ancora i riferimenti Rc alla vita della finestra: alla distruzione vengono rilasciati
        // esplicitamente, evitando che le closure dei widget li mantengano in vita.
        let destroy_anchors = Rc::new(RefCell::new(Some((
            canvas.clone(),
            dashboard.clone(),
            thick_preset_anchor,
            radius_preset_anchor,
            laser_preset_anchor,
            tool_buttons_anchor,
            slot_buttons_anchor,
            paper_cards_anchor,
            create_slot_anchor,
            dynamic_popovers_anchor,
            vec![
                thick_popover.clone(),
                export_popover.clone(),
                settings_popover.clone(),
                grid_popover.clone(),
                eraser_popover.clone(),
                laser_popover.clone(),
            ],
        ))));
        let sm_destroy = libadwaita::StyleManager::default();
        let sm_slot_destroy = sm_handler_slot.clone();
        window.connect_destroy(move |_| {
            if let Some(handler) = sm_slot_destroy.borrow_mut().take() {
                sm_destroy.disconnect(handler);
            }
            // I popover parentati manualmente devono essere sganciati prima della
            // finalizzazione della finestra per evitare warning/leak GTK.
            if let Some((
                _canvas,
                _dashboard,
                _p1,
                _p2,
                _p3,
                _p4,
                _p5,
                _p6,
                _p7,
                dynamic_popovers,
                popovers,
            )) = destroy_anchors.borrow_mut().take()
            {
                for popover in popovers {
                    popover.unparent();
                }
                for weak in dynamic_popovers.borrow().iter() {
                    if let Some(popover) = weak.upgrade() {
                        popover.popdown();
                        popover.unparent();
                    }
                }
                dynamic_popovers.borrow_mut().clear();
            }
        });

        let win = Self {
            window,
            canvas,
            notebook_dock_box,
            whiteboard_dock_box,
            stack,
            dashboard,
            sync_page_dock,
        };
        win.sync_dock_mode();
        (win.sync_page_dock)();
        win
    }

    pub fn sync_dock_mode(&self) {
        let is_wb = self.canvas.document_format() == DocumentFormat::Whiteboard;
        self.notebook_dock_box.set_visible(!is_wb);
        self.whiteboard_dock_box.set_visible(is_wb);
    }

    pub fn canvas(&self) -> &Rc<NoteCanvas> {
        &self.canvas
    }

    pub fn window(&self) -> &ApplicationWindow {
        &self.window
    }

    pub fn stack(&self) -> &gtk4::Stack {
        &self.stack
    }

    pub fn dashboard(&self) -> &Rc<crate::dashboard::UniNoteDashboard> {
        &self.dashboard
    }

    pub fn show_dashboard(&self) {
        self.canvas.persist_changes();
        self.canvas.update_thumbnail();
        self.dashboard.refresh();
        self.window.set_title(Some("UniNote — Hub Accademico"));
        self.stack.set_visible_child_name("dashboard");
    }

    pub fn show_editor(&self) {
        self.sync_dock_mode();
        let title = self.canvas.document_title();
        self.window.set_title(Some(&format!("UniNote — {}", title)));
        self.stack.set_visible_child_name("editor");
        (self.sync_page_dock)();
    }

    fn is_pdf_path(path: &std::path::Path) -> bool {
        path.extension()
            .and_then(|ext| ext.to_str())
            .map(|ext| ext.eq_ignore_ascii_case("pdf"))
            .unwrap_or(false)
    }

    /// Apre un file esterno nella finestra corrente (PDF importato con backing o `.uninote`),
    /// aggiornando dashboard, recenti, dock e mostrando un dialogo in caso di errore.
    pub fn open_external_file(&self, path: &std::path::Path) -> Result<(), String> {
        let is_pdf = Self::is_pdf_path(path);
        let result: Result<(), String> = if is_pdf {
            self.canvas.create_from_pdf(path).map_err(|e| e.to_string())
        } else {
            self.canvas.open_file(path.to_path_buf())
        };
        match result {
            Ok(()) => {
                if !is_pdf {
                    register_recent_from_canvas(&self.canvas, &self.dashboard);
                }
                self.sync_dock_mode();
                self.canvas.center_page_1();
                self.show_editor();
                self.dashboard.refresh();
                Ok(())
            }
            Err(e) => {
                let title = if is_pdf {
                    "Errore apertura PDF"
                } else {
                    "Errore apertura documento"
                };
                eprintln!("Errore durante l'apertura di {}: {}", path.display(), e);
                show_error_dialog(
                    &self.window,
                    title,
                    &format!("Impossibile aprire {}: {}", path.display(), e),
                );
                Err(e)
            }
        }
    }

    pub fn open_file(app: &Application, path: &std::path::Path) -> Self {
        let win = Self::new(app);
        let _ = win.open_external_file(path);
        win
    }

    pub fn create_document(
        app: &Application,
        title: &str,
        format: uninote_core::model::DocumentFormat,
        bg: uninote_core::model::PageBackground,
    ) -> Self {
        let win = Self::new(app);

        // Autosave: assegna file fisico univoco nella cartella note predefinita e avvia StorageWorker
        let store = crate::preferences::DashboardRecentStore::load();
        let _ = store.ensure_default_notes_dir();
        let notes_dir = std::path::PathBuf::from(&store.default_notes_dir);
        let (safe_title, note_path) =
            match crate::dashboard::safe_new_document_path(&notes_dir, title) {
                Ok(pair) => pair,
                Err(_) => {
                    let fallback_title = crate::canvas::sanitize_note_stem(title);
                    let path = crate::canvas::unique_note_path_in_dir(&notes_dir, &fallback_title);
                    (fallback_title, path)
                }
            };
        win.canvas.create_document(&safe_title, format, bg);
        win.sync_dock_mode();
        win.canvas.center_page_1();

        if let Err(e) = win.canvas.save_as(note_path.clone()) {
            eprintln!("Attenzione: impossibile inizializzare autosave: {}", e);
            show_error_dialog(
                &win.window,
                "Errore salvataggio documento",
                &format!(
                    "Impossibile inizializzare l'autosave {}: {e}",
                    note_path.display()
                ),
            );
        } else {
            register_recent_from_canvas(&win.canvas, &win.dashboard);
        }

        win.show_editor();
        win
    }

    pub fn create_from_pdf(
        app: &Application,
        pdf_path: &std::path::Path,
    ) -> Result<Self, Box<dyn std::error::Error>> {
        let win = Self::new(app);
        win.canvas.create_from_pdf(pdf_path)?;
        register_recent_from_canvas(&win.canvas, &win.dashboard);
        win.sync_dock_mode();
        win.canvas.center_page_1();
        win.show_editor();
        Ok(win)
    }

    pub fn present(&self) {
        self.window.present();
    }
}

/// Mostra un dialogo di errore non bloccante sul thread GTK.
fn show_error_dialog(parent: &impl IsA<gtk4::Window>, title: &str, message: &str) {
    let dialog = gtk4::AlertDialog::builder()
        .message(title)
        .detail(message)
        .modal(true)
        .build();
    dialog.show(Some(parent));
}

/// Riconosce in modo restrittivo un documento auto-nominato dal sistema ("Nuova nota N")
/// verificando anche che il nome del file corrisponda al titolo.
pub fn is_auto_named_document(title: &str, file_path: Option<&std::path::Path>) -> bool {
    let Some(rest) = title.strip_prefix("Nuova nota ") else {
        return false;
    };
    let Ok(number) = rest.parse::<usize>() else {
        return false;
    };
    if number == 0 || number.to_string() != rest {
        return false;
    }
    let Some(path) = file_path else {
        return false;
    };
    let stem_matches = path.file_stem().and_then(|s| s.to_str()) == Some(title);
    let ext_matches = path
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| e.eq_ignore_ascii_case("uninote"));
    stem_matches && ext_matches
}

/// Rimuove il file della nota e gli eventuali sidecar SQLite `-wal`/`-shm`.
fn remove_note_and_sidecars(path: &std::path::Path) -> Result<(), String> {
    for suffix in ["-wal", "-shm"] {
        let mut sidecar = path.as_os_str().to_os_string();
        sidecar.push(suffix);
        let sidecar = std::path::PathBuf::from(sidecar);
        if sidecar.exists() {
            std::fs::remove_file(&sidecar).map_err(|e| {
                format!(
                    "Impossibile rimuovere il file temporaneo {}: {e}",
                    sidecar.display()
                )
            })?;
        }
    }
    match std::fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(format!("Impossibile eliminare {}: {e}", path.display())),
    }
}

/// Elimina una nota auto-nominata fermando prima il worker, pulendo i sidecar e
/// azzerando lo stato del canvas per non ricreare il file dopo la rimozione.
pub fn delete_auto_named_document(
    canvas: &NoteCanvas,
    path: &std::path::Path,
) -> Result<(), String> {
    // Chiude e attende il worker SQLite, committendo l'editor inline.
    canvas.flush_finalize();
    if let Err(err) = remove_note_and_sidecars(path) {
        // Il file principale è ancora sul disco: ripristina l'autosave sul documento corrente.
        let _ = canvas.save_as(path.to_path_buf());
        return Err(err);
    }
    // Sgancia il documento precedente dal percorso eliminato.
    canvas.load_document(uninote_core::Document::new_empty("Quaderno Senza Titolo"));
    Ok(())
}

/// Registra/aggiorna nei recenti il documento attualmente collegato a un file su disco.
fn register_recent_from_canvas(
    canvas: &NoteCanvas,
    dashboard: &crate::dashboard::UniNoteDashboard,
) {
    let Some(path) = canvas.file_path() else {
        return;
    };
    let (title, format, page_count) = {
        let state_rc = canvas.state();
        let st = state_rc.borrow();
        (
            st.document.title.clone(),
            st.document.format,
            st.document.pages.len().max(1),
        )
    };
    let meta = crate::canvas::recent_meta_for_document(&path, &title, format, page_count);
    let store_rc = dashboard.store();
    let mut store = store_rc.borrow_mut();
    store.add_recent(meta);
    let _ = store.save();
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;

    #[test]
    fn debounce_coalesces_multiple_ticks_into_single_save() {
        let pending: Rc<RefCell<Option<glib::SourceId>>> = Rc::new(RefCell::new(None));
        let called = Rc::new(Cell::new(0u32));
        for _ in 0..5 {
            let called_ref = called.clone();
            schedule_debounced(&pending, Duration::from_millis(40), move || {
                called_ref.set(called_ref.get() + 1);
            });
        }
        assert_eq!(called.get(), 0, "nessuna esecuzione sincrona");
        assert!(pending.borrow().is_some(), "un solo timer pendente");

        let ctx = glib::MainContext::default();
        let deadline = std::time::Instant::now() + Duration::from_secs(2);
        while called.get() == 0 && std::time::Instant::now() < deadline {
            while ctx.pending() {
                let _ = ctx.iteration(false);
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(called.get(), 1, "i 5 tick devono produrre un solo save");
        assert!(pending.borrow().is_none());
    }
}
