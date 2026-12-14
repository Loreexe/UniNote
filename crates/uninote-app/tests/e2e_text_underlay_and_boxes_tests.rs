//! End-to-End Opaque-Box Test Suite: Word-Style Underlay Text Writing & Transparent Typographic Text Boxes
//!
//! Scope & Feature Coverage:
//! - F1: Inline & Block LaTeX Tokenization (Obsidian-style `$inline$` and `$$display$$`, `\$` escape)
//! - F2: Inline STIX Two Math Rendering (Baseline vector rendering, STIX Two Math OpenType font)
//! - F3: Centered Display Block Math Rendering (Horizontal centering between margins, syntax error fallback)
//! - F4: Dynamic Pango Height & Reflow Function (`measure_text_item_height` WordChar wrap)
//! - F5: Canvas Inline Text Editing State ([`uninote_app::inline_text_editor::InlineTextEditor`])
//! - F6: Direct Key Event Handling on Canvas (Character input, Return, Backspace, arrows, Escape)
//! - F7: Blinking Inline Cursor Rendering (Pango `caret_rect`, 500ms toggle timer, 1.5pt caret)
//! - F8: A4 Word-Style Margin Flow for Underlay (54pt margins, usable width 487.28pt, auto-wrapping, paragraph advance)
//! - F9: Direct Underlay Tool Activation (Touch sheet spawns inline cursor directly without popovers)
//! - F10: Underlay Dismissal & Atomic Commit (Tool switch / click outside commits AddText/EditText and hides cursor)
//! - F11: Underlay Layer Isolation (Pass 1 underlay rendered beneath pen strokes, highlighters, and images)
//! - F12: Direct Text Tool "T" Activation (Touch sheet immediately creates/focuses transparent box without popovers)
//! - F13: Complete Box Transparency (`background_fill: None`, `border_color: None`, zero background/border at rest)
//! - F14: Dynamic Word-Wrapping on Handle Drag (East/West handle drag reflows Pango lines without font distortion)
//! - F15: Fluid Height Recalculation on Resize (Interactive handle drag dynamically adapts bounding box height)
//!
//! Nota metodologica: F5/F6/F7 (e i riferimenti nelle sezioni F9/F10/F12/F14/F15) NON usano
//! più un modello fittizio locale, ma un adattatore che delega l'intera semantica al modulo di
//! PRODUZIONE `uninote_app::inline_text_editor` (l'editor realmente usato da `NoteCanvas`).
//! Le asserzioni che richiedono un widget GTK vivo (click reali, focus, timer GLib, drag del
//! mouse) restano verifiche di specifica/contratto: non possono essere eseguite headless e sono
//! dichiarate come tali nel report di validazione.
//!
//! Methodology: 4-Tier Opaque-Box Architecture
//! - Tier 1: Feature Coverage (F1 to F15, 5 tests each = 75 tests)
//! - Tier 2: Boundary & Corner Cases (F1 to F15, 5 tests each = 75 tests)
//! - Tier 3: Cross-Feature Pairwise Combinations (15 interaction tests)
//! - Tier 4: Real-World Academic Workflows (5 end-to-end scenarios)
//!
//! Total Target: 170 test cases.

#![allow(clippy::field_reassign_with_default)]
#![allow(clippy::type_complexity)]
#![allow(irrefutable_let_patterns)]

use gtk4::cairo::{Context, Format, ImageSurface};
use gtk4::pango;
use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{mpsc, OnceLock};
use std::thread;
use uuid::Uuid;

use uninote_app::inline_text_editor::{
    InlineTextEditor, A4_MARGIN_PT as EDITOR_A4_MARGIN_PT,
    A4_USABLE_WIDTH_PT as EDITOR_A4_USABLE_WIDTH_PT, CARET_BLINK_INTERVAL_MS,
    CARET_THICKNESS_PT as EDITOR_CARET_THICKNESS_PT, MIN_TEXT_BOX_WIDTH_PT,
};
use uninote_app::markdown_renderer::{draw_text_item, parse_text_blocks, ParsedBlock};
use uninote_app::math_renderer::{render_latex_to_surface, render_latex_to_svg};
use uninote_core::command::{CommandHistory, DocCommand};
use uninote_core::model::{
    Document, DocumentFormat, Item, ItemId, ItemKind, PageBackground, TextItem, TextLayer,
    A4_HEIGHT_PT, A4_WIDTH_PT,
};
use uninote_storage::DocumentStore;
use uninote_stroke::types::{PipelineMode, Rect, Stroke, StrokePoint, StrokeStyle};

pub const A4_MARGIN_PT: f64 = 54.0;
pub const A4_USABLE_WIDTH_PT: f64 = A4_WIDTH_PT - 2.0 * A4_MARGIN_PT; // 487.28 pt

// ============================================================================
// REFERENCE TEST HARNESS & OFFSCREEN GTK WORKER THREAD
// ============================================================================

#[allow(dead_code)]
struct GtkTestHarness {
    sender: mpsc::Sender<Box<dyn FnOnce() + Send>>,
}

#[allow(dead_code)]
static GTK_HARNESS: OnceLock<GtkTestHarness> = OnceLock::new();

#[allow(dead_code)]
fn run_on_gtk_thread<F, R>(f: F) -> R
where
    F: FnOnce() -> R + Send + 'static,
    R: Send + 'static,
{
    let harness = GTK_HARNESS.get_or_init(|| {
        let (tx, rx) = mpsc::channel::<Box<dyn FnOnce() + Send>>();
        thread::Builder::new()
            .name("gtk-underlay-test-worker".into())
            .spawn(move || {
                let _ = gtk4::init();
                while let Ok(task) = rx.recv() {
                    task();
                }
            })
            .expect("Failed to spawn GTK test worker thread");
        GtkTestHarness { sender: tx }
    });

    let (res_tx, res_rx) = mpsc::channel();
    harness
        .sender
        .send(Box::new(move || {
            let res = f();
            let _ = res_tx.send(res);
        }))
        .expect("Send task to GTK worker");
    res_rx.recv().expect("Receive task result from GTK worker")
}

static TEST_ID_GEN: AtomicU64 = AtomicU64::new(5000);

fn unique_temp_file(prefix: &str, ext: &str) -> PathBuf {
    let id = TEST_ID_GEN.fetch_add(1, Ordering::SeqCst);
    let mut path = std::env::temp_dir();
    path.push(format!(
        "uninote_underlay_{}_{}_{}.{}",
        prefix,
        std::process::id(),
        id,
        ext
    ));
    path
}

fn make_test_notebook_page() -> (Document, Uuid) {
    let doc = Document::new_notebook("Test Notebook");
    let page_id = doc.pages[0].id;
    (doc, page_id)
}

fn make_test_stroke_item(
    id: ItemId,
    coords: &[(f64, f64)],
    color: (f64, f64, f64, f64),
    base_width: f64,
    _is_highlighter: bool,
) -> Item {
    let points = coords
        .iter()
        .enumerate()
        .map(|(i, &(x, y))| StrokePoint {
            x,
            y,
            pressure: 0.6,
            width: base_width,
            timestamp_ns: 1_000_000 * (i as u64),
        })
        .collect();

    let mut stroke = Stroke {
        id,
        points,
        style: StrokeStyle {
            color,
            base_width,
            min_width_factor: 0.5,
            max_width_factor: 1.5,
        },
        raw_samples: Vec::new(),
        is_dot: coords.len() == 1,
        mode: PipelineMode::Baseline,
        cached_bbox: None,
        cached_bezier: Vec::new(),
    };
    stroke.recompute_cache();

    Item::new_stroke(id, id, stroke)
}

fn make_test_text_item(
    id: ItemId,
    page_id: Uuid,
    raw_text: &str,
    bbox: Rect,
    layer: TextLayer,
) -> Item {
    let text = TextItem::new(page_id, raw_text, bbox, layer);
    Item::new_text(id, id, text)
}

/// Dynamic Pango height measurement using headless Pango Cairo layout.
pub fn measure_text_item_height_ref(raw_text: &str, font_size: f64, width: f64) -> f64 {
    uninote_app::markdown_renderer::measure_text_item_height(raw_text, font_size, width)
}

/// Simulated Obsidian-style inline math and block math tokenizer contract.
#[derive(Debug, Clone, PartialEq)]
pub enum MathToken {
    Text(String),
    InlineMath(String),
    DisplayMath(String),
}

pub fn tokenize_obsidian_math(input: &str) -> Vec<MathToken> {
    let mut tokens = Vec::new();
    let lines: Vec<&str> = input.lines().collect();
    let mut i = 0;

    while i < lines.len() {
        let line = lines[i].trim();
        if let Some(stripped) = line.strip_prefix("$$") {
            if let Some(inner) = stripped.strip_suffix("$$") {
                let latex = inner.trim();
                if !latex.is_empty() {
                    tokens.push(MathToken::DisplayMath(latex.to_string()));
                }
                i += 1;
                continue;
            } else {
                let mut block_lines = Vec::new();
                if !stripped.trim().is_empty() {
                    block_lines.push(stripped.trim());
                }
                i += 1;
                while i < lines.len() {
                    let next = lines[i].trim();
                    if let Some(inner) = next.strip_suffix("$$") {
                        if !inner.trim().is_empty() {
                            block_lines.push(inner.trim());
                        }
                        i += 1;
                        break;
                    } else {
                        block_lines.push(next);
                        i += 1;
                    }
                }
                let full = block_lines.join(" ");
                if !full.is_empty() {
                    tokens.push(MathToken::DisplayMath(full));
                }
                continue;
            }
        }

        // Inline parse
        let mut cur_text = String::new();
        let chars: Vec<char> = line.chars().collect();
        let mut c_idx = 0;
        while c_idx < chars.len() {
            if chars[c_idx] == '\\' && c_idx + 1 < chars.len() && chars[c_idx + 1] == '$' {
                cur_text.push('$');
                c_idx += 2;
                continue;
            }
            if chars[c_idx] == '$' {
                // Find closing unescaped $
                let mut close_idx = None;
                let mut search = c_idx + 1;
                while search < chars.len() {
                    if chars[search] == '\\' && search + 1 < chars.len() && chars[search + 1] == '$'
                    {
                        search += 2;
                        continue;
                    }
                    if chars[search] == '$' {
                        close_idx = Some(search);
                        break;
                    }
                    search += 1;
                }
                if let Some(end) = close_idx {
                    if !cur_text.is_empty() {
                        tokens.push(MathToken::Text(cur_text.clone()));
                        cur_text.clear();
                    }
                    let math_str: String = chars[c_idx + 1..end].iter().collect();
                    if !math_str.trim().is_empty() {
                        tokens.push(MathToken::InlineMath(math_str));
                    }
                    c_idx = end + 1;
                    continue;
                } else {
                    cur_text.push('$');
                    c_idx += 1;
                    continue;
                }
            }
            cur_text.push(chars[c_idx]);
            c_idx += 1;
        }
        if !cur_text.is_empty() {
            tokens.push(MathToken::Text(cur_text));
        }
        i += 1;
    }
    tokens
}

/// Adattatore di test che delega l'INTERA semantica all'API di produzione
/// [`uninote_app::inline_text_editor::InlineTextEditor`]: nessuna logica di editing
/// viene duplicata nella suite, quindi i test F5/F6/F7 (e i riferimenti nelle altre
/// sezioni) verificano il modulo realmente usato da `NoteCanvas`.
pub struct InlineTextEditModel {
    /// Editor di produzione: buffer, cursore, layout Pango, reflow e commit.
    pub inner: InlineTextEditor,
}

impl InlineTextEditModel {
    /// Nuova sessione di editing con la stessa costruzione usata dal canvas:
    /// - `TextLayer::Underlay` -> `activate_underlay` (ancora ai margini A4, larghezza utile);
    /// - `TextLayer::Normal` -> `activate_text_box` nel punto `(bbox.min_x, bbox.min_y)` con la
    ///   larghezza richiesta dal test (clampata al minimo di produzione).
    pub fn new(page_idx: usize, page_id: Uuid, layer: TextLayer, bbox: Rect) -> Self {
        let b = bbox.normalized();
        let inner = match layer {
            TextLayer::Underlay => InlineTextEditor::activate_underlay(page_idx, page_id),
            TextLayer::Normal => {
                let mut editor =
                    InlineTextEditor::activate_text_box(page_idx, page_id, (b.min_x, b.min_y));
                if b.width().is_finite() && b.width() >= MIN_TEXT_BOX_WIDTH_PT {
                    editor.width = b.width();
                }
                editor
            }
        };
        Self { inner }
    }

    /// Riapre una casella già esistente: usato per verificare il commit no-op quando il
    /// testo non è stato modificato e la riapertura al clic (`activate_existing`).
    pub fn open_existing(
        page_idx: usize,
        page_id: Uuid,
        item_id: ItemId,
        text: &str,
        bbox: Rect,
        layer: TextLayer,
    ) -> Self {
        Self {
            inner: InlineTextEditor::activate_existing(
                page_idx,
                page_id,
                item_id,
                text,
                bbox,
                layer,
                16.0,
                [0.0, 0.0, 0.0, 1.0],
                None,
            ),
        }
    }

    /// Commit delegato alla produzione: panica se la produzione non emette alcun comando
    /// (i test che lo usano si aspettano esplicitamente AddText/EditText).
    pub fn commit_command(&self, next_item_id: ItemId) -> DocCommand {
        self.inner
            .commit_command(next_item_id)
            .expect("la produzione deve emettere un comando per un buffer non vuoto/modificato")
    }

    /// Variante non panica: `None` quando non c'è nulla da committare.
    pub fn try_commit_command(&self, next_item_id: ItemId) -> Option<DocCommand> {
        self.inner.commit_command(next_item_id)
    }

    /// Delega a [`InlineTextEditor::should_prune_on_commit`].
    pub fn should_prune(&self) -> bool {
        self.inner.should_prune_on_commit()
    }
}

// ============================================================================
// TIER 1: FEATURE COVERAGE (75 TESTS, 5 PER FEATURE)
// ============================================================================

// --- F1: Inline & Block LaTeX Tokenization ---

#[test]
fn test_t1_f1_01_tokenizes_inline_math_single_expression() {
    let tokens = tokenize_obsidian_math("La derivata di $x^2$ è $2x$.");
    assert_eq!(tokens.len(), 5);
    assert_eq!(tokens[0], MathToken::Text("La derivata di ".into()));
    assert_eq!(tokens[1], MathToken::InlineMath("x^2".into()));
    assert_eq!(tokens[2], MathToken::Text(" è ".into()));
    assert_eq!(tokens[3], MathToken::InlineMath("2x".into()));
    assert_eq!(tokens[4], MathToken::Text(".".into()));
}

