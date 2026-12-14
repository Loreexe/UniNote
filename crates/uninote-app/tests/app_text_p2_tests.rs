//! Test mirati per i finding medi/bassi dell'area app-text (F04..F22).

use gtk4::cairo::{Context, Format, ImageSurface};
use uninote_app::inline_text_editor::{InlineTextEditor, TEXT_ITEM_PADDING_PT};
use uninote_app::markdown_renderer::{
    bare_math_candidate, draw_display_math, draw_text_item, markdown_line_to_pango,
    measure_plain_text_height, measure_text_item_height_for_layer, parse_text_blocks,
    split_markup_tokens, tokenize_inline_spans, InlineSpan, ParsedBlock,
};
use uninote_app::math_renderer::render_latex_styled;
use uninote_core::command::DocCommand;
use uninote_core::model::{TextItem, TextLayer};
use uninote_stroke::types::Rect;
use uuid::Uuid;

fn copy_surface(source: &ImageSurface) -> ImageSurface {
    let copy = ImageSurface::create(Format::ARgb32, source.width(), source.height())
        .expect("copy ImageSurface create");
    {
        let cr = Context::new(&copy).expect("copy Context create");
        cr.set_source_surface(source, 0.0, 0.0)
            .expect("set_source_surface");
        cr.paint().expect("paint copy");
    }
    copy
}

fn alpha_bounds(surface: &mut ImageSurface) -> (u8, u8) {
    surface.flush();
    let stride = surface.stride() as usize;
    let width = surface.width() as usize;
    let height = surface.height() as usize;
    let data = surface.data().expect("surface data");
    let mut min_alpha = 255u8;
    let mut max_alpha = 0u8;
    for y in 0..height {
        let row = &data[y * stride..y * stride + width * 4];
        for pixel in row.as_chunks::<4>().0 {
            min_alpha = min_alpha.min(pixel[3]);
            max_alpha = max_alpha.max(pixel[3]);
        }
    }
    (min_alpha, max_alpha)
}

fn painted_luminance_bounds(surface: &mut ImageSurface) -> (f64, f64) {
    surface.flush();
    let stride = surface.stride() as usize;
    let width = surface.width() as usize;
    let height = surface.height() as usize;
    let data = surface.data().expect("surface data");
    let mut min_lum = f64::INFINITY;
    let mut max_lum = f64::NEG_INFINITY;
    for y in 0..height {
        let row = &data[y * stride..y * stride + width * 4];
        for pixel in row.as_chunks::<4>().0 {
            if pixel[3] < 200 {
                continue;
            }
            let b = pixel[0] as f64 / 255.0;
            let g = pixel[1] as f64 / 255.0;
            let r = pixel[2] as f64 / 255.0;
            let lum = 0.2126 * r + 0.7152 * g + 0.0722 * b;
            min_lum = min_lum.min(lum);
            max_lum = max_lum.max(lum);
        }
    }
    (min_lum, max_lum)
}

// --- F04 ---

#[test]
fn f04_bare_math_candidate_rejects_prose_with_punctuation_and_commands() {
    for prose in [
        "Ciao! (a)",
        "Nota: x=1",
        "bene-detto",
        r"\alpha è una lettera",
        r"\frac{1}{2} e poi testo",
        "f(x) + testo",
    ] {
        assert_eq!(
            bare_math_candidate(prose),
            None,
            "prosa interpretata come formula: {prose:?}"
        );
    }
    for formula in [
        "x^2",
        "E=mc^2",
        "x^2 + y^2 = 1",
        r"\frac{1}{2}",
        r"\alpha",
        "f(x)",
        "a + b",
    ] {
        assert_eq!(
            bare_math_candidate(formula),
            Some(formula),
            "formula nuda rifiutata: {formula:?}"
        );
    }
}

// --- F05 ---

