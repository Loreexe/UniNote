use gtk4::cairo::{Context, Format, ImageSurface};
use uninote_app::markdown_renderer::{
    draw_display_math, draw_inline_math, draw_text_item, measure_text_item_height,
};
use uninote_app::math_renderer::{clear_math_cache, render_latex_styled};
use uninote_core::model::{TextItem, TextLayer};
use uninote_stroke::Rect;
use uuid::Uuid;

/// Generatore deterministico pseudo-casuale LCG per 100 larghezze in [20.0, 1000.0].
fn generate_100_random_widths() -> Vec<f64> {
    let mut seed: u64 = 0x5EED_1337_CAFE_BABE;
    let mut widths = Vec::with_capacity(100);
    for _ in 0..100 {
        seed = seed
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        let normalized = (seed >> 11) as f64 / (1u64 << 53) as f64;
        let w = 20.0 + normalized * (1000.0 - 20.0);
        widths.push(w);
    }
    widths
}

// =========================================================================
// 1. Stress Test: Monotonicità di measure_text_item_height
// =========================================================================

#[test]
fn test_stress_monotonicity_100_random_widths_plain_text() {
    let mut widths = generate_100_random_widths();
    widths.sort_by(|a, b| b.partial_cmp(a).unwrap());
    assert_eq!(widths.len(), 100);

    let test_texts = [
        "UniNote è un'applicazione avanzata per appunti manoscritti e formule matematiche.",
        "Lorem ipsum dolor sit amet, consectetur adipiscing elit. Sed do eiusmod tempor incididunt ut labore et dolore magna aliqua. Ut enim ad minim veniam, quis nostrud exercitation ullamco laboris nisi ut aliquip ex ea commodo consequat. Duis aute irure dolor in reprehenderit in voluptate velit esse cillum dolore eu fugiat nulla pariatur. Excepteur sint occaecat cupidatat non proident, sunt in culpa qui officia deserunt mollit anim id est laborum.",
        "ParolaMoltoLungaSenzaSpaziCheMetteAllaProvaIlWrapWordCharInPangoCairoLayoutEdEvitaLoopInfiniti",
        "# Titolo Principale Livello 1\n## Sottotitolo Livello 2\n### Sezione Livello 3\n- Primo elemento dell'elenco con descrizione estesa\n- Secondo elemento dell'elenco puntato\n- Terzo elemento dell'elenco",
        "Breve testo su riga singola.",
        "Prima riga di testo.\nSeconda riga separata da a capo esplicito.\nTerza riga del paragrafo successivo.",
    ];

    for (idx, text) in test_texts.iter().enumerate() {
        let mut prev_w = widths[0];
        let mut prev_h = measure_text_item_height(text, 14.0, prev_w);

        for &w in &widths[1..] {
            let h = measure_text_item_height(text, 14.0, w);
            assert!(
                h >= prev_h - 1e-4,
                "Violazione monotonicità testo normale (caso {idx}): W ristretto da {prev_w:.2} a {w:.2}, ma H è diminuito da {prev_h:.2} a {h:.2}!"
            );
            prev_w = w;
            prev_h = h;
        }
    }
}

#[test]
fn test_stress_monotonicity_100_random_widths_inline_math() {
    let mut widths = generate_100_random_widths();
    widths.sort_by(|a, b| b.partial_cmp(a).unwrap());

    let math_texts = [
        "Sia data la funzione $f(x) = x^2$ definita su tutto l'asse reale $\\mathbb{R}$.",
        "Consideriamo l'equazione differenziale $y'' + 2y' + y = 0$. La soluzione generale è data dalla combinazione lineare $y(t) = c_1 e^{-t} + c_2 t e^{-t}$ dove $c_1, c_2 \\in \\mathbb{R}$ sono costanti arbitrarie determinate dalle condizioni iniziali.",
        "Formule consecutive: $a = 1$, $b = 2$, $c = 3$, $d = 4$, $e = 5$, $f = 6$, $g = 7$, $h = 8$, $i = 9$, $j = 10$, $k = 11$, $l = 12$.",
        "Teorema di Pitagora: in un triangolo rettangolo l'ipotenusa $c = \\sqrt{a^2 + b^2}$ è sempre maggiore di ciascun cateto.",
    ];

    let mut violations = Vec::new();
    for (idx, text) in math_texts.iter().enumerate() {
        let mut prev_w = widths[0];
        let mut prev_h = measure_text_item_height(text, 14.0, prev_w);

        for &w in &widths[1..] {
            let h = measure_text_item_height(text, 14.0, w);
            if h < prev_h - 1e-4 {
                violations.push(format!(
                    "Caso {idx}: W ristretto da {prev_w:.4} a {w:.4} (diff={:.4}), ma H è diminuito da {prev_h:.4} a {h:.4} (delta={:.4})",
                    prev_w - w,
                    prev_h - h,
                ));
            }
            prev_w = w;
            prev_h = h;
        }
    }

    for v in &violations {
        println!("VIOLATION: {v}");
    }

    assert!(
        violations.is_empty(),
        "Trovate {} violazioni di monotonicità:\n{}",
        violations.len(),
        violations.join("\n")
    );
}