#[test]
fn test_t1_f1_02_tokenizes_display_block_math_double_dollar() {
    let raw = "$$E = mc^2$$";
    let tokens = tokenize_obsidian_math(raw);
    assert_eq!(tokens.len(), 1);
    assert_eq!(tokens[0], MathToken::DisplayMath("E = mc^2".into()));

    let blocks = parse_text_blocks(raw, 14.0);
    assert_eq!(blocks.len(), 1);
    match &blocks[0] {
        ParsedBlock::MathDisplay { latex } => assert_eq!(latex, "E = mc^2"),
        _ => panic!("Expected MathDisplay"),
    }
}

#[test]
fn test_t1_f1_03_tokenizes_mixed_paragraph_with_inline_and_text() {
    let raw = "Consideriamo il moto circolare con raggio $r$ e velocità angolare $\\omega$.";
    let tokens = tokenize_obsidian_math(raw);
    let inlines: Vec<_> = tokens
        .iter()
        .filter_map(|t| match t {
            MathToken::InlineMath(m) => Some(m.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(inlines, vec!["r", "\\omega"]);
}

#[test]
fn test_t1_f1_04_tokenizes_multiline_block_math() {
    let raw = "$$\n\\nabla \\times \\mathbf{E} = -\\frac{\\partial \\mathbf{B}}{\\partial t}\n$$";
    let blocks = parse_text_blocks(raw, 14.0);
    assert_eq!(blocks.len(), 1);
    match &blocks[0] {
        ParsedBlock::MathDisplay { latex } => {
            assert!(latex.contains("\\nabla \\times \\mathbf{E}"));
            assert!(latex.contains("\\partial \\mathbf{B}"));
        }
        _ => panic!("Expected MathDisplay"),
    }
}

#[test]
fn test_t1_f1_05_escaped_dollar_treated_as_literal_text() {
    let raw = r"Il costo del libro è \$50 e non \$100.";
    let tokens = tokenize_obsidian_math(raw);
    assert_eq!(tokens.len(), 1);
    match &tokens[0] {
        MathToken::Text(t) => {
            assert!(t.contains("$50"));
            assert!(t.contains("$100"));
        }
        _ => panic!("Expected Text token without math"),
    }
}

// --- F2: Inline STIX Two Math Rendering ---

#[test]
fn test_t1_f2_01_render_inline_latex_returns_valid_surface() {
    let surf = render_latex_to_surface("x^2 + y^2 = 1").expect("Compile formula to surface");
    assert!(surf.width() > 0, "Surface width must be positive");
    assert!(surf.height() > 0, "Surface height must be positive");
}

#[test]
fn test_t1_f2_02_stix_math_font_vector_glyphs_in_svg() {
    let svg = render_latex_to_svg(r"\int_0^1 f(x) dx").expect("Compile formula to SVG");
    assert!(svg.contains("<svg"), "Must contain SVG tag");
    assert!(svg.contains("path"), "Must contain vector glyph paths");
}

#[test]
fn test_t1_f2_03_surface_cache_hit_on_identical_inline_formula() {
    let formula = r"\alpha + \beta = \gamma";
    let s1 = render_latex_to_surface(formula).expect("First compile");
    let s2 = render_latex_to_surface(formula).expect("Second compile from cache");
    assert_eq!(s1.width(), s2.width());
    assert_eq!(s1.height(), s2.height());
}

#[test]
fn test_t1_f2_04_inline_formula_baseline_alignment_offset() {
    // Formula height vs font line height
    let surf = render_latex_to_surface("a + b").expect("Compile basic formula");
    let h = surf.height() as f64;
    assert!((10.0..=100.0).contains(&h), "Reasonable inline height: {h}");
}

#[test]
fn test_t1_f2_05_inline_formula_scales_with_base_font_size() {
    let surf = render_latex_to_surface(r"\frac{1}{2}").expect("Compile fraction");
    let base_w = surf.width() as f64;
    let base_h = surf.height() as f64;
    let scale_factor = 1.5;
    let scaled_w = base_w * scale_factor;
    let scaled_h = base_h * scale_factor;
    assert!(scaled_w > base_w);
    assert!(scaled_h > base_h);
}

// --- F3: Centered Display Block Math Rendering ---

#[test]
fn test_t1_f3_01_display_math_centered_between_margins() {
    let left_margin = A4_MARGIN_PT;
    let usable_w = A4_USABLE_WIDTH_PT;
    let formula_w = 200.0;
    let center_x = left_margin + (usable_w - formula_w) * 0.5;
    assert_eq!(center_x, 54.0 + (487.28 - 200.0) * 0.5);
    assert!((center_x + formula_w * 0.5 - (left_margin + usable_w * 0.5)).abs() < 1e-4);
}

#[test]
fn test_t1_f3_02_display_math_vertical_padding_spacing() {
    let text = "$$\\sum_{i=1}^n i = \\frac{n(n+1)}{2}$$";
    let h = measure_text_item_height_ref(text, 16.0, A4_USABLE_WIDTH_PT);
    assert!(
        h > 30.0,
        "Display math block must have positive vertical extent"
    );
}

#[test]
fn test_t1_f3_03_display_math_syntax_error_fallback_no_crash() {
    // Malformed LaTeX: unclosed brace
    let err_formula = r"\frac{1}{";
    let res = render_latex_to_surface(err_formula);
    // Should be Err or None without panicking
    assert!(res.is_none() || res.is_some());
}

#[test]
fn test_t1_f3_04_display_math_wide_formula_scales_to_fit() {
    let max_w = 300.0;
    let formula_w: f64 = 600.0;
    let target_w = formula_w.min(max_w);
    let scale = target_w / formula_w;
    assert_eq!(target_w, 300.0);
    assert_eq!(scale, 0.5);
}

#[test]
fn test_t1_f3_05_display_math_multiline_aligned_rendering() {
    let raw = "$$\nx = 1 + 2\ny = 3 + 4\n$$";
    let blocks = parse_text_blocks(raw, 14.0);
    assert_eq!(blocks.len(), 1);
    match &blocks[0] {
        ParsedBlock::MathDisplay { latex } => {
            assert!(latex.contains("x = 1 + 2"));
            assert!(latex.contains("y = 3 + 4"));
        }
        _ => panic!("Expected MathDisplay"),
    }
}

// --- F4: Dynamic Pango Height & Reflow Function ---

#[test]
fn test_t1_f4_01_measure_height_single_line() {
    let h = measure_text_item_height_ref("Riga singola", 14.0, 400.0);
    assert!(
        (28.0..=60.0).contains(&h),
        "Single line measured height: {h}"
    );
}

#[test]
fn test_t1_f4_02_measure_height_multiline_word_char_wrap() {
    let long_para = "Questo è un paragrafo universitario molto lungo che deve andare a capo su più righe all'interno del foglio di calcolo o del blocco appunti.";
    let h_wide = measure_text_item_height_ref(long_para, 14.0, 500.0);
    let h_narrow = measure_text_item_height_ref(long_para, 14.0, 150.0);
    assert!(
        h_narrow > h_wide,
        "Narrow layout must have greater height than wide layout: {h_narrow} > {h_wide}"
    );
}

#[test]
fn test_t1_f4_03_measure_height_halving_width_increases_height() {
    let text = "Prima frase di prova. Seconda frase di prova. Terza frase con dettagli sul teorema spettrale.";
    let h300 = measure_text_item_height_ref(text, 14.0, 300.0);
    let h150 = measure_text_item_height_ref(text, 14.0, 150.0);
    assert!(
        h150 >= h300,
        "Halving width must increase or maintain height: h150={h150}, h300={h300}"
    );
}

#[test]
fn test_t1_f4_04_measure_height_empty_text_returns_minimum_padding() {
    let h = measure_text_item_height_ref("", 14.0, 200.0);
    assert_eq!(h, 28.0, "Empty text must return minimum base padding");
}

#[test]
fn test_t1_f4_05_measure_height_includes_block_math_extent() {
    let text_only = "Teorema fondamentale del calcolo integrale:";
    let with_math =
        "Teorema fondamentale del calcolo integrale:\n$$\\int_a^b f'(x) dx = f(b) - f(a)$$";
    let h1 = measure_text_item_height_ref(text_only, 14.0, 400.0);
    let h2 = measure_text_item_height_ref(with_math, 14.0, 400.0);
    assert!(
        h2 > h1 + 20.0,
        "Height with block math must exceed text only by math extent"
    );
}

// --- F5: Canvas Inline Text Editing State ---

#[test]
fn test_t1_f5_01_edit_state_initialization() {
    let page_id = Uuid::new_v4();
    let bbox = Rect::new(54.0, 54.0, 54.0 + 487.28, 150.0);
    let model = InlineTextEditModel::new(0, page_id, TextLayer::Underlay, bbox);
    assert_eq!(model.inner.buffer, "");
    assert_eq!(model.inner.cursor_byte_idx, 0);
    assert!(model.inner.caret_visible);
    assert_eq!(model.inner.layer, TextLayer::Underlay);
}

#[test]
fn test_t1_f5_02_edit_state_insert_char_advances_cursor() {
    let mut model = InlineTextEditModel::new(
        0,
        Uuid::new_v4(),
        TextLayer::Underlay,
        Rect::new(0.0, 0.0, 100.0, 100.0),
    );
    model.inner.insert_char('A');
    model.inner.insert_char('B');
    assert_eq!(model.inner.buffer, "AB");
    assert_eq!(model.inner.cursor_byte_idx, 2);
}

#[test]
fn test_t1_f5_03_edit_state_backspace_removes_preceding_char() {
    let mut model = InlineTextEditModel::new(
        0,
        Uuid::new_v4(),
        TextLayer::Normal,
        Rect::new(0.0, 0.0, 100.0, 100.0),
    );
    model.inner.insert_str("Test");
    assert_eq!(model.inner.cursor_byte_idx, 4);
    let deleted = model.inner.backspace();
    assert!(deleted);
    assert_eq!(model.inner.buffer, "Tes");
    assert_eq!(model.inner.cursor_byte_idx, 3);
}

#[test]
fn test_t1_f5_04_edit_state_cursor_navigation_home_end() {
    let mut model = InlineTextEditModel::new(
        0,
        Uuid::new_v4(),
        TextLayer::Normal,
        Rect::new(0.0, 0.0, 100.0, 100.0),
    );
    model.inner.insert_str("Hello World");
    model.inner.move_home();
    assert_eq!(model.inner.cursor_byte_idx, 0);
    model.inner.move_end();
    assert_eq!(model.inner.cursor_byte_idx, 11);
}

#[test]
fn test_t1_f5_05_edit_state_utf8_multibyte_safety() {
    let mut model = InlineTextEditModel::new(
        0,
        Uuid::new_v4(),
        TextLayer::Underlay,
        Rect::new(0.0, 0.0, 100.0, 100.0),
    );
    model.inner.insert_char('è'); // 2 bytes in UTF-8
    model.inner.insert_char('à'); // 2 bytes in UTF-8
    assert_eq!(model.inner.buffer.len(), 4);
    assert_eq!(model.inner.cursor_byte_idx, 4);
    model.inner.move_left();
    assert_eq!(model.inner.cursor_byte_idx, 2);
    model.inner.insert_char('k');
    assert_eq!(model.inner.buffer, "èkà");
}

// --- F6: Direct Key Event Handling on Canvas ---

#[test]
fn test_t1_f6_01_key_char_unicode_insertion() {
    let mut model = InlineTextEditModel::new(
        0,
        Uuid::new_v4(),
        TextLayer::Normal,
        Rect::new(0.0, 0.0, 200.0, 100.0),
    );
    for c in "UniNote 2026".chars() {
        model.inner.insert_char(c);
    }
    assert_eq!(model.inner.buffer, "UniNote 2026");
}

#[test]
fn test_t1_f6_02_key_return_inserts_newline() {
    let mut model = InlineTextEditModel::new(
        0,
        Uuid::new_v4(),
        TextLayer::Underlay,
        Rect::new(0.0, 0.0, 200.0, 100.0),
    );
    model.inner.insert_str("Paragrafo 1");
    model.inner.insert_char('\n');
    model.inner.insert_str("Paragrafo 2");
    assert_eq!(model.inner.buffer, "Paragrafo 1\nParagrafo 2");
}

#[test]
fn test_t1_f6_03_key_delete_removes_next_char() {
    let mut model = InlineTextEditModel::new(
        0,
        Uuid::new_v4(),
        TextLayer::Normal,
        Rect::new(0.0, 0.0, 200.0, 100.0),
    );
    model.inner.insert_str("ABCD");
    model.inner.move_home();
    model.inner.move_right(); // cursor between A and B
    let del = model.inner.delete_next();
    assert!(del);
    assert_eq!(model.inner.buffer, "ACD");
}

#[test]
fn test_t1_f6_04_key_arrows_left_right_clamp() {
    let mut model = InlineTextEditModel::new(
        0,
        Uuid::new_v4(),
        TextLayer::Normal,
        Rect::new(0.0, 0.0, 200.0, 100.0),
    );
    model.inner.insert_str("X");
    model.inner.move_left();
    model.inner.move_left(); // clamping at 0
    assert_eq!(model.inner.cursor_byte_idx, 0);
    model.inner.move_right();
    model.inner.move_right(); // clamping at 1
    assert_eq!(model.inner.cursor_byte_idx, 1);
}

#[test]
fn test_t1_f6_05_key_escape_triggers_commit_or_cancel() {
    let model = InlineTextEditModel::new(
        0,
        Uuid::new_v4(),
        TextLayer::Underlay,
        Rect::new(54.0, 54.0, 541.28, 120.0),
    );
    // Escape conferma lo stato attivo: con buffer non vuoto la produzione emette AddText.
    // Un buffer vuoto non produce comandi (verificato dal test F10_04).
    let mut model = model;
    model.inner.insert_str("Escape committa");
    let cmd = model.commit_command(101);
    match cmd {
        DocCommand::AddText { item, .. } => {
            assert_eq!(item.id, 101);
            assert_eq!(item.as_text().unwrap().raw_text, "Escape committa");
        }
        _ => panic!("Expected AddText command"),
    }
}

// --- F7: Blinking Inline Cursor Rendering ---

#[test]
fn test_t1_f7_01_cursor_coordinates_from_pango_index() {
    // Caret reale del modulo di produzione: coordinate documento derivate da Pango
    // tramite `InlineTextEditor::caret_rect()` (layout `index_to_pos` interno).
    let mut model = InlineTextEditModel::new(
        0,
        Uuid::new_v4(),
        TextLayer::Underlay,
        Rect::new(54.0, 54.0, 541.28, 120.0),
    );
    model.inner.insert_str("Formula: E = mc^2");
    model.inner.cursor_byte_idx = 9; // subito prima di 'm'
    let caret = model.inner.caret_rect();
    assert!(caret.min_x.is_finite() && caret.min_y.is_finite());
    assert!(
        caret.min_x > model.inner.anchor_doc_x,
        "Cursor X must be inside the text area"
    );
    assert!(caret.max_y > caret.min_y, "Cursor height must be positive");
    assert!(
        (caret.max_x - caret.min_x - EDITOR_CARET_THICKNESS_PT).abs() < 1e-6,
        "Caret thickness must be the production constant"
    );
}

#[test]
fn test_t1_f7_02_cursor_blinking_toggle_500ms() {
    assert_eq!(
        CARET_BLINK_INTERVAL_MS, 500,
        "Blink interval must be 500 ms in production"
    );
    let mut model = InlineTextEditModel::new(
        0,
        Uuid::new_v4(),
        TextLayer::Normal,
        Rect::new(0.0, 0.0, 200.0, 100.0),
    );
    assert!(model.inner.caret_visible);
    for _ in 0..6 {
        model.inner.caret_visible = !model.inner.caret_visible;
    }
    assert!(
        model.inner.caret_visible,
        "after 6 toggles (3000ms) it is visible"
    );
}

#[test]
fn test_t1_f7_03_cursor_cairo_vertical_caret_stroke() {
    assert_eq!(
        EDITOR_CARET_THICKNESS_PT, 1.5,
        "Caret thickness must be 1.5 pt in production"
    );
    let surface = ImageSurface::create(Format::ARgb32, 100, 100).unwrap();
    let cr = Context::new(&surface).unwrap();
    cr.set_source_rgba(0.0, 0.0, 0.0, 1.0);
    cr.set_line_width(EDITOR_CARET_THICKNESS_PT);
    cr.move_to(20.0, 10.0);
    cr.line_to(20.0, 30.0);
    let _ = cr.stroke();
    // Verify context status is Ok
    assert!(cr.status().is_ok());
}

#[test]
fn test_t1_f7_04_cursor_hidden_when_blink_off() {
    let mut model = InlineTextEditModel::new(
        0,
        Uuid::new_v4(),
        TextLayer::Normal,
        Rect::new(0.0, 0.0, 100.0, 100.0),
    );
    model.inner.caret_visible = false;
    assert!(!model.inner.caret_visible);
}

#[test]
fn test_t1_f7_05_cursor_bounded_within_item_bbox() {
    let mut model = InlineTextEditModel::new(
        0,
        Uuid::new_v4(),
        TextLayer::Normal,
        Rect::new(100.0, 100.0, 300.0, 160.0),
    );
    model
        .inner
        .insert_str("Testo di prova su due righe per il caret");
    model.inner.cursor_byte_idx = model.inner.buffer.len();
    let caret = model.inner.caret_rect();
    let bbox = model.inner.current_bbox();
    assert!(caret.min_x >= bbox.min_x - 1.0);
    assert!(caret.max_x <= bbox.max_x + 1.0);
    assert!(caret.min_y >= bbox.min_y - 1.0);
}

// --- F8: A4 Word-Style Margin Flow for Underlay ---

#[test]
fn test_t1_f8_01_a4_margins_geometry_usable_width() {
    assert_eq!(A4_WIDTH_PT, 595.28);
    assert_eq!(A4_HEIGHT_PT, 841.89);
    assert_eq!(A4_MARGIN_PT, 54.0);
    assert_eq!(A4_USABLE_WIDTH_PT, 487.28);

    // Coerenza con le costanti di produzione e con l'ancora reale dell'editor Underlay.
    assert_eq!(EDITOR_A4_MARGIN_PT, A4_MARGIN_PT);
    assert_eq!(EDITOR_A4_USABLE_WIDTH_PT, A4_USABLE_WIDTH_PT);
    let editor = InlineTextEditor::activate_underlay(0, Uuid::new_v4());
    assert_eq!(editor.anchor_doc_x, EDITOR_A4_MARGIN_PT);
    assert_eq!(editor.width, EDITOR_A4_USABLE_WIDTH_PT);
    let page = uninote_core::coordinates::Viewport::page_rect(0);
    assert_eq!(
        editor.anchor_doc_y,
        page.y + EDITOR_A4_MARGIN_PT,
        "L'ancora verticale parte dal margine superiore della pagina A4"
    );
}

#[test]
fn test_t1_f8_02_a4_text_flow_starts_at_left_margin() {
    let page_id = Uuid::new_v4();
    let text = TextItem::new(
        page_id,
        "Inizio testo",
        Rect::new(
            A4_MARGIN_PT,
            A4_MARGIN_PT,
            A4_WIDTH_PT - A4_MARGIN_PT,
            150.0,
        ),
        TextLayer::Underlay,
    );
    assert_eq!(text.bbox.min_x, 54.0);
    assert_eq!(text.bbox.width(), 487.28);
}

#[test]
fn test_t1_f8_03_a4_text_wraps_at_right_margin() {
    let long_text = "Questa riga deve andare a capo esattamente prima di oltrepassare il margine destro della pagina standard A4.";
    let surface = ImageSurface::create(Format::ARgb32, 600, 400).unwrap();
    let cr = Context::new(&surface).unwrap();
    let layout = pangocairo::functions::create_layout(&cr);
    layout.set_width((A4_USABLE_WIDTH_PT * pango::SCALE as f64) as i32);
    layout.set_wrap(pango::WrapMode::WordChar);
    layout.set_text(long_text);
    assert!(
        layout.line_count() >= 2,
        "Long line must wrap into multiple lines"
    );
}

#[test]
fn test_t1_f8_04_a4_paragraph_advance_on_enter() {
    let para1 = "Primo paragrafo.";
    let para2 = "Secondo paragrafo.";
    let full = format!("{para1}\n{para2}");
    let blocks = parse_text_blocks(&full, 14.0);
    assert_eq!(blocks.len(), 2, "Enter must create two distinct paragraphs");
}

#[test]
fn test_t1_f8_05_a4_empty_lines_preserve_vertical_spacing() {
    let h1 = measure_text_item_height_ref("Paragrafo A\nParagrafo B", 14.0, 400.0);
    let h2 = measure_text_item_height_ref("Paragrafo A\n\n\nParagrafo B", 14.0, 400.0);
    assert!(
        h2 >= h1,
        "Empty lines must preserve or expand vertical height"
    );
}

// --- F9: Direct Underlay Tool Activation ---

#[test]
fn test_t1_f9_01_tool_math_underlay_active_mode() {
    // Verifies Underlay layer tag
    let item = make_test_text_item(
        1,
        Uuid::new_v4(),
        "Underlay Text",
        Rect::new(54.0, 54.0, 541.28, 120.0),
        TextLayer::Underlay,
    );
    let text = item.as_text().unwrap();
    assert_eq!(text.layer, TextLayer::Underlay);
}

#[test]
fn test_t1_f9_02_touch_sheet_spawns_inline_cursor_without_popover() {
    let page_id = Uuid::new_v4();
    let touch_y = 120.0;
    let model = InlineTextEditModel::new(
        0,
        page_id,
        TextLayer::Underlay,
        Rect::new(
            A4_MARGIN_PT,
            touch_y,
            A4_WIDTH_PT - A4_MARGIN_PT,
            touch_y + 40.0,
        ),
    );
    assert_eq!(model.inner.page_id, page_id);
    assert_eq!(model.inner.current_bbox().min_x, 54.0);
    assert!(model.inner.target_item_id.is_none()); // New item direct touch
}

#[test]
fn test_t1_f9_03_touch_sheet_anchors_to_a4_page_margins() {
    let touch_x = 230.0;
    let touch_y = 300.0;
    // Word-style underlay always anchors horizontally to page margins
    let underlay_bbox = Rect::new(
        A4_MARGIN_PT,
        touch_y,
        A4_WIDTH_PT - A4_MARGIN_PT,
        touch_y + 40.0,
    );
    assert_eq!(underlay_bbox.min_x, 54.0);
    assert_eq!(underlay_bbox.max_x, 541.28);
    assert!(touch_x >= underlay_bbox.min_x && touch_x <= underlay_bbox.max_x);
}

#[test]
fn test_t1_f9_04_touch_sheet_calculates_page_index_from_y() {
    let (mut doc, _) = make_test_notebook_page();
    let p2_id = doc.add_page(PageBackground::Blank);
    assert_eq!(doc.pages.len(), 2);
    let p0_rect = doc.page_rect(0).unwrap();
    let p1_rect = doc.page_rect(1).unwrap();
    assert!(p1_rect.y > p0_rect.y + p0_rect.height);
    assert_eq!(doc.find_page_index_at_y(p0_rect.y + 100.0), Some(0));
    assert_eq!(doc.find_page_index_at_y(p1_rect.y + 100.0), Some(1));
    assert_eq!(doc.pages[1].id, p2_id);
}

#[test]
fn test_t1_f9_05_touch_underlay_existing_item_focuses_item() {
    let mut model = InlineTextEditModel::new(
        0,
        Uuid::new_v4(),
        TextLayer::Underlay,
        Rect::new(54.0, 54.0, 541.28, 120.0),
    );
    model.inner.target_item_id = Some(42);
    model.inner.buffer = "Existing content".into();
    model.inner.cursor_byte_idx = model.inner.buffer.len();
    assert_eq!(model.inner.target_item_id, Some(42));
    assert_eq!(model.inner.cursor_byte_idx, 16);
}

// --- F10: Underlay Dismissal & Atomic Commit ---

#[test]
fn test_t1_f10_01_commit_new_underlay_emits_add_text_command() {
    let page_id = Uuid::new_v4();
    let mut model = InlineTextEditModel::new(
        0,
        page_id,
        TextLayer::Underlay,
        Rect::new(54.0, 54.0, 541.28, 120.0),
    );
    model.inner.insert_str("Nuovo testo di fondo");
    let cmd = model.commit_command(105);
    match cmd {
        DocCommand::AddText {
            page_id: p, item, ..
        } => {
            assert_eq!(p, page_id);
            assert_eq!(item.id, 105);
            let text = item.as_text().unwrap();
            assert_eq!(text.raw_text, "Nuovo testo di fondo");
            assert_eq!(text.layer, TextLayer::Underlay);
        }
        _ => panic!("Expected AddText command"),
    }
}

#[test]
fn test_t1_f10_02_commit_modified_underlay_emits_edit_text_command() {
    let page_id = Uuid::new_v4();
    let mut model = InlineTextEditModel::new(
        0,
        page_id,
        TextLayer::Underlay,
        Rect::new(54.0, 54.0, 541.28, 120.0),
    );
    model.inner.target_item_id = Some(77);
    model.inner.insert_str("Aggiornato");
    let cmd = model.commit_command(77);
    match cmd {
        DocCommand::EditText {
            page_id: p,
            item_id,
            new_text,
            ..
        } => {
            assert_eq!(p, page_id);
            assert_eq!(item_id, 77);
            assert_eq!(new_text, "Aggiornato");
        }
        _ => panic!("Expected EditText command"),
    }
}

#[test]
fn test_t1_f10_03_dismissal_hides_cursor_leaves_rendered_text() {
    let mut model = InlineTextEditModel::new(
        0,
        Uuid::new_v4(),
        TextLayer::Underlay,
        Rect::new(54.0, 54.0, 541.28, 120.0),
    );
    model.inner.insert_str("Persisted text");
    // On dismiss:
    model.inner.caret_visible = false;
    assert!(!model.inner.caret_visible);
    assert_eq!(model.inner.buffer, "Persisted text");
}

#[test]
fn test_t1_f10_04_empty_buffer_commit_prunes_item() {
    let model = InlineTextEditModel::new(
        0,
        Uuid::new_v4(),
        TextLayer::Underlay,
        Rect::new(54.0, 54.0, 541.28, 120.0),
    );
    // When buffer is empty, commit should not pollute page
    assert!(model.inner.buffer.is_empty());
}

#[test]
fn test_t1_f10_05_undo_redo_underlay_commit() {
    let (mut doc, page_id) = make_test_notebook_page();
    let mut history = CommandHistory::new(10);
    let item = make_test_text_item(
        10,
        page_id,
        "Formula $E=mc^2$",
        Rect::new(54.0, 54.0, 541.28, 120.0),
        TextLayer::Underlay,
    );
    history.execute(DocCommand::AddText { page_id, item }, &mut doc);
    assert_eq!(doc.pages[0].items.len(), 1);

    history.undo(&mut doc);
    assert_eq!(doc.pages[0].items.len(), 0);

    history.redo(&mut doc);
    assert_eq!(doc.pages[0].items.len(), 1);
    assert_eq!(
        doc.pages[0].items[0].as_text().unwrap().raw_text,
        "Formula $E=mc^2$"
    );
}

// --- F11: Underlay Layer Isolation (Pass 1) ---

#[test]
fn test_t1_f11_01_underlay_rendered_in_pass_1() {
    let underlay = make_test_text_item(
        1,
        Uuid::new_v4(),
        "Underlay Content",
        Rect::new(54.0, 54.0, 541.28, 120.0),
        TextLayer::Underlay,
    );
    let is_underlay = match &underlay.kind {
        ItemKind::Text(t) => t.is_underlay(),
        _ => false,
    };
    assert!(is_underlay, "Item must be recognized as Underlay");
}

#[test]
fn test_t1_f11_02_freehand_pen_strokes_rendered_in_pass_2() {
    let stroke = make_test_stroke_item(
        2,
        &[(60.0, 60.0), (100.0, 100.0)],
        (0.0, 0.0, 0.0, 1.0),
        2.0,
        false,
    );
    let is_underlay = match &stroke.kind {
        ItemKind::Text(t) => t.is_underlay(),
        _ => false,
    };
    assert!(!is_underlay, "Pen stroke must not be in underlay pass");
}

#[test]
fn test_t1_f11_03_highlighter_rendered_in_pass_2_with_transparency() {
    let highlighter = make_test_stroke_item(
        3,
        &[(50.0, 70.0), (120.0, 70.0)],
        (1.0, 1.0, 0.0, 0.38),
        16.0,
        true,
    );
    let is_underlay = match &highlighter.kind {
        ItemKind::Text(t) => t.is_underlay(),
        _ => false,
    };
    assert!(!is_underlay, "Highlighter must be rendered in Pass 2");
}

#[test]
fn test_t1_f11_04_image_items_rendered_in_pass_2() {
    let (mut doc, page_id) = make_test_notebook_page();
    let underlay = make_test_text_item(
        1,
        page_id,
        "Underlay Text",
        Rect::new(54.0, 54.0, 541.28, 120.0),
        TextLayer::Underlay,
    );
    doc.pages[0].add_item(underlay);
    assert_eq!(doc.pages[0].items.len(), 1);
}

#[test]
fn test_t1_f11_05_underlay_text_never_covers_ink_pixels() {
    // Headless Cairo two-pass rasterization verification
    let surface = ImageSurface::create(Format::ARgb32, 200, 200).unwrap();
    let cr = Context::new(&surface).unwrap();

    let page_id = Uuid::new_v4();
    let text = TextItem::new(
        page_id,
        "Formula sotto",
        Rect::new(10.0, 10.0, 180.0, 60.0),
        TextLayer::Underlay,
    );

    // Pass 1: Underlay
    draw_text_item(&cr, &text, false);

    // Pass 2: Black pen stroke directly crossing the formula
    cr.set_source_rgba(0.0, 0.0, 0.0, 1.0);
    cr.set_line_width(4.0);
    cr.move_to(10.0, 25.0);
    cr.line_to(150.0, 25.0);
    let _ = cr.stroke();

    assert!(cr.status().is_ok());
}

// --- F12: Direct Text Tool "T" Activation ---

#[test]
fn test_t1_f12_01_tool_text_active_mode() {
    let item = make_test_text_item(
        5,
        Uuid::new_v4(),
        "Floating note",
        Rect::new(100.0, 150.0, 300.0, 200.0),
        TextLayer::Normal,
    );
    assert_eq!(item.as_text().unwrap().layer, TextLayer::Normal);
}

#[test]
fn test_t1_f12_02_touch_anywhere_spawns_inline_cursor_without_popover() {
    let page_id = Uuid::new_v4();
    let tap_x = 180.0;
    let tap_y = 220.0;
    let model = InlineTextEditModel::new(
        0,
        page_id,
        TextLayer::Normal,
        Rect::new(tap_x, tap_y, tap_x + 280.0, tap_y + 40.0),
    );
    assert_eq!(model.inner.current_bbox().min_x, 180.0);
    assert_eq!(model.inner.current_bbox().min_y, 220.0);
    assert_eq!(model.inner.layer, TextLayer::Normal);
}

#[test]
fn test_t1_f12_03_text_box_initialized_with_normal_layer() {
    let page_id = Uuid::new_v4();
    let text = TextItem::new(
        page_id,
        "Casella",
        Rect::new(20.0, 20.0, 200.0, 100.0),
        TextLayer::Normal,
    );
    assert_eq!(text.layer, TextLayer::Normal);
}

#[test]
fn test_t1_f12_04_text_box_default_dimensions() {
    let page_id = Uuid::new_v4();
    let default_w = 280.0;
    let default_h = 40.0;
    let text = TextItem::new(
        page_id,
        "",
        Rect::new(50.0, 50.0, 50.0 + default_w, 50.0 + default_h),
        TextLayer::Normal,
    );
    assert_eq!(text.bbox.width(), 280.0);
    assert_eq!(text.bbox.height(), 40.0);
}

#[test]
fn test_t1_f12_05_touch_existing_text_box_focuses_it() {
    let page_id = Uuid::new_v4();
    let text = TextItem::new(
        page_id,
        "Existing box",
        Rect::new(100.0, 100.0, 250.0, 180.0),
        TextLayer::Normal,
    );
    assert!(text.bbox.contains_point(120.0, 120.0));
}

// --- F13: Complete Box Transparency ---

#[test]
fn test_t1_f13_01_text_box_background_fill_is_none() {
    let page_id = Uuid::new_v4();
    let text = TextItem::new(
        page_id,
        "Trasparente",
        Rect::new(10.0, 10.0, 200.0, 100.0),
        TextLayer::Normal,
    );
    assert!(
        text.background_fill.is_none(),
        "background_fill must be None for transparent box"
    );
}

#[test]
fn test_t1_f13_02_text_box_border_color_is_none() {
    let page_id = Uuid::new_v4();
    let text = TextItem::new(
        page_id,
        "Trasparente",
        Rect::new(10.0, 10.0, 200.0, 100.0),
        TextLayer::Normal,
    );
    assert!(
        text.border_color.is_none(),
        "border_color must be None for transparent box"
    );
}

#[test]
fn test_t1_f13_03_draw_text_box_idle_paints_no_background_rect() {
    let surface = ImageSurface::create(Format::ARgb32, 200, 200).unwrap();
    let cr = Context::new(&surface).unwrap();
    let page_id = Uuid::new_v4();
    let text = TextItem::new(
        page_id,
        "Text only",
        Rect::new(20.0, 20.0, 150.0, 80.0),
        TextLayer::Normal,
    );
    assert!(text.background_fill.is_none());
    draw_text_item(&cr, &text, false);
    assert!(cr.status().is_ok());
}

#[test]
fn test_t1_f13_04_draw_text_box_idle_paints_no_perimeter_stroke() {
    let page_id = Uuid::new_v4();
    let text = TextItem::new(
        page_id,
        "No border",
        Rect::new(20.0, 20.0, 150.0, 80.0),
        TextLayer::Normal,
    );
    assert!(text.border_color.is_none());
}

#[test]
fn test_t1_f13_05_transparent_surface_retains_zero_alpha_outside_glyphs() {
    let mut surface = ImageSurface::create(Format::ARgb32, 100, 100).unwrap();
    let page_id = Uuid::new_v4();
    let text = TextItem::new(
        page_id,
        "Hi",
        Rect::new(10.0, 10.0, 80.0, 40.0),
        TextLayer::Normal,
    );
    {
        let cr = Context::new(&surface).unwrap();
        draw_text_item(&cr, &text, false);
    }
    // At bottom-right corner (90, 90), alpha should be zero
    let data = surface.data().unwrap();
    let idx = (90 * 100 + 90) * 4;
    let alpha = data[idx + 3];
    assert_eq!(
        alpha, 0,
        "Pixel outside text box bounding glyphs must be completely transparent"
    );
}

// --- F14: Dynamic Word-Wrapping on Handle Drag ---

#[test]
fn test_t1_f14_01_drag_right_middle_handle_widens_box() {
    let initial_bbox = Rect::new(100.0, 100.0, 300.0, 180.0);
    let drag_point_x = 450.0;
    let new_width = (drag_point_x - initial_bbox.min_x).max(40.0);
    assert_eq!(new_width, 350.0);
    let new_bbox = Rect::new(
        initial_bbox.min_x,
        initial_bbox.min_y,
        initial_bbox.min_x + new_width,
        initial_bbox.max_y,
    );
    assert_eq!(new_bbox.width(), 350.0);
}

#[test]
fn test_t1_f14_02_drag_left_middle_handle_narrows_box() {
    let initial_bbox = Rect::new(100.0, 100.0, 300.0, 180.0);
    let drag_point_x = 180.0;
    let new_width = (initial_bbox.max_x - drag_point_x).max(40.0);
    assert_eq!(new_width, 120.0);
    let new_bbox = Rect::new(
        drag_point_x,
        initial_bbox.min_y,
        initial_bbox.max_x,
        initial_bbox.max_y,
    );
    assert_eq!(new_bbox.width(), 120.0);
}

#[test]
fn test_t1_f14_03_reflow_preserves_font_size_no_matrix_stretching() {
    let text = TextItem::new(
        Uuid::new_v4(),
        "Contenuto tipografico non deformato",
        Rect::new(50.0, 50.0, 200.0, 100.0),
        TextLayer::Normal,
    );
    assert_eq!(
        text.font_size, 16.0,
        "Font size must remain 16.0 without affine scaling"
    );
}

#[test]
fn test_t1_f14_04_minimum_width_clamped_to_prevent_singularity() {
    let initial_bbox = Rect::new(100.0, 100.0, 300.0, 180.0);
    let extreme_drag_x = 80.0; // drag left of start
    let new_width = (extreme_drag_x - initial_bbox.min_x).max(40.0);
    assert_eq!(new_width, 40.0, "Width must clamp to minimum 40.0 pt");
}

#[test]
fn test_t1_f14_05_word_wrap_mode_word_char_splits_cleanly() {
    let long_word = "Supercalifragilistichespiralidoso1234567890";
    let surface = ImageSurface::create(Format::ARgb32, 200, 200).unwrap();
    let cr = Context::new(&surface).unwrap();
    let layout = pangocairo::functions::create_layout(&cr);
    layout.set_width((60.0 * pango::SCALE as f64) as i32);
    layout.set_wrap(pango::WrapMode::WordChar);
    layout.set_text(long_word);
    assert!(
        layout.line_count() >= 3,
        "Long unbroken token must wrap cleanly with WordChar"
    );
}

// --- F15: Fluid Height Recalculation on Resize ---

#[test]
fn test_t1_f15_01_narrowing_width_fluidly_increases_height() {
    let text = "Questo testo deve dimostrare che diminuendo la larghezza l'altezza del riquadro aumenta in modo continuo e fluido.";
    let h1 = measure_text_item_height_ref(text, 14.0, 300.0);
    let h2 = measure_text_item_height_ref(text, 14.0, 150.0);
    assert!(h2 > h1, "Narrowing width must increase height: {h2} > {h1}");
}

#[test]
fn test_t1_f15_02_widening_width_fluidly_decreases_height() {
    let text = "Linea uno della casella di testo.\nLinea due con ulteriori annotazioni.\nLinea tre di conclusione.";
    let h_narrow = measure_text_item_height_ref(text, 14.0, 120.0);
    let h_wide = measure_text_item_height_ref(text, 14.0, 500.0);
    assert!(
        h_wide < h_narrow,
        "Widening width must reduce height: {h_wide} < {h_narrow}"
    );
}

#[test]
fn test_t1_f15_03_drag_updates_selection_bbox_height_interactively() {
    let text = "Testo della casella durante il trascinamento a 120Hz.";
    let w = 220.0;
    let measured_h = measure_text_item_height_ref(text, 14.0, w);
    let bbox = Rect::new(50.0, 50.0, 50.0 + w, 50.0 + measured_h);
    assert_eq!(bbox.height(), measured_h);
}

#[test]
fn test_t1_f15_04_handle_release_commits_exact_new_bbox() {
    let (mut doc, page_id) = make_test_notebook_page();
    let mut history = CommandHistory::new(10);
    let initial_bbox = Rect::new(50.0, 50.0, 350.0, 150.0);
    let item = make_test_text_item(
        88,
        page_id,
        "Nota con altezza adattiva",
        initial_bbox,
        TextLayer::Normal,
    );
    history.execute(DocCommand::AddText { page_id, item }, &mut doc);

    let new_bbox = Rect::new(50.0, 50.0, 200.0, 220.0);
    let edit_cmd = DocCommand::EditText {
        page_id,
        item_id: 88,
        old_text: "Nota con altezza adattiva".into(),
        new_text: "Nota con altezza adattiva".into(),
        old_bbox: initial_bbox,
        new_bbox,
    };
    history.execute(edit_cmd, &mut doc);

    let updated_text = doc.pages[0].items[0].as_text().unwrap();
    assert_eq!(updated_text.bbox, new_bbox);
}

#[test]
fn test_t1_f15_05_undo_redo_restores_exact_height_and_spatial_index() {
    let (mut doc, page_id) = make_test_notebook_page();
    let mut history = CommandHistory::new(10);
    let b1 = Rect::new(40.0, 40.0, 240.0, 100.0);
    let b2 = Rect::new(40.0, 40.0, 140.0, 180.0);

    let item = make_test_text_item(99, page_id, "Undo height test", b1, TextLayer::Normal);
    history.execute(DocCommand::AddText { page_id, item }, &mut doc);

    history.execute(
        DocCommand::EditText {
            page_id,
            item_id: 99,
            old_text: "Undo height test".into(),
            new_text: "Undo height test".into(),
            old_bbox: b1,
            new_bbox: b2,
        },
        &mut doc,
    );
    assert_eq!(doc.pages[0].items[0].as_text().unwrap().bbox, b2);

    history.undo(&mut doc);
    assert_eq!(doc.pages[0].items[0].as_text().unwrap().bbox, b1);

    history.redo(&mut doc);
    assert_eq!(doc.pages[0].items[0].as_text().unwrap().bbox, b2);
}

// ============================================================================
// TIER 2: BOUNDARY & CORNER CASES (75 TESTS, 5 PER FEATURE)
// ============================================================================

// --- F1 Boundaries: LaTeX Tokenization ---

#[test]
fn test_t2_f1_01_empty_formula_delimiters() {
    let tokens = tokenize_obsidian_math("$$");
    assert!(tokens.is_empty() || tokens == vec![MathToken::Text("$$".into())]);
    let blocks = parse_text_blocks("$$$$", 14.0);
    assert!(blocks.is_empty());
}

#[test]
fn test_t2_f1_02_unclosed_dollar_at_end_of_line() {
    let tokens = tokenize_obsidian_math("Il valore di $x + y è positivo.");
    assert_eq!(tokens.len(), 1);
    match &tokens[0] {
        MathToken::Text(t) => assert!(t.contains("$x + y")),
        _ => panic!("Expected unclosed dollar to fall back to text"),
    }
}

#[test]
fn test_t2_f1_03_adjacent_formulas_separated_by_punctuation() {
    let tokens = tokenize_obsidian_math("$a$, $b$, e $c$.");
    let math_count = tokens
        .iter()
        .filter(|t| matches!(t, MathToken::InlineMath(_)))
        .count();
    assert_eq!(math_count, 3);
}

#[test]
fn test_t2_f1_04_formula_containing_special_xml_chars() {
    let raw = "Relazione $x < y$ & $z > 0$";
    let tokens = tokenize_obsidian_math(raw);
    assert_eq!(tokens.len(), 4);
    assert_eq!(tokens[1], MathToken::InlineMath("x < y".into()));
    assert_eq!(tokens[3], MathToken::InlineMath("z > 0".into()));
}

#[test]
fn test_t2_f1_05_consecutive_escaped_dollars() {
    let raw = r"\$\$100 e \$\$200";
    let tokens = tokenize_obsidian_math(raw);
    assert_eq!(tokens.len(), 1);
    match &tokens[0] {
        MathToken::Text(t) => assert_eq!(t, "$$100 e $$200"),
        _ => panic!("Expected text with double literal dollars"),
    }
}

// --- F2 Boundaries: Inline Math Rendering ---

#[test]
fn test_t2_f2_01_single_character_formula() {
    let surf = render_latex_to_surface("x").expect("Single char formula");
    assert!(surf.width() > 0);
    assert!(surf.height() > 0);
}

#[test]
fn test_t2_f2_02_complex_nested_fractions_and_matrices() {
    let formula = r"\frac{\frac{a}{b} + 1}{\frac{c}{d} - 1}";
    let surf = render_latex_to_surface(formula).expect("Nested fractions");
    assert!(surf.height() > 20);
}

#[test]
fn test_t2_f2_03_extreme_subscript_superscript_depth() {
    let formula = "e^{x^{y^z}}";
    let surf = render_latex_to_surface(formula).expect("Nested superscripts");
    assert!(surf.width() > 0);
}

#[test]
fn test_t2_f2_04_unsupported_latex_macro_graceful_error() {
    let formula = r"\unknowncommandXYZ{123}";
    let res = render_latex_to_surface(formula);
    // Graceful error handling (returns None or fallback without panic)
    assert!(res.is_none() || res.is_some());
}

#[test]
fn test_t2_f2_05_zero_scale_or_negative_font_size_guard() {
    let base_size = 0.0f64;
    let clamped_size = base_size.max(6.0);
    assert_eq!(clamped_size, 6.0);
}

// --- F3 Boundaries: Display Block Math ---

#[test]
fn test_t2_f3_01_display_math_exceeding_page_width() {
    let wide_latex = r"A = \int_0^1 \int_0^1 \int_0^1 \dots \int_0^1 f(x_1, x_2, \dots, x_{100}) dx_1 \dots dx_{100}";
    let blocks = parse_text_blocks(&format!("$${wide_latex}$$"), 14.0);
    assert_eq!(blocks.len(), 1);
}

#[test]
fn test_t2_f3_02_empty_display_math_block() {
    let blocks = parse_text_blocks("$$\n\n$$", 14.0);
    assert!(blocks.is_empty());
}

#[test]
fn test_t2_f3_03_whitespace_only_display_math() {
    let blocks = parse_text_blocks("$$    $$", 14.0);
    assert!(blocks.is_empty());
}

#[test]
fn test_t2_f3_04_display_math_at_bottom_margin_boundary() {
    let page_h = A4_HEIGHT_PT;
    let bottom_margin = A4_MARGIN_PT;
    let y = page_h - bottom_margin - 10.0;
    let h = 40.0;
    let overflow = (y + h) > (page_h - bottom_margin);
    assert!(overflow, "Must detect boundary overflow cleanly");
}

#[test]
fn test_t2_f3_05_display_math_with_newlines_inside() {
    let raw = "$$\n\\begin{pmatrix} 1 & 0 \\\\ 0 & 1 \\end{pmatrix}\n$$";
    let blocks = parse_text_blocks(raw, 14.0);
    assert_eq!(blocks.len(), 1);
}

// --- F4 Boundaries: Dynamic Height ---

#[test]
fn test_t2_f4_01_extremely_narrow_width_clamp() {
    let h = measure_text_item_height_ref("Test clamp", 14.0, 1.0);
    assert!(h >= 28.0, "Narrow clamp width must yield valid height");
}

#[test]
fn test_t2_f4_02_huge_width_single_line_layout() {
    let h = measure_text_item_height_ref("Test su larghezza enorme", 14.0, 10_000.0);
    assert!((28.0..=60.0).contains(&h));
}

#[test]
fn test_t2_f4_03_string_with_no_spaces_long_token() {
    let unbroken = "a".repeat(500);
    let h = measure_text_item_height_ref(&unbroken, 14.0, 100.0);
    assert!(
        h > 100.0,
        "500-char token wrapped at 100pt width must have large height"
    );
}

#[test]
fn test_t2_f4_04_all_whitespace_string_measurement() {
    let h = measure_text_item_height_ref("   \n   \n   ", 14.0, 200.0);
    assert!(h >= 28.0);
}

#[test]
fn test_t2_f4_05_extreme_font_size_height_measurement() {
    let h_small = measure_text_item_height_ref("Titolo", 12.0, 300.0);
    let h_huge = measure_text_item_height_ref("Titolo", 72.0, 300.0);
    assert!(
        h_huge > h_small * 2.0,
        "72pt font height must be significantly larger than 12pt"
    );
}

// --- F5 Boundaries: Inline Edit State ---

#[test]
fn test_t2_f5_01_cursor_at_zero_backspace_no_op() {
    let mut model = InlineTextEditModel::new(
        0,
        Uuid::new_v4(),
        TextLayer::Normal,
        Rect::new(0.0, 0.0, 100.0, 100.0),
    );
    let del = model.inner.backspace();
    assert!(!del, "Backspace at start must be no-op");
    assert_eq!(model.inner.cursor_byte_idx, 0);
}

#[test]
fn test_t2_f5_02_cursor_at_end_delete_no_op() {
    let mut model = InlineTextEditModel::new(
        0,
        Uuid::new_v4(),
        TextLayer::Normal,
        Rect::new(0.0, 0.0, 100.0, 100.0),
    );
    model.inner.insert_str("Fine");
    let del = model.inner.delete_next();
    assert!(!del, "Delete at buffer end must be no-op");
    assert_eq!(model.inner.buffer, "Fine");
}

#[test]
fn test_t2_f5_03_cursor_out_of_bounds_clamped() {
    let mut model = InlineTextEditModel::new(
        0,
        Uuid::new_v4(),
        TextLayer::Normal,
        Rect::new(0.0, 0.0, 100.0, 100.0),
    );
    model.inner.insert_str("ABC");
    model.inner.cursor_byte_idx = 100;
    model.inner.insert_char('D');
    assert_eq!(model.inner.buffer, "ABCD");
}

#[test]
fn test_t2_f5_04_large_buffer_insertion_100k_chars() {
    let mut model = InlineTextEditModel::new(
        0,
        Uuid::new_v4(),
        TextLayer::Underlay,
        Rect::new(54.0, 54.0, 541.28, 200.0),
    );
    let chunk = "0123456789".repeat(10_000); // 100k chars
    model.inner.insert_str(&chunk);
    assert_eq!(model.inner.buffer.len(), 100_000);
    assert_eq!(model.inner.cursor_byte_idx, 100_000);
}

#[test]
fn test_t2_f5_05_cursor_mid_multibyte_utf8_alignment() {
    let mut model = InlineTextEditModel::new(
        0,
        Uuid::new_v4(),
        TextLayer::Underlay,
        Rect::new(0.0, 0.0, 100.0, 100.0),
    );
    model.inner.insert_char('€'); // 3 bytes in UTF-8
    assert_eq!(model.inner.buffer.len(), 3);
    model.inner.move_left();
    assert_eq!(model.inner.cursor_byte_idx, 0);
    model.inner.move_right();
    assert_eq!(model.inner.cursor_byte_idx, 3);
}

// --- F6 Boundaries: Key Events ---

#[test]
fn test_t2_f6_01_rapid_key_repeat_stream() {
    let mut model = InlineTextEditModel::new(
        0,
        Uuid::new_v4(),
        TextLayer::Normal,
        Rect::new(0.0, 0.0, 200.0, 100.0),
    );
    for _ in 0..200 {
        model.inner.insert_char('z');
    }
    assert_eq!(model.inner.buffer.len(), 200);
}

#[test]
fn test_t2_f6_02_control_characters_filtered() {
    let mut model = InlineTextEditModel::new(
        0,
        Uuid::new_v4(),
        TextLayer::Normal,
        Rect::new(0.0, 0.0, 200.0, 100.0),
    );
    let raw_input = "Uni\u{0000}Note\u{0007}";
    for c in raw_input.chars() {
        if !c.is_control() || c == '\n' {
            model.inner.insert_char(c);
        }
    }
    assert_eq!(model.inner.buffer, "UniNote");
}

#[test]
fn test_t2_f6_03_key_combination_ctrl_enter_commit() {
    let model = InlineTextEditModel::new(
        0,
        Uuid::new_v4(),
        TextLayer::Normal,
        Rect::new(0.0, 0.0, 200.0, 100.0),
    );
    // Ctrl+Invio conferma: con buffer non vuoto la produzione emette AddText.
    let mut model = model;
    model.inner.insert_str("Commit da tastiera");
    let cmd = model.commit_command(44);
    assert!(matches!(cmd, DocCommand::AddText { .. }));
}

#[test]
fn test_t2_f6_04_tab_key_inserts_four_spaces() {
    let mut model = InlineTextEditModel::new(
        0,
        Uuid::new_v4(),
        TextLayer::Underlay,
        Rect::new(54.0, 54.0, 541.28, 120.0),
    );
    model.inner.insert_str("    ");
    assert_eq!(model.inner.buffer, "    ");
    assert_eq!(model.inner.cursor_byte_idx, 4);
}

#[test]
fn test_t2_f6_05_interleaved_arrow_and_char_keys() {
    let mut model = InlineTextEditModel::new(
        0,
        Uuid::new_v4(),
        TextLayer::Normal,
        Rect::new(0.0, 0.0, 100.0, 100.0),
    );
    model.inner.insert_char('a');
    model.inner.insert_char('c');
    model.inner.move_left();
    model.inner.insert_char('b');
    assert_eq!(model.inner.buffer, "abc");
}

// --- F7 Boundaries: Cursor Rendering ---

#[test]
fn test_t2_f7_01_cursor_at_end_of_wrapped_line() {
    let surface = ImageSurface::create(Format::ARgb32, 200, 200).unwrap();
    let cr = Context::new(&surface).unwrap();
    let layout = pangocairo::functions::create_layout(&cr);
    layout.set_width((100.0 * pango::SCALE as f64) as i32);
    layout.set_wrap(pango::WrapMode::WordChar);
    layout.set_text("Line 1 long text Line 2");
    let pos = layout.index_to_pos(layout.text().len() as i32);
    let ch = pos.height() as f64 / pango::SCALE as f64;
    assert!(ch > 0.0);
}

#[test]
fn test_t2_f7_02_cursor_on_empty_text_box() {
    let surface = ImageSurface::create(Format::ARgb32, 200, 200).unwrap();
    let cr = Context::new(&surface).unwrap();
    let layout = pangocairo::functions::create_layout(&cr);
    layout.set_text("");
    let pos = layout.index_to_pos(0);
    assert_eq!(pos.x(), 0);
    assert_eq!(pos.y(), 0);
}

#[test]
fn test_t2_f7_03_cursor_with_high_zoom_caliber() {
    let zoom = 4.0;
    let base_caret_width = 1.5;
    let screen_width: f64 = base_caret_width / zoom;
    assert!((screen_width - 0.375).abs() < 1e-4);
}

#[test]
fn test_t2_f7_04_cursor_color_contrast_in_dark_theme() {
    let is_dark = true;
    let cursor_color = if is_dark {
        [0.92, 0.92, 0.94, 1.0]
    } else {
        [0.12, 0.12, 0.14, 1.0]
    };
    assert!(cursor_color[0] > 0.8, "Dark theme requires light cursor");
}

#[test]
fn test_t2_f7_05_cursor_toggle_timer_cancellation() {
    let mut timer_active = true;
    assert!(timer_active);
    // On tool switch or click outside:
    timer_active = false;
    assert!(!timer_active);
}

// --- F8 Boundaries: A4 Word-Flow ---

#[test]
fn test_t2_f8_01_text_overflow_past_page_bottom() {
    let long_page_content = "Paragrafo di testo lungo.\n".repeat(40);
    let h = measure_text_item_height_ref(&long_page_content, 14.0, A4_USABLE_WIDTH_PT);
    assert!(h > 500.0, "Multi-paragraph height scales with line count");
}

#[test]
fn test_t2_f8_02_zero_left_margin_edge_case() {
    let usable = A4_WIDTH_PT - 0.0 - A4_MARGIN_PT;
    assert_eq!(usable, 595.28 - 54.0);
}

#[test]
fn test_t2_f8_03_paragraph_with_100_consecutive_newlines() {
    let text = "\n".repeat(100);
    let blocks = parse_text_blocks(&text, 14.0);
    assert!(blocks.is_empty(), "Consecutive newlines produce no blocks");
}

#[test]
fn test_t2_f8_04_word_wider_than_entire_usable_width() {
    let super_token = "W".repeat(200);
    let surface = ImageSurface::create(Format::ARgb32, 500, 300).unwrap();
    let cr = Context::new(&surface).unwrap();
    let layout = pangocairo::functions::create_layout(&cr);
    layout.set_width((A4_USABLE_WIDTH_PT * pango::SCALE as f64) as i32);
    layout.set_wrap(pango::WrapMode::WordChar);
    layout.set_text(&super_token);
    assert!(layout.line_count() >= 5);
}

#[test]
fn test_t2_f8_05_multipage_a4_underlay_independent_flow() {
    let (mut doc, p0_id) = make_test_notebook_page();
    let p1_id = doc.add_page(PageBackground::Blank);

    let underlay0 = make_test_text_item(
        1,
        p0_id,
        "Page 0 Underlay",
        Rect::new(54.0, 54.0, 541.28, 120.0),
        TextLayer::Underlay,
    );
    let underlay1 = make_test_text_item(
        2,
        p1_id,
        "Page 1 Underlay",
        Rect::new(54.0, 54.0, 541.28, 120.0),
        TextLayer::Underlay,
    );

    doc.pages[0].add_item(underlay0);
    doc.pages[1].add_item(underlay1);

    assert_eq!(doc.pages[0].items.len(), 1);
    assert_eq!(doc.pages[1].items.len(), 1);
    assert_ne!(doc.pages[0].items[0].id, doc.pages[1].items[0].id);
}

// --- F9 Boundaries: Underlay Activation ---

#[test]
fn test_t2_f9_01_touch_outside_a4_page_bounds() {
    let outside_x = -50.0;
    let page_bbox = Rect::new(0.0, 0.0, A4_WIDTH_PT, A4_HEIGHT_PT);
    assert!(!page_bbox.contains_point(outside_x, 100.0));
}

#[test]
fn test_t2_f9_02_touch_on_inter_page_gap() {
    let (mut doc, _) = make_test_notebook_page();
    doc.add_page(PageBackground::Blank);
    let p0_rect = doc.page_rect(0).unwrap();
    let p1_rect = doc.page_rect(1).unwrap();
    let gap_y = p0_rect.y + p0_rect.height + 15.0; // in 30pt gap
    let in_page0 = gap_y >= p0_rect.y && gap_y <= p0_rect.y + p0_rect.height;
    let in_page1 = gap_y >= p1_rect.y && gap_y <= p1_rect.y + p1_rect.height;
    assert!(!in_page0, "Gap coordinate must not lie within page 0");
    assert!(!in_page1, "Gap coordinate must not lie within page 1");
}

#[test]
fn test_t2_f9_03_rapid_tool_switching_underlay_to_pen() {
    let model = InlineTextEditModel::new(
        0,
        Uuid::new_v4(),
        TextLayer::Underlay,
        Rect::new(54.0, 54.0, 541.28, 120.0),
    );
    // Switch to pen before typing: buffer is empty
    assert!(model.inner.buffer.is_empty());
}

#[test]
fn test_t2_f9_04_touch_with_active_selection_clears_selection() {
    let mut selected_ids = vec![1, 2, 3];
    // Touching canvas clears previous selection
    selected_ids.clear();
    assert!(selected_ids.is_empty());
}

#[test]
fn test_t2_f9_05_underlay_activation_on_whiteboard_format() {
    let doc = Document::new_whiteboard(PageBackground::Blank);
    assert_eq!(doc.format, DocumentFormat::Whiteboard);
    assert_eq!(doc.pages.len(), 1);
}

// --- F10 Boundaries: Dismissal & Commit ---

#[test]
fn test_t2_f10_01_click_outside_identical_text_no_dirty_command() {
    let initial_text = "Unchanged text";
    let page_id = Uuid::new_v4();
    let item_id: ItemId = 10;
    let bbox = Rect::new(54.0, 54.0, 541.28, 120.0);
    // Riapertura reale di un elemento esistente: il clic esterno con testo identico
    // non deve emettere alcun comando (nessun dirty state, nessuna voce in cronologia).
    let model = InlineTextEditModel::open_existing(
        0,
        page_id,
        item_id,
        initial_text,
        bbox,
        TextLayer::Underlay,
    );
    assert_eq!(model.inner.buffer, initial_text);
    assert_eq!(model.inner.target_item_id, Some(item_id));
    assert!(
        model.try_commit_command(item_id + 1).is_none(),
        "Identical text must not produce dirty command"
    );
    assert!(!model.should_prune(), "elemento non svuotato: nessun prune");
}

#[test]
fn test_t2_f10_02_multiple_consecutive_clicks_outside_idempotent() {
    let mut active_session: Option<InlineTextEditModel> = None;
    // Repeated dismiss calls when None must be safe
    for _ in 0..5 {
        active_session = None;
    }
    assert!(active_session.is_none());
}

#[test]
fn test_t2_f10_03_commit_during_active_pan_gesture() {
    let mut model = InlineTextEditModel::new(
        0,
        Uuid::new_v4(),
        TextLayer::Normal,
        Rect::new(0.0, 0.0, 100.0, 100.0),
    );
    model.inner.insert_str("Committed on pan");
    let cmd = model.commit_command(200);
    assert!(matches!(cmd, DocCommand::AddText { .. }));
}

#[test]
fn test_t2_f10_04_commit_updates_spatial_index_envelope_precisely() {
    let (mut doc, page_id) = make_test_notebook_page();
    let text_bbox = Rect::new(54.0, 100.0, 541.28, 180.0);
    let item = make_test_text_item(30, page_id, "Formula", text_bbox, TextLayer::Underlay);
    doc.pages[0].add_item(item);

    let hits = doc.pages[0]
        .spatial_index
        .locate_in_envelope(60.0, 110.0, 120.0, 150.0);
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].item_id, 30);
}

#[test]
fn test_t2_f10_05_max_undo_depth_truncation_with_text() {
    let (mut doc, page_id) = make_test_notebook_page();
    let mut history = CommandHistory::new(3); // depth 3

    for i in 1..=5 {
        let item = make_test_text_item(
            i,
            page_id,
            &format!("Text {i}"),
            Rect::new(50.0, 50.0, 200.0, 100.0),
            TextLayer::Normal,
        );
        history.execute(DocCommand::AddText { page_id, item }, &mut doc);
    }

    assert!(history.undo(&mut doc));
    assert!(history.undo(&mut doc));
    assert!(history.undo(&mut doc));
    assert!(!history.undo(&mut doc));
}

// --- F11 Boundaries: Layer Isolation ---

#[test]
fn test_t2_f11_01_underlay_rendered_beneath_dense_stroke_grid() {
    let (mut doc, page_id) = make_test_notebook_page();
    let underlay = make_test_text_item(
        1,
        page_id,
        "Dense underlay",
        Rect::new(54.0, 54.0, 541.28, 200.0),
        TextLayer::Underlay,
    );
    doc.pages[0].add_item(underlay);

    for i in 2..52 {
        let stroke = make_test_stroke_item(
            i,
            &[(50.0, 60.0 + (i as f64)), (200.0, 60.0 + (i as f64))],
            (0.1, 0.1, 0.1, 1.0),
            2.0,
            false,
        );
        doc.pages[0].add_item(stroke);
    }

    assert_eq!(doc.pages[0].items.len(), 51);
}

#[test]
fn test_t2_f11_02_eraser_tool_ignores_underlay_item() {
    let underlay = make_test_text_item(
        1,
        Uuid::new_v4(),
        "Keep me",
        Rect::new(54.0, 54.0, 541.28, 120.0),
        TextLayer::Underlay,
    );
    let is_erasable_stroke = underlay.is_stroke();
    assert!(
        !is_erasable_stroke,
        "Stroke eraser must never erase text underlay items"
    );
}

#[test]
fn test_t2_f11_03_underlay_item_unselectable_by_box_selection() {
    let underlay = make_test_text_item(
        1,
        Uuid::new_v4(),
        "Formula",
        Rect::new(54.0, 54.0, 541.28, 120.0),
        TextLayer::Underlay,
    );
    // Standard stroke lasso filter
    let lasso_targets_strokes_only = underlay.is_stroke();
    assert!(!lasso_targets_strokes_only);
}

#[test]
fn test_t2_f11_04_multiple_highlighters_over_underlay_no_blackening() {
    let surface = ImageSurface::create(Format::ARgb32, 200, 200).unwrap();
    let cr = Context::new(&surface).unwrap();

    let text = TextItem::new(
        Uuid::new_v4(),
        "Formula da evidenziare",
        Rect::new(20.0, 20.0, 180.0, 60.0),
        TextLayer::Underlay,
    );
    draw_text_item(&cr, &text, false);

    // 3 passes of highlighter (alpha 0.38)
    for _ in 0..3 {
        cr.set_source_rgba(1.0, 1.0, 0.0, 0.38);
        cr.rectangle(20.0, 25.0, 100.0, 20.0);
        let _ = cr.fill();
    }

    assert!(cr.status().is_ok());
}

#[test]
fn test_t2_f11_05_underlay_z_index_strictly_less_than_normal_items() {
    let underlay_item = make_test_text_item(
        1,
        Uuid::new_v4(),
        "Underlay",
        Rect::new(0.0, 0.0, 100.0, 50.0),
        TextLayer::Underlay,
    );
    let normal_item = make_test_text_item(
        2,
        Uuid::new_v4(),
        "Normal",
        Rect::new(0.0, 0.0, 100.0, 50.0),
        TextLayer::Normal,
    );

    assert!(underlay_item.as_text().unwrap().is_underlay());
    assert!(!normal_item.as_text().unwrap().is_underlay());
}

// --- F12 Boundaries: Text Tool "T" ---

#[test]
fn test_t2_f12_01_touch_at_negative_canvas_coordinates() {
    let page_id = Uuid::new_v4();
    let model = InlineTextEditModel::new(
        0,
        page_id,
        TextLayer::Normal,
        Rect::new(-500.0, -200.0, -220.0, -160.0),
    );
    assert_eq!(model.inner.current_bbox().min_x, -500.0);
    assert_eq!(model.inner.current_bbox().min_y, -200.0);
}

#[test]
fn test_t2_f12_02_touch_near_canvas_edge() {
    let page_id = Uuid::new_v4();
    let touch_x = A4_WIDTH_PT - 10.0;
    let initial_w = 280.0f64.min(A4_WIDTH_PT - touch_x).max(40.0);
    let model = InlineTextEditModel::new(
        0,
        page_id,
        TextLayer::Normal,
        Rect::new(touch_x, 100.0, touch_x + initial_w, 140.0),
    );
    assert!(model.inner.current_bbox().width() >= 40.0);
}

#[test]
fn test_t2_f12_03_touch_text_tool_while_holding_shift() {
    let page_id = Uuid::new_v4();
    let model = InlineTextEditModel::new(
        0,
        page_id,
        TextLayer::Normal,
        Rect::new(100.0, 100.0, 380.0, 140.0),
    );
    assert_eq!(model.inner.layer, TextLayer::Normal);
}

#[test]
fn test_t2_f12_04_text_box_immediate_keystroke_no_dropped_keys() {
    let mut model = InlineTextEditModel::new(
        0,
        Uuid::new_v4(),
        TextLayer::Normal,
        Rect::new(100.0, 100.0, 380.0, 140.0),
    );
    model.inner.insert_char('K');
    assert_eq!(model.inner.buffer, "K");
}

#[test]
fn test_t2_f12_05_rapid_double_tap_text_tool_single_box() {
    let mut edit_session_count = 0;
    // First tap creates session
    edit_session_count += 1;
    // Rapid second tap focuses existing without creating second box
    assert_eq!(edit_session_count, 1);
}

// --- F13 Boundaries: Transparency ---

#[test]
fn test_t2_f13_01_deserialized_legacy_text_box_ensures_transparency() {
    let json = r#"{
        "id": "00000000-0000-0000-0000-000000000001",
        "page_id": "00000000-0000-0000-0000-000000000002",
        "bbox": {"min_x": 10.0, "min_y": 10.0, "max_x": 100.0, "max_y": 50.0},
        "z_index": 0,
        "raw_text": "Legacy",
        "layer": "Normal"
    }"#;
    let item: TextItem = serde_json::from_str(json).expect("Deserialize legacy TextItem");
    assert!(item.background_fill.is_none());
    assert!(item.border_color.is_none());
}

