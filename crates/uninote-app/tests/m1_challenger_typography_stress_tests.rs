//! Suite di Stress Test Avversariale per Milestone 1: Tipografia, LaTeX STIX Two Math e Layout Pango.
//!
//! Esegue test di robustezza su:
//! 1. Fuzzing e casi limite del tokenizer Markdown/LaTeX (`tokenize_inline_spans`, `parse_text_blocks`).
//! 2. Panic-safety e gestione errori di `render_latex_styled` con LaTeX malformato, input estremi e font size degeneri.
//! 3. Comportamento di `measure_text_item_height` con larghezze nulle, negative, NaN, infinite e testi massivi.
//! 4. Robustezza di rendering Cairo (`draw_text_item`, `draw_inline_math`, `draw_display_math`).

use gtk4::cairo::{Context, Format, ImageSurface};
use uninote_app::markdown_renderer::{
    draw_display_math, draw_inline_math, draw_text_item, is_char_escaped, measure_text_item_height,
    parse_text_blocks, split_markup_tokens, tokenize_inline_spans, unescape_dollars, InlineSpan,
    ParsedBlock,
};
use uninote_app::math_renderer::{clear_math_cache, render_latex_styled};
use uninote_core::model::{TextItem, TextLayer};
use uninote_stroke::Rect;
use uuid::Uuid;

// ============================================================================
// 1. TOKENIZER & PARSER ADVERSARIAL STRESS TESTS
// ============================================================================

#[test]
fn test_adversarial_is_char_escaped_boundaries() {
    assert!(!is_char_escaped("", 0));
    assert!(!is_char_escaped("$", 0));

    let s = r"\\\\\$"; // 5 backslash prima del dollaro a indice 5
    assert!(is_char_escaped(s, 5));

    let s4 = r"\\\\$"; // 4 backslash prima del dollaro a indice 4
    assert!(!is_char_escaped(s4, 4));

    assert!(!is_char_escaped("hello world", 5));
}

#[test]
fn test_adversarial_is_char_escaped_out_of_bounds() {
    // Se un chiamante passa un indice oltre la lunghezza, la funzione non deve andare in panic
    // Testiamo la robustezza API con std::panic::catch_unwind
    let res = std::panic::catch_unwind(|| {
        is_char_escaped("test", 100);
    });
    // Documentiamo se si verifica panico per indice fuori dai limiti
    if res.is_err() {
        eprintln!("FINDING: is_char_escaped va in panic se byte_idx > s.len()");
    }
}