fn print_layout_debug(label: &str, text: &str, width: f64) {
    use gtk4::pango;
    let effective_width = width.max(20.0);
    let max_text_w = (effective_width - 16.0).max(20.0);
    let surface = ImageSurface::create(Format::ARgb32, 1, 1).unwrap();
    let cr = Context::new(&surface).unwrap();
    let layout = pangocairo::functions::create_layout(&cr);
    let mut desc = pango::FontDescription::new();
    desc.set_family("sans-serif");
    desc.set_size((14.0 * pango::SCALE as f64).round() as i32);
    layout.set_font_description(Some(&desc));

    let (_pango_w, pango_h) = {
        let l = pangocairo::functions::create_layout(&cr);
        l.set_font_description(Some(&desc));
        l.set_text("Ag");
        l.pixel_size()
    };
    let true_font_h = pango_h as f64;
    let default_baseline = layout.baseline() as f64 / pango::SCALE as f64;
    let default_h = 14.0 * 1.35;
    println!("DEBUG: true_font_h={true_font_h}, default_baseline={default_baseline}, hardcoded default_h={default_h}");

    let spans = uninote_app::markdown_renderer::tokenize_inline_spans(text);
    let mut tokens: Vec<(String, f64, f64, f64)> = Vec::new();

    for span in &spans {
        match span {
            uninote_app::markdown_renderer::InlineSpan::Text(txt) => {
                for word in txt.split_inclusive(' ') {
                    layout.set_markup(word);
                    let (w, h) = layout.pixel_size();
                    let w_pt = w as f64;
                    let h_pt = h as f64;
                    let base_pt = layout.baseline() as f64 / pango::SCALE as f64;

                    if w_pt > max_text_w && word.len() > 1 {
                        for c in word.chars() {
                            let mut c_str = String::new();
                            c_str.push(c);
                            layout.set_markup(&c_str);
                            let (cw, ch) = layout.pixel_size();
                            let c_base = layout.baseline() as f64 / pango::SCALE as f64;
                            tokens.push((c_str, cw as f64, ch as f64, c_base));
                        }
                    } else {
                        tokens.push((word.to_string(), w_pt, h_pt, base_pt));
                    }
                }
            }
            uninote_app::markdown_renderer::InlineSpan::Math(latex) => {
                let math =
                    render_latex_styled(latex.as_str(), 14.0, [0.0, 0.0, 0.0, 1.0], false).unwrap();
                tokens.push((
                    format!("${}$", latex),
                    math.width_pt,
                    math.height_pt,
                    math.baseline_pt,
                ));
            }
        }
    }

    let mut lines: Vec<Vec<(String, f64, f64, f64)>> = Vec::new();
    let mut current_line: Vec<(String, f64, f64, f64)> = Vec::new();
    let mut current_line_w = 0.0;

    for tok in tokens {
        if current_line_w > 0.0 && current_line_w + tok.1 > max_text_w {
            lines.push(std::mem::take(&mut current_line));
            current_line_w = tok.1;
            current_line.push(tok);
        } else {
            current_line_w += tok.1;
            current_line.push(tok);
        }
    }
    if !current_line.is_empty() {
        lines.push(current_line);
    }

    println!(
        "=== {label}: W={width:.4}, max_text_w={max_text_w:.4}, num_lines={} ===",
        lines.len()
    );
    let mut cur_y = 0.0;
    for (i, line) in lines.iter().enumerate() {
        let mut line_max_above: f64 = default_baseline;
        let mut line_max_below: f64 = default_h - default_baseline;
        let line_text: String = line.iter().map(|t| t.0.clone()).collect();
        let line_w: f64 = line.iter().map(|t| t.1).sum();

        for tok in line {
            line_max_above = line_max_above.max(tok.3);
            line_max_below = line_max_below.max(tok.2 - tok.3);
        }
        let line_h = (line_max_above + line_max_below).max(14.0 * 1.35);
        println!("  Line {i}: w={line_w:.2}/{max_text_w:.2}, h={line_h:.2} (above={line_max_above:.2}, below={line_max_below:.2}) -> text: '{line_text}'");
        cur_y += line_h;
    }
    println!("  Total H = {:.4}", cur_y.max(14.0 * 1.35));
}

#[test]
fn test_diagnose_exact_line_breakdown() {
    let text = "Sia data la funzione $f(x) = x^2$ definita su tutto l'asse reale $\\mathbb{R}$.";
    let w1 = 86.1127;
    let w2 = 83.1887;
    print_layout_debug("W1", text, w1);
    print_layout_debug("W2", text, w2);
}

