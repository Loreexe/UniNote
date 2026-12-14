use gtk4::cairo::{Context, Format, ImageSurface};
use uninote_app::markdown_renderer::{
    bare_math_candidate, draw_display_math, draw_inline_math, draw_text_item, is_char_escaped,
    markdown_line_to_pango, measure_text_item_height, measure_text_item_height_for_layer,
    parse_text_blocks, resolve_text_color, theme_text_color, tokenize_inline_spans,
    unescape_dollars, InlineSpan, ParsedBlock,
};
use uninote_app::math_renderer::{
    render_latex_styled, render_latex_to_surface, render_latex_to_svg,
};
use uninote_core::model::{TextItem, TextLayer};
use uninote_stroke::Rect;
use uuid::Uuid;

#[test]
fn test_render_latex_to_svg_and_surface() {
    let formula = r"\frac{a}{b} + \sqrt{x}";
    let svg = render_latex_to_svg(formula).expect("LaTeX to SVG should succeed");
    assert!(svg.contains("<svg"), "SVG output must contain <svg tag");

    let surf = render_latex_to_surface(formula).expect("LaTeX to surface should succeed");
    assert!(surf.width() > 0, "Surface width must be positive");
    assert!(surf.height() > 0, "Surface height must be positive");
}

#[test]
fn test_markdown_parser_blocks() {
    let md = "# Titolo Principale\n## Sottotitolo\n- Primo punto\n* Secondo punto\n$$E = mc^2$$\nTesto normale con **grassetto**";
    let blocks = parse_text_blocks(md, 14.0);
    assert!(blocks.len() >= 5);

    let mut found_heading = false;
    let mut found_math = false;
    let mut found_bullet = false;

    for b in blocks {
        match b {
            ParsedBlock::Paragraph {
                is_heading, spans, ..
            } => {
                if is_heading {
                    found_heading = true;
                }
                for s in spans {
                    if s.content().contains('•') {
                        found_bullet = true;
                    }
                }
            }
            ParsedBlock::Markup {
                is_heading, text, ..
            } => {
                if is_heading {
                    found_heading = true;
                }
                if text.contains('•') {
                    found_bullet = true;
                }
            }
            ParsedBlock::MathDisplay { latex } => {
                if latex.contains("E = mc^2") {
                    found_math = true;
                }
            }
        }
    }

    assert!(found_heading, "Heading block must be found");
    assert!(found_math, "Math display block must be found");
    assert!(found_bullet, "Bullet points must be formatted");
}

#[test]
fn test_draw_text_item_cairo_no_crash() {
    let surface = ImageSurface::create(Format::ARgb32, 400, 300).expect("ImageSurface create");
    let cr = Context::new(&surface).expect("Cairo Context create");

    let page_id = Uuid::new_v4();
    let underlay_item = TextItem::new(
        page_id,
        r"\int_0^1 x^2 dx = \frac{1}{3}",
        Rect::new(20.0, 20.0, 180.0, 80.0),
        TextLayer::Underlay,
    );

    draw_text_item(&cr, &underlay_item, true);
    draw_text_item(&cr, &underlay_item, false);

    let normal_item = TextItem::new(
        page_id,
        "# Nota di Laboratorio\n- Misurazione 1\n$$V = I R$$",
        Rect::new(10.0, 10.0, 250.0, 180.0),
        TextLayer::Normal,
    );

    draw_text_item(&cr, &normal_item, true);
    draw_text_item(&cr, &normal_item, false);
}

// --- Explorer 1 Tokenizer & Delimiter Edge Cases ---

#[test]
fn test_is_char_escaped() {
    assert!(!is_char_escaped("$100", 0));
    assert!(is_char_escaped(r"\$100", 1));
    assert!(!is_char_escaped(r"\\$100", 2));
    assert!(is_char_escaped(r"\\\$100", 3));
    assert!(!is_char_escaped("test", 100));
    assert!(!is_char_escaped("", 0));
    assert!(!is_char_escaped("", 1));
}

