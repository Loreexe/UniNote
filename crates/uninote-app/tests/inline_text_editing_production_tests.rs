//! Test di PRODUZIONE (headless) per "Scrittura di fondo stile Word" (`TextLayer::Underlay`)
//! e "Caselle di testo tipografiche trasparenti" (`TextLayer::Normal`) di UniNote v0.6.0.
//!
//! A differenza della suite E2E che contiene anche verifiche di specifica, ogni asserzione di
//! questo file esercita il codice realmente compilato nel binario:
//! - `uninote_app::inline_text_editor::InlineTextEditor` (macchina a stati dell'editing inline);
//! - `uninote_app::selection::{compute_text_reflow_bbox, handle_resizes_text_width}` (reflow);
//! - `uninote_app::markdown_renderer::{draw_text_item, measure_text_item_height}` (rendering);
//! - `uninote_core::command::{CommandHistory, DocCommand}` (commit atomico e Undo/Redo).
//!
//! Non è verificabile qui (e non viene dichiarato verificato): penna MPP/Wacom, touchscreen,
//! rendering su display reale, IME/dead keys, timer GLib in un loop principale vivo.

use gtk4::cairo::{Context, Format, ImageSurface};
use gtk4::pango;
use uninote_app::inline_text_editor::{
    InlineTextEditor, A4_MARGIN_PT, A4_USABLE_WIDTH_PT, CARET_BLINK_INTERVAL_MS,
    CARET_THICKNESS_PT, DEFAULT_TEXT_BOX_WIDTH_PT, MIN_TEXT_BOX_WIDTH_PT, TEXT_ITEM_PADDING_PT,
};
use uninote_app::markdown_renderer::{
    draw_text_item, measure_plain_text_height, measure_text_item_height,
    plain_edit_preview_content, text_item_content_width,
};
use uninote_app::selection::{compute_text_reflow_bbox, handle_resizes_text_width, HandleId};
use uninote_core::command::{CommandHistory, DocCommand};
use uninote_core::coordinates::Viewport;
use uninote_core::model::{Item, TextItem, TextLayer, A4_HEIGHT_PT, A4_WIDTH_PT};
use uninote_stroke::types::Rect;
use uuid::Uuid;

/// Tolleranza per i confronti in virgola mobile.
const EPS: f64 = 1e-6;

fn approx(a: f64, b: f64) -> bool {
    (a - b).abs() < 1e-6
}

/// Pagina A4 della pagina logica `page_index` (origine documento del foglio).
fn page_rect(page_index: usize) -> uninote_core::coordinates::Rect2D {
    Viewport::page_rect(page_index)
}

/// Editor Underlay nuovo sulla pagina indicata.
fn underlay(page_index: usize) -> InlineTextEditor {
    InlineTextEditor::activate_underlay(page_index, Uuid::new_v4())
}

/// Larghezza dei pixel ARgb32 campionati da una superficie Cairo trasparente.
fn alpha_at(surface: &mut ImageSurface, x: usize, y: usize) -> u8 {
    surface.flush();
    let stride = surface.stride() as usize;
    let data = surface.data().expect("superficie Cairo leggibile");
    let idx = y * stride + x * 4;
    data[idx + 3]
}

// ============================================================================
// 1. Geometria A4 stile Word (margini 54 pt, larghezza utile 487,28 pt)
// ============================================================================

#[test]
fn underlay_anchor_and_width_match_a4_margins_on_every_page() {
    assert!(approx(A4_USABLE_WIDTH_PT, 487.28));
    assert!(approx(A4_MARGIN_PT, 54.0));

    for page_index in 0..3 {
        let editor = underlay(page_index);
        let page = page_rect(page_index);
        assert!(approx(editor.anchor_doc_x, page.x + A4_MARGIN_PT));
        assert!(approx(editor.anchor_doc_y, page.y + A4_MARGIN_PT));
        assert!(approx(editor.width, A4_USABLE_WIDTH_PT));
        let bbox = editor.current_bbox();
        assert!(approx(bbox.max_x, bbox.min_x + A4_USABLE_WIDTH_PT));
        // Mai oltre il margine destro del foglio A4.
        assert!(bbox.max_x <= page.x + page.width - A4_MARGIN_PT + EPS);
    }
}