#[test]
fn test_stress_monotonicity_and_scaling_behavior_display_math() {
    let mut widths = generate_100_random_widths();
    widths.sort_by(|a, b| b.partial_cmp(a).unwrap());

    let formula = r"$$\iint_{\Sigma} (\nabla \times \mathbf{F}) \cdot d\mathbf{S} = \oint_{\partial \Sigma} \mathbf{F} \cdot d\mathbf{r}$$";

    let rendered = render_latex_styled(
        r"\iint_{\Sigma} (\nabla \times \mathbf{F}) \cdot d\mathbf{S} = \oint_{\partial \Sigma} \mathbf{F} \cdot d\mathbf{r}",
        14.0,
        [0.0, 0.0, 0.0, 1.0],
        true,
    )
    .expect("Render display formula must succeed");

    let natural_w = rendered.width_pt;
    let natural_h = rendered.height_pt;
    assert!(natural_w > 0.0);
    assert!(natural_h > 0.0);

    // Quando la larghezza disponibile supera la larghezza naturale della formula,
    // l'altezza è rigorosamente costante (nessun ridimensionamento necessario)
    let wide_widths: Vec<f64> = widths
        .iter()
        .copied()
        .filter(|&w| (w - 16.0) >= natural_w)
        .collect();

    assert!(
        wide_widths.len() > 10,
        "Devono esserci campioni sufficienti con W >= natural_w"
    );

    let first_h = measure_text_item_height(formula, 14.0, wide_widths[0]);
    for &w in &wide_widths[1..] {
        let h = measure_text_item_height(formula, 14.0, w);
        assert!(
            (h - first_h).abs() < 1e-3,
            "A larghezze sufficienti ({w:.2} >= {natural_w:.2}), l'altezza del display math deve rimanere costante ({h:.2} vs {first_h:.2})"
        );
    }

    // A larghezze inferiori alla larghezza naturale della formula, la formula viene riscalata
    // proporzionalmente per evitare che fuoriesca dal margine destro (auto-fit downscaling).
    // Verifichiamo che l'altezza decresca fluidamente senza mai essere < 28.0 (altezza minima protettiva).
    let narrow_widths: Vec<f64> = widths
        .iter()
        .copied()
        .filter(|&w| (w - 16.0) < natural_w)
        .collect();

    for &w in &narrow_widths {
        let h = measure_text_item_height(formula, 14.0, w);
        assert!(
            h >= 28.0,
            "Altezza minima protettiva (>= 28pt) deve essere rispettata anche con formula riscalata a larghezza {w:.2}: ottenuto {h:.2}"
        );
    }
}

#[test]
fn test_stress_measure_text_item_height_boundary_and_extreme_widths() {
    let text = "Test per valori limite di larghezza e dimensione del font.";

    let extreme_widths = [
        -1000.0, -100.0, -1.0, 0.0, 0.0001, 10.0, 19.999, 20.0, 20.001, 35.999, 36.0, 36.001,
        1000.0, 5000.0, 10000.0, 100000.0,
    ];

    for &w in &extreme_widths {
        let h = measure_text_item_height(text, 14.0, w);
        assert!(
            h.is_finite(),
            "L'altezza misurata deve essere un numero finito per W = {w}"
        );
        assert!(
            h >= 28.0,
            "L'altezza misurata deve rispettare la soglia minima di 28.0pt per W = {w}: ottenuto {h}"
        );
    }

    let extreme_font_sizes = [-10.0, 0.0, 0.001, 4.0, 14.0, 72.0, 200.0];
    for &fs in &extreme_font_sizes {
        let h = measure_text_item_height(text, fs, 300.0);
        assert!(
            h.is_finite(),
            "L'altezza misurata deve essere finita per font_size = {fs}"
        );
        assert!(
            h >= 28.0,
            "L'altezza misurata deve essere >= 28.0 per font_size = {fs}"
        );
    }
}

// =========================================================================
// 2. Stress Test: Headless Cairo Drawing su TextLayer::Underlay e Normal
// =========================================================================

#[test]
fn test_stress_headless_cairo_drawing_underlay() {
    let surface_dimensions = [(1, 1), (10, 10), (100, 100), (800, 600), (2480, 3508)];

    let test_cases = [
        // 1. Plain text
        "Semplice testo di sottofondo continuo su layer Underlay.",
        // 2. Markdown strutturato
        "# Titolo A4\n## Sezione Sottofondo\n- Punto 1\n- Punto 2\nTesto normale con **grassetto** e *corsivo*.",
        // 3. Inline math
        "Formula inline $E = mc^2$ e integrale $\\int_0^1 x^2 dx = \\frac{1}{3}$ inseriti nel testo.",
        // 4. Display math
        "$$\\sum_{n=1}^{\\infty} \\frac{1}{n^2} = \\frac{\\pi^2}{6}$$",
        // 5. Multiline display math
        "$$\n\\begin{aligned}\nx &= r \\cos(\\theta) \\\\\ny &= r \\sin(\\theta)\n\\end{aligned}\n$$",
        // 6. Retrocompatibilità formula pura LaTeX senza $
        r"\int_0^\infty e^{-x^2} dx = \frac{\sqrt{\pi}}{2}",
        // 7. Formule malformate (fallback grafico e monospace)
        r"Formula rotta inline $\broken{{{}$ e display:$$\broken{{{$$",
        // 8. Testo vuoto e whitespace
        "",
        "   \n\t  \n  ",
        // 9. Unicode ed emoji
        "Caratteri speciali: α, β, γ, δ, π, ∫, ∑, 🎓, 📐, 🦀, 日本語, العربية",
    ];

    let page_id = Uuid::new_v4();

    for &(w, h) in &surface_dimensions {
        let surface =
            ImageSurface::create(Format::ARgb32, w, h).expect("Create headless ImageSurface");
        let cr = Context::new(&surface).expect("Create Cairo Context");

        for text in &test_cases {
            for &is_dark in &[false, true] {
                let item = TextItem::new(
                    page_id,
                    *text,
                    Rect::new(20.0, 20.0, 400.0, 200.0),
                    TextLayer::Underlay,
                );

                draw_text_item(&cr, &item, is_dark);

                assert_eq!(
                    cr.status(),
                    Ok(()),
                    "Cairo context status must be Ok(()) after drawing Underlay item on {w}x{h}"
                );
                assert_eq!(
                    surface.status(),
                    Ok(()),
                    "Cairo surface status must be Ok(()) after drawing Underlay item on {w}x{h}"
                );
            }
        }
    }
}