#[test]
fn test_unescape_dollars() {
    assert_eq!(unescape_dollars(r"Prezzo \$100"), "Prezzo $100");
    assert_eq!(unescape_dollars(r"Path \\$100"), r"Path \\$100");
    assert_eq!(unescape_dollars(r"Path \\\$100"), r"Path \\$100");
    assert_eq!(unescape_dollars("No escape here"), "No escape here");
}

#[test]
fn test_tokenize_inline_math_basic() {
    let line = "La celebre formula $E = mc^2$ di Einstein";
    let spans = tokenize_inline_spans(line);
    assert_eq!(spans.len(), 3);
    assert_eq!(
        spans[0],
        InlineSpan::Text("La celebre formula ".to_string())
    );
    assert_eq!(spans[1], InlineSpan::Math("E = mc^2".to_string()));
    assert_eq!(spans[2], InlineSpan::Text(" di Einstein".to_string()));
}

#[test]
fn test_tokenize_escaped_dollars() {
    let line = r"Il prezzo è \$100 e il risparmio è \$20";
    let spans = tokenize_inline_spans(line);
    assert_eq!(spans.len(), 1);
    assert_eq!(
        spans[0],
        InlineSpan::Text("Il prezzo è $100 e il risparmio è $20".to_string())
    );
}

#[test]
fn test_tokenize_unclosed_dollar_graceful_fallback() {
    let line = "Digitazione interattiva $x + y senza chiusura";
    let spans = tokenize_inline_spans(line);
    assert_eq!(spans.len(), 1);
    assert_eq!(
        spans[0],
        InlineSpan::Text("Digitazione interattiva $x + y senza chiusura".to_string())
    );
}

#[test]
fn test_tokenize_currency_not_math() {
    let line = "Costa $5 e rende $10 sul mercato";
    let spans = tokenize_inline_spans(line);
    assert_eq!(spans.len(), 1);
    assert_eq!(
        spans[0],
        InlineSpan::Text("Costa $5 e rende $10 sul mercato".to_string())
    );
}

#[test]
fn test_tokenize_empty_dollars() {
    let line = "Token doppio dollaro $$ nel testo";
    let spans = tokenize_inline_spans(line);
    assert_eq!(spans.len(), 1);
    assert_eq!(
        spans[0],
        InlineSpan::Text("Token doppio dollaro $$ nel testo".to_string())
    );
}

#[test]
fn test_tokenize_multiple_formulas() {
    let line = "Siano $x_1$ e $x_2$ le radici di $ax^2 + bx + c = 0$";
    let spans = tokenize_inline_spans(line);
    assert_eq!(spans.len(), 6);
    assert_eq!(spans[0], InlineSpan::Text("Siano ".to_string()));
    assert_eq!(spans[1], InlineSpan::Math("x_1".to_string()));
    assert_eq!(spans[2], InlineSpan::Text(" e ".to_string()));
    assert_eq!(spans[3], InlineSpan::Math("x_2".to_string()));
    assert_eq!(spans[4], InlineSpan::Text(" le radici di ".to_string()));
    assert_eq!(spans[5], InlineSpan::Math("ax^2 + bx + c = 0".to_string()));
}

#[test]
fn test_parse_text_blocks_mixed_document() {
    let raw =
        "# Teorema per $f(x)$\n\nSia dato $x > 0$:\n$$E = mc^2$$\n- Proprietà: $\\alpha < \\beta$";
    let blocks = parse_text_blocks(raw, 16.0);
    assert!(blocks.len() >= 4);

    // Heading with math
    match &blocks[0] {
        ParsedBlock::Paragraph {
            spans, is_heading, ..
        } => {
            assert!(is_heading);
            assert!(spans.iter().any(|s| s.is_math()));
        }
        _ => panic!("Expected Paragraph heading with math"),
    }

    // Display math block
    assert!(blocks
        .iter()
        .any(|b| matches!(b, ParsedBlock::MathDisplay { latex } if latex == "E = mc^2")));

    // Bullet point with math
    assert!(blocks.iter().any(|b| match b {
        ParsedBlock::Paragraph {
            spans, is_heading, ..
        } => {
            !is_heading
                && spans.iter().any(|s| s.content().contains('•'))
                && spans.iter().any(|s| s.is_math())
        }
        _ => false,
    }));
}