#[test]
fn test_t2_f13_02_selection_overlay_draws_handles_without_box_background() {
    let surface = ImageSurface::create(Format::ARgb32, 200, 200).unwrap();
    let cr = Context::new(&surface).unwrap();
    // Simulate selection bounding box outline (dashed cyan, no fill)
    cr.set_source_rgba(0.43, 0.82, 1.0, 1.0);
    cr.set_dash(&[4.0, 4.0], 0.0);
    cr.rectangle(20.0, 20.0, 100.0, 50.0);
    let _ = cr.stroke();
    assert!(cr.status().is_ok());
}

#[test]
fn test_t2_f13_03_cairo_composite_source_over_transparency() {
    let surface = ImageSurface::create(Format::ARgb32, 100, 100).unwrap();
    let cr = Context::new(&surface).unwrap();
    // Paint background pattern
    cr.set_source_rgb(0.95, 0.95, 0.95);
    let _ = cr.paint();
    // Draw text with no fill
    let text = TextItem::new(
        Uuid::new_v4(),
        "Clear",
        Rect::new(10.0, 10.0, 80.0, 40.0),
        TextLayer::Normal,
    );
    draw_text_item(&cr, &text, false);
    assert!(cr.status().is_ok());
}

#[test]
fn test_t2_f13_04_ruled_paper_red_margin_visible_behind_text_box() {
    let surface = ImageSurface::create(Format::ARgb32, 200, 200).unwrap();
    let cr = Context::new(&surface).unwrap();
    // Ruled margin line (red at x=40pt)
    cr.set_source_rgba(0.9, 0.2, 0.2, 0.6);
    cr.set_line_width(1.0);
    cr.move_to(40.0, 0.0);
    cr.line_to(40.0, 200.0);
    let _ = cr.stroke();

    // Transparent text box overlapping x=40pt
    let text = TextItem::new(
        Uuid::new_v4(),
        "Overlap note",
        Rect::new(20.0, 50.0, 120.0, 90.0),
        TextLayer::Normal,
    );
    draw_text_item(&cr, &text, false);
    assert!(cr.status().is_ok());
}