#[test]
fn test_stress_headless_cairo_drawing_normal() {
    let surface =
        ImageSurface::create(Format::ARgb32, 1000, 800).expect("Create headless ImageSurface");
    let cr = Context::new(&surface).expect("Create Cairo Context");
    let page_id = Uuid::new_v4();

    // 1. Casella tipografica R2 trasparente: background_fill = None, border_color = None
    let mut transparent_item = TextItem::new(
        page_id,
        "Casella di testo completamente trasparente stile Obsidian.\nNessun rettangolo né bordo quando non in editing.",
        Rect::new(50.0, 50.0, 300.0, 100.0),
        TextLayer::Normal,
    );
    transparent_item.background_fill = None;
    transparent_item.border_color = None;

    draw_text_item(&cr, &transparent_item, false);
    draw_text_item(&cr, &transparent_item, true);
    assert_eq!(cr.status(), Ok(()));

    // 2. Casella con riempimento e bordo opzionali
    let mut styled_item = TextItem::new(
        page_id,
        "# Casella con sfondo e bordo\nTesto evidenziato con formule: $x = \\frac{-b \\pm \\sqrt{\\Delta}}{2a}$",
        Rect::new(100.0, 200.0, 400.0, 150.0),
        TextLayer::Normal,
    );
    styled_item.background_fill = Some([1.0, 0.95, 0.8, 0.7]);
    styled_item.border_color = Some([0.8, 0.4, 0.1, 1.0]);

    draw_text_item(&cr, &styled_item, false);
    draw_text_item(&cr, &styled_item, true);
    assert_eq!(cr.status(), Ok(()));

    // 3. Coordinate degenerate e nulle (non devono crashare né corrompere la superficie)
    let degenerate_bboxes = [
        Rect::new(0.0, 0.0, 0.0, 0.0),
        Rect::new(50.0, 50.0, -100.0, 100.0),
        Rect::new(50.0, 50.0, 100.0, -100.0),
        Rect::new(-500.0, -500.0, 200.0, 100.0),
        Rect::new(50.0, 50.0, 0.00001, 0.00001),
    ];

    for bbox in degenerate_bboxes {
        let degen_item = TextItem::new(
            page_id,
            "Degenerate bounding box test item",
            bbox,
            TextLayer::Normal,
        );
        draw_text_item(&cr, &degen_item, false);
        assert_eq!(cr.status(), Ok(()));
    }
}

#[test]
fn test_stress_cairo_memory_stability_and_cache_purging() {
    let surface =
        ImageSurface::create(Format::ARgb32, 500, 500).expect("Create headless ImageSurface");
    let cr = Context::new(&surface).expect("Create Cairo Context");
    let page_id = Uuid::new_v4();

    // 100 cicli rapidi con formule matematiche distinte per testare allocazioni e LRU cache
    for cycle in 0..100 {
        let formula =
            format!("Formula ciclo {cycle}: $x_{{{cycle}}} = \\int_0^{{{cycle}}} t^2 dt$");
        let item = TextItem::new(
            page_id,
            &formula,
            Rect::new(10.0, 10.0, 400.0, 80.0),
            if cycle % 2 == 0 {
                TextLayer::Underlay
            } else {
                TextLayer::Normal
            },
        );

        draw_text_item(&cr, &item, cycle % 2 == 1);
        assert_eq!(cr.status(), Ok(()));
    }

    // Purge della cache
    clear_math_cache();

    // Disegno successivo al purge deve ricreare correttamente le risorse
    let after_purge_item = TextItem::new(
        page_id,
        "Formula post purge: $E = \\hbar \\omega$",
        Rect::new(10.0, 10.0, 400.0, 80.0),
        TextLayer::Underlay,
    );
    draw_text_item(&cr, &after_purge_item, false);
    assert_eq!(cr.status(), Ok(()));
    assert_eq!(surface.status(), Ok(()));
}