// --- Explorer 2 STIX Two Math Metrics & Rendering ---

#[test]
fn test_render_latex_styled_metrics_and_baseline() {
    let res = render_latex_styled(r"\frac{a}{b}", 16.0, [0.0, 0.0, 0.0, 1.0], false)
        .expect("STIX Two Math rendering of fraction should succeed");
    assert!(res.width_pt > 0.0, "Width must be positive");
    assert!(res.height_pt > 0.0, "Height must be positive");
    assert!(res.baseline_pt > 0.0, "Baseline must be positive");
    assert!(
        res.baseline_pt <= res.height_pt,
        "Baseline must be within height: {} <= {}",
        res.baseline_pt,
        res.height_pt
    );
    assert!(res.surface.width() > 0, "Raster width must be positive");
    assert!(res.surface.height() > 0, "Raster height must be positive");
}

#[test]
fn test_render_latex_styled_malformed_syntax_graceful_error() {
    let err = render_latex_styled(r"\invalid{{{", 16.0, [0.0, 0.0, 0.0, 1.0], false);
    assert!(
        err.is_err(),
        "Malformed LaTeX syntax must return Err without panicking"
    );
}

#[test]
fn test_draw_inline_math_fallback_no_crash() {
    let surface = ImageSurface::create(Format::ARgb32, 200, 100).expect("ImageSurface create");
    let cr = Context::new(&surface).expect("Context create");
    let advance_w = draw_inline_math(&cr, r"\broken{{{", 10.0, 50.0, 14.0, [0.0, 0.0, 0.0, 1.0]);
    assert!(
        advance_w > 0.0,
        "Fallback monospace drawing must return positive advance width"
    );
}

#[test]
fn test_draw_display_math_centering_and_scaling() {
    let surface = ImageSurface::create(Format::ARgb32, 300, 200).expect("ImageSurface create");
    let cr = Context::new(&surface).expect("Context create");

    let h = draw_display_math(
        &cr,
        "E = mc^2",
        10.0,
        20.0,
        250.0,
        14.0,
        [0.0, 0.0, 0.0, 1.0],
    );
    assert!(h > 16.0, "Display math height must exceed padding");

    let h_err = draw_display_math(
        &cr,
        r"\broken{{{",
        10.0,
        20.0,
        250.0,
        14.0,
        [0.0, 0.0, 0.0, 1.0],
    );
    assert!(
        h_err > 20.0,
        "Error fallback card must return positive height"
    );
}

// --- Explorer 3 Dynamic Pango Height & Word-Wrap ---

#[test]
fn test_measure_text_item_height_monotonic_reflow() {
    let text = "UniNote è un'applicazione avanzata per appunti manoscritti e formule matematiche in ambiente Linux. Il motore di impaginazione dinamica supporta il reflow automatico del testo con Pango Cairo.";
    let font_size = 14.0;

    let h_narrow = measure_text_item_height(text, font_size, 120.0);
    let h_medium = measure_text_item_height(text, font_size, 250.0);
    let h_wide = measure_text_item_height(text, font_size, 500.0);

    assert!(
        h_narrow > h_medium,
        "L'altezza a larghezza stretta ({h_narrow}) deve essere strettamente maggiore di quella a larghezza media ({h_medium})"
    );
    assert!(
        h_medium > h_wide,
        "L'altezza a larghezza media ({h_medium}) deve essere strettamente maggiore di quella a larghezza ampia ({h_wide})"
    );
}