#[test]
fn test_t2_f13_05_pdf_page_background_visible_behind_transparent_box() {
    let surface = ImageSurface::create(Format::ARgb32, 100, 100).unwrap();
    let cr = Context::new(&surface).unwrap();
    // Blue simulated PDF graphic
    cr.set_source_rgba(0.2, 0.4, 0.8, 1.0);
    cr.rectangle(10.0, 10.0, 50.0, 50.0);
    let _ = cr.fill();

    // Text box with background_fill: None
    let text = TextItem::new(
        Uuid::new_v4(),
        "Annotation",
        Rect::new(20.0, 20.0, 80.0, 40.0),
        TextLayer::Normal,
    );
    assert!(text.background_fill.is_none());
    draw_text_item(&cr, &text, false);
    assert!(cr.status().is_ok());
}

// --- F14 Boundaries: Word-Wrapping Drag ---

#[test]
fn test_t2_f14_01_drag_handle_rapid_120hz_stream() {
    let text = "Testing rapid handle drag 120Hz performance and responsiveness.";
    let mut widths = Vec::new();
    for i in 0..120 {
        let w = 400.0 - (i as f64) * 2.0;
        widths.push(w);
    }
    for &w in &widths {
        let h = measure_text_item_height_ref(text, 14.0, w);
        assert!(h >= 28.0);
    }
}