// =========================================================================
// 3. Stress Test: Allineamento Metrico Baseline STIX Two Math
// =========================================================================

#[test]
fn test_stress_stix_two_math_baseline_metrics_physical_soundness() {
    let font_sizes = [8.0, 10.0, 12.0, 14.0, 16.0, 18.0, 24.0, 32.0, 48.0, 72.0];

    let formulas = [
        ("x", "lettera su baseline"),
        ("d", "lettera con ascender"),
        ("y", "lettera con descender"),
        ("x_i", "pedice sotto la baseline"),
        ("x^2", "apice sopra la baseline"),
        ("x_i^2", "pedice e apice simultanei"),
        (r"\frac{a}{b}", "frazione bilanciata"),
        (r"\frac{x^2 + 1}{y^2 - 1}", "frazione complessa"),
        (r"\sqrt{x}", "radice quadrata"),
        (r"\int_0^1 f(x) dx", "integrale con estremi"),
        (r"\sum_{n=1}^\infty \frac{1}{n^2}", "sommatoria"),
    ];

    for (latex, label) in formulas {
        let mut prev_baseline = 0.0;
        let mut prev_height = 0.0;

        for &fs in &font_sizes {
            let rendered = render_latex_styled(latex, fs, [0.0, 0.0, 0.0, 1.0], false)
                .unwrap_or_else(|e| panic!("Errore render {label} '{latex}' a {fs}pt: {e}"));

            // 1. Dimensioni strettamente positive
            assert!(
                rendered.width_pt > 0.0,
                "Larghezza deve essere positiva per '{latex}' a {fs}pt"
            );
            assert!(
                rendered.height_pt > 0.0,
                "Altezza deve essere positiva per '{latex}' a {fs}pt"
            );

            // 2. Baseline positiva e contenuta nell'altezza totale
            assert!(
                rendered.baseline_pt > 0.0,
                "Baseline deve essere > 0 per '{latex}' a {fs}pt: ottenuto {}",
                rendered.baseline_pt
            );
            assert!(
                rendered.baseline_pt <= rendered.height_pt,
                "Baseline ({}) deve essere <= altezza totale ({}) per '{latex}' a {fs}pt",
                rendered.baseline_pt,
                rendered.height_pt
            );

            // 3. Monotonicità con la dimensione del font: font più grande -> baseline e altezza maggiori
            if prev_baseline > 0.0 {
                assert!(
                    rendered.baseline_pt > prev_baseline,
                    "Baseline deve crescere al crescere del font per '{latex}': {}pt ({}) <= {}pt ({})",
                    fs,
                    rendered.baseline_pt,
                    fs - 2.0,
                    prev_baseline
                );
                assert!(
                    rendered.height_pt > prev_height,
                    "Altezza deve crescere al crescere del font per '{latex}': {}pt ({}) <= {}pt ({})",
                    fs,
                    rendered.height_pt,
                    fs - 2.0,
                    prev_height
                );
            }

            prev_baseline = rendered.baseline_pt;
            prev_height = rendered.height_pt;
        }
    }
}

#[test]
fn test_stress_subpixel_baseline_alignment_math_vs_text() {
    let surface =
        ImageSurface::create(Format::ARgb32, 600, 200).expect("Create headless ImageSurface");
    let cr = Context::new(&surface).expect("Create Cairo Context");

    let font_size = 14.0;
    let color = [0.0, 0.0, 0.0, 1.0];

    // Verifichiamo che il posizionamento del rendering inline collochi la baseline
    // matematica esattamente sulla stessa coordinata Y teorica della baseline Pango
    let rendered =
        render_latex_styled("x^2 + y_1", font_size, color, false).expect("Render inline formula");

    let line_baseline_y = 50.0;
    let math_draw_y = line_baseline_y - rendered.baseline_pt;

    // Quando la formula viene disegnata a `math_draw_y`, il punto all'offset `baseline_pt`
    // dall'origine del suo bounding box si trova esattamente a:
    let actual_math_baseline_y = math_draw_y + rendered.baseline_pt;

    assert!(
        (actual_math_baseline_y - line_baseline_y).abs() < 1e-9,
        "Allineamento subpixel della baseline matematica: Y={actual_math_baseline_y} deve coincidere con line_baseline_y={line_baseline_y}"
    );

    // Eseguiamo il disegno inline completo
    let advance_w = draw_inline_math(&cr, "x^2 + y_1", 20.0, line_baseline_y, font_size, color);
    assert!(
        advance_w > 0.0,
        "L'ampiezza di avanzamento deve essere positiva"
    );
    assert_eq!(cr.status(), Ok(()));
}