#[test]
fn test_measure_text_item_height_mixed_blocks_with_math() {
    let md = "# Teorema di Stokes\n\
              Sia data una superficie orientata nello spazio euclideo tridimensionale.\n\
              $$\\iint_{\\Sigma} (\\nabla \\times \\mathbf{F}) \\cdot d\\mathbf{S} = \\oint_{\\partial \\Sigma} \\mathbf{F} \\cdot d\\mathbf{r}$$\n\
              Questo teorema mette in relazione il flusso del rotore con la circuitazione.";
    let font_size = 14.0;

    let h_narrow = measure_text_item_height(md, font_size, 150.0);
    let h_wide = measure_text_item_height(md, font_size, 450.0);

    assert!(
        h_narrow > h_wide,
        "L'altezza per documento misto deve decrescere all'allargarsi del riquadro: stretta ({h_narrow}) > ampia ({h_wide})"
    );
    assert!(
        h_wide >= 60.0,
        "Un documento con formula display e testo deve superare 60pt di altezza"
    );
}

#[test]
fn test_measure_text_item_height_empty_and_whitespace_safety() {
    let h_empty = measure_text_item_height("", 14.0, 300.0);
    assert!(
        h_empty >= 28.0,
        "Il testo vuoto deve restituire un'altezza minima protettiva per il cursore (>= 28pt), ottenuto {h_empty}"
    );

    let h_spaces = measure_text_item_height("   \n\n\t  ", 14.0, 300.0);
    assert!(
        h_spaces >= 28.0,
        "Testo di soli spazi deve restituire un'altezza minima protettiva (>= 28pt), ottenuto {h_spaces}"
    );
}

#[test]
fn test_measure_text_item_height_degenerate_inputs_and_wordchar() {
    let text = "Test di robustezza numerica e gestione casi limite.";

    // Larghezza zero o negativa: non deve andare in panic o integer underflow
    let h_zero = measure_text_item_height(text, 14.0, 0.0);
    assert!(
        h_zero > 0.0,
        "Larghezza zero deve produrre altezza positiva valida"
    );

    let h_neg = measure_text_item_height(text, 14.0, -100.0);
    assert!(
        h_neg > 0.0,
        "Larghezza negativa deve produrre altezza positiva valida"
    );

    // Font size zero o negativa: deve applicare fallback sicuro
    let h_zero_font = measure_text_item_height(text, 0.0, 300.0);
    assert!(
        h_zero_font > 0.0,
        "Font size zero deve produrre altezza positiva valida"
    );

    // Parola lunghissima continua senza spazi (verifica WrapMode::WordChar)
    let long_word = "a".repeat(250);
    let h_long_narrow = measure_text_item_height(&long_word, 14.0, 60.0);
    let h_long_wide = measure_text_item_height(&long_word, 14.0, 600.0);
    assert!(
        h_long_narrow > h_long_wide,
        "Parola continua senza spazi deve andare a capo con WordChar: stretta ({h_long_narrow}) > ampia ({h_long_wide})"
    );
}