#[test]
fn new_text_box_anchors_at_click_and_uses_default_width() {
    let click = (120.0, 240.0);
    let editor = InlineTextEditor::activate_text_box(1, Uuid::new_v4(), click);
    assert!(editor.is_active());
    assert_eq!(editor.layer, TextLayer::Normal);
    assert!(approx(editor.anchor_doc_x, click.0));
    assert!(approx(editor.anchor_doc_y, click.1));
    assert!(approx(editor.width, DEFAULT_TEXT_BOX_WIDTH_PT));
    const { assert!(DEFAULT_TEXT_BOX_WIDTH_PT >= MIN_TEXT_BOX_WIDTH_PT) };
}

#[test]
fn text_flow_starts_left_and_wraps_before_right_margin() {
    let mut editor = underlay(0);
    let single_line = editor.reflow_height();
    editor.insert_str("Questa riga è abbastanza lunga da dover andare a capo almeno una volta prima di oltrepassare il margine destro del foglio A4 standard.");
    let wrapped = editor.reflow_height();
    assert!(
        wrapped > single_line + 1.0,
        "il testo deve occupare più righe: single={single_line}, wrapped={wrapped}"
    );
    let bbox = editor.current_bbox();
    assert!(approx(bbox.min_x, 54.0));
    assert!(bbox.max_x <= 54.0 + A4_USABLE_WIDTH_PT + EPS);
}

#[test]
fn enter_inserts_new_paragraph_and_grows_height() {
    let mut editor = underlay(0);
    editor.insert_str("Primo paragrafo.");
    let h1 = editor.reflow_height();
    editor.insert_char('\n');
    editor.insert_str("Secondo paragrafo.");
    let h2 = editor.reflow_height();
    assert_eq!(editor.buffer, "Primo paragrafo.\nSecondo paragrafo.");
    assert!(h2 > h1, "Un nuovo paragrafo deve aumentare l'altezza");
}

#[test]
fn reflow_height_grows_monotonically_as_width_shrinks() {
    let text = "Testo di prova con parole abbastanza lunghe per il wrapping tipografico.";
    let h_wide = measure_text_item_height(text, 16.0, 400.0);
    let h_mid = measure_text_item_height(text, 16.0, 200.0);
    let h_narrow = measure_text_item_height(text, 16.0, 100.0);
    assert!(h_wide <= h_mid && h_mid <= h_narrow);
    assert!(
        h_narrow > h_wide,
        "restringendo la larghezza l'altezza deve crescere"
    );
    assert!(h_narrow.is_finite() && h_narrow >= 28.0);
}

// ============================================================================
// 2. Buffer UTF-8, navigazione e caret
// ============================================================================

#[test]
fn utf8_multibyte_insert_backspace_and_arrow_navigation() {
    let mut editor = InlineTextEditor::activate_text_box(0, Uuid::new_v4(), (0.0, 0.0));
    assert!(editor.insert_char('è'));
    assert!(editor.insert_char('à'));
    assert_eq!(editor.buffer, "èà");
    assert_eq!(editor.buffer.len(), 4);
    assert_eq!(editor.cursor_byte_idx, 4);

    assert!(editor.backspace());
    assert_eq!(editor.buffer, "è");
    assert_eq!(editor.cursor_byte_idx, 2);

    assert!(editor.move_left());
    assert_eq!(editor.cursor_byte_idx, 0);
    assert!(!editor.move_left(), "a inizio buffer non deve muoversi");

    assert!(editor.insert_char('k'));
    assert_eq!(editor.buffer, "kè");
}

#[test]
fn caret_starts_at_padding_and_advances_to_the_right() {
    let mut editor = underlay(0);
    let start = editor.caret_rect();
    assert!(approx(
        start.min_x,
        editor.anchor_doc_x + TEXT_ITEM_PADDING_PT
    ));
    assert!(approx(
        start.min_y,
        editor.anchor_doc_y + TEXT_ITEM_PADDING_PT
    ));
    assert!(approx(start.max_x - start.min_x, CARET_THICKNESS_PT));

    editor.insert_str("Formula: E = mc^2");
    let end = editor.caret_rect();
    assert!(
        end.min_x > start.min_x,
        "il caret deve avanzare con il testo"
    );
    assert!(end.max_y > end.min_y);
}