#[test]
fn f05_grapheme_clusters_are_edited_atomically() {
    let mut editor = InlineTextEditor::activate_text_box(0, Uuid::new_v4(), (0.0, 0.0));

    // Combining mark: e + U+0301 è un solo cluster.
    editor.insert_str("e\u{0301}x");
    assert!(editor.backspace());
    assert_eq!(editor.buffer, "e\u{0301}");
    assert_eq!(editor.cursor_byte_idx, "e\u{0301}".len());
    assert!(editor.backspace());
    assert_eq!(editor.buffer, "");
    assert_eq!(editor.cursor_byte_idx, 0);

    // Emoji con modificatore di tono.
    let thumbs = "👍🏽";
    editor.insert_str(thumbs);
    editor.insert_str("!");
    assert!(editor.backspace());
    assert_eq!(editor.buffer, thumbs);
    assert!(editor.backspace());
    assert_eq!(editor.buffer, "");

    // Sequenza ZWJ.
    let family = "👨‍👩‍👧";
    editor.insert_str(family);
    assert_eq!(editor.buffer, family);
    assert!(editor.move_left());
    assert_eq!(editor.cursor_byte_idx, 0);
    assert!(editor.move_right());
    assert_eq!(editor.cursor_byte_idx, family.len());
    editor.move_home();
    assert!(editor.delete_next());
    assert_eq!(editor.buffer, "");

    // Bandiera (coppia di Regional Indicator).
    let flag = "🇮🇹";
    editor.insert_str(flag);
    editor.insert_str("a");
    editor.move_left();
    assert_eq!(editor.cursor_byte_idx, flag.len());
    assert!(editor.move_left());
    assert_eq!(editor.cursor_byte_idx, 0);
    assert!(editor.move_right());
    assert_eq!(editor.cursor_byte_idx, flag.len());
    assert!(editor.move_right());
    assert_eq!(editor.cursor_byte_idx, flag.len() + 1);
    assert!(editor.backspace());
    assert_eq!(editor.buffer, flag);
    assert!(editor.backspace());
    assert_eq!(editor.buffer, "");
    assert_eq!(editor.cursor_byte_idx, 0);
}

// --- F06 ---

#[test]
fn f06_home_end_operate_on_current_logical_line() {
    let mut editor = InlineTextEditor::activate_text_box(0, Uuid::new_v4(), (0.0, 0.0));
    editor.insert_str("prima\nseconda");
    let second_start = "prima\n".len();
    let second_end = editor.buffer.len();
    editor.cursor_byte_idx = second_start + 3;
    assert!(editor.move_home());
    assert_eq!(editor.cursor_byte_idx, second_start);
    assert!(!editor.move_home());
    assert!(editor.move_end());
    assert_eq!(editor.cursor_byte_idx, second_end);
    assert!(!editor.move_end());
    editor.move_home();
    editor.move_left();
    assert_eq!(editor.cursor_byte_idx, second_start - 1);
}

// --- F07 ---

#[test]
fn f07_code_span_protects_dollars_and_emphasis() {
    let spans = tokenize_inline_spans("Testo `$x$` e `**y**` e `a_b` e $z$");
    assert_eq!(spans.len(), 2);
    assert!(
        matches!(&spans[0], InlineSpan::Text(t) if t.contains("<tt>$x$</tt>") && t.contains("<tt>**y**</tt>") && t.contains("<tt>a_b</tt>"))
    );
    assert_eq!(spans[1], InlineSpan::Math("z".to_string()));
}

// --- F08 ---