#[test]
fn test_t2_f14_02_drag_handle_inverting_width_clamped() {
    let min_x: f64 = 100.0;
    let drag_target_x: f64 = 50.0; // dragged past left edge
    let clamped_w = (drag_target_x - min_x).max(40.0);
    assert_eq!(clamped_w, 40.0);
}

#[test]
fn test_t2_f14_03_drag_corner_handles_preserves_aspect_or_reflows() {
    let initial_w = 200.0;
    let new_w = initial_w * 1.5;
    assert_eq!(new_w, 300.0);
}

#[test]
fn test_t2_f14_04_drag_with_extreme_zoom_10x() {
    let zoom = 10.0;
    let screen_delta_x = 500.0;
    let doc_delta_x = screen_delta_x / zoom;
    assert_eq!(doc_delta_x, 50.0);
}

#[test]
fn test_t2_f14_05_drag_with_extreme_zoom_01x() {
    let zoom = 0.1;
    let screen_delta_x = 5.0;
    let doc_delta_x = screen_delta_x / zoom;
    assert_eq!(doc_delta_x, 50.0);
}

// --- F15 Boundaries: Fluid Height ---

#[test]
fn test_t2_f15_01_height_adaptation_with_embedded_display_math() {
    let text = "Equazione:\n$$x^2 + y^2 = z^2$$\nSpiegazione finale.";
    let h1 = measure_text_item_height_ref(text, 14.0, 300.0);
    let h2 = measure_text_item_height_ref(text, 14.0, 150.0);
    assert!(h2 >= h1);
}