#[test]
fn caret_follows_wrapped_line_and_stays_inside_horizontal_bounds() {
    let mut editor = InlineTextEditor::activate_text_box(0, Uuid::new_v4(), (100.0, 100.0));
    editor.insert_str(
        "Testo sufficientemente lungo per forzare il wrapping su più righe visive nel layout Pango.",
    );
    editor.move_end();
    let caret = editor.caret_rect();
    let bbox = editor.current_bbox();
    assert!(
        caret.min_y > bbox.min_y,
        "il caret deve stare su una riga successiva"
    );
    assert!(caret.min_x >= bbox.min_x - 1.0);
    assert!(caret.max_x <= bbox.max_x + 1.0);
}

#[test]
fn set_caret_from_doc_point_clamps_to_buffer_bounds() {
    let mut editor = underlay(0);
    editor.insert_str("Testo cliccabile");
    editor.set_caret_from_doc_point((editor.anchor_doc_x - 500.0, editor.anchor_doc_y - 500.0));
    assert_eq!(
        editor.cursor_byte_idx, 0,
        "clic a sinistra/sopra -> inizio buffer"
    );
    editor.set_caret_from_doc_point((
        editor.anchor_doc_x + 10_000.0,
        editor.anchor_doc_y + 10_000.0,
    ));
    assert_eq!(
        editor.cursor_byte_idx,
        editor.buffer.len(),
        "clic a destra/sotto -> fine buffer"
    );
}

#[test]
fn blink_and_caret_constants_are_the_designed_values() {
    assert_eq!(CARET_BLINK_INTERVAL_MS, 500);
    assert!(approx(CARET_THICKNESS_PT, 1.5));
}

// ============================================================================
// 3. Commit atomico AddText / EditText / prune / no-op
// ============================================================================

#[test]
fn commit_new_underlay_emits_add_text_with_layer_and_geometry() {
    let page_id = Uuid::new_v4();
    let mut editor = InlineTextEditor::activate_underlay(0, page_id);
    editor.insert_str("$E = mc^2$");

    let cmd = editor.commit_command(101).expect("AddText atteso");
    match cmd {
        DocCommand::AddText { page_id: p, item } => {
            assert_eq!(p, page_id);
            assert_eq!(item.id, 101);
            let text = item.as_text().expect("item di testo");
            assert_eq!(text.raw_text, "$E = mc^2$");
            assert_eq!(text.layer, TextLayer::Underlay);
            assert!(text.is_underlay());
            assert!(approx(text.bbox.width(), A4_USABLE_WIDTH_PT));
            // Trasparenza strutturale: nessuno sfondo né bordo.
            assert!(text.background_fill.is_none());
            assert!(text.border_color.is_none());
        }
        other => panic!("atteso AddText, trovato {other:?}"),
    }
}

#[test]
fn commit_new_normal_box_emits_add_text_normal_layer() {
    let page_id = Uuid::new_v4();
    let mut editor = InlineTextEditor::activate_text_box(0, page_id, (200.0, 300.0));
    editor.insert_str("Casella trasparente");
    match editor.commit_command(7).expect("AddText atteso") {
        DocCommand::AddText { item, .. } => {
            let text = item.as_text().expect("item di testo");
            assert_eq!(text.layer, TextLayer::Normal);
            assert!(!text.is_underlay());
            assert!(approx(text.bbox.min_x, 200.0));
            assert!(approx(text.bbox.min_y, 300.0));
            assert!(text.background_fill.is_none());
            assert!(text.border_color.is_none());
        }
        other => panic!("atteso AddText, trovato {other:?}"),
    }
}

#[test]
fn commit_existing_emits_edit_text_with_old_and_new_bbox() {
    let page_id = Uuid::new_v4();
    let bbox = Rect::new(100.0, 100.0, 300.0, 140.0);
    let mut editor = InlineTextEditor::activate_existing(
        0,
        page_id,
        55,
        "Testo originale",
        bbox,
        TextLayer::Normal,
        16.0,
        [0.0, 0.0, 0.0, 1.0],
        None,
    );
    let height_before = editor.reflow_height();
    editor.insert_str(" modificato");
    assert!(editor.reflow_height() >= height_before);

    match editor.commit_command(55).expect("EditText atteso") {
        DocCommand::EditText {
            page_id: p,
            item_id,
            old_text,
            new_text,
            old_bbox,
            new_bbox,
        } => {
            assert_eq!(p, page_id);
            assert_eq!(item_id, 55);
            assert_eq!(old_text, "Testo originale");
            assert_eq!(new_text, "Testo originale modificato");
            assert_eq!(old_bbox.min_x, 100.0);
            assert_eq!(new_bbox.min_x, 100.0);
            assert!(
                approx(new_bbox.max_x, 300.0),
                "la larghezza resta quella della casella"
            );
        }
        other => panic!("atteso EditText, trovato {other:?}"),
    }
}