#[test]
fn f08_unclosed_or_trailing_display_math_does_not_swallow_document() {
    let raw = "$$\n\\int_0^1 x dx\nParagrafo successivo";
    let blocks = parse_text_blocks(raw, 14.0);
    assert!(blocks
        .iter()
        .all(|b| !matches!(b, ParsedBlock::MathDisplay { .. })));
    let joined = blocks
        .iter()
        .filter_map(|b| match b {
            ParsedBlock::Paragraph { spans, .. } => Some(
                spans
                    .iter()
                    .map(|s| s.content().to_string())
                    .collect::<String>(),
            ),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("\n");
    assert!(joined.contains(r"\int_0^1 x dx"));
    assert!(joined.contains("Paragrafo successivo"));

    let raw_same_line = "$$x$$ testo\nAltro paragrafo";
    let blocks2 = parse_text_blocks(raw_same_line, 14.0);
    assert!(blocks2
        .iter()
        .all(|b| !matches!(b, ParsedBlock::MathDisplay { .. })));
    let joined2 = blocks2
        .iter()
        .filter_map(|b| match b {
            ParsedBlock::Paragraph { spans, .. } => Some(
                spans
                    .iter()
                    .map(|s| s.content().to_string())
                    .collect::<String>(),
            ),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("\n");
    assert!(joined2.contains("$$x$$ testo"));
    assert!(joined2.contains("Altro paragrafo"));
}

// --- F09 ---

#[test]
fn f09_empty_lines_and_trailing_newline_grow_height_and_bbox() {
    let h_a = measure_text_item_height_for_layer("a", 16.0, 200.0, TextLayer::Normal);
    let h_a_newline = measure_text_item_height_for_layer("a\n", 16.0, 200.0, TextLayer::Normal);
    assert!(
        h_a_newline > h_a,
        "newline terminale deve aumentare il reflow: {h_a_newline} vs {h_a}"
    );
    let h_ab = measure_text_item_height_for_layer("a\nb", 16.0, 200.0, TextLayer::Normal);
    let h_a_blank_b = measure_text_item_height_for_layer("a\n\nb", 16.0, 200.0, TextLayer::Normal);
    assert!(h_a_blank_b > h_ab);

    let mut editor = InlineTextEditor::activate_underlay(0, Uuid::new_v4());
    editor.insert_str("a");
    let h1 = editor.reflow_height();
    editor.insert_char('\n');
    let h2 = editor.reflow_height();
    assert!(h2 > h1, "Invio a fine testo deve aumentare il bbox");
    let caret = editor.caret_rect();
    let bbox = editor.current_bbox();
    assert!(
        caret.max_y <= bbox.max_y + 1.0,
        "caret={caret:?} bbox={bbox:?}"
    );
}

// --- F10 ---

#[test]
fn f10_parse_text_blocks_preserves_leading_and_trailing_spaces() {
    let blocks = parse_text_blocks("  ciao  ", 14.0);
    assert_eq!(blocks.len(), 1);
    match &blocks[0] {
        ParsedBlock::Paragraph { spans, .. } => {
            let text: String = spans.iter().map(|s| s.content()).collect();
            assert_eq!(text, "  ciao  ");
        }
        other => panic!("atteso Paragraph, ottenuto {other:?}"),
    }
}

// --- F11 ---

#[test]
fn f11_editor_cache_invalidates_and_display_item_is_deterministic() {
    let mut editor = InlineTextEditor::activate_text_box(0, Uuid::new_v4(), (20.0, 30.0));
    editor.insert_str("testo stabile");
    let l1 = editor.create_layout();
    let l2 = editor.create_layout();
    assert_eq!(l1.line_count(), l2.line_count());
    let h1 = editor.reflow_height();
    assert_eq!(h1, editor.reflow_height());

    let d1 = editor.build_display_item();
    let d2 = editor.build_display_item();
    assert_eq!(d1.id, d2.id);
    assert_eq!(d1.id, Uuid::nil());

    editor.insert_str("!");
    let h2 = editor.reflow_height();
    assert!(h2 >= h1);
    assert_eq!(editor.create_layout().text().as_str(), "testo stabile!");
}

// --- F12/F13/F14 ---

#[test]
fn f12_metrics_match_rendered_metrics() {
    let metrics = uninote_app::math_renderer::measure_latex(r"\frac{a}{b}", 16.0, false)
        .expect("metriche LaTeX");
    let rendered = render_latex_styled(r"\frac{a}{b}", 16.0, [0.0, 0.0, 0.0, 1.0], false)
        .expect("render LaTeX");
    assert!((metrics.width_pt - rendered.width_pt).abs() < 1e-9);
    assert!((metrics.height_pt - rendered.height_pt).abs() < 1e-9);
    assert!((metrics.baseline_pt - rendered.baseline_pt).abs() < 1e-9);
}

#[test]
fn f14_math_alpha_is_applied_to_rendered_pixels() {
    let opaque = render_latex_styled("x", 24.0, [0.0, 0.0, 0.0, 1.0], false).expect("render opaco");
    let mut opaque_copy = copy_surface(&opaque.surface);
    let (_, opaque_max_alpha) = alpha_bounds(&mut opaque_copy);
    assert!(opaque_max_alpha > 200);

    let half = render_latex_styled("x", 24.0, [0.0, 0.0, 0.0, 0.5], false)
        .expect("render semitrasparente");
    let mut half_copy = copy_surface(&half.surface);
    let (_, half_max_alpha) = alpha_bounds(&mut half_copy);
    assert!(
        half_max_alpha > 0 && half_max_alpha <= 140,
        "alpha massimo atteso ~128, ottenuto {half_max_alpha}"
    );
}

// --- F15 ---

#[test]
fn f15_wide_inline_formula_scales_within_box() {
    let width = 60.0;
    let item = TextItem::new(
        Uuid::new_v4(),
        r"$\sum_{i=1}^{n} \frac{i^2}{n}$",
        Rect::new(10.0, 10.0, 10.0 + width, 140.0),
        TextLayer::Normal,
    );
    let mut surface = ImageSurface::create(Format::ARgb32, 240, 200).expect("surface");
    {
        let cr = Context::new(&surface).expect("context");
        draw_text_item(&cr, &item, false);
    }
    surface.flush();
    let stride = surface.stride() as usize;
    let surface_width = surface.width() as usize;
    let surface_height = surface.height() as usize;
    let data = surface.data().expect("surface data");
    let mut max_painted_x = 0usize;
    for y in 0..surface_height {
        let row = &data[y * stride..y * stride + surface_width * 4];
        for (x, pixel) in row.as_chunks::<4>().0.iter().enumerate() {
            if pixel[3] > 0 {
                max_painted_x = max_painted_x.max(x);
            }
        }
    }
    let bbox_max_x = item.bbox.max_x as usize;
    assert!(
        max_painted_x <= bbox_max_x,
        "formula inline sfora il bbox: max_x={max_painted_x}, bbox.max_x={bbox_max_x}"
    );
}

// --- F16 ---

#[test]
fn f16_split_markup_tokens_decodes_xml_entities_in_plain_text() {
    let markup = "<b>a &amp; b &lt; c &gt; d &#65; &#x42; &quot;q&quot; &apos;s&apos;</b>";
    for by_char in [false, true] {
        let tokens = split_markup_tokens(markup, by_char);
        let plain: String = tokens.iter().map(|t| t.plain_text.as_str()).collect();
        assert_eq!(plain, "a & b < c > d A B \"q\" 's'");
        assert!(tokens.iter().all(|t| !t.plain_text.contains("&amp;")));
    }
}

// --- F17 ---

#[test]
fn f17_error_fallback_follows_text_theme_color() {
    let render = |color: [f64; 4]| {
        let surface = ImageSurface::create(Format::ARgb32, 240, 120).expect("surface");
        let cr = Context::new(&surface).expect("context");
        let _ = draw_display_math(&cr, r"\broken{{{", 10.0, 10.0, 200.0, 14.0, color);
        drop(cr);
        let mut copy = copy_surface(&surface);
        painted_luminance_bounds(&mut copy)
    };
    let (_, dark_theme_max) = render([0.92, 0.92, 0.94, 1.0]);
    let (light_theme_min, _) = render([0.12, 0.12, 0.14, 1.0]);
    assert!(
        dark_theme_max > 0.5,
        "errore su tema scuro deve essere leggibile (max={dark_theme_max})"
    );
    assert!(
        light_theme_min < 0.5,
        "errore su tema chiaro deve essere scuro (min={light_theme_min})"
    );
}

// --- F18 ---

#[test]
fn f18_markdown_escapes_are_not_interpreted() {
    let escaped_bold = markdown_line_to_pango(r"\*non corsivo\*");
    assert!(!escaped_bold.contains("<i>"));
    assert_eq!(escaped_bold, "*non corsivo*");

    let escaped_code = markdown_line_to_pango(r"\`non codice\`");
    assert!(!escaped_code.contains("<tt>"));
    assert_eq!(escaped_code, "`non codice`");

    assert_eq!(markdown_line_to_pango(r"2 \* 3"), "2 * 3");
    let slash_then_italic = markdown_line_to_pango(r"\\*x*");
    assert!(slash_then_italic.contains("<i>x</i>"));
    assert!(slash_then_italic.starts_with('\\'));
}

// --- F19 ---

#[test]
fn f19_new_normal_box_uses_requested_z_index() {
    let mut editor = InlineTextEditor::activate_text_box(0, Uuid::new_v4(), (10.0, 20.0));
    editor.insert_str("Sopra");
    editor.set_new_item_z_index(42);
    assert_eq!(editor.build_display_item().z_index, 42);
    match editor.commit_command(7).expect("AddText") {
        DocCommand::AddText { item, .. } => {
            assert_eq!(item.z_index, 42);
        }
        other => panic!("atteso AddText, ottenuto {other:?}"),
    }

    let mut underlay = InlineTextEditor::activate_underlay(0, Uuid::new_v4());
    underlay.insert_str("Sotto");
    underlay.set_new_item_z_index(42);
    match underlay.commit_command(8).expect("AddText") {
        DocCommand::AddText { item, .. } => assert_eq!(item.z_index, 0),
        other => panic!("atteso AddText, ottenuto {other:?}"),
    }
}

// --- F20 ---

#[test]
fn f20_existing_blank_item_is_not_pruned_without_changes() {
    let mut editor = InlineTextEditor::activate_existing(
        0,
        Uuid::new_v4(),
        55,
        "   \n  ",
        Rect::new(10.0, 10.0, 210.0, 60.0),
        TextLayer::Normal,
        16.0,
        [0.0, 0.0, 0.0, 1.0],
        None,
    );
    assert!(!editor.should_prune_on_commit());
    assert!(editor.commit_command(56).is_none());

    editor.insert_char('x');
    editor.backspace();
    assert!(!editor.should_prune_on_commit());

    let mut existing = InlineTextEditor::activate_existing(
        0,
        Uuid::new_v4(),
        57,
        "abc",
        Rect::new(10.0, 10.0, 210.0, 60.0),
        TextLayer::Normal,
        16.0,
        [0.0, 0.0, 0.0, 1.0],
        None,
    );
    existing.buffer.clear();
    existing.cursor_byte_idx = 0;
    assert!(existing.should_prune_on_commit());
}

// --- F22 ---

#[test]
fn f22_non_finite_box_colors_are_sanitized_before_cairo() {
    let surface = ImageSurface::create(Format::ARgb32, 120, 80).expect("surface");
    let cr = Context::new(&surface).expect("context");
    let mut item = TextItem::new(
        Uuid::new_v4(),
        "Colori sporchi",
        Rect::new(10.0, 10.0, 110.0, 70.0),
        TextLayer::Normal,
    );
    item.background_fill = Some([f64::NAN; 4]);
    item.border_color = Some([f64::INFINITY; 4]);
    draw_text_item(&cr, &item, false);
    assert!(cr.status().is_ok());

    item.background_fill = Some([2.0, -1.0, 0.5, 0.25]);
    item.border_color = Some([0.1, 0.2, 0.3, 1.0]);
    draw_text_item(&cr, &item, true);
    assert!(cr.status().is_ok());
}

// --- F01/F02 regression checks remain coherent ---

#[test]
fn preview_plain_text_height_matches_editor_bbox_for_trailing_newline() {
    let mut editor = InlineTextEditor::activate_underlay(0, Uuid::new_v4());
    editor.insert_str("a\n");
    editor.move_end();
    let bbox = editor.current_bbox();
    assert!((bbox.height() - measure_plain_text_height("a\n", 16.0, editor.width)).abs() < 1e-6);
    let caret = editor.caret_rect();
    assert!(caret.min_y >= bbox.min_y);
    assert!(caret.max_y <= bbox.max_y + 1.0);
    assert!(bbox.width() > 2.0 * TEXT_ITEM_PADDING_PT);
}