#[test]
fn test_text_item_dynamic_resizing_simulation() {
    let page_id = Uuid::new_v4();
    let text =
        "Verifica del reflow reattivo del TextItem al trascinamento della maniglia perimetrale.";
    let initial_w = 320.0;
    let initial_h = measure_text_item_height(text, 14.0, initial_w);

    let mut item = TextItem::new(
        page_id,
        text,
        Rect::new(50.0, 50.0, 50.0 + initial_w, 50.0 + initial_h),
        TextLayer::Normal,
    );

    assert_eq!(item.bbox.width(), initial_w);
    assert_eq!(item.bbox.height(), initial_h);

    // Simulazione restringimento orizzontale (maniglia destra trascinata a sinistra)
    let narrow_w = 140.0;
    let narrow_h = measure_text_item_height(&item.raw_text, item.font_size, narrow_w);
    item.bbox = Rect::new(
        item.bbox.min_x,
        item.bbox.min_y,
        item.bbox.min_x + narrow_w,
        item.bbox.min_y + narrow_h,
    );

    assert_eq!(item.bbox.width(), 140.0);
    assert!(
        item.bbox.height() > initial_h,
        "Restringendo il riquadro, l'altezza calcolata deve aumentare"
    );

    // Simulazione allargamento orizzontale
    let wide_w = 480.0;
    let wide_h = measure_text_item_height(&item.raw_text, item.font_size, wide_w);
    item.bbox = Rect::new(
        item.bbox.min_x,
        item.bbox.min_y,
        item.bbox.min_x + wide_w,
        item.bbox.min_y + wide_h,
    );

    assert_eq!(item.bbox.width(), 480.0);
    assert!(
        item.bbox.height() < narrow_h,
        "Allargando il riquadro, l'altezza calcolata deve ridursi rispetto a quella ristretta"
    );
}

#[test]
fn test_draw_text_item_with_inline_and_display_math() {
    let surface = ImageSurface::create(Format::ARgb32, 600, 500).expect("ImageSurface create");
    let cr = Context::new(&surface).expect("Cairo Context create");
    let page_id = Uuid::new_v4();

    // Documento Underlay con testo fluido e formule miste
    let doc = "# Teoria della Relatività\n\
               L'energia a riposo è legata alla massa dalla celebre relazione $E = mc^2$.\n\
               $$\\mathcal{L} = -\\frac{1}{4} F_{\\mu\\nu} F^{\\mu\\nu}$$\n\
               - Proprietà fondamentale: $c = 299792458\\text{ m/s}$\n\
               - Invarianza di Lorentz per ogni osservatore inerziale.";

    let underlay_item = TextItem::new(
        page_id,
        doc,
        Rect::new(54.0, 54.0, 541.0, 400.0),
        TextLayer::Underlay,
    );

    draw_text_item(&cr, &underlay_item, false);
    draw_text_item(&cr, &underlay_item, true);

    // Documento Normal con casella trasparente
    let mut normal_box = TextItem::new(
        page_id,
        "Casella con formula $a^2 + b^2 = c^2$ e testo a capo",
        Rect::new(100.0, 100.0, 300.0, 150.0),
        TextLayer::Normal,
    );
    normal_box.background_fill = None;
    normal_box.border_color = None;

    draw_text_item(&cr, &normal_box, false);
    draw_text_item(&cr, &normal_box, true);
}

#[test]
fn test_mixed_markdown_formatting_and_inline_math() {
    let surface = ImageSurface::create(Format::ARgb32, 600, 400).expect("ImageSurface create");
    let cr = Context::new(&surface).expect("Cairo Context create");

    // Test multi-word bold, italic, and inline math in the same paragraph
    let md = "**Passo 1: definizione** del tensore $T_{\\mu\\nu}$ e *proprietà di simmetria* $T_{\\mu\\nu} = T_{\\nu\\mu}$.";
    let h = measure_text_item_height(md, 14.0, 300.0);
    assert!(h > 28.0, "Altezza deve essere calcolata correttamente");

    let page_id = Uuid::new_v4();
    let item = TextItem::new(
        page_id,
        md,
        Rect::new(50.0, 50.0, 350.0, 50.0 + h),
        TextLayer::Normal,
    );
    draw_text_item(&cr, &item, false);
}