#[test]
fn commit_is_noop_when_text_unchanged_or_new_buffer_is_blank() {
    let page_id = Uuid::new_v4();
    let existing = InlineTextEditor::activate_existing(
        0,
        page_id,
        9,
        "Invariato",
        Rect::new(50.0, 50.0, 250.0, 90.0),
        TextLayer::Underlay,
        16.0,
        [0.0, 0.0, 0.0, 1.0],
        None,
    );
    assert!(existing.commit_command(10).is_none());
    assert!(!existing.should_prune_on_commit());

    let blank_new = underlay(0);
    assert!(blank_new.commit_command(11).is_none());
    assert!(
        !blank_new.should_prune_on_commit(),
        "un nuovo vuoto non va potato"
    );

    let mut emptied = InlineTextEditor::activate_existing(
        0,
        page_id,
        12,
        "Da svuotare",
        Rect::new(50.0, 50.0, 250.0, 90.0),
        TextLayer::Normal,
        16.0,
        [0.0, 0.0, 0.0, 1.0],
        None,
    );
    while emptied.backspace() {}
    assert!(emptied.should_prune_on_commit());
    assert!(emptied.commit_command(13).is_none());
}

#[test]
fn build_display_item_reflects_buffer_and_reflowed_height() {
    let mut editor = underlay(0);
    editor.insert_str(
        "Riga uno con testo sufficientemente lungo per andare a capo certamente.\nRiga due.",
    );
    let display = editor.build_display_item();
    assert_eq!(
        plain_edit_preview_content(&display.raw_text),
        Some(editor.buffer.as_str()),
        "l'anteprima di editing deve portare il buffer grezzo in modalità testo semplice"
    );
    assert_eq!(display.layer, TextLayer::Underlay);
    assert!(approx(
        display.bbox.max_y - display.bbox.min_y,
        editor.reflow_height()
    ));
    assert!(display.background_fill.is_none());
    assert!(display.border_color.is_none());
}

// ============================================================================
// 4. Ridimensionamento con reflow dinamico (motore puro selection.rs)
// ============================================================================

#[test]
fn reflow_resize_right_and_left_handles_keep_opposite_edge_fixed() {
    let bbox = Rect::new(100.0, 50.0, 300.0, 130.0);
    let measure = |w: f64| 1000.0 / w.max(1.0);

    let right = compute_text_reflow_bbox(
        HandleId::RightMiddle,
        &bbox,
        (450.0, 90.0),
        MIN_TEXT_BOX_WIDTH_PT,
        measure,
    )
    .expect("RightMiddle deve ridimensionare");
    assert!(approx(right.min_x, 100.0), "bordo sinistro fisso");
    assert!(approx(right.width(), 350.0));
    assert!(approx(right.height(), measure(350.0)));

    let left = compute_text_reflow_bbox(
        HandleId::LeftMiddle,
        &bbox,
        (40.0, 90.0),
        MIN_TEXT_BOX_WIDTH_PT,
        measure,
    )
    .expect("LeftMiddle deve ridimensionare");
    assert!(approx(left.max_x, 300.0), "bordo destro fisso");
    assert!(approx(left.width(), 260.0));
}

#[test]
fn reflow_resize_clamps_minimum_width_and_rejects_vertical_handles() {
    let bbox = Rect::new(100.0, 50.0, 300.0, 130.0);
    let measure = |_: f64| 28.0;
    let clamped = compute_text_reflow_bbox(
        HandleId::RightMiddle,
        &bbox,
        (105.0, 90.0),
        MIN_TEXT_BOX_WIDTH_PT,
        measure,
    )
    .expect("clamp atteso");
    assert!(approx(clamped.width(), MIN_TEXT_BOX_WIDTH_PT));

    for handle in [HandleId::TopMiddle, HandleId::BottomMiddle] {
        assert!(!handle_resizes_text_width(handle));
        assert!(compute_text_reflow_bbox(handle, &bbox, (200.0, 10.0), 60.0, measure).is_none());
    }
    for handle in [
        HandleId::LeftMiddle,
        HandleId::RightMiddle,
        HandleId::TopLeft,
        HandleId::TopRight,
        HandleId::BottomLeft,
        HandleId::BottomRight,
    ] {
        assert!(handle_resizes_text_width(handle));
    }
}