#[test]
fn test_adversarial_unescape_dollars_semantics() {
    assert_eq!(unescape_dollars(""), "");
    assert_eq!(unescape_dollars("$"), "$");
    assert_eq!(unescape_dollars(r"Prezzo \$100"), "Prezzo $100");
    assert_eq!(
        unescape_dollars(r"Solo una barra finale \"),
        r"Solo una barra finale \"
    );
    assert_eq!(
        unescape_dollars(r"Doppia barra finale \\"),
        r"Doppia barra finale \\"
    );

    // Verifica discrepanza di semantica tra is_char_escaped e unescape_dollars:
    // in r"\\$", ci sono due backslash seguiti da un dollaro.
    // is_char_escaped(r"\\$", 2) restituisce false (il dollaro NON è escaped).
    // unescape_dollars consuma la seconda barra e produce r"\$".
    let unescaped_double_backslash = unescape_dollars(r"\\$");
    eprintln!("unescape_dollars(r\"\\\\$\") ha prodotto: {unescaped_double_backslash}");
}

#[test]
fn test_adversarial_tokenize_boundary_delimiters() {
    let spans1 = tokenize_inline_spans("$");
    assert_eq!(spans1.len(), 1);
    assert_eq!(spans1[0], InlineSpan::Text("$".to_string()));

    let spans2 = tokenize_inline_spans("$$");
    assert_eq!(spans2.len(), 1);
    assert_eq!(spans2[0], InlineSpan::Text("$$".to_string()));

    let spans3 = tokenize_inline_spans("$$$");
    assert_eq!(spans3.len(), 1);
    assert_eq!(spans3[0], InlineSpan::Text("$$$".to_string()));

    let spans4 = tokenize_inline_spans("$$$$");
    assert_eq!(spans4.len(), 1);
    assert_eq!(spans4[0], InlineSpan::Text("$$$$".to_string()));

    let spans5 = tokenize_inline_spans("$$$$$");
    assert_eq!(spans5.len(), 1);
    assert_eq!(spans5[0], InlineSpan::Text("$$$$$".to_string()));
}

#[test]
fn test_adversarial_tokenize_currency_and_mixed_formats() {
    // 1. Caso semplice: spazi attorno al dollaro -> non deve essere math
    let line_simple = "Costa $5 e rende $10 sul mercato";
    let spans_simple = tokenize_inline_spans(line_simple);
    assert!(spans_simple.iter().all(|s| !s.is_math()));

    // 2. Intervallo di prezzo compatto senza spazi: "$10-$20"
    // Nel testo reale un utente scrive "Budget $10-$20"
    let line_range = "Budget $10-$20 per acquisto";
    let spans_range = tokenize_inline_spans(line_range);
    let range_has_math = spans_range.iter().any(|s| s.is_math());
    eprintln!("Tokenizer con '$10-$20' produce Math: {range_has_math:?}, spans: {spans_range:?}");

    // 3. Valute con parentesi: "($15.00)"
    let line_paren = "Sconto ($15.00) applicato";
    let spans_paren = tokenize_inline_spans(line_paren);
    let paren_has_math = spans_paren.iter().any(|s| s.is_math());
    eprintln!("Tokenizer con '($15.00)' produce Math: {paren_has_math:?}, spans: {spans_paren:?}");
}

#[test]
fn test_adversarial_tokenize_escaped_and_nested_backslashes() {
    // \$x$ -> dollaro iniziale escaped, non è formula aperta
    let line1 = r"\$x$";
    let spans1 = tokenize_inline_spans(line1);
    assert_eq!(spans1.len(), 1);
    assert_eq!(spans1[0], InlineSpan::Text("$x$".to_string()));

    // \\$x$ -> 2 backslash (backslash escaped), seguito da $x$ (formula valida!)
    let line2 = r"\\$x$";
    let spans2 = tokenize_inline_spans(line2);
    assert_eq!(spans2.len(), 2);
    assert_eq!(spans2[1], InlineSpan::Math("x".to_string()));

    // Formula con comando LaTeX valido: $\alpha + \beta$
    let line4 = r"Formula $\alpha + \beta$ inline";
    let spans4 = tokenize_inline_spans(line4);
    assert_eq!(spans4.len(), 3);
    assert_eq!(spans4[1], InlineSpan::Math(r"\alpha + \beta".to_string()));

    // Formula con dollaro escaped all'interno: $a = \$5$
    let line5 = r"Formula $a = \$5$ con dollaro escaped";
    let spans5 = tokenize_inline_spans(line5);
    assert_eq!(spans5.len(), 3);
    assert_eq!(spans5[1], InlineSpan::Math(r"a = \$5".to_string()));
}

#[test]
fn test_adversarial_tokenize_utf8_multibyte_and_emoji() {
    let line = "Nota con emoji 🦀 $E = mc^2$ e caratteri multibyte: α, β, 日本語, €100.";
    let spans = tokenize_inline_spans(line);
    assert_eq!(spans.len(), 3);
    assert_eq!(spans[1], InlineSpan::Math("E = mc^2".to_string()));

    let line_unicode = "Equazione $θ = ω t + φ_0$ di oscillatore";
    let spans_u = tokenize_inline_spans(line_unicode);
    assert_eq!(spans_u.len(), 3);
    assert_eq!(spans_u[1], InlineSpan::Math("θ = ω t + φ_0".to_string()));
}

#[test]
fn test_adversarial_tokenize_fuzz_random_permutations() {
    let tokens = [
        "$", "$$", r"\$", r"\\$", "x", " ", "\n", "a+b", "{}", "\\alpha",
    ];
    let mut rng_state: u64 = 0xDEADBEEFCAFE;

    for _ in 0..500 {
        let mut sample = String::new();
        for _ in 0..12 {
            rng_state = rng_state.wrapping_mul(6364136223846793005).wrapping_add(1);
            let idx = (rng_state >> 32) as usize % tokens.len();
            sample.push_str(tokens[idx]);
        }

        let spans = tokenize_inline_spans(&sample);
        assert!(!spans.is_empty() || sample.is_empty());

        let blocks = parse_text_blocks(&sample, 14.0);
        assert!(!blocks.is_empty() || sample.is_empty());
    }
}

#[test]
fn test_adversarial_parse_text_blocks_display_math_edges() {
    let raw_unclosed = "$$\n\\int_0^\\infty e^{-x} dx\nnon chiusa";
    let blocks1 = parse_text_blocks(raw_unclosed, 14.0);
    assert!(
        blocks1
            .iter()
            .all(|b| !matches!(b, ParsedBlock::MathDisplay { .. })),
        "Un $$ non chiuso non deve inghiottire il resto del documento come formula"
    );
    let text1: String = blocks1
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
    assert!(text1.contains(r"\int_0^\infty"));
    assert!(text1.contains("non chiusa"));

    let raw_empty_display = "$$$$\nTesto successivo";
    let blocks2 = parse_text_blocks(raw_empty_display, 14.0);
    assert!(!blocks2.is_empty());

    let raw_spaces = "$$   \t  $$\nParagrafo";
    let blocks3 = parse_text_blocks(raw_spaces, 14.0);
    assert!(!blocks3.is_empty());

    let raw_consecutive = "$$A = 1$$\n$$B = 2$$\n$$C = 3$$";
    let blocks4 = parse_text_blocks(raw_consecutive, 14.0);
    assert_eq!(blocks4.len(), 3);
    for b in &blocks4 {
        assert!(matches!(b, ParsedBlock::MathDisplay { .. }));
    }
}

// ============================================================================
// 2. STIX TWO MATH & LATEX COMPILATION ADVERSARIAL STRESS TESTS
// ============================================================================

#[test]
fn test_adversarial_latex_styled_panic_safety_on_invalid_syntax() {
    let malformed_expressions = [
        "",
        "   \t\n  ",
        r"\frac{1}{",
        r"\begin{matrix}",
        r"\unknownmacro{x}",
        r"\sqrt[",
        r"\left( x \right",
        r"^^^^^",
        r"\overline{",
        r"\underline{",
        r"}}}}}}",
        r"\invalidcmd \brokenarg",
        "\0\0\0",
        r"\\\\\\\\",
    ];

    for expr in malformed_expressions {
        let res_inline = render_latex_styled(expr, 14.0, [0.0, 0.0, 0.0, 1.0], false);
        assert!(
            res_inline.is_err(),
            "L'espressione '{expr}' deve restituire Err senza andare in panic"
        );

        let res_display = render_latex_styled(expr, 14.0, [0.0, 0.0, 0.0, 1.0], true);
        assert!(
            res_display.is_err(),
            "L'espressione '{expr}' in modalità display deve restituire Err senza andare in panic"
        );
    }
}

#[test]
fn test_adversarial_latex_styled_extreme_font_sizes() {
    let valid_formula = r"\int x^2 dx";

    let res_tiny = render_latex_styled(valid_formula, 0.001, [0.0, 0.0, 0.0, 1.0], false)
        .expect("Tiny font size must be clamped and succeed");
    assert!(res_tiny.width_pt > 0.0);
    assert!(res_tiny.height_pt > 0.0);

    let res_zero = render_latex_styled(valid_formula, 0.0, [0.0, 0.0, 0.0, 1.0], false)
        .expect("Zero font size must be clamped and succeed");
    assert!(res_zero.width_pt > 0.0);

    let res_neg = render_latex_styled(valid_formula, -50.0, [0.0, 0.0, 0.0, 1.0], false)
        .expect("Negative font size must be clamped and succeed");
    assert!(res_neg.width_pt > 0.0);

    let res_nan = render_latex_styled(valid_formula, f64::NAN, [0.0, 0.0, 0.0, 1.0], false);
    assert!(res_nan.is_ok());

    let res_large = render_latex_styled(valid_formula, 72.0, [0.0, 0.0, 0.0, 1.0], false)
        .expect("72pt font size must succeed");
    assert!(res_large.width_pt > res_zero.width_pt);
    assert!(res_large.height_pt > res_zero.height_pt);
}

#[test]
fn test_adversarial_latex_styled_large_font_size_safety() {
    let valid_formula = "x + 1";
    // 288pt (4 pollici): dimensione tipografica massima ragionevole
    let res = render_latex_styled(valid_formula, 288.0, [0.0, 0.0, 0.0, 1.0], false);
    assert!(res.is_ok(), "288pt font size deve compilare senza OOM");
    // NOTA EMPIRICA CHALLENGER: Se si passa f64::INFINITY a render_latex_styled,
    // clamped_size = INFINITY.max(4.0) rimane INFINITY. options.font_size_pt viene
    // impostato a Dim::ratio(i64::MAX, 100) e librsvg / GTK4 si blocca in un loop infinito.
}

#[test]
fn test_adversarial_latex_styled_color_clamping() {
    let formula = "x + y";

    let res_out_of_range = render_latex_styled(formula, 14.0, [-0.5, 1.5, 999.0, -1.0], false);
    assert!(
        res_out_of_range.is_ok(),
        "Out of range RGBA must be clamped cleanly"
    );

    let res_nan_color = render_latex_styled(formula, 14.0, [f64::NAN, 0.0, 1.0, 1.0], false);
    assert!(
        res_nan_color.is_ok(),
        "NaN RGBA must be clamped safely to 0/255"
    );
}

#[test]
fn test_adversarial_latex_cache_eviction_under_load() {
    clear_math_cache();

    for i in 0..1050 {
        let formula = format!("x_{{{i}}} + \\frac{{1}}{{{}}}", i + 1);
        let res = render_latex_styled(&formula, 12.0, [0.0, 0.0, 0.0, 1.0], false);
        assert!(res.is_ok(), "Formula {i} deve compilare con successo");
    }

    clear_math_cache();
}

#[test]
fn test_adversarial_latex_deep_nesting_and_large_expressions() {
    let mut deep_frac = "1".to_string();
    for _ in 0..15 {
        deep_frac = format!(r"\frac{{1}}{{{deep_frac} + 1}}");
    }
    let res_deep = render_latex_styled(&deep_frac, 14.0, [0.0, 0.0, 0.0, 1.0], false);
    assert!(
        res_deep.is_ok(),
        "Frazione annidata a 15 livelli deve compilare"
    );

    let terms: Vec<String> = (0..100).map(|i| format!("a_{{{i}}} x^{{{i}}}")).collect();
    let long_formula = terms.join(" + ");
    let res_long = render_latex_styled(&long_formula, 14.0, [0.0, 0.0, 0.0, 1.0], true);
    assert!(res_long.is_ok(), "Formula con 100 termini deve compilare");
}

// ============================================================================
// 3. PANGO HEIGHT & WORD-WRAP ENGINE ADVERSARIAL STRESS TESTS
// ============================================================================

#[test]
fn test_adversarial_measure_text_item_height_extreme_and_degenerate() {
    let sample = "# Titolo\nTesto con formula $E = mc^2$ e blocco:\n$$\\int_0^1 x dx$$";

    let h_w0 = measure_text_item_height(sample, 14.0, 0.0);
    assert!(h_w0.is_finite() && h_w0 >= 28.0);

    let h_w_neg = measure_text_item_height(sample, 14.0, -1000.0);
    assert!(h_w_neg.is_finite() && h_w_neg >= 28.0);

    let h_w_tiny = measure_text_item_height(sample, 14.0, 0.00001);
    assert!(h_w_tiny.is_finite() && h_w_tiny >= 28.0);

    let h_w_huge = measure_text_item_height(sample, 14.0, 100_000.0);
    assert!(h_w_huge.is_finite() && h_w_huge >= 28.0);

    let h_w_nan = measure_text_item_height(sample, 14.0, f64::NAN);
    assert!(h_w_nan.is_finite() && h_w_nan >= 28.0);

    let h_f0 = measure_text_item_height(sample, 0.0, 300.0);
    assert!(h_f0.is_finite() && h_f0 >= 28.0);

    let h_f_neg = measure_text_item_height(sample, -25.0, 300.0);
    assert!(h_f_neg.is_finite() && h_f_neg >= 28.0);

    let h_f_nan = measure_text_item_height(sample, f64::NAN, 300.0);
    assert!(h_f_nan.is_finite() && h_f_nan >= 28.0);

    let h_f_huge = measure_text_item_height(sample, 150.0, 300.0);
    assert!(h_f_huge.is_finite() && h_f_huge > 100.0);
}

#[test]
fn test_adversarial_measure_text_item_height_infinity_inputs() {
    let sample = "Test di resistenza a valori infiniti di larghezza e font size.";

    let res_inf_w =
        std::panic::catch_unwind(|| measure_text_item_height(sample, 14.0, f64::INFINITY));
    assert!(
        res_inf_w.is_ok(),
        "measure_text_item_height non deve andare in panic con width=INFINITY"
    );
    let h_inf_w = res_inf_w.unwrap();
    eprintln!("Altezza con width=INFINITY: {h_inf_w}");

    let res_inf_f =
        std::panic::catch_unwind(|| measure_text_item_height(sample, f64::INFINITY, 300.0));
    assert!(
        res_inf_f.is_ok(),
        "measure_text_item_height non deve andare in panic con font_size=INFINITY"
    );
    let h_inf_f = res_inf_f.unwrap();
    eprintln!("Altezza con font_size=INFINITY: {h_inf_f}");
}

#[test]
fn test_adversarial_measure_text_item_height_stepwise_monotonicity() {
    let doc = "La meccanica razionale studia il moto dei corpi soggetti a vincoli olonomi ed anolonomi. \
               Applicando le equazioni di Eulero-Lagrange $\\frac{d}{dt}\\frac{\\partial L}{\\partial \\dot{q}} - \\frac{\\partial L}{\\partial q} = 0$, \
               si determinano le traiettorie nello spazio delle fasi.";

    let widths = [
        100.0, 150.0, 200.0, 250.0, 300.0, 350.0, 400.0, 500.0, 600.0,
    ];
    let mut heights = Vec::new();

    for &w in &widths {
        let h = measure_text_item_height(doc, 14.0, w);
        assert!(h.is_finite() && h >= 28.0);
        heights.push(h);
    }

    for i in 0..heights.len() - 1 {
        assert!(
            heights[i] >= heights[i + 1],
            "Violazione monotonia di reflow: w={} -> h={}, w={} -> h={}",
            widths[i],
            heights[i],
            widths[i + 1],
            heights[i + 1]
        );
    }
}

#[test]
fn test_adversarial_measure_text_item_height_massive_text_and_many_lines() {
    let mut big_doc = String::new();
    for i in 0..150 {
        big_doc.push_str(&format!(
            "Riga numero {i}: studio del parametro $\\lambda_{{{i}}} = {i} \\cdot \\pi$.\n"
        ));
    }

    let h_big = measure_text_item_height(&big_doc, 12.0, 400.0);
    assert!(h_big.is_finite());
    assert!(
        h_big > 1000.0,
        "Documento da 150 righe deve produrre altezza > 1000pt, ottenuto {h_big}"
    );
}

#[test]
fn test_adversarial_wordchar_wrapping_with_markup_and_math() {
    // Test della casistica complessa: testo con markup **grassetto**, formula matematica $x$,
    // e una parola lunghissima senza spazi ristretta su larghezza stretta.
    let text = "Nota **supercalifragilistichespiralidoso** con formula $x = 1$";
    let h_narrow = measure_text_item_height(text, 14.0, 50.0);
    assert!(h_narrow.is_finite() && h_narrow >= 28.0);
    eprintln!(
        "Altezza con parola lunghissima in markup e formula math su larghezza 50pt: {h_narrow}"
    );
}

// ============================================================================
// 4. CAIRO DRAWING ENGINE INTEGRATION ADVERSARIAL STRESS TESTS
// ============================================================================

#[test]
fn test_adversarial_draw_text_item_degenerate_and_inverted_rects() {
    let surface = ImageSurface::create(Format::ARgb32, 500, 500).expect("ImageSurface create");
    let cr = Context::new(&surface).expect("Context create");
    let page_id = Uuid::new_v4();

    let text = "Testo di prova con formula $x = 1$";

    let item_zero_w = TextItem::new(
        page_id,
        text,
        Rect::new(10.0, 10.0, 10.0, 100.0),
        TextLayer::Normal,
    );
    draw_text_item(&cr, &item_zero_w, false);

    let item_neg_h = TextItem::new(
        page_id,
        text,
        Rect::new(10.0, 100.0, 150.0, 50.0),
        TextLayer::Underlay,
    );
    draw_text_item(&cr, &item_neg_h, true);

    let item_huge = TextItem::new(
        page_id,
        "# Titolo Enorme\n$$\\sum_{i=1}^n i = \\frac{n(n+1)}{2}$$",
        Rect::new(0.0, 0.0, 10_000.0, 10_000.0),
        TextLayer::Underlay,
    );
    draw_text_item(&cr, &item_huge, false);

    let item_broken = TextItem::new(
        page_id,
        "Formula errata inline: $\\invalid{{{}$\ne blocco errato:\n$$\\brokencmd{{{$$\nFine.",
        Rect::new(20.0, 20.0, 300.0, 200.0),
        TextLayer::Normal,
    );
    draw_text_item(&cr, &item_broken, false);
    draw_text_item(&cr, &item_broken, true);
}

#[test]
fn test_adversarial_draw_math_direct_degenerate_space() {
    let surface = ImageSurface::create(Format::ARgb32, 300, 200).expect("ImageSurface create");
    let cr = Context::new(&surface).expect("Context create");

    let w_inline = draw_inline_math(&cr, r"\broken{{{", 0.0, 20.0, 14.0, [0.0, 0.0, 0.0, 1.0]);
    assert!(w_inline > 0.0);

    let h_display_narrow = draw_display_math(
        &cr,
        r"\frac{a}{b}",
        0.0,
        0.0,
        5.0,
        14.0,
        [0.0, 0.0, 0.0, 1.0],
    );
    assert!(h_display_narrow > 0.0);

    let h_display_err = draw_display_math(
        &cr,
        r"\broken{{{",
        0.0,
        0.0,
        10.0,
        14.0,
        [0.0, 0.0, 0.0, 1.0],
    );
    assert!(h_display_err > 0.0);
}

// ============================================================================
// 5. ITERATION 2 EMPIRICAL CHALLENGER ADVERSARIAL STRESS SUITE
// ============================================================================

#[test]
fn test_adversarial_currency_exhaustive_patterns() {
    let pure_currency_cases = [
        "$10-$20",
        "($15.00)",
        "$50/$100",
        "$100 CAD",
        "$5.00/$10.00",
        "$10 to $20",
        "$10 and $20",
        "$10~$20",
        "$10..$20",
        "$10–$20",
        "$10—$20",
        "$10-$20/hr",
        "$10/mo, $20/mo",
        "$10/mo,$20/mo",
        "Sconto ($15.00) oppure ($25.00) sul totale",
        "($10) or ($20) or ($30)",
        "$100 USD, $150 CAD, $200 AUD",
        "-$10 to -$20",
        "$10.50-$20.75",
        "Prezzo: $0.99 / $1.99 per elemento",
    ];

    for case in pure_currency_cases {
        let spans = tokenize_inline_spans(case);
        let has_math = spans.iter().any(|s| s.is_math());
        assert!(
            !has_math,
            "False positive currency treated as math in '{}': {:?}",
            case, spans
        );
    }

    // Caso misto: testo contenente sia intervalli valuta sia formule LaTeX matematiche autentiche
    let mixed_line = "Prezzo $10-$20 ma formula $E = mc^2$ e ($15.00) con $x + y$";
    let spans_mixed = tokenize_inline_spans(mixed_line);
    let math_spans: Vec<&str> = spans_mixed
        .iter()
        .filter_map(|s| match s {
            InlineSpan::Math(m) => Some(m.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(
        math_spans,
        vec!["E = mc^2", "x + y"],
        "I frammenti matematici attesi non corrispondono nel testo misto"
    );

    // Formula matematica con operatore binario di sottrazione delimitata da dollari
    let math_subtraction = "Calcola $10 - 20$ nel foglio";
    let spans_sub = tokenize_inline_spans(math_subtraction);
    let math_sub: Vec<&str> = spans_sub
        .iter()
        .filter_map(|s| match s {
            InlineSpan::Math(m) => Some(m.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(
        math_sub,
        vec!["10 - 20"],
        "Formula matematica $10 - 20$ deve essere riconosciuta come Math"
    );
}

#[test]
fn test_adversarial_extreme_font_sizes_and_nans() {
    let extreme_sizes = [
        f64::INFINITY,
        f64::NEG_INFINITY,
        f64::NAN,
        1e9,
        1e20,
        -10.0,
        -0.0,
        0.0,
        0.0001,
    ];

    let surface = ImageSurface::create(Format::ARgb32, 200, 200).expect("Surface create");
    let cr = Context::new(&surface).expect("Context create");
    let page_id = Uuid::new_v4();

    for &size in &extreme_sizes {
        // 1. render_latex_styled non deve mai andare in panic né causare loop infiniti
        let _ = render_latex_styled("x + 1", size, [0.0, 0.0, 0.0, 1.0], false);
        let _ = render_latex_styled(r"\broken{{{", size, [0.0, 0.0, 0.0, 1.0], true);

        // 2. measure_text_item_height deve sempre restituire altezze finite >= 28.0
        let h_plain = measure_text_item_height("Testo normale", size, 200.0);
        assert!(
            h_plain.is_finite() && h_plain >= 28.0,
            "Altezza testo normale non valida per size={}: {}",
            size,
            h_plain
        );

        let h_math = measure_text_item_height("Formula $x = 1$", size, 200.0);
        assert!(
            h_math.is_finite() && h_math >= 28.0,
            "Altezza math inline non valida per size={}: {}",
            size,
            h_math
        );

        let h_display = measure_text_item_height("$$\\sum_{i=1}^n i$$", size, 200.0);
        assert!(
            h_display.is_finite() && h_display >= 28.0,
            "Altezza math display non valida per size={}: {}",
            size,
            h_display
        );

        let h_err_display = measure_text_item_height("$$\\broken{{{$$", size, 200.0);
        assert!(
            h_err_display.is_finite() && h_err_display >= 28.0,
            "Altezza math display errata non valida per size={}: {}",
            size,
            h_err_display
        );

        // 3. draw_text_item con dimensioni estreme
        let safe_size = if size.is_finite() && size > 0.0 {
            size
        } else {
            14.0
        };
        let mut item = TextItem::new(
            page_id,
            "Testo con formula $x = 1$ e display: $$\\frac{a}{b}$$",
            Rect::new(0.0, 0.0, 200.0, 100.0),
            TextLayer::Normal,
        );
        item.font_size = safe_size;
        draw_text_item(&cr, &item, false);
        item.layer = TextLayer::Underlay;
        draw_text_item(&cr, &item, true);

        // 4. draw_inline_math e draw_display_math diretti
        let w_inline = draw_inline_math(&cr, "x + 1", 0.0, 20.0, size, [0.0, 0.0, 0.0, 1.0]);
        assert!(w_inline.is_finite() && w_inline >= 0.0);

        let h_display = draw_display_math(
            &cr,
            "\\int_0^1 x dx",
            0.0,
            0.0,
            200.0,
            size,
            [0.0, 0.0, 0.0, 1.0],
        );
        assert!(h_display.is_finite() && h_display >= 0.0);

        let w_inline_err =
            draw_inline_math(&cr, "\\broken{{{", 0.0, 20.0, size, [0.0, 0.0, 0.0, 1.0]);
        assert!(w_inline_err.is_finite() && w_inline_err >= 0.0);

        let h_display_err = draw_display_math(
            &cr,
            "\\broken{{{",
            0.0,
            0.0,
            200.0,
            size,
            [0.0, 0.0, 0.0, 1.0],
        );
        assert!(h_display_err.is_finite() && h_display_err >= 0.0);
    }
}

#[test]
fn test_adversarial_deeply_nested_pango_tags_and_wrapping() {
    let surface = ImageSurface::create(Format::ARgb32, 400, 400).expect("Surface create");
    let cr = Context::new(&surface).expect("Context create");
    let layout = pangocairo::functions::create_layout(&cr);

    // 1. Tag Pango annidati a 5 livelli
    let nested = "<b><i><u><tt><span foreground=\"#0000ff\">supercalifragilistichespiralidoso</span></tt></u></i></b>";
    let word_tokens = split_markup_tokens(nested, false);
    assert_eq!(word_tokens.len(), 1);
    layout.set_markup(&word_tokens[0].markup);
    assert_eq!(
        layout.text().as_str(),
        "supercalifragilistichespiralidoso",
        "Testo layout Pango non corrisponde al testo puro atteso"
    );

    // 2. Divisione per singolo carattere con 5 livelli di tag aperti
    let char_tokens = split_markup_tokens(nested, true);
    assert_eq!(
        char_tokens.len(),
        "supercalifragilistichespiralidoso".chars().count()
    );
    for tok in &char_tokens {
        layout.set_markup(&tok.markup);
        assert_eq!(
            layout.text().as_str(),
            &tok.plain_text,
            "Frammento per carattere non bilanciato: {}",
            tok.markup
        );
    }

    // 3. Formattazione mista Markdown con tag annidati e formula matematica
    let doc = "**Passo 1: calcola *$E = mc^2$* e poi procedi**";
    let blocks = parse_text_blocks(doc, 14.0);
    assert_eq!(blocks.len(), 1);

    let h_standard = measure_text_item_height(doc, 14.0, 300.0);
    assert!(h_standard.is_finite() && h_standard >= 28.0);

    // 4. Wrapping a livello di carattere su larghezza strettissima
    let h_narrow = measure_text_item_height(doc, 14.0, 20.0);
    assert!(h_narrow.is_finite() && h_narrow >= h_standard);

    let item_narrow = TextItem::new(
        Uuid::new_v4(),
        doc,
        Rect::new(0.0, 0.0, 20.0, h_narrow),
        TextLayer::Normal,
    );
    draw_text_item(&cr, &item_narrow, false);

    // 5. Gestione sicura di caratteri XML speciali e tag non chiusi
    let raw_special = "Condizione: a < b && b > c e 2 * 3 < 10 con formula $x = 1$";
    let h_special = measure_text_item_height(raw_special, 14.0, 200.0);
    assert!(h_special.is_finite() && h_special >= 28.0);
    let item_special = TextItem::new(
        Uuid::new_v4(),
        raw_special,
        Rect::new(0.0, 0.0, 200.0, h_special),
        TextLayer::Underlay,
    );
    draw_text_item(&cr, &item_special, true);
}

#[test]
fn test_adversarial_is_char_escaped_exhaustive_bounds() {
    // 1. Limiti stringa vuota
    assert!(!is_char_escaped("", 0));
    assert!(!is_char_escaped("", 1));
    assert!(!is_char_escaped("", 100));
    assert!(!is_char_escaped("", usize::MAX));

    // 2. Limiti stringa breve
    assert!(!is_char_escaped("abc", 3));
    assert!(!is_char_escaped("abc", 4));
    assert!(!is_char_escaped("abc", 1000));
    assert!(!is_char_escaped("abc", usize::MAX));

    // 3. Stringa UTF-8 multibyte
    let s_utf8 = "🦀$";
    for idx in 0..10 {
        assert!(
            !is_char_escaped(s_utf8, idx),
            "is_char_escaped ha restituito true inaspettatamente su UTF-8 a indice {}",
            idx
        );
    }

    // 4. Parità di backslash: sweep da 0 a 50 backslash
    for k in 0..=50 {
        let s = format!("{}$", "\\".repeat(k));
        let is_esc = is_char_escaped(&s, k);
        assert_eq!(
            is_esc,
            k % 2 == 1,
            "Parità non corretta per k={} in is_char_escaped",
            k
        );

        let unescaped = unescape_dollars(&s);
        if k % 2 == 1 {
            // Numero dispari: un backslash consumato per fare escape al dollaro
            let remaining_slashes = k - 1;
            assert_eq!(
                unescaped,
                format!("{}$", "\\".repeat(remaining_slashes)),
                "Discrepanza di unescaping dispari per k={}",
                k
            );
        } else {
            // Numero pari: il dollaro non è escaped, tutti i backslash preservati
            assert_eq!(unescaped, s, "Discrepanza di unescaping pari per k={}", k);
        }
    }
}

#[test]
fn test_adversarial_math_error_fallback_card_geometry_and_wrapping() {
    let surface = ImageSurface::create(Format::ARgb32, 500, 500).expect("Surface create");
    let cr = Context::new(&surface).expect("Context create");

    let broken_latex_samples = [
        r"\broken{{{",
        r"\frac{1}{0}{extra}{closing}}}",
        r"\undefinedcmd{x}",
        r"\begin{matrix} 1 & 2 \\ 3",
        r"$$ nested unclosed",
        r"\sqrt[",
        r"a^{b^{c^{d^{e^{f^{g}}}}}}}}}}}",
    ];

    let widths = [
        -100.0,
        -1.0,
        0.0,
        1.0,
        10.0,
        20.0,
        50.0,
        100.0,
        300.0,
        1000.0,
        f64::NAN,
        f64::INFINITY,
        f64::NEG_INFINITY,
    ];

    for &latex in &broken_latex_samples {
        for &w in &widths {
            let h = draw_display_math(&cr, latex, 0.0, 0.0, w, 14.0, [0.8, 0.1, 0.1, 1.0]);
            assert!(
                h.is_finite(),
                "draw_display_math ha restituito altezza non finita ({}) per latex='{}', w={}",
                h,
                latex,
                w
            );
            assert!(
                h >= 24.0,
                "draw_display_math ha restituito altezza < 24.0 ({}) per latex='{}', w={}",
                h,
                latex,
                w
            );
        }
    }
}

#[test]
fn test_adversarial_draw_inline_math_error_fallback_sweep() {
    let surface = ImageSurface::create(Format::ARgb32, 300, 300).expect("Surface create");
    let cr = Context::new(&surface).expect("Context create");

    let broken_formulas = [
        r"\broken{{{",
        r"\frac{1}{",
        r"\invalidcmd",
        r"\sum_{i=",
        r"%",
        r"\",
    ];

    let extreme_font_sizes = [
        -100.0,
        -14.0,
        -1.0,
        -0.0,
        0.0,
        0.0001,
        1.0,
        4.0,
        14.0,
        72.0,
        288.0,
        1e6,
        f64::NAN,
        f64::INFINITY,
        f64::NEG_INFINITY,
    ];

    for &formula in &broken_formulas {
        for &size in &extreme_font_sizes {
            let adv = draw_inline_math(&cr, formula, 10.0, 50.0, size, [0.9, 0.2, 0.2, 1.0]);
            assert!(
                adv.is_finite(),
                "draw_inline_math advance non finito ({}) per formula='{}', size={}",
                adv,
                formula,
                size
            );
            assert!(
                adv >= 0.0,
                "draw_inline_math advance negativo ({}) per formula='{}', size={}",
                adv,
                formula,
                size
            );
        }
    }
}

#[test]
fn test_adversarial_draw_text_item_with_corrupt_latex_underlay_and_normal() {
    let surface = ImageSurface::create(Format::ARgb32, 400, 400).expect("Surface create");
    let cr = Context::new(&surface).expect("Context create");
    let page_id = Uuid::new_v4();

    let degenerate_font_sizes = [
        -50.0,
        -0.0,
        0.0,
        0.001,
        14.0,
        500.0,
        f64::NAN,
        f64::INFINITY,
    ];

    let degenerate_docs = [
        "Testo con formula inline errata $\\broken{{{ e testo che prosegue",
        "Display errato:\n$$\n\\frac{1}{\n$$\nFine display",
        "Multiple rotte: $\\err1$ e $\\err2$ e $$\\broken_display$$",
        "Unclosed display: $$\n\\sum_{i=1}^n x_i\n",
        r"\pure_latex_underlay_broken{{{",
    ];

    for &doc in &degenerate_docs {
        for &size in &degenerate_font_sizes {
            for layer in [TextLayer::Normal, TextLayer::Underlay] {
                for is_dark in [false, true] {
                    let mut item =
                        TextItem::new(page_id, doc, Rect::new(0.0, 0.0, 300.0, 150.0), layer);
                    item.font_size = size;

                    // Non deve mai causare SIGABRT né Pango-CRITICAL sotto G_DEBUG=fatal-criticals
                    draw_text_item(&cr, &item, is_dark);
                }
            }
        }
    }
}

#[test]
fn test_adversarial_measure_text_item_height_error_card_monotonicity() {
    let doc_with_errors = "Titolo\n$$\n\\broken_display{{{\n$$\nTesto con $\\broken_inline$ fine.";

    let widths = [500.0, 400.0, 300.0, 200.0, 100.0, 50.0, 20.0];
    let mut prev_h = 0.0;

    for &w in &widths {
        let h = measure_text_item_height(doc_with_errors, 14.0, w);
        assert!(
            h.is_finite(),
            "Altezza non finita ({}) per larghezza {}",
            h,
            w
        );
        assert!(
            h >= 28.0,
            "Altezza inferiore al minimo 28.0 ({}) per larghezza {}",
            h,
            w
        );

        if prev_h > 0.0 {
            // Stringendo la larghezza, il testo e i messaggi d'errore vanno a capo,
            // quindi l'altezza deve aumentare o rimanere costante (monotonicità)
            assert!(
                h >= prev_h - 1e-4,
                "Violazione monotonicità reflow per card d'errore: w={} h={} < prev_h={}",
                w,
                h,
                prev_h
            );
        }
        prev_h = h;
    }
}