#[test]
fn test_long_formatted_word_char_wrapping_no_pango_warning() {
    let surface = ImageSurface::create(Format::ARgb32, 200, 200).expect("ImageSurface create");
    let cr = Context::new(&surface).expect("Cairo Context create");

    // Parola lunghissima formattata in grassetto che eccede la larghezza (forzando il char-wrap)
    let long_word = format!("**{}** $x = 1$", "a".repeat(100));
    let h = measure_text_item_height(&long_word, 14.0, 50.0);
    assert!(
        h > 40.0,
        "Char wrapping deve avvenire senza warning né panics"
    );

    let page_id = Uuid::new_v4();
    let item = TextItem::new(
        page_id,
        &long_word,
        Rect::new(10.0, 10.0, 60.0, 10.0 + h),
        TextLayer::Normal,
    );
    draw_text_item(&cr, &item, false);
}

#[test]
fn test_currency_ranges_not_math() {
    let s = tokenize_inline_spans("Budget $10-$20 per acquisto");
    assert_eq!(
        s,
        vec![InlineSpan::Text("Budget $10-$20 per acquisto".to_string())]
    );

    let s2 = tokenize_inline_spans("subtotale $150.00, sconto 10% ($15.00)");
    assert_eq!(
        s2,
        vec![InlineSpan::Text(
            "subtotale $150.00, sconto 10% ($15.00)".to_string()
        )]
    );
}

#[test]
fn test_render_latex_styled_clamped_font_size_dos_defense() {
    let res_inf = render_latex_styled("x + 1", f64::INFINITY, [0.0, 0.0, 0.0, 1.0], false);
    assert!(res_inf.is_ok());

    let res_nan = render_latex_styled("x + 1", f64::NAN, [0.0, 0.0, 0.0, 1.0], false);
    assert!(res_nan.is_ok());

    let res_astronomical = render_latex_styled("x + 1", 1e8, [0.0, 0.0, 0.0, 1.0], false);
    assert!(res_astronomical.is_ok());

    let res_negative = render_latex_styled("x + 1", -10.0, [0.0, 0.0, 0.0, 1.0], false);
    assert!(res_negative.is_ok());
}

// --- Theme-aware text and math colors (v0.6.1 / BUG-005, BUG-006) ---

/// Restituisce (luminanza minima, luminanza massima) dei pixel opachi della superficie.
fn surface_luminance_bounds(surface: &mut ImageSurface) -> (f64, f64) {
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
            // ARgb32 nativo: il canale alpha è l'ultimo byte.
            let alpha = pixel[3] as f64 / 255.0;
            if alpha <= 0.0 {
                continue;
            }
            // Per i colori di tema (quasi neutri) l'ordine R/B è ininfluente.
            let c0 = pixel[0] as f64 / 255.0;
            let c1 = pixel[1] as f64 / 255.0;
            let c2 = pixel[2] as f64 / 255.0;
            let lum = 0.2126 * c0 + 0.7152 * c1 + 0.0722 * c2;
            min_lum = min_lum.min(lum);
            max_lum = max_lum.max(lum);
        }
    }
    (min_lum, max_lum)
}

fn paint_background(surface: &ImageSurface, is_dark: bool) {
    let cr = Context::new(surface).expect("Context create");
    if is_dark {
        cr.set_source_rgb(0.090, 0.129, 0.149);
    } else {
        cr.set_source_rgb(0.985, 0.980, 0.965);
    }
    cr.paint().expect("background paint");
}

/// Copia i pixel in una superficie esclusiva: Cairo rifiuta `data()` se la
/// superficie è ancora referenziata da un `Context` o dalla cache LaTeX.
fn copy_surface(source: &ImageSurface) -> ImageSurface {
    let copy = ImageSurface::create(Format::ARgb32, source.width(), source.height())
        .expect("copy ImageSurface create");
    {
        let cr = Context::new(&copy).expect("copy Context create");
        cr.set_source_surface(source, 0.0, 0.0)
            .expect("copy set_source_surface");
        cr.paint().expect("copy paint");
    }
    copy
}