#[test]
fn reflow_resize_corner_uses_opposite_edge_and_recomputes_height() {
    let bbox = Rect::new(100.0, 50.0, 300.0, 130.0);
    let measure = |w: f64| 5000.0 / w.max(1.0);

    let tl = compute_text_reflow_bbox(
        HandleId::TopLeft,
        &bbox,
        (150.0, 100.0),
        MIN_TEXT_BOX_WIDTH_PT,
        measure,
    )
    .expect("angolo alto-sinistro");
    assert!(
        approx(tl.max_x, 300.0),
        "angolo alto-sinistro: bordo destro fisso"
    );
    assert!(approx(tl.width(), 150.0));
    assert!(approx(tl.height(), measure(150.0)));

    let br = compute_text_reflow_bbox(
        HandleId::BottomRight,
        &bbox,
        (760.0, 500.0),
        MIN_TEXT_BOX_WIDTH_PT,
        measure,
    )
    .expect("angolo basso-destro");
    assert!(
        approx(br.min_x, 100.0),
        "angolo basso-destro: bordo sinistro fisso"
    );
    assert!(approx(br.width(), 660.0));
}

// ============================================================================
// 5. Trasparenza 100% delle caselle di testo (rendering Cairo reale)
// ============================================================================

#[test]
fn draw_text_item_paints_no_opaque_rectangle_outside_glyphs() {
    let width = 320;
    let height = 160;
    let mut surface =
        ImageSurface::create(Format::ARgb32, width, height).expect("superficie Cairo");
    let cr = Context::new(&surface).expect("contesto Cairo");

    let page_id = Uuid::new_v4();
    let text = TextItem::new(
        page_id,
        "Casella trasparente",
        Rect::new(20.0, 20.0, 300.0, 100.0),
        TextLayer::Normal,
    );
    assert!(text.background_fill.is_none());
    assert!(text.border_color.is_none());
    draw_text_item(&cr, &text, false);
    assert!(cr.status().is_ok());
    // Il contesto va rilasciato prima di leggere i pixel (Cairo richiede accesso esclusivo).
    drop(cr);

    // I quattro angoli del foglio devono restare completamente trasparenti: nessun
    // rettangolo di sfondo o bordo coprente è stato disegnato.
    for (x, y) in [
        (0, 0),
        (width - 1, 0),
        (0, height - 1),
        (width - 1, height - 1),
    ] {
        assert_eq!(
            alpha_at(&mut surface, x as usize, y as usize),
            0,
            "pixel d'angolo ({x},{y}) deve essere trasparente"
        );
    }
    // Anche il perimetro inferiore/destro appena fuori dal testo resta trasparente.
    for x in [30usize, 150, 280] {
        assert_eq!(alpha_at(&mut surface, x, 150), 0);
    }

    // Ma i glifi devono essere effettivamente dipinti all'interno del bbox.
    let mut painted = 0usize;
    for y in 24..96 {
        for x in 24..300 {
            if alpha_at(&mut surface, x, y) > 0 {
                painted += 1;
            }
        }
    }
    assert!(
        painted > 0,
        "il testo deve essere renderizzato dentro il bbox"
    );
}

#[test]
fn draw_empty_text_box_paints_nothing_at_all() {
    let mut surface = ImageSurface::create(Format::ARgb32, 120, 80).expect("superficie Cairo");
    let cr = Context::new(&surface).expect("contesto Cairo");
    let text = TextItem::new(
        Uuid::new_v4(),
        "   ",
        Rect::new(10.0, 10.0, 110.0, 70.0),
        TextLayer::Normal,
    );
    draw_text_item(&cr, &text, true);
    drop(cr);
    for y in [0usize, 5, 40, 79] {
        for x in [0usize, 5, 60, 119] {
            assert_eq!(alpha_at(&mut surface, x, y), 0);
        }
    }
}

// ============================================================================
// 6. Commit su documento reale: EditText + Undo/Redo
// ============================================================================