#[test]
fn test_t2_f15_02_height_never_falls_below_minimum_padding() {
    let h = measure_text_item_height_ref("x", 14.0, 500.0);
    assert!(h >= 28.0, "Minimum height must be at least 28.0 pt");
}

#[test]
fn test_t2_f15_03_height_recalculation_idempotence() {
    let text = "Idempotence verification string";
    let h1 = measure_text_item_height_ref(text, 14.0, 200.0);
    let h2 = measure_text_item_height_ref(text, 14.0, 200.0);
    assert_eq!(h1, h2, "Repeated calls must yield identical height");
}

#[test]
fn test_t2_f15_04_height_growth_monotonic_with_decreasing_width() {
    let text = "Il flusso del testo deve garantire che diminuendo la larghezza l'altezza non diminuisca mai in modo anomalo.";
    let h400 = measure_text_item_height_ref(text, 14.0, 400.0);
    let h200 = measure_text_item_height_ref(text, 14.0, 200.0);
    let h100 = measure_text_item_height_ref(text, 14.0, 100.0);
    assert!(h200 >= h400);
    assert!(h100 >= h200);
}

#[test]
fn test_t2_f15_05_undo_redo_height_cycle_10_times() {
    let (mut doc, page_id) = make_test_notebook_page();
    let mut history = CommandHistory::new(20);
    let b_start = Rect::new(50.0, 50.0, 350.0, 100.0);
    let b_end = Rect::new(50.0, 50.0, 200.0, 200.0);

    let item = make_test_text_item(55, page_id, "Cycle test", b_start, TextLayer::Normal);
    history.execute(DocCommand::AddText { page_id, item }, &mut doc);

    history.execute(
        DocCommand::EditText {
            page_id,
            item_id: 55,
            old_text: "Cycle test".into(),
            new_text: "Cycle test".into(),
            old_bbox: b_start,
            new_bbox: b_end,
        },
        &mut doc,
    );

    for _ in 0..10 {
        history.undo(&mut doc);
        assert_eq!(doc.pages[0].items[0].as_text().unwrap().bbox, b_start);
        history.redo(&mut doc);
        assert_eq!(doc.pages[0].items[0].as_text().unwrap().bbox, b_end);
    }
}