#[test]
fn test_resolve_text_color_automatic_and_explicit() {
    assert_eq!(
        resolve_text_color([0.0, 0.0, 0.0, 0.0], true),
        theme_text_color(true)
    );
    assert_eq!(
        resolve_text_color([0.0, 0.0, 0.0, 0.0], false),
        theme_text_color(false)
    );
    // Nero opaco legacy: deve seguire il tema, non restare invisibile su foglio scuro.
    assert_eq!(
        resolve_text_color([0.0, 0.0, 0.0, 1.0], true),
        theme_text_color(true)
    );
    assert_eq!(
        resolve_text_color([0.0, 0.0, 0.0, 1.0], false),
        theme_text_color(false)
    );
    // Colore esplicito: preservato in entrambi i temi.
    let explicit = [0.8, 0.1, 0.1, 1.0];
    assert_eq!(resolve_text_color(explicit, true), explicit);
    assert_eq!(resolve_text_color(explicit, false), explicit);
}

#[test]
fn test_text_color_follows_theme_in_both_layers() {
    for layer in [TextLayer::Underlay, TextLayer::Normal] {
        for is_dark in [true, false] {
            let surface =
                ImageSurface::create(Format::ARgb32, 260, 80).expect("ImageSurface create");
            paint_background(&surface, is_dark);
            let cr = Context::new(&surface).expect("Context create");
            let item = TextItem::new(
                Uuid::new_v4(),
                "Tema chiaro e scuro",
                Rect::new(16.0, 16.0, 240.0, 64.0),
                layer,
            );
            draw_text_item(&cr, &item, is_dark);
            let mut snapshot = copy_surface(&surface);
            let (min_lum, max_lum) = surface_luminance_bounds(&mut snapshot);
            if is_dark {
                assert!(
                    max_lum > 0.6,
                    "Testo automatico nel layer {layer:?} deve essere chiaro sul tema scuro (max={max_lum})"
                );
            } else {
                assert!(
                    min_lum < 0.4,
                    "Testo automatico nel layer {layer:?} deve essere scuro sul tema chiaro (min={min_lum})"
                );
            }
        }
    }
}

#[test]
fn test_legacy_black_text_becomes_light_on_dark_theme() {
    let surface = ImageSurface::create(Format::ARgb32, 260, 80).expect("ImageSurface create");
    paint_background(&surface, true);
    let cr = Context::new(&surface).expect("Context create");
    let mut item = TextItem::new(
        Uuid::new_v4(),
        "Documento v0.6.0",
        Rect::new(16.0, 16.0, 240.0, 64.0),
        TextLayer::Underlay,
    );
    item.text_color = [0.0, 0.0, 0.0, 1.0];
    draw_text_item(&cr, &item, true);
    let mut snapshot = copy_surface(&surface);
    let (_, max_lum) = surface_luminance_bounds(&mut snapshot);
    assert!(
        max_lum > 0.6,
        "Il nero legacy deve essere reinterpretato come colore automatico sul tema scuro (max={max_lum})"
    );
}

#[test]
fn test_latex_surface_uses_requested_theme_color() {
    let light_math = render_latex_styled("x^2 + 1", 16.0, theme_text_color(true), false)
        .expect("LaTeX theme-light render");
    let mut light_snapshot = copy_surface(&light_math.surface);
    let (_, light_max) = surface_luminance_bounds(&mut light_snapshot);
    assert!(
        light_max > 0.6,
        "LaTeX sul tema scuro deve usare glifi chiari (max={light_max})"
    );

    let dark_math = render_latex_styled("x^2 + 1", 16.0, theme_text_color(false), false)
        .expect("LaTeX theme-dark render");
    let mut dark_snapshot = copy_surface(&dark_math.surface);
    let (dark_min, _) = surface_luminance_bounds(&mut dark_snapshot);
    assert!(
        dark_min < 0.4,
        "LaTeX sul tema chiaro deve usare glifi scuri (min={dark_min})"
    );
}