#[test]
fn edit_text_command_is_atomic_and_reversible() {
    let mut doc = uninote_core::Document::new_notebook("Test Undo Reflow");
    let page_id = doc.pages[0].id;
    let old_bbox = Rect::new(100.0, 100.0, 300.0, 140.0);
    let text = TextItem::new(page_id, "Testo base", old_bbox, TextLayer::Normal);
    doc.pages[0].add_item(Item::new_text(1, 1, text));

    let new_bbox = Rect::new(100.0, 100.0, 180.0, 210.0);
    let cmd = DocCommand::EditText {
        page_id,
        item_id: 1,
        old_text: "Testo base".to_string(),
        new_text: "Testo base con reflow".to_string(),
        old_bbox,
        new_bbox,
    };

    let mut history = CommandHistory::new(10);
    history.execute(cmd, &mut doc);
    let updated = doc.pages[0].items[0].as_text().expect("item di testo");
    assert_eq!(updated.raw_text, "Testo base con reflow");
    assert_eq!(updated.bbox, new_bbox);

    assert!(history.undo(&mut doc));
    let restored = doc.pages[0].items[0].as_text().expect("item di testo");
    assert_eq!(restored.raw_text, "Testo base");
    assert_eq!(restored.bbox, old_bbox);

    assert!(history.redo(&mut doc));
    let redone = doc.pages[0].items[0].as_text().expect("item di testo");
    assert_eq!(redone.raw_text, "Testo base con reflow");
    assert_eq!(redone.bbox, new_bbox);
}

#[test]
fn underlay_is_below_ink_and_normal_above_by_layer_contract() {
    let page_id = Uuid::new_v4();
    let under = TextItem::new(
        page_id,
        "$x^2$",
        Rect::new(54.0, 84.0, 541.28, 140.0),
        TextLayer::Underlay,
    );
    let normal = TextItem::new(
        page_id,
        "Nota",
        Rect::new(100.0, 200.0, 300.0, 240.0),
        TextLayer::Normal,
    );
    assert!(under.is_underlay());
    assert!(!normal.is_underlay());
    // La separazione delle passate nel compositor usa il layer, non lo z-index.
    assert_eq!(TextLayer::default(), TextLayer::Normal);
}

#[test]
fn a4_page_height_and_flow_cover_the_full_sheet() {
    assert!(approx(A4_HEIGHT_PT, 841.89));
    assert!(approx(A4_WIDTH_PT, 595.28));
    let page = page_rect(0);
    // L'area utile verticale parte dal margine superiore e arriva a quello inferiore.
    let usable_top = page.y + A4_MARGIN_PT;
    let usable_bottom = page.y + A4_HEIGHT_PT - A4_MARGIN_PT;
    assert!(usable_bottom > usable_top);
    assert!(approx(
        usable_bottom - usable_top,
        A4_HEIGHT_PT - 2.0 * A4_MARGIN_PT
    ));
}

// ============================================================================
// 7. Coerenza layout editor / rendering live (F01, F02)
// ============================================================================