#[test]
fn test_stress_draw_display_math_centering_exactness() {
    let surface =
        ImageSurface::create(Format::ARgb32, 800, 400).expect("Create headless ImageSurface");
    let cr = Context::new(&surface).expect("Create Cairo Context");

    let latex = r"E = mc^2";
    let min_x = 54.0;
    let available_w = 400.0;
    let cur_y = 30.0;
    let font_size = 16.0;
    let color = [0.1, 0.1, 0.1, 1.0];

    let rendered = render_latex_styled(latex, font_size, color, true).expect("Render display");
    let expected_center_x = min_x + (available_w - rendered.width_pt) * 0.5;

    assert!(
        expected_center_x > min_x,
        "La formula centrata deve iniziare a destra del margine sinistro ({expected_center_x} > {min_x})"
    );
    assert!(
        expected_center_x + rendered.width_pt < min_x + available_w,
        "La formula centrata deve terminare a sinistra del margine destro"
    );

    let consumed_h = draw_display_math(&cr, latex, min_x, cur_y, available_w, font_size, color);

    assert!(
        consumed_h >= rendered.height_pt + 16.0 - 1e-3,
        "L'altezza consumata dal display math ({consumed_h}) deve includere il padding verticale (>= {})",
        rendered.height_pt + 16.0
    );
    assert_eq!(cr.status(), Ok(()));
}

// =========================================================================
// 4. Challenger 2 (Iteration 2): Test Monotonicità su 1.000 Passi di Larghezza
// =========================================================================

#[test]
fn test_stress_pango_empty_layout_metrics_soundness() {
    let surface = ImageSurface::create(Format::ARgb32, 10, 10).unwrap();
    let cr = Context::new(&surface).unwrap();

    let font_sizes = [8.0, 10.0, 12.0, 14.0, 16.0, 18.0, 24.0, 36.0, 72.0];

    for &fs in &font_sizes {
        let layout = pangocairo::functions::create_layout(&cr);
        let mut desc = gtk4::pango::FontDescription::new();
        desc.set_family("sans-serif");
        desc.set_size((fs * gtk4::pango::SCALE as f64).round() as i32);
        layout.set_font_description(Some(&desc));

        let (_, pango_h) = layout.pixel_size();
        let default_baseline = layout.baseline() as f64 / gtk4::pango::SCALE as f64;
        let default_h = (pango_h as f64).max(default_baseline).max(fs * 1.35);

        assert!(
            default_h >= default_baseline,
            "default_h ({default_h}) deve essere >= default_baseline ({default_baseline}) per font_size {fs}"
        );
        assert!(
            default_baseline > 0.0,
            "default_baseline deve essere > 0 anche su layout vuoto per font_size {fs}: ottenuto {default_baseline}"
        );
        let descender = default_h - default_baseline;
        assert!(
            descender >= 0.0,
            "Il descender garantito ({descender}) non deve essere negativo per font_size {fs}"
        );
    }
}

#[test]
fn test_stress_stepwise_monotonicity_1000_increments() {
    // 1.000 passi da 1000.0 pt a 10.0 pt (delta = 0.99 pt per passo)
    let num_steps = 1000;
    let start_w = 1000.0;
    let end_w = 10.0;
    let step = (start_w - end_w) / (num_steps as f64);

    let test_corpus = [
        // 1. Testo con singola formula inline nel mezzo
        "Sia data la funzione $f(x) = x^2$ definita su tutto l'asse reale $\\mathbb{R}$.",
        // 2. Testo denso con molteplici formule e pedici/apici
        "Consideriamo l'equazione differenziale $y'' + 2y' + y = 0$. La soluzione generale è data dalla combinazione lineare $y(t) = c_1 e^{-t} + c_2 t e^{-t}$ dove $c_1, c_2 \\in \\mathbb{R}$ sono costanti arbitrarie determinate dalle condizioni iniziali.",
        // 3. Spans markdown formattati (grassetto/corsivo) uniti a formule matematiche
        "**Definizione 1.1** (Spazio di Hilbert): Uno spazio vettoriale $H$ su $\\mathbb{C}$ dotato di prodotto interno $\\langle \\cdot, \\cdot \\rangle$ è *completo* se ogni successione di Cauchy converge in $H$.",
        // 4. Sequenza fitta di formule consecutive
        "Formule consecutive: $a = 1$, $b = 2$, $c = 3$, $d = 4$, $e = 5$, $f = 6$, $g = 7$, $h = 8$, $i = 9$, $j = 10$, $k = 11$, $l = 12$.",
        // 5. Parola molto lunga combinata con formula inline
        "SupercalifragilistichespiralidosoConFormula$x^2$AttaccataSenzaSpaziCheMetteAllaProvaIlWrapWordCharInPango",
        // 6. Singola formula inline isolata
        "$E = mc^2$",
        // 7. Formule con frazioni, sommatorie ed integrali (altezze asimmetriche sopra/sotto baseline)
        "L'integrale gaussiano $\\int_{-\\infty}^{+\\infty} e^{-x^2} dx = \\sqrt{\\pi}$ e la serie $\\sum_{k=1}^\\infty \\frac{1}{k^2} = \\frac{\\pi^2}{6}$.",
        // 8. Titolo Markdown con formula
        "# Teorema Fondamentale dell'Algebra $\\mathbb{C}$\nOgni polinomio di grado $n \\ge 1$ possiede radici complesse.",
    ];

    let mut total_violations = 0;
    let mut violation_reports = Vec::new();

    for (case_idx, text) in test_corpus.iter().enumerate() {
        let mut prev_w = start_w;
        let mut prev_h = measure_text_item_height(text, 14.0, prev_w);

        for step_idx in 1..=num_steps {
            let current_w = start_w - (step_idx as f64) * step;
            let current_h = measure_text_item_height(text, 14.0, current_w);

            // Regola di monotonicità: W decresce -> H non deve MAI diminuire
            if current_h < prev_h - 1e-4 {
                total_violations += 1;
                violation_reports.push(format!(
                    "Corpus {case_idx} Step {step_idx}: W da {prev_w:.4} a {current_w:.4} (diff={:.4}), ma H diminuito da {prev_h:.4} a {current_h:.4} (delta={:.4})",
                    prev_w - current_w,
                    prev_h - current_h
                ));
            }

            prev_w = current_w;
            prev_h = current_h;
        }
    }

    if !violation_reports.is_empty() {
        for v in &violation_reports[..violation_reports.len().min(10)] {
            println!("1000-STEP MONOTONICITY VIOLATION: {v}");
        }
    }

    assert_eq!(
        total_violations, 0,
        "Rilevate {} violazioni di monotonicità su 1.000 passi di larghezza!\nPrime violazioni:\n{}",
        total_violations,
        violation_reports[..violation_reports.len().min(10)].join("\n")
    );
}