#[test]
fn test_bare_math_candidate_accepts_formulas_and_rejects_prose() {
    for formula in [
        "x^2",
        "E=mc^2",
        "x^2 + y^2 = 1",
        r"\frac{1}{2}",
        "f(x)",
        "a + b",
    ] {
        assert_eq!(
            bare_math_candidate(formula),
            Some(formula),
            "Formula nuda non riconosciuta: {formula}"
        );
    }

    for prose in [
        "Ciao mondo",
        "Oggi ho 2 esami",
        "Il valore è x^2",
        "Ciao",
        "",
        "$x^2$",
        "x^2\ny",
    ] {
        assert_eq!(
            bare_math_candidate(prose),
            None,
            "Testo di prosa interpretato come formula: {prose:?}"
        );
    }
}

#[test]
fn test_underlay_bare_formula_uses_math_metrics() {
    let formula = r"\frac{1}{2}";
    let math = render_latex_styled(formula, 16.0, [0.0, 0.0, 0.0, 1.0], true)
        .expect("bare formula render");
    let expected_height = (math.height_pt + 16.0).max(28.0);
    let measured = measure_text_item_height_for_layer(formula, 16.0, 400.0, TextLayer::Underlay);
    assert!(
        (measured - expected_height).abs() < 0.01,
        "Il layer Underlay deve misurare la formula con le metriche STIX: misurato={measured}, atteso={expected_height}"
    );
}

// --- F03: Markdown con enfasi annidata produce markup Pango ben formato ---

fn pango_plain_text_from_markup(markup: &str) -> String {
    let surface = ImageSurface::create(Format::ARgb32, 8, 8).expect("ImageSurface create");
    let cr = Context::new(&surface).expect("Cairo Context create");
    let layout = pangocairo::functions::create_layout(&cr);
    layout.set_markup(markup);
    layout.text().as_str().to_string()
}

#[test]
fn test_markdown_nested_emphasis_produces_balanced_pango_markup() {
    let cases: &[(&str, &str)] = &[
        ("***x***", "x"),
        ("**a *b***", "a b"),
        ("*a **b***", "a b"),
        ("**a *b* c**", "a b c"),
        ("*a **b** c*", "a b c"),
        ("***a *b* c***", "a b c"),
        ("**a `code` b**", "a code b"),
        ("`**x**`", "**x**"),
        (r"\*x\*", "*x*"),
        (r"2 \* 3", "2 * 3"),
        (r"\`x\`", "`x`"),
        ("**unclosed", "**unclosed"),
        ("*unclosed", "*unclosed"),
    ];

    for (source, expected_text) in cases {
        let markup = markdown_line_to_pango(source);
        assert!(
            !markup.contains("<b><i>") || !markup.contains("</b></i>"),
            "tag incrociati per {source:?}: {markup}"
        );
        let rendered = pango_plain_text_from_markup(&markup);
        assert_eq!(
            rendered, *expected_text,
            "testo Pango inatteso per {source:?}: markup={markup}"
        );
    }

    // I tag annidati devono seguire l'ordine LIFO di apertura/chiusura.
    assert_eq!(markdown_line_to_pango("***x***"), "<b><i>x</i></b>");
    assert_eq!(markdown_line_to_pango("**a *b***"), "<b>a <i>b</i></b>");
    assert_eq!(markdown_line_to_pango("*a **b***"), "<i>a <b>b</b></i>");
}

#[test]
fn test_code_span_protects_inline_math_from_interpretation() {
    let spans = tokenize_inline_spans("`$x$` e `**y**`");
    assert_eq!(spans.len(), 1);
    match &spans[0] {
        InlineSpan::Text(t) => {
            assert!(t.contains("<tt>$x$</tt>"), "markup inatteso: {t}");
            assert!(t.contains("<tt>**y**</tt>"), "markup inatteso: {t}");
        }
        other => panic!("atteso solo testo, ottenuto {other:?}"),
    }
}