#[test]
fn editing_preview_is_plain_for_markdown_math_and_underlay_bare_formula() {
    let cases = [
        (TextLayer::Normal, "**grassetto**"),
        (TextLayer::Normal, "$x^2$"),
        (TextLayer::Normal, "# titolo"),
        (TextLayer::Underlay, r"\frac{1}{2}"),
    ];

    let surface = ImageSurface::create(Format::ARgb32, 320, 160).expect("superficie Cairo");
    let cr = Context::new(&surface).expect("contesto Cairo");

    for (layer, text) in cases {
        let page_id = Uuid::new_v4();
        let mut editor = if layer == TextLayer::Underlay {
            InlineTextEditor::activate_underlay(0, page_id)
        } else {
            InlineTextEditor::activate_text_box(0, page_id, (80.0, 80.0))
        };
        editor.insert_str(text);

        let display = editor.build_display_item();
        assert_eq!(
            plain_edit_preview_content(&display.raw_text),
            Some(text),
            "durante l'editing il preview deve mostrare il testo grezzo"
        );
        assert_eq!(display.layer, layer);
        draw_text_item(&cr, &display, false);
        assert!(cr.status().is_ok(), "disegno preview senza errori Cairo");

        // Il caret segue il layout grezzo del buffer, non i token interpretati.
        editor.move_home();
        let start = editor.caret_rect();
        editor.move_right();
        editor.move_right();
        let after_markers = editor.caret_rect();
        assert!(after_markers.min_x >= start.min_x);
        assert!(after_markers.min_y >= start.min_y);

        // Clic nel punto del carattere `target` (centro tra glifo e successivo).
        let target = 2usize.min(editor.buffer.len().saturating_sub(1));
        let layout = editor.create_layout();
        let scale = pango::SCALE as f64;
        let pos_a = layout.index_to_pos(target as i32);
        let pos_b = layout.index_to_pos((target + 1) as i32);
        let center_x = (pos_a.x() as f64 + pos_b.x() as f64) * 0.5 / scale;
        let center_y = pos_a.y() as f64 / scale + (pos_a.height() as f64 / scale) * 0.5;
        editor.set_caret_from_doc_point((
            editor.anchor_doc_x + TEXT_ITEM_PADDING_PT + center_x,
            editor.anchor_doc_y + TEXT_ITEM_PADDING_PT + center_y,
        ));
        assert!(editor.cursor_byte_idx <= editor.buffer.len());
        assert!(editor.buffer.is_char_boundary(editor.cursor_byte_idx));

        // Il caret in fondo resta dentro il bbox calcolato dal reflow.
        editor.move_end();
        let caret = editor.caret_rect();
        let bbox = editor.current_bbox();
        assert!(caret.min_x >= bbox.min_x - 1.0);
        assert!(caret.max_x <= bbox.max_x + 1.0);
        assert!(caret.max_y <= bbox.max_y + 1.0);
        assert!(approx(
            bbox.height(),
            measure_plain_text_height(&editor.buffer, editor.font_size, editor.width)
        ));

        // Il commit salva il testo reale, senza marcatore di anteprima.
        match editor.commit_command(77).expect("comando atteso") {
            DocCommand::AddText { item, .. } => {
                let saved = item.as_text().expect("item testo");
                assert_eq!(saved.raw_text, text);
            }
            other => panic!("atteso AddText, ottenuto {other:?}"),
        }
    }
}

#[test]
fn editor_layout_width_matches_renderer_padding_across_critical_widths() {
    let mut editor = InlineTextEditor::activate_text_box(0, Uuid::new_v4(), (50.0, 50.0));
    editor.insert_str(
        "Testo abbastanza lungo da andare a capo piu volte anche con larghezze critiche.",
    );
    let surface = ImageSurface::create(Format::ARgb32, 1, 1).expect("superficie Cairo");
    let cr = Context::new(&surface).expect("contesto Cairo");

    let mut saw_padding_difference = false;
    for width in [
        60.0,
        61.0,
        80.0,
        100.0,
        123.0,
        160.0,
        200.0,
        300.0,
        A4_USABLE_WIDTH_PT,
    ] {
        editor.width = width;

        let expected_w = text_item_content_width(width);
        let scale = pango::SCALE as f64;
        let make_layout = |layout_w: f64| {
            let layout = pangocairo::functions::create_layout(&cr);
            let mut desc = pango::FontDescription::new();
            desc.set_family("sans-serif");
            desc.set_size((editor.font_size * scale).round() as i32);
            layout.set_font_description(Some(&desc));
            layout.set_text(&editor.buffer);
            layout.set_width((layout_w * scale).round() as i32);
            layout.set_wrap(pango::WrapMode::WordChar);
            layout
        };

        let editor_layout = editor.create_layout();
        let render_layout = make_layout(expected_w);
        let buggy_layout = make_layout(width - TEXT_ITEM_PADDING_PT);
        assert_eq!(
            editor_layout.line_count(),
            render_layout.line_count(),
            "line_count editor e renderer devono coincidere (width={width})"
        );
        if buggy_layout.line_count() != render_layout.line_count() {
            saw_padding_difference = true;
        }

        editor.move_end();
        let caret = editor.caret_rect();
        let bbox = editor.current_bbox();
        assert!(
            caret.max_y <= bbox.max_y + 1.0,
            "caret dentro il bbox per width={width}: caret={caret:?}, bbox={bbox:?}"
        );
    }
    assert!(
        saw_padding_difference,
        "il test deve coprire almeno una larghezza critica in cui il vecchio width-8 differiva"
    );
}