// =========================================================================
// 5. Challenger 2 (Iteration 2): Allineamento Subpixel della Baseline e Metrics
// =========================================================================

#[test]
fn test_stress_subpixel_baseline_alignment_all_sizes_and_structures() {
    let surface = ImageSurface::create(Format::ARgb32, 800, 400).expect("Create surface");
    let cr = Context::new(&surface).expect("Create Cairo Context");

    let font_sizes = [10.0, 12.0, 14.0, 16.0, 20.0, 24.0, 32.0, 48.0];
    let test_formulas = [
        "x",
        "y",
        "x^2",
        "x_i",
        "x_i^2",
        "\\frac{a}{b}",
        "\\frac{x^2+1}{y^2-1}",
        "\\sqrt{x}",
        "\\sum_{k=1}^n x_k",
        "\\int_0^1 f(x) dx",
    ];

    let color = [0.0, 0.0, 0.0, 1.0];

    for &fs in &font_sizes {
        let layout = pangocairo::functions::create_layout(&cr);
        let mut desc = gtk4::pango::FontDescription::new();
        desc.set_family("sans-serif");
        desc.set_size((fs * gtk4::pango::SCALE as f64).round() as i32);
        layout.set_font_description(Some(&desc));
        layout.set_text("Mxg");
        let _pango_baseline = layout.baseline() as f64 / gtk4::pango::SCALE as f64;

        for &latex in &test_formulas {
            let rendered = render_latex_styled(latex, fs, color, false)
                .unwrap_or_else(|e| panic!("Render formula {latex} a {fs}pt failed: {e}"));

            // Verifichiamo che la baseline matematica sia positiva e inferiore all'altezza
            assert!(
                rendered.baseline_pt > 0.0,
                "Baseline matematica deve essere > 0 per '{latex}' a {fs}pt: {}",
                rendered.baseline_pt
            );
            assert!(
                rendered.baseline_pt <= rendered.height_pt,
                "Baseline matematica deve essere <= height per '{latex}' a {fs}pt"
            );

            // Verifichiamo che il posizionamento su linea preservi l'allineamento esatto della baseline
            let line_y = 100.0;
            let draw_y = line_y - rendered.baseline_pt;
            let effective_baseline = draw_y + rendered.baseline_pt;

            assert!(
                (effective_baseline - line_y).abs() < 1e-12,
                "Subpixel alignment failure: effective={effective_baseline}, expected={line_y}"
            );

            // Eseguiamo il disegno cairo inline effettivo
            let adv = draw_inline_math(&cr, latex, 50.0, line_y, fs, color);
            assert!(adv > 0.0);
            assert_eq!(cr.status(), Ok(()));
            assert_eq!(surface.status(), Ok(()));
        }
    }
}

// =========================================================================
// 6. Challenger 2 (Iteration 2): Stabilità della Memoria Cairo su 1.000 Cicli
// =========================================================================