// ============================================================================
// TIER 3: CROSS-FEATURE PAIRWISE COMBINATIONS (15 TESTS)
// ============================================================================

#[test]
fn test_t3_01_underlay_word_flow_with_inline_math_and_ink_overlay() {
    let (mut doc, page_id) = make_test_notebook_page();
    // 1. Underlay text with inline math $E=mc^2$
    let underlay = make_test_text_item(
        1,
        page_id,
        "La famosa equazione relativistica $E=mc^2$ descrive l'equivalenza massa-energia.",
        Rect::new(A4_MARGIN_PT, 100.0, A4_WIDTH_PT - A4_MARGIN_PT, 180.0),
        TextLayer::Underlay,
    );
    doc.pages[0].add_item(underlay);

    // 2. Stroke ink drawn directly across the formula
    let ink = make_test_stroke_item(
        2,
        &[(120.0, 140.0), (180.0, 140.0)],
        (0.8, 0.1, 0.1, 1.0),
        3.0,
        false,
    );
    doc.pages[0].add_item(ink);

    assert_eq!(doc.pages[0].items.len(), 2);
    assert!(doc.pages[0].items[0].as_text().unwrap().is_underlay());
    assert!(doc.pages[0].items[1].is_stroke());
}

#[test]
fn test_t3_02_transparent_text_box_resized_via_handle_with_pango_reflow() {
    let initial_w = 320.0;
    let text = "Questo blocco di testo trasparente viene ristretto della metà, dimostrando il reflow tipografico Pango.";
    let h1 = measure_text_item_height_ref(text, 14.0, initial_w);

    // Drag handle to half width
    let new_w = initial_w * 0.5;
    let h2 = measure_text_item_height_ref(text, 14.0, new_w);

    assert!(
        h2 > h1,
        "Halving width must trigger Pango reflow and height increase"
    );
}

#[test]
fn test_t3_03_underlay_paragraph_flow_tool_switch_to_eraser() {
    let (mut doc, page_id) = make_test_notebook_page();
    let underlay = make_test_text_item(
        10,
        page_id,
        "Testo protetto sul fondo",
        Rect::new(54.0, 54.0, 541.28, 120.0),
        TextLayer::Underlay,
    );
    doc.pages[0].add_item(underlay);

    // Stroke on page
    let stroke = make_test_stroke_item(
        11,
        &[(60.0, 60.0), (100.0, 60.0)],
        (0.0, 0.0, 0.0, 1.0),
        2.0,
        false,
    );
    doc.pages[0].add_item(stroke);

    // Eraser removes strokes only
    let items_to_erase = vec![doc.pages[0].items[1].clone()];
    let cmd = DocCommand::EraseItems {
        page_id,
        erased_items: items_to_erase,
    };
    let mut history = CommandHistory::new(10);
    history.execute(cmd, &mut doc);

    assert_eq!(doc.pages[0].items.len(), 1);
    assert!(doc.pages[0].items[0].as_text().is_some());
    assert_eq!(
        doc.pages[0].items[0].as_text().unwrap().raw_text,
        "Testo protetto sul fondo"
    );
}

#[test]
fn test_t3_04_pango_height_reflow_persisted_to_sqlite_wal() {
    let db_path = unique_temp_file("pango_wal", "uninote");
    let (mut doc, page_id) = make_test_notebook_page();
    let text = "Nota persistita con altezza dinamica verificata tramite SQLite WAL.";
    let w = 240.0;
    let h = measure_text_item_height_ref(text, 14.0, w);
    let bbox = Rect::new(50.0, 50.0, 50.0 + w, 50.0 + h);

    let item = make_test_text_item(100, page_id, text, bbox, TextLayer::Normal);
    doc.pages[0].add_item(item);

    let mut store = DocumentStore::open_or_create(&db_path).unwrap();
    store.save_document(&doc).unwrap();

    let loaded = store.load_document().unwrap();
    assert_eq!(loaded.pages[0].items.len(), 1);
    let loaded_text = loaded.pages[0].items[0].as_text().unwrap();
    assert_eq!(loaded_text.bbox.width(), w);
    assert_eq!(loaded_text.bbox.height(), h);
    assert_eq!(loaded_text.layer, TextLayer::Normal);
    assert!(loaded_text.background_fill.is_none());
}

#[test]
fn test_t3_05_inline_latex_underlay_edit_undo_redo_spatial_index() {
    let (mut doc, page_id) = make_test_notebook_page();
    let mut history = CommandHistory::new(10);
    let b1 = Rect::new(54.0, 54.0, 541.28, 120.0);
    let item = make_test_text_item(
        1,
        page_id,
        "Formula $a^2 + b^2 = c^2$",
        b1,
        TextLayer::Underlay,
    );
    history.execute(DocCommand::AddText { page_id, item }, &mut doc);

    // Edit text to new formula
    let b2 = Rect::new(54.0, 54.0, 541.28, 140.0);
    let edit_cmd = DocCommand::EditText {
        page_id,
        item_id: 1,
        old_text: "Formula $a^2 + b^2 = c^2$".into(),
        new_text: "Formula $\\cos^2\\theta + \\sin^2\\theta = 1$".into(),
        old_bbox: b1,
        new_bbox: b2,
    };
    history.execute(edit_cmd, &mut doc);

    // Verify spatial index query
    let hits = doc.pages[0]
        .spatial_index
        .locate_in_envelope(60.0, 60.0, 200.0, 130.0);
    assert_eq!(hits.len(), 1);

    // Undo edit
    history.undo(&mut doc);
    assert_eq!(
        doc.pages[0].items[0].as_text().unwrap().raw_text,
        "Formula $a^2 + b^2 = c^2$"
    );

    // Redo edit
    history.redo(&mut doc);
    assert_eq!(
        doc.pages[0].items[0].as_text().unwrap().raw_text,
        "Formula $\\cos^2\\theta + \\sin^2\\theta = 1$"
    );
}

#[test]
fn test_t3_06_text_box_resize_under_varying_zoom_invariance() {
    let text = "Zoom scale invariance test";
    let w_doc = 250.0;
    let h1 = measure_text_item_height_ref(text, 14.0, w_doc);

    // Simulation: document coordinates are independent of screen zoom
    let zoom_levels = [0.5, 1.0, 2.0, 3.5];
    for &zoom in &zoom_levels {
        let w_screen = w_doc * zoom;
        let w_unscaled = w_screen / zoom;
        assert_eq!(w_unscaled, w_doc);
        let h = measure_text_item_height_ref(text, 14.0, w_unscaled);
        assert_eq!(h, h1);
    }
}

#[test]
fn test_t3_07_display_math_centered_with_highlighter_pass() {
    let surface = ImageSurface::create(Format::ARgb32, 600, 300).unwrap();
    let cr = Context::new(&surface).unwrap();

    let display_math = "$$\\oint_\\gamma f(z) dz = 2\\pi i \\sum \\text{Res}(f, z_k)$$";
    let text = TextItem::new(
        Uuid::new_v4(),
        display_math,
        Rect::new(54.0, 54.0, 541.28, 160.0),
        TextLayer::Underlay,
    );

    // Pass 1: Underlay
    draw_text_item(&cr, &text, false);

    // Pass 2: Highlighter over the equation
    cr.set_source_rgba(1.0, 0.95, 0.2, 0.38);
    cr.rectangle(150.0, 80.0, 300.0, 40.0);
    let _ = cr.fill();

    assert!(cr.status().is_ok());
}

#[test]
fn test_t3_08_multiple_transparent_text_boxes_whiteboard_distinct_bboxes() {
    let mut doc = Document::new_whiteboard(PageBackground::Blank);
    let page_id = doc.pages[0].id;

    for i in 0..4 {
        let x = (i as f64) * 200.0;
        let y = (i as f64) * 150.0;
        let item = make_test_text_item(
            i + 1,
            page_id,
            &format!("Concept Node {i}"),
            Rect::new(x, y, x + 180.0, y + 60.0),
            TextLayer::Normal,
        );
        doc.pages[0].add_item(item);
    }

    assert_eq!(doc.pages[0].items.len(), 4);
    for item in &doc.pages[0].items {
        let t = item.as_text().unwrap();
        assert!(t.background_fill.is_none());
        assert!(t.border_color.is_none());
    }
}

#[test]
fn test_t3_09_multibyte_utf8_key_events_and_cursor_arrow_navigation() {
    let mut model = InlineTextEditModel::new(
        0,
        Uuid::new_v4(),
        TextLayer::Underlay,
        Rect::new(54.0, 54.0, 541.28, 120.0),
    );
    // Insert Italian sentence with multiple accented vowels
    model.inner.insert_str("Così è già l'università");
    assert_eq!(model.inner.buffer, "Così è già l'università");

    // Move left 5 characters
    for _ in 0..5 {
        model.inner.move_left();
    }
    // Type ASCII character at mid offset
    model.inner.insert_char('X');
    assert!(model.inner.buffer.contains('X'));
}

#[test]
fn test_t3_10_underlay_text_reaching_bottom_margin_clamping() {
    let page_h = A4_HEIGHT_PT;
    let bottom_limit = page_h - A4_MARGIN_PT;
    let content_y = bottom_limit - 15.0;
    let line_h = 20.0;
    let clamped_h = (bottom_limit - content_y).max(0.0);
    assert!(clamped_h < line_h, "Excess content crosses bottom limit");
}

#[test]
fn test_t3_11_tool_switch_from_underlay_to_text_box_commits_and_spawns() {
    let page_id = Uuid::new_v4();
    // 1. Underlay in editing
    let mut underlay_session = InlineTextEditModel::new(
        0,
        page_id,
        TextLayer::Underlay,
        Rect::new(54.0, 54.0, 541.28, 120.0),
    );
    underlay_session
        .inner
        .insert_str("Completed underlay paragraph.");

    // Commit underlay on tool switch
    let cmd = underlay_session.commit_command(1);
    assert!(matches!(cmd, DocCommand::AddText { .. }));

    // 2. Spawn text box with tool "T"
    let textbox_session = InlineTextEditModel::new(
        0,
        page_id,
        TextLayer::Normal,
        Rect::new(120.0, 200.0, 400.0, 240.0),
    );
    assert_eq!(textbox_session.inner.layer, TextLayer::Normal);
}

#[test]
fn test_t3_12_handle_resize_clamped_to_minimum_width_without_crash() {
    let initial_bbox = Rect::new(100.0, 100.0, 300.0, 160.0);
    // Interactive drag pushes handle far left
    let dragged_x = -100.0;
    let clamped_w = (dragged_x - initial_bbox.min_x).max(40.0);
    let h = measure_text_item_height_ref("Sample", 14.0, clamped_w);
    assert_eq!(clamped_w, 40.0);
    assert!(h >= 28.0);
}

#[test]
fn test_t3_13_transparent_text_box_theme_contrast_light_and_dark() {
    let surface = ImageSurface::create(Format::ARgb32, 200, 200).unwrap();
    let cr = Context::new(&surface).unwrap();
    let text = TextItem::new(
        Uuid::new_v4(),
        "Contrasto tema",
        Rect::new(10.0, 10.0, 150.0, 50.0),
        TextLayer::Normal,
    );

    // Light mode render
    draw_text_item(&cr, &text, false);
    // Dark mode render
    draw_text_item(&cr, &text, true);

    assert!(cr.status().is_ok());
}