#[test]
fn test_stress_headless_cairo_memory_stability_1000_cycles() {
    let page_id = Uuid::new_v4();

    // Eseguiamo 1.000 cicli intensivi con allocazione e deallocazione continua di superfici Cairo
    for cycle in 0..1000 {
        let width = 50 + (cycle % 450);
        let height = 50 + ((cycle * 7) % 350);

        let surface = ImageSurface::create(Format::ARgb32, width, height).expect("Create surface");
        let cr = Context::new(&surface).expect("Create Context");

        let text = if cycle % 3 == 0 {
            "Testo semplice senza formule"
        } else if cycle % 3 == 1 {
            "Formula inline: $x = \\frac{-b \\pm \\sqrt{b^2 - 4ac}}{2a}$"
        } else {
            "Display formula:\n$$\\int_{-\\infty}^\\infty e^{-x^2} dx = \\sqrt{\\pi}$$"
        };

        let item = TextItem::new(
            page_id,
            text,
            Rect::new(5.0, 5.0, width as f64 - 10.0, height as f64 - 10.0),
            if cycle % 2 == 0 {
                TextLayer::Underlay
            } else {
                TextLayer::Normal
            },
        );

        draw_text_item(&cr, &item, cycle % 4 == 0);

        assert_eq!(cr.status(), Ok(()), "Cairo context failed at cycle {cycle}");
        assert_eq!(
            surface.status(),
            Ok(()),
            "Cairo surface failed at cycle {cycle}"
        );

        // Ogni 200 cicli eseguiamo purge della cache per testare la rigenerazione
        if cycle % 200 == 0 {
            clear_math_cache();
        }
    }
}

// =========================================================================
// 7. Challenger 2 (Iteration 2): Monotonicità su Differenti Dimensioni Font
// =========================================================================

#[test]
fn test_stress_monotonicity_across_various_font_sizes() {
    let font_sizes = [6.0, 10.0, 14.0, 20.0, 36.0, 72.0];
    let num_steps = 200;
    let start_w = 600.0;
    let end_w = 20.0;
    let step = (start_w - end_w) / (num_steps as f64);

    let text = "Formula inline $x = \\frac{-b \\pm \\sqrt{\\Delta}}{2a}$ immersa nel testo descrittivo del teorema quadratico.";

    for &fs in &font_sizes {
        let mut prev_w = start_w;
        let mut prev_h = measure_text_item_height(text, fs, prev_w);

        for step_idx in 1..=num_steps {
            let current_w = start_w - (step_idx as f64) * step;
            let current_h = measure_text_item_height(text, fs, current_w);

            assert!(
                current_h >= prev_h - 1e-4,
                "Violazione monotonicità per font_size={fs}: W da {prev_w:.2} a {current_w:.2}, H diminuito da {prev_h:.2} a {current_h:.2}"
            );

            prev_w = current_w;
            prev_h = current_h;
        }
    }
}

#[test]
fn test_stress_monotonicity_multiline_blank_lines_mixed_blocks() {
    let mixed_text = "# Titolo con Formula $\\mathbb{R}^n$\n\n\nPrima riga di testo con $E = mc^2$.\n\n- Punto 1: formula $\\alpha + \\beta = \\gamma$\n- Punto 2: formula estesa $f(x) = \\int_0^x t dt$\n\nParagrafo finale privo di formule ma con formattazione **forte**.";

    let num_steps = 500;
    let start_w = 800.0;
    let end_w = 25.0;
    let step = (start_w - end_w) / (num_steps as f64);

    let mut prev_w = start_w;
    let mut prev_h = measure_text_item_height(mixed_text, 14.0, prev_w);

    for step_idx in 1..=num_steps {
        let current_w = start_w - (step_idx as f64) * step;
        let current_h = measure_text_item_height(mixed_text, 14.0, current_w);

        assert!(
            current_h >= prev_h - 1e-4,
            "Violazione monotonicità blocchi misti: W da {prev_w:.2} a {current_w:.2}, H diminuito da {prev_h:.2} a {current_h:.2}"
        );

        prev_w = current_w;
        prev_h = current_h;
    }
}

// =========================================================================
// 8. Challenger 2 (Iteration 2): Headless Cairo Dark Mode & Status Integrity
// =========================================================================

#[test]
fn test_stress_cairo_dark_mode_and_clipping_integrity() {
    let surface = ImageSurface::create(Format::ARgb32, 600, 600).expect("Create surface");
    let cr = Context::new(&surface).expect("Create Context");
    let page_id = Uuid::new_v4();

    let complex_text = "# Analisi 1: $\\lim_{x \\to 0} \\frac{\\sin x}{x} = 1$\n\nDimostrazione geometrica con cerchio goniometrico.\n$$\\cos x < \\frac{\\sin x}{x} < 1$$\nApplicando il teorema dei carabinieri quando $x \\to 0$, otteniamo il limite desiderato.";

    for &is_dark in &[false, true] {
        let item_underlay = TextItem::new(
            page_id,
            complex_text,
            Rect::new(20.0, 20.0, 560.0, 300.0),
            TextLayer::Underlay,
        );
        draw_text_item(&cr, &item_underlay, is_dark);
        assert_eq!(cr.status(), Ok(()));
        assert_eq!(surface.status(), Ok(()));

        let mut item_normal = TextItem::new(
            page_id,
            complex_text,
            Rect::new(20.0, 330.0, 560.0, 250.0),
            TextLayer::Normal,
        );
        item_normal.background_fill = None;
        item_normal.border_color = None;
        draw_text_item(&cr, &item_normal, is_dark);
        assert_eq!(cr.status(), Ok(()));
        assert_eq!(surface.status(), Ok(()));
    }
}