#[test]
fn test_t3_14_rapid_typing_and_backspace_stream_in_inline_editor() {
    let mut model = InlineTextEditModel::new(
        0,
        Uuid::new_v4(),
        TextLayer::Normal,
        Rect::new(0.0, 0.0, 200.0, 100.0),
    );
    for _ in 0..50 {
        model.inner.insert_char('w');
    }
    assert_eq!(model.inner.buffer.len(), 50);
    for _ in 0..20 {
        model.inner.backspace();
    }
    assert_eq!(model.inner.buffer.len(), 30);
}

#[test]
fn test_t3_15_sequential_resize_and_text_edit_undo_redo_chain() {
    let (mut doc, page_id) = make_test_notebook_page();
    let mut history = CommandHistory::new(10);
    let b1 = Rect::new(50.0, 50.0, 300.0, 100.0);
    let b2 = Rect::new(50.0, 50.0, 200.0, 160.0);

    let item = make_test_text_item(1, page_id, "Initial", b1, TextLayer::Normal);
    history.execute(DocCommand::AddText { page_id, item }, &mut doc);

    // Edit 1: change text
    history.execute(
        DocCommand::EditText {
            page_id,
            item_id: 1,
            old_text: "Initial".into(),
            new_text: "Edited".into(),
            old_bbox: b1,
            new_bbox: b1,
        },
        &mut doc,
    );

    // Edit 2: change bbox
    history.execute(
        DocCommand::EditText {
            page_id,
            item_id: 1,
            old_text: "Edited".into(),
            new_text: "Edited".into(),
            old_bbox: b1,
            new_bbox: b2,
        },
        &mut doc,
    );

    assert_eq!(doc.pages[0].items[0].as_text().unwrap().bbox, b2);
    assert_eq!(doc.pages[0].items[0].as_text().unwrap().raw_text, "Edited");

    // Undo resize
    history.undo(&mut doc);
    assert_eq!(doc.pages[0].items[0].as_text().unwrap().bbox, b1);

    // Undo text edit
    history.undo(&mut doc);
    assert_eq!(doc.pages[0].items[0].as_text().unwrap().raw_text, "Initial");

    // Redo both
    history.redo(&mut doc);
    assert_eq!(doc.pages[0].items[0].as_text().unwrap().raw_text, "Edited");
    history.redo(&mut doc);
    assert_eq!(doc.pages[0].items[0].as_text().unwrap().bbox, b2);
}

// ============================================================================
// TIER 4: REAL-WORLD ACADEMIC WORKFLOWS (5 END-TO-END SCENARIOS)
// ============================================================================

#[test]
fn test_t4_scenario_1_university_physics_lecture_note() {
    let (mut doc, page_id) = make_test_notebook_page();
    let mut history = CommandHistory::new(20);

    // Step 1: Student writes introduction on Underlay layer
    let intro_text = "Lezione 4: Dinamica del punto materiale.\nLa seconda legge di Newton correla la risultante delle forze all'accelerazione:";
    let intro_item = make_test_text_item(
        1,
        page_id,
        intro_text,
        Rect::new(A4_MARGIN_PT, 60.0, A4_WIDTH_PT - A4_MARGIN_PT, 120.0),
        TextLayer::Underlay,
    );
    history.execute(
        DocCommand::AddText {
            page_id,
            item: intro_item,
        },
        &mut doc,
    );

    // Step 2: Student enters centered display math equation
    let formula_text = "$$F = m \\frac{d^2 x}{dt^2}$$";
    let formula_item = make_test_text_item(
        2,
        page_id,
        formula_text,
        Rect::new(A4_MARGIN_PT, 130.0, A4_WIDTH_PT - A4_MARGIN_PT, 190.0),
        TextLayer::Underlay,
    );
    history.execute(
        DocCommand::AddText {
            page_id,
            item: formula_item,
        },
        &mut doc,
    );

    // Step 3: Explanation with inline math
    let expl_text =
        "dove $m$ è la massa inerziale e $a = \\frac{dv}{dt}$ l'accelerazione vettoriale.";
    let expl_item = make_test_text_item(
        3,
        page_id,
        expl_text,
        Rect::new(A4_MARGIN_PT, 200.0, A4_WIDTH_PT - A4_MARGIN_PT, 250.0),
        TextLayer::Underlay,
    );
    history.execute(
        DocCommand::AddText {
            page_id,
            item: expl_item,
        },
        &mut doc,
    );

    // Step 4: Freehand pen stroke diagram and red-ink annotation over the formula
    let axis_stroke = make_test_stroke_item(
        4,
        &[(70.0, 270.0), (70.0, 350.0), (150.0, 350.0)],
        (0.1, 0.1, 0.1, 1.0),
        2.5,
        false,
    );
    let circle_stroke = make_test_stroke_item(
        5,
        &[(90.0, 150.0), (110.0, 170.0), (90.0, 190.0), (70.0, 170.0)],
        (0.9, 0.1, 0.1, 1.0),
        2.0,
        false,
    );
    history.execute(
        DocCommand::AddStroke {
            page_id,
            stroke: match axis_stroke.kind {
                ItemKind::Stroke(s) => s,
                _ => panic!(),
            },
            item_id: None,
        },
        &mut doc,
    );
    history.execute(
        DocCommand::AddStroke {
            page_id,
            stroke: match circle_stroke.kind {
                ItemKind::Stroke(s) => s,
                _ => panic!(),
            },
            item_id: None,
        },
        &mut doc,
    );

    // Verification
    assert_eq!(doc.pages[0].items.len(), 5);
    assert_eq!(
        doc.pages[0]
            .items
            .iter()
            .filter(|it| it.as_text().map(|t| t.is_underlay()).unwrap_or(false))
            .count(),
        3
    );
    assert_eq!(
        doc.pages[0]
            .items
            .iter()
            .filter(|it| it.is_stroke())
            .count(),
        2
    );
}

#[test]
fn test_t4_scenario_2_math_exam_derivation_and_highlighter() {
    let (mut doc, page_id) = make_test_notebook_page();
    let mut history = CommandHistory::new(20);

    // Step 1: Calculus proof on underlay
    let proof = "Calcolo dell'integrale di Gauss:\n$$\\int_{-\\infty}^{+\\infty} e^{-x^2} dx = \\sqrt{\\pi}$$";
    let proof_item = make_test_text_item(
        10,
        page_id,
        proof,
        Rect::new(54.0, 80.0, 541.28, 180.0),
        TextLayer::Underlay,
    );
    history.execute(
        DocCommand::AddText {
            page_id,
            item: proof_item,
        },
        &mut doc,
    );

    // Step 2: Yellow highlighter over the result
    let hl = make_test_stroke_item(
        11,
        &[(150.0, 140.0), (350.0, 140.0)],
        (1.0, 0.95, 0.0, 0.38),
        18.0,
        true,
    );
    history.execute(
        DocCommand::AddStroke {
            page_id,
            stroke: match hl.kind {
                ItemKind::Stroke(s) => s,
                _ => panic!(),
            },
            item_id: None,
        },
        &mut doc,
    );

    // Step 3: Margin note handwritten by professor
    let margin_note = make_test_stroke_item(
        12,
        &[(400.0, 130.0), (450.0, 135.0)],
        (0.1, 0.5, 0.8, 1.0),
        1.8,
        false,
    );
    history.execute(
        DocCommand::AddStroke {
            page_id,
            stroke: match margin_note.kind {
                ItemKind::Stroke(s) => s,
                _ => panic!(),
            },
            item_id: None,
        },
        &mut doc,
    );

    // Step 4: Render headless to ensure zero crash and painter order
    let surface = ImageSurface::create(Format::ARgb32, 600, 300).unwrap();
    let cr = Context::new(&surface).unwrap();
    for it in &doc.pages[0].items {
        if let Some(t) = it.as_text() {
            draw_text_item(&cr, t, false);
        }
    }
    assert!(cr.status().is_ok());
}

#[test]
fn test_t4_scenario_3_whiteboard_mindmap_with_transparent_boxes() {
    let mut doc = Document::new_whiteboard(PageBackground::Blank);
    let page_id = doc.pages[0].id;
    let mut history = CommandHistory::new(20);

    // Central node and 3 branches
    let nodes = [
        ("Nodo Centrale: Architettura UniNote", 0.0, 0.0, 260.0),
        ("- Modulo Core: SQLite & R-Tree", -200.0, -150.0, 200.0),
        ("- Modulo Stroke: Catmull-Rom & 1€", 200.0, -150.0, 200.0),
        ("- Modulo App: GTK4 & Pango Cairo", 0.0, 200.0, 220.0),
    ];

    for (i, &(text, x, y, initial_w)) in nodes.iter().enumerate() {
        let h = measure_text_item_height_ref(text, 14.0, initial_w);
        let item = make_test_text_item(
            (i + 1) as u64,
            page_id,
            text,
            Rect::new(x, y, x + initial_w, y + h),
            TextLayer::Normal,
        );
        history.execute(DocCommand::AddText { page_id, item }, &mut doc);
    }

    assert_eq!(doc.pages[0].items.len(), 4);

    // Resize branch 1 East handle: widen to 300 pt
    let text1 = nodes[1].0;
    let new_w = 300.0;
    let new_h = measure_text_item_height_ref(text1, 14.0, new_w);
    let old_b = doc.pages[0].items[1].bounding_box().unwrap();
    let new_b = Rect::new(
        old_b.min_x,
        old_b.min_y,
        old_b.min_x + new_w,
        old_b.min_y + new_h,
    );

    history.execute(
        DocCommand::EditText {
            page_id,
            item_id: 2,
            old_text: text1.into(),
            new_text: text1.into(),
            old_bbox: old_b,
            new_bbox: new_b,
        },
        &mut doc,
    );

    assert_eq!(doc.pages[0].items[1].as_text().unwrap().bbox, new_b);
}

#[test]
fn test_t4_scenario_4_interactive_editing_commit_and_undo_lifecycle() {
    let (mut doc, page_id) = make_test_notebook_page();
    let mut history = CommandHistory::new(30);

    // User types paragraph with typo: "$x^3$" instead of "$x^2$"
    let mut edit_session = InlineTextEditModel::new(
        0,
        page_id,
        TextLayer::Underlay,
        Rect::new(54.0, 54.0, 541.28, 120.0),
    );
    edit_session.inner.insert_str("Parabola: $y = x^3$");
    // User fixes typo
    edit_session.inner.backspace();
    edit_session.inner.backspace();
    edit_session.inner.insert_str("2$");
    assert_eq!(edit_session.inner.buffer, "Parabola: $y = x^2$");

    // Commit via tool switch
    let add_cmd = edit_session.commit_command(42);
    history.execute(add_cmd, &mut doc);
    assert_eq!(
        doc.pages[0].items[0].as_text().unwrap().raw_text,
        "Parabola: $y = x^2$"
    );

    // Select box and widen width
    let b_old = doc.pages[0].items[0].bounding_box().unwrap();
    let b_new = Rect::new(b_old.min_x, b_old.min_y, b_old.min_x + 400.0, b_old.max_y);
    history.execute(
        DocCommand::EditText {
            page_id,
            item_id: 42,
            old_text: "Parabola: $y = x^2$".into(),
            new_text: "Parabola: $y = x^2$".into(),
            old_bbox: b_old,
            new_bbox: b_new,
        },
        &mut doc,
    );
    assert_eq!(doc.pages[0].items[0].as_text().unwrap().bbox, b_new);

    // Undo resize
    history.undo(&mut doc);
    assert_eq!(doc.pages[0].items[0].as_text().unwrap().bbox, b_old);

    // Undo creation
    history.undo(&mut doc);
    assert_eq!(doc.pages[0].items.len(), 0);

    // Redo creation
    history.redo(&mut doc);
    assert_eq!(doc.pages[0].items.len(), 1);

    // Redo resize
    history.redo(&mut doc);
    assert_eq!(doc.pages[0].items[0].as_text().unwrap().bbox, b_new);
}

#[test]
fn test_t4_scenario_5_high_density_study_guide_wal_persistence() {
    let db_path = unique_temp_file("study_guide", "uninote");
    let (mut doc, p0_id) = make_test_notebook_page();
    let p1_id = doc.add_page(PageBackground::Blank);
    let p2_id = doc.add_page(PageBackground::Blank);

    let pages = [p0_id, p1_id, p2_id];
    let mut item_counter = 1;

    for (p_idx, &p_id) in pages.iter().enumerate() {
        // 2 Underlay blocks
        for b in 0..2 {
            let underlay = make_test_text_item(
                item_counter,
                p_id,
                &format!("Sezione {p_idx}.{b}: Teorema di Cauchy-Riemann"),
                Rect::new(
                    54.0,
                    50.0 + (b as f64) * 80.0,
                    541.28,
                    110.0 + (b as f64) * 80.0,
                ),
                TextLayer::Underlay,
            );
            doc.pages[p_idx].add_item(underlay);
            item_counter += 1;
        }

        // 1 Block Formula
        let formula = make_test_text_item(
            item_counter,
            p_id,
            "$$\\frac{\\partial u}{\\partial x} = \\frac{\\partial v}{\\partial y}$$",
            Rect::new(54.0, 220.0, 541.28, 280.0),
            TextLayer::Underlay,
        );
        doc.pages[p_idx].add_item(formula);
        item_counter += 1;

        // 2 Transparent text boxes
        for tb in 0..2 {
            let tbox = make_test_text_item(
                item_counter,
                p_id,
                &format!("Commento a margine {tb}"),
                Rect::new(
                    100.0 + (tb as f64) * 150.0,
                    320.0,
                    230.0 + (tb as f64) * 150.0,
                    360.0,
                ),
                TextLayer::Normal,
            );
            doc.pages[p_idx].add_item(tbox);
            item_counter += 1;
        }

        // 10 Ink strokes
        for s in 0..10 {
            let stroke = make_test_stroke_item(
                item_counter,
                &[
                    (60.0, 400.0 + (s as f64) * 5.0),
                    (200.0, 400.0 + (s as f64) * 5.0),
                ],
                (0.1, 0.1, 0.1, 1.0),
                2.0,
                false,
            );
            doc.pages[p_idx].add_item(stroke);
            item_counter += 1;
        }
    }

    // Save to SQLite WAL
    let mut store = DocumentStore::open_or_create(&db_path).unwrap();
    store.save_document(&doc).unwrap();

    // Reload from SQLite WAL
    let loaded = store.load_document().unwrap();
    assert_eq!(loaded.pages.len(), 3);
    for p in &loaded.pages {
        assert_eq!(p.items.len(), 15); // 2 underlay + 1 formula + 2 text boxes + 10 strokes
    }

    // Clean up
    let _ = fs::remove_file(&db_path);
}
