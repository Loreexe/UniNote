//! Parser e renderer tipografico per caselle di testo in stile Obsidian.
//!
//! Converte la sintassi Markdown (titoli, grassetto, corsivo, elenchi, codice)
//! in Pango Markup e individua i blocchi matematici LaTeX (`$$...$$` e `$inline$`)
//! per il disegno vettoriale composito su contesti Cairo.

use crate::math_renderer::{measure_latex, render_latex_styled, MathRendered};
use gtk4::cairo;
use gtk4::pango;
use std::borrow::Cow;
use std::cell::RefCell;
use uninote_core::model::{TextItem, TextLayer};

thread_local! {
    /// Superficie e contesto Cairo riutilizzati per le misure Pango (1x1 trasparente).
    static MEASURE_CONTEXT: RefCell<Option<(cairo::ImageSurface, cairo::Context)>> =
        const { RefCell::new(None) };
}

/// Esegue una misura Pango riutilizzando il contesto Cairo del thread corrente.
fn with_measure_context<R>(f: impl FnOnce(&cairo::Context) -> R) -> Option<R> {
    MEASURE_CONTEXT.with(|cell| {
        let mut slot = cell.borrow_mut();
        if slot.is_none() {
            let surface = cairo::ImageSurface::create(cairo::Format::ARgb32, 1, 1).ok()?;
            let cr = cairo::Context::new(&surface).ok()?;
            *slot = Some((surface, cr));
        }
        let (_, cr) = slot.as_ref()?;
        Some(f(cr))
    })
}

/// Normalizza un colore RGBA in [0,1], proteggendo Cairo da valori non finiti.
fn sanitize_rgba(color: [f64; 4]) -> [f64; 4] {
    let mut out = [0.0f64; 4];
    for (slot, value) in out.iter_mut().zip(color.iter()) {
        if value.is_finite() {
            *slot = value.clamp(0.0, 1.0);
        }
    }
    out
}

/// Sanitizza un colore opzionale (sfondo/bordo): valori non finiti vengono scartati.
fn sanitize_optional_rgba(color: [f64; 4]) -> Option<[f64; 4]> {
    if color.iter().any(|channel| !channel.is_finite()) {
        None
    } else {
        Some(sanitize_rgba(color))
    }
}

#[derive(Clone, Copy)]
struct ErrorPalette {
    primary_rgb: [f64; 3],
    detail_rgb: [f64; 3],
}

/// Palette d'errore coerente col tema/colore del testo: rossa scura su sfondi chiari,
/// rossa chiara su sfondi scuri, derivata dalla luminanza del colore passato.
fn error_palette(color: [f64; 4]) -> ErrorPalette {
    let safe = sanitize_rgba(color);
    let luminance = 0.2126 * safe[0] + 0.7152 * safe[1] + 0.0722 * safe[2];
    if luminance >= 0.5 {
        ErrorPalette {
            primary_rgb: [1.0, 0.52, 0.48],
            detail_rgb: [0.72, 0.74, 0.79],
        }
    } else {
        ErrorPalette {
            primary_rgb: [0.72, 0.12, 0.12],
            detail_rgb: [0.40, 0.40, 0.44],
        }
    }
}

fn rgb_hex(rgb: [f64; 3]) -> String {
    format!(
        "#{:02X}{:02X}{:02X}",
        (rgb[0].clamp(0.0, 1.0) * 255.0).round() as u8,
        (rgb[1].clamp(0.0, 1.0) * 255.0).round() as u8,
        (rgb[2].clamp(0.0, 1.0) * 255.0).round() as u8
    )
}

/// Padding interno orizzontale e verticale del riquadro testo in punti.
///
/// È la costante condivisa da editing inline, misura del reflow e rendering:
/// il testo utile è sempre `larghezza - 2 * TEXT_ITEM_PADDING_PT` (minimo 20 pt).
pub const TEXT_ITEM_PADDING_PT: f64 = 8.0;

/// Larghezza utile per il testo al netto dei padding sinistro e destro.
pub fn text_item_content_width(width: f64) -> f64 {
    (width - 2.0 * TEXT_ITEM_PADDING_PT).max(20.0)
}

/// Prefisso riservato che marca un `TextItem` temporaneo come anteprima di
/// editing in testo semplice (buffer grezzo, senza interpretazione Markdown/LaTeX).
///
/// Il marcatore vive solo nel `TextItem` temporaneo di `build_display_item` e non
/// viene mai persistito: gli item committati contengono il testo reale.
pub const PLAIN_EDIT_PREVIEW_MARKER: &str = "\u{E000}UNINOTE_EDIT_PREVIEW\u{E001}";

/// Codifica il buffer grezzo per l'anteprima di editing in testo semplice.
pub fn plain_edit_preview_text(raw_text: &str) -> String {
    let mut out = String::with_capacity(PLAIN_EDIT_PREVIEW_MARKER.len() + raw_text.len());
    out.push_str(PLAIN_EDIT_PREVIEW_MARKER);
    out.push_str(raw_text);
    out
}

/// Restituisce il contenuto grezzo se il testo porta il marcatore di anteprima
/// di editing in testo semplice.
pub fn plain_edit_preview_content(raw_text: &str) -> Option<&str> {
    raw_text.strip_prefix(PLAIN_EDIT_PREVIEW_MARKER)
}

/// Frammento inline all'interno di un blocco tipografico (paragrafo, titolo o elenco).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InlineSpan {
    /// Frammento di testo formattato con Pango Markup (grassetto, corsivo, codice, entità XML).
    Text(String),
    /// Formula matematica LaTeX inline (sintassi LaTeX pura senza delimitatori '$').
    Math(String),
}

impl InlineSpan {
    /// Restituisce il contenuto testuale o la formula del frammento.
    pub fn content(&self) -> &str {
        match self {
            InlineSpan::Text(s) | InlineSpan::Math(s) => s,
        }
    }

    /// Restituisce true se il frammento è una formula matematica LaTeX.
    pub fn is_math(&self) -> bool {
        matches!(self, InlineSpan::Math(_))
    }
}

/// Rappresentazione di un blocco di contenuto all'interno di una casella di testo o foglio.
#[derive(Debug, Clone, PartialEq)]
pub enum ParsedBlock {
    /// Paragrafo o titolo tipografico formattato con solo Pango Markup (per retrocompatibilità).
    Markup {
        text: String,
        font_size: f64,
        is_heading: bool,
    },
    /// Paragrafo tipografico contenente uno o più frammenti inline (testo e/o formule matematiche).
    Paragraph {
        spans: Vec<InlineSpan>,
        font_size: f64,
        is_heading: bool,
    },
    /// Formula matematica a blocco centrato (`$$ ... $$`).
    MathDisplay { latex: String },
}

impl ParsedBlock {
    /// Restituisce la dimensione del font associata al blocco.
    pub fn font_size(&self, base_font_size: f64) -> f64 {
        match self {
            ParsedBlock::Markup { font_size, .. } => *font_size,
            ParsedBlock::Paragraph { font_size, .. } => *font_size,
            ParsedBlock::MathDisplay { .. } => base_font_size * 1.3,
        }
    }
}

/// Esegue l'escape dei caratteri speciali XML per generare Pango Markup valido.
pub fn escape_pango(text: &str) -> Cow<'_, str> {
    if !text.contains('&') && !text.contains('<') && !text.contains('>') {
        return Cow::Borrowed(text);
    }
    let mut out = String::with_capacity(text.len() + 16);
    for c in text.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            _ => out.push(c),
        }
    }
    Cow::Owned(out)
}

/// Nodo interno del parser inline Markdown (testo, codice, enfasi annidata).
#[derive(Debug, Clone)]
enum MarkdownNode {
    Text(String),
    Code(String),
    Styled {
        tag: &'static str,
        children: Vec<MarkdownNode>,
    },
}

/// Token lessicale dell'inline Markdown.
#[derive(Debug, Clone)]
enum InlineLexToken {
    Text(String),
    Code(String),
    StarRun(usize),
}

/// Restituisce true se `c` è un carattere ASCII di punteggiatura escapabile con `\`.
fn is_markdown_escapable(c: char) -> bool {
    matches!(
        c,
        '\\' | '`'
            | '*'
            | '_'
            | '{'
            | '}'
            | '['
            | ']'
            | '('
            | ')'
            | '#'
            | '+'
            | '-'
            | '.'
            | '!'
            | '|'
            | '>'
            | '$'
    )
}

/// Scompone una riga Markdown in token: testo con escape risolti, code span e run di `*`.
fn lex_inline_markdown(line: &str) -> Vec<InlineLexToken> {
    let mut tokens = Vec::new();
    let mut text = String::new();
    let mut chars = line.char_indices().peekable();

    let flush_text = |tokens: &mut Vec<InlineLexToken>, text: &mut String| {
        if !text.is_empty() {
            tokens.push(InlineLexToken::Text(std::mem::take(text)));
        }
    };

    while let Some((idx, ch)) = chars.next() {
        match ch {
            '\\' => {
                if let Some(&(_, next)) = chars.peek() {
                    if is_markdown_escapable(next) {
                        chars.next();
                        text.push(next);
                        continue;
                    }
                }
                text.push('\\');
            }
            '`' => {
                let rest = &line[idx + 1..];
                if let Some(close_rel) = rest.find('`') {
                    flush_text(&mut tokens, &mut text);
                    let content = &rest[..close_rel];
                    tokens.push(InlineLexToken::Code(content.to_string()));
                    // Avanza l'iteratore oltre il backtick di chiusura.
                    let close_idx = idx + 1 + close_rel;
                    while let Some(&(pos, _)) = chars.peek() {
                        if pos <= close_idx {
                            chars.next();
                        } else {
                            break;
                        }
                    }
                } else {
                    text.push('`');
                }
            }
            '*' => {
                flush_text(&mut tokens, &mut text);
                let mut run = 1usize;
                while let Some(&(_, next)) = chars.peek() {
                    if next == '*' {
                        chars.next();
                        run += 1;
                    } else {
                        break;
                    }
                }
                tokens.push(InlineLexToken::StarRun(run));
            }
            _ => text.push(ch),
        }
    }
    flush_text(&mut tokens, &mut text);
    tokens
}

/// Frame aperto di enfasi durante la costruzione dell'albero Markdown.
struct EmphasisFrame {
    marker_len: usize,
    tag: &'static str,
    parent_nodes: Vec<MarkdownNode>,
}

/// Apre un frame di enfasi spostando i nodi correnti nel genitore.
fn open_emphasis(
    frames: &mut Vec<EmphasisFrame>,
    current: &mut Vec<MarkdownNode>,
    marker_len: usize,
    tag: &'static str,
) {
    let parent_nodes = std::mem::take(current);
    frames.push(EmphasisFrame {
        marker_len,
        tag,
        parent_nodes,
    });
}

/// Chiude il frame in cima allo stack e lo annida nel genitore.
fn close_emphasis_top(frames: &mut Vec<EmphasisFrame>, current: &mut Vec<MarkdownNode>) {
    if let Some(frame) = frames.pop() {
        let children = std::mem::replace(current, frame.parent_nodes);
        current.push(MarkdownNode::Styled {
            tag: frame.tag,
            children,
        });
    }
}

/// Trova quanti frame in cima allo stack compongono esattamente `run_len` asterischi.
fn matching_close_frames(frames: &[EmphasisFrame], run_len: usize) -> Option<usize> {
    let mut sum = 0usize;
    for (idx, frame) in frames.iter().rev().enumerate() {
        sum += frame.marker_len;
        if sum == run_len {
            return Some(idx + 1);
        }
        if sum > run_len {
            return None;
        }
    }
    None
}

/// Converte la lista di token in un albero ben annidato; i marcatori non chiusi
/// restano testo letterale.
fn build_markdown_nodes(tokens: Vec<InlineLexToken>) -> Vec<MarkdownNode> {
    let mut frames: Vec<EmphasisFrame> = Vec::new();
    let mut current: Vec<MarkdownNode> = Vec::new();

    for token in tokens {
        match token {
            InlineLexToken::Text(t) => current.push(MarkdownNode::Text(t)),
            InlineLexToken::Code(c) => current.push(MarkdownNode::Code(c)),
            InlineLexToken::StarRun(run_len) => {
                if let Some(close_count) = matching_close_frames(&frames, run_len) {
                    for _ in 0..close_count {
                        close_emphasis_top(&mut frames, &mut current);
                    }
                } else {
                    // Apertura: `***` diventa grassetto+corsivo annidati, poi `**` e `*`.
                    let mut remaining = run_len;
                    while remaining > 0 {
                        if remaining >= 2 {
                            open_emphasis(&mut frames, &mut current, 2, "b");
                            remaining -= 2;
                        } else {
                            open_emphasis(&mut frames, &mut current, 1, "i");
                            remaining -= 1;
                        }
                    }
                }
            }
        }
    }

    // I frame rimasti aperti non hanno chiusura: i loro asterischi tornano letterali.
    while let Some(frame) = frames.pop() {
        let inner = std::mem::take(&mut current);
        let mut merged = frame.parent_nodes;
        merged.push(MarkdownNode::Text("*".repeat(frame.marker_len)));
        merged.extend(inner);
        current = merged;
    }
    current
}

/// Serializza un albero Markdown in Pango Markup con escape XML del testo.
fn render_markdown_nodes(nodes: &[MarkdownNode], out: &mut String) {
    for node in nodes {
        match node {
            MarkdownNode::Text(t) => out.push_str(&escape_pango(t)),
            MarkdownNode::Code(c) => {
                out.push_str("<tt>");
                out.push_str(&escape_pango(c));
                out.push_str("</tt>");
            }
            MarkdownNode::Styled { tag, children } => {
                out.push('<');
                out.push_str(tag);
                out.push('>');
                render_markdown_nodes(children, out);
                out.push_str("</");
                out.push_str(tag);
                out.push('>');
            }
        }
    }
}

/// Converte una riga di testo Markdown semplice in Pango Markup con stili inline.
///
/// Il parsing avviene in un unico passaggio con stack di enfasi: il markup
/// prodotto è sempre ben annidato (`***x***` -> `<b><i>x</i></b>`,
/// `**a *b***` -> `<b>a <i>b</i></b>`) e gli escape `\*`, `` \` ``, `\$` non
/// aprono nuovi tag.
pub fn markdown_line_to_pango(line: &str) -> String {
    let tokens = lex_inline_markdown(line);
    let nodes = build_markdown_nodes(tokens);
    let mut out = String::with_capacity(line.len() + 16);
    render_markdown_nodes(&nodes, &mut out);
    out
}

/// Verifica se il carattere al byte index `byte_idx` è preceduto da un numero dispari di backslash (escaped).
pub fn is_char_escaped(s: &str, byte_idx: usize) -> bool {
    if byte_idx >= s.len() {
        return false;
    }
    let bytes = s.as_bytes();
    let mut backslash_count = 0;
    let mut j = byte_idx;
    while j > 0 && bytes[j - 1] == b'\\' {
        backslash_count += 1;
        j -= 1;
    }
    backslash_count % 2 == 1
}

/// Converte sequenze di escape `\$` (precedute da un numero dispari di backslash) in caratteri letterali `$`.
/// Se il dollaro è preceduto da un numero pari di backslash (es. `\\$`), il dollaro NON è escaped
/// e i backslash vengono preservati coerentemente con `is_char_escaped`.
pub fn unescape_dollars(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut backslash_count = 0;

    for c in s.chars() {
        if c == '\\' {
            backslash_count += 1;
        } else if c == '$' {
            if backslash_count % 2 == 1 {
                // Numero dispari di backslash: il dollaro è escaped (\$ -> $)
                for _ in 0..backslash_count - 1 {
                    out.push('\\');
                }
                out.push('$');
            } else {
                // Numero pari di backslash: il dollaro NON è escaped (es. \\$)
                for _ in 0..backslash_count {
                    out.push('\\');
                }
                out.push('$');
            }
            backslash_count = 0;
        } else {
            for _ in 0..backslash_count {
                out.push('\\');
            }
            backslash_count = 0;
            out.push(c);
        }
    }

    for _ in 0..backslash_count {
        out.push('\\');
    }

    out
}

/// Scompone una singola riga di testo in frammenti inline di testo formattato (Pango Markup) e formule LaTeX.
pub fn tokenize_inline_spans(line: &str) -> Vec<InlineSpan> {
    let mut spans = Vec::new();
    let mut last_idx = 0;
    let mut i = 0;
    let bytes = line.as_bytes();
    let len = bytes.len();

    while i < len {
        // I code span inline proteggono il contenuto dal parsing `$...$`.
        if bytes[i] == b'`' && !is_char_escaped(line, i) {
            if let Some(close_rel) = line[i + 1..].find('`') {
                i += 1 + close_rel + 1;
                continue;
            }
        }
        if bytes[i] == b'$' && !is_char_escaped(line, i) {
            // Se incontra un doppio dollaro $$ inline non vuoto, saltalo per evitare parsing anomalo
            if i + 1 < len && bytes[i + 1] == b'$' && !is_char_escaped(line, i + 1) {
                i += 2;
                continue;
            }

            // Ricerca del delimitatore di chiusura '$' non preceduto da backslash
            let open_idx = i;
            let mut close_idx = None;
            let mut j = open_idx + 1;

            while j < len {
                if bytes[j] == b'$' && !is_char_escaped(line, j) {
                    if j + 1 < len && bytes[j + 1] == b'$' && !is_char_escaped(line, j + 1) {
                        j += 2;
                        continue;
                    }
                    close_idx = Some(j);
                    break;
                }
                j += 1;
            }

            if let Some(end_idx) = close_idx {
                let inner = &line[open_idx + 1..end_idx];
                let followed_by_digit = end_idx + 1 < len && bytes[end_idx + 1].is_ascii_digit();
                let invalid_end_char = inner.ends_with('-')
                    || inner.ends_with('+')
                    || inner.ends_with('/')
                    || inner.ends_with('*')
                    || inner.ends_with('~')
                    || inner.ends_with('=')
                    || inner.ends_with('(');

                // Regola Obsidian/Pandoc:
                // 1. non vuoto
                // 2. nessun spazio a ridosso dei delimitatori (apertura e chiusura)
                // 3. il dollaro di chiusura non deve essere immediatamente seguito da cifre numeriche (evita falsi positivi di valuta $10-$20)
                // 4. la formula non deve terminare con operatori incompleti o punteggiatura di range (es. 10-)
                if !inner.is_empty()
                    && !inner.starts_with(' ')
                    && !inner.ends_with(' ')
                    && !followed_by_digit
                    && !invalid_end_char
                {
                    // 1. Emetti il frammento di testo precedente
                    if open_idx > last_idx {
                        let text_chunk = &line[last_idx..open_idx];
                        let processed = markdown_line_to_pango(&unescape_dollars(text_chunk));
                        if !processed.is_empty() {
                            spans.push(InlineSpan::Text(processed));
                        }
                    }
                    // 2. Emetti la formula matematica LaTeX (raw, senza escape XML)
                    spans.push(InlineSpan::Math(inner.to_string()));
                    last_idx = end_idx + 1;
                    i = last_idx;
                    continue;
                }
            }
        }
        i += 1;
    }

    // Emetti l'eventuale porzione finale di testo
    if last_idx < len {
        let text_chunk = &line[last_idx..len];
        let processed = markdown_line_to_pango(&unescape_dollars(text_chunk));
        if !processed.is_empty() {
            spans.push(InlineSpan::Text(processed));
        }
    }

    if spans.is_empty() && !line.is_empty() {
        spans.push(InlineSpan::Text(markdown_line_to_pango(&unescape_dollars(
            line,
        ))));
    }

    spans
}

/// Scompone il testo grezzo di una casella in blocchi tipografici e formule matematiche.
pub fn parse_text_blocks(raw_text: &str, base_font_size: f64) -> Vec<ParsedBlock> {
    let safe_base_size = if base_font_size.is_finite() && base_font_size > 0.0 {
        base_font_size.clamp(4.0, 288.0)
    } else {
        14.0
    };
    let mut blocks = Vec::new();
    // Un documento di soli spazi/newline non produce blocchi (compatibilità).
    if !raw_text.chars().any(|c| !c.is_whitespace()) {
        return blocks;
    }
    // `split('\n')` conserva la riga vuota finale dopo un newline terminale.
    let lines: Vec<&str> = raw_text
        .split('\n')
        .map(|line| line.strip_suffix('\r').unwrap_or(line))
        .collect();
    let mut idx = 0;

    while idx < lines.len() {
        let raw_line = lines[idx];
        let line = raw_line.trim();

        // 1. Blocco Display Math: $$ ... $$
        if let Some(after_open) = line.strip_prefix("$$") {
            let mut handled_display = false;
            if let Some(close_rel) = after_open.find("$$") {
                let inner = &after_open[..close_rel];
                let trailing = &after_open[close_rel + 2..];
                if trailing.trim().is_empty() {
                    // Formula su singola riga: $$formula$$
                    let latex = inner.trim();
                    if !latex.is_empty() {
                        blocks.push(ParsedBlock::MathDisplay {
                            latex: latex.to_string(),
                        });
                    }
                    idx += 1;
                    handled_display = true;
                }
                // Altrimenti (`$$x$$ testo`) non è display valido: fallback a paragrafo.
            } else {
                // Possibile formula multilinea: cerca una riga di chiusura composta da `$$`.
                let close_idx = ((idx + 1)..lines.len()).find(|&j| lines[j].trim() == "$$");
                if let Some(close_idx) = close_idx {
                    let mut math_lines = Vec::new();
                    let first = after_open.trim();
                    if !first.is_empty() {
                        math_lines.push(first);
                    }
                    for inner_line in &lines[(idx + 1)..close_idx] {
                        math_lines.push(inner_line.trim());
                    }
                    let full_latex = math_lines.join("\n");
                    if !full_latex.trim().is_empty() {
                        blocks.push(ParsedBlock::MathDisplay { latex: full_latex });
                    }
                    idx = close_idx + 1;
                    handled_display = true;
                }
                // Altrimenti `$$` non chiuso: fallback al paragrafo letterale senza
                // assorbire le righe successive.
            }
            if handled_display {
                continue;
            }
        }

        // 2. Titoli Markdown: #, ##, ### (supportano formule inline nel titolo)
        if let Some(title) = raw_line.strip_prefix("### ") {
            let spans = tokenize_inline_spans(title);
            blocks.push(ParsedBlock::Paragraph {
                spans,
                font_size: safe_base_size * 1.18,
                is_heading: true,
            });
            idx += 1;
            continue;
        }
        if let Some(title) = raw_line.strip_prefix("## ") {
            let spans = tokenize_inline_spans(title);
            blocks.push(ParsedBlock::Paragraph {
                spans,
                font_size: safe_base_size * 1.35,
                is_heading: true,
            });
            idx += 1;
            continue;
        }
        if let Some(title) = raw_line.strip_prefix("# ") {
            let spans = tokenize_inline_spans(title);
            blocks.push(ParsedBlock::Paragraph {
                spans,
                font_size: safe_base_size * 1.6,
                is_heading: true,
            });
            idx += 1;
            continue;
        }

        // 3. Elenchi puntati: - elemento o * elemento (supportano formule inline)
        if raw_line.starts_with("- ") || raw_line.starts_with("* ") {
            let bullet_line = format!("• {}", &raw_line[2..]);
            let spans = tokenize_inline_spans(&bullet_line);
            blocks.push(ParsedBlock::Paragraph {
                spans,
                font_size: safe_base_size,
                is_heading: false,
            });
            idx += 1;
            continue;
        }

        // 4. Riga vuota: contribuisce come paragrafo vuoto alla spaziatura verticale.
        if line.is_empty() {
            blocks.push(ParsedBlock::Paragraph {
                spans: Vec::new(),
                font_size: safe_base_size,
                is_heading: false,
            });
            idx += 1;
            continue;
        }

        // 5. Paragrafo ordinario: preserva gli spazi iniziali/finali della riga.
        let spans = tokenize_inline_spans(raw_line);
        blocks.push(ParsedBlock::Paragraph {
            spans,
            font_size: safe_base_size,
            is_heading: false,
        });
        idx += 1;
    }

    blocks
}

/// Disegna una formula già rasterizzata, applicando un eventuale fattore di scala.
fn paint_rendered_math(
    cr: &cairo::Context,
    math: &MathRendered,
    x: f64,
    line_baseline_y: f64,
    scale: f64,
) -> f64 {
    let surf_w = math.surface.width() as f64;
    let surf_h = math.surface.height() as f64;
    if surf_w <= 0.0 || surf_h <= 0.0 || !scale.is_finite() || scale <= 0.0 {
        return 0.0;
    }

    let draw_y = line_baseline_y - math.baseline_pt * scale;

    let _ = cr.save();
    cr.translate(x, draw_y);
    cr.scale(
        (math.width_pt / surf_w) * scale,
        (math.height_pt / surf_h) * scale,
    );
    let _ = cr.set_source_surface(&math.surface, 0.0, 0.0);
    let pattern = cr.source();
    pattern.set_filter(cairo::Filter::Bilinear);
    let _ = cr.paint();
    let _ = cr.restore();

    math.width_pt * scale
}

/// Fallback testuale per formule inline malformate, coerente con il colore del testo.
fn draw_inline_math_fallback(
    cr: &cairo::Context,
    latex: &str,
    x: f64,
    line_baseline_y: f64,
    safe_size: f64,
    color: [f64; 4],
) -> f64 {
    let layout = pangocairo::functions::create_layout(cr);
    let mut desc = pango::FontDescription::new();
    desc.set_family("monospace");
    desc.set_size((safe_size * 0.9 * pango::SCALE as f64).round() as i32);
    layout.set_font_description(Some(&desc));
    let palette = error_palette(color);
    layout.set_markup(&format!(
        "<span foreground=\"{}\">${}$</span>",
        rgb_hex(palette.primary_rgb),
        escape_pango(latex)
    ));

    let baseline_pango = layout.baseline() as f64 / pango::SCALE as f64;
    let draw_y = line_baseline_y - baseline_pango;

    let _ = cr.save();
    cr.move_to(x, draw_y);
    pangocairo::functions::show_layout(cr, &layout);
    let _ = cr.restore();

    let (w, _) = layout.pixel_size();
    (w as f64).max(0.0)
}

/// Disegna una formula inline allineata alla baseline della riga di testo Pango.
pub fn draw_inline_math(
    cr: &cairo::Context,
    latex: &str,
    x: f64,
    line_baseline_y: f64,
    font_size: f64,
    color: [f64; 4],
) -> f64 {
    let safe_size = if font_size.is_finite() && font_size > 0.0 {
        font_size.clamp(4.0, 288.0)
    } else {
        14.0
    };

    match render_latex_styled(latex, safe_size, color, false) {
        Ok(math) => paint_rendered_math(cr, &math, x, line_baseline_y, 1.0),
        Err(_) => draw_inline_math_fallback(cr, latex, x, line_baseline_y, safe_size, color),
    }
}

/// Disegna una formula a blocco centrata orizzontalmente nello spazio disponibile.
pub fn draw_display_math(
    cr: &cairo::Context,
    latex: &str,
    min_x: f64,
    cur_y: f64,
    available_w: f64,
    font_size: f64,
    color: [f64; 4],
) -> f64 {
    let safe_size = if font_size.is_finite() && font_size > 0.0 {
        font_size.clamp(4.0, 288.0)
    } else {
        14.0
    };
    let safe_available_w = if available_w.is_finite() && available_w > 0.0 {
        available_w
    } else {
        20.0
    };
    let safe_min_x = if min_x.is_finite() { min_x } else { 0.0 };
    let safe_cur_y = if cur_y.is_finite() { cur_y } else { 0.0 };

    match render_latex_styled(latex, safe_size, color, true) {
        Ok(math) => {
            let surf_w = math.surface.width() as f64;
            let surf_h = math.surface.height() as f64;
            if surf_w <= 0.0 || surf_h <= 0.0 {
                return 0.0;
            }

            let scale_fit = if math.width_pt > safe_available_w {
                safe_available_w / math.width_pt
            } else {
                1.0
            };
            let actual_w = math.width_pt * scale_fit;
            let actual_h = math.height_pt * scale_fit;

            let draw_x = safe_min_x + (safe_available_w - actual_w) * 0.5;
            let draw_y = safe_cur_y + 8.0;

            let _ = cr.save();
            cr.translate(draw_x, draw_y);
            cr.scale(
                (math.width_pt / surf_w) * scale_fit,
                (math.height_pt / surf_h) * scale_fit,
            );
            let _ = cr.set_source_surface(&math.surface, 0.0, 0.0);
            let pattern = cr.source();
            pattern.set_filter(cairo::Filter::Bilinear);
            let _ = cr.paint();
            let _ = cr.restore();

            actual_h + 16.0
        }
        Err(err_msg) => {
            let palette = error_palette(color);
            let layout = pangocairo::functions::create_layout(cr);
            let mut desc = pango::FontDescription::new();
            desc.set_family("monospace");
            desc.set_size((safe_size * 0.85 * pango::SCALE as f64).round() as i32);
            layout.set_font_description(Some(&desc));
            layout.set_markup(&format!(
                "<span foreground=\"{}\">$$ {} $$</span>\n<span size=\"smaller\" foreground=\"{}\">{}</span>",
                rgb_hex(palette.primary_rgb),
                escape_pango(latex),
                rgb_hex(palette.detail_rgb),
                escape_pango(&err_msg)
            ));
            layout.set_width((safe_available_w * pango::SCALE as f64).round() as i32);
            layout.set_wrap(pango::WrapMode::WordChar);

            let (w, h) = layout.pixel_size();
            let w = (w as f64).min(safe_available_w).max(0.0);
            let h = (h as f64).max(0.0);
            let draw_x = safe_min_x + (safe_available_w - w) * 0.5;
            let draw_y = safe_cur_y + 8.0;

            let card_w = (w + 12.0).max(4.0);
            let card_h = (h + 8.0).max(4.0);
            let corner_r = 4.0f64.min(card_w * 0.25).min(card_h * 0.25);
            let primary = palette.primary_rgb;

            let _ = cr.save();
            cr.set_source_rgba(primary[0], primary[1], primary[2], 0.08);
            draw_rounded_rect(cr, draw_x - 6.0, draw_y - 4.0, card_w, card_h, corner_r);
            let _ = cr.fill();
            cr.set_source_rgba(primary[0], primary[1], primary[2], 0.35);
            cr.set_line_width(1.0);
            draw_rounded_rect(cr, draw_x - 6.0, draw_y - 4.0, card_w, card_h, corner_r);
            let _ = cr.stroke();

            cr.move_to(draw_x, draw_y);
            cr.set_source_rgba(primary[0], primary[1], primary[2], 1.0);
            pangocairo::functions::show_layout(cr, &layout);
            let _ = cr.restore();

            h + 24.0
        }
    }
}

/// Helper per estrarre il nome di un tag XML da una stringa di apertura (es. "b" da "<b>" o "span" da "<span ...>").
fn extract_pango_tag_name(open_tag: &str) -> Option<&str> {
    let s = open_tag.strip_prefix('<')?;
    let without_slash = s.strip_prefix('/').unwrap_or(s);
    let name_end = without_slash
        .find(|c: char| c.is_whitespace() || c == '>' || c == '/')
        .unwrap_or(without_slash.len());
    if name_end > 0 {
        Some(&without_slash[..name_end])
    } else {
        None
    }
}

/// Genera la stringa di chiusura per tutti i tag XML correntemente aperti in ordine inverso (LIFO).
fn active_pango_close_tags(open_tags: &[String]) -> String {
    let mut close = String::new();
    for tag in open_tags.iter().rev() {
        if let Some(tag_name) = extract_pango_tag_name(tag) {
            close.push_str("</");
            close.push_str(tag_name);
            close.push('>');
        }
    }
    close
}

/// Decodifica le entità XML/Pango note per il campo `plain_text` dei token.
fn decode_xml_entity(entity: &str) -> Option<String> {
    match entity {
        "&amp;" => return Some("&".to_string()),
        "&lt;" => return Some("<".to_string()),
        "&gt;" => return Some(">".to_string()),
        "&quot;" => return Some("\"".to_string()),
        "&apos;" => return Some("'".to_string()),
        _ => {}
    }
    let body = entity.strip_prefix("&#")?.strip_suffix(';')?;
    let code = if let Some(hex) = body.strip_prefix('x').or_else(|| body.strip_prefix('X')) {
        u32::from_str_radix(hex, 16).ok()?
    } else {
        body.parse::<u32>().ok()?
    };
    char::from_u32(code).map(|c| c.to_string())
}

/// Token per frammenti di testo Pango con markup bilanciato per singola parola o carattere.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MarkupWordToken {
    /// Frammento XML valido e autoconclusivo per Pango (es. `<b>Passo </b>`).
    pub markup: String,
    /// Testo puro corrispondente senza tag XML (es. `"Passo "`).
    pub plain_text: String,
}

/// Suddivide una stringa di Pango Markup in token autoconclusivi (per parola o per carattere),
/// bilanciando automaticamente i tag XML aperti su ogni confine di token ed evitando la rottura di tag o entità.
pub fn split_markup_tokens(markup: &str, by_char: bool) -> Vec<MarkupWordToken> {
    let mut open_tags: Vec<String> = Vec::new();
    let mut tokens: Vec<MarkupWordToken> = Vec::new();
    let mut cur_markup: Vec<String> = Vec::new();
    let mut cur_plain = String::new();
    let bytes = markup.as_bytes();
    let n = bytes.len();
    let mut i = 0;

    while i < n {
        if bytes[i] == b'<' {
            if let Some(close_offset) = markup[i..].find('>') {
                let close_pos = i + close_offset;
                let tag_str = &markup[i..=close_pos];
                if tag_str.starts_with("</") {
                    if let Some(close_name) = extract_pango_tag_name(tag_str) {
                        if let Some(pos) = open_tags.iter().rposition(|t| {
                            extract_pango_tag_name(t).is_some_and(|name| name == close_name)
                        }) {
                            open_tags.remove(pos);
                        }
                    }
                    cur_markup.push(tag_str.to_string());
                } else if tag_str.ends_with("/>") {
                    cur_markup.push(tag_str.to_string());
                } else {
                    open_tags.push(tag_str.to_string());
                    cur_markup.push(tag_str.to_string());
                }
                i = close_pos + 1;
                continue;
            }
        }

        // Gestione entità XML (es. &amp;, &lt;, &gt;)
        if bytes[i] == b'&' {
            if let Some(semi_offset) = markup[i..].find(';') {
                if semi_offset <= 10 {
                    let ent_str = &markup[i..=i + semi_offset];
                    cur_markup.push(ent_str.to_string());
                    if let Some(decoded) = decode_xml_entity(ent_str) {
                        cur_plain.push_str(&decoded);
                    } else {
                        cur_plain.push_str(ent_str);
                    }
                    i += semi_offset + 1;
                    if by_char {
                        let full_markup = format!(
                            "{}{}",
                            cur_markup.join(""),
                            active_pango_close_tags(&open_tags)
                        );
                        tokens.push(MarkupWordToken {
                            markup: full_markup,
                            plain_text: std::mem::take(&mut cur_plain),
                        });
                        cur_markup = open_tags.clone();
                    }
                    continue;
                }
            }
        }

        let ch = markup[i..].chars().next().unwrap_or(' ');
        let ch_len = ch.len_utf8();
        if !by_char && ch == ' ' {
            cur_markup.push(" ".to_string());
            cur_plain.push(' ');
            let full_markup = format!(
                "{}{}",
                cur_markup.join(""),
                active_pango_close_tags(&open_tags)
            );
            tokens.push(MarkupWordToken {
                markup: full_markup,
                plain_text: std::mem::take(&mut cur_plain),
            });
            cur_markup = open_tags.clone();
        } else if by_char {
            cur_markup.push(ch.to_string());
            cur_plain.push(ch);
            let full_markup = format!(
                "{}{}",
                cur_markup.join(""),
                active_pango_close_tags(&open_tags)
            );
            tokens.push(MarkupWordToken {
                markup: full_markup,
                plain_text: std::mem::take(&mut cur_plain),
            });
            cur_markup = open_tags.clone();
        } else {
            cur_markup.push(ch.to_string());
            cur_plain.push(ch);
        }
        i += ch_len;
    }

    if !cur_plain.is_empty() {
        let full_markup = format!(
            "{}{}",
            cur_markup.join(""),
            active_pango_close_tags(&open_tags)
        );
        tokens.push(MarkupWordToken {
            markup: full_markup,
            plain_text: cur_plain,
        });
    }

    tokens
}

enum SpanTokenKind<'a> {
    Text(String),
    Math {
        latex: &'a str,
        rendered: Option<MathRendered>,
        scale: f64,
    },
}

struct SpanToken<'a> {
    kind: SpanTokenKind<'a>,
    width: f64,
    height: f64,
    baseline: f64,
}

struct ParagraphRenderConfig {
    font_size: f64,
    is_heading: bool,
    margin_x: f64,
    start_y: f64,
    max_text_w: f64,
    color: [f64; 4],
    draw: bool,
}

fn render_or_measure_paragraph_spans(
    cr: &cairo::Context,
    spans: &[InlineSpan],
    cfg: &ParagraphRenderConfig,
) -> f64 {
    let safe_font_size = if cfg.font_size.is_finite() && cfg.font_size > 0.0 {
        cfg.font_size.clamp(4.0, 288.0)
    } else {
        14.0
    };

    if spans.is_empty() {
        let layout = pangocairo::functions::create_layout(cr);
        let mut desc = pango::FontDescription::new();
        desc.set_family("sans-serif");
        desc.set_size((safe_font_size * pango::SCALE as f64).round() as i32);
        if cfg.is_heading {
            desc.set_weight(pango::Weight::Bold);
        }
        layout.set_font_description(Some(&desc));
        let (_, pango_h) = layout.pixel_size();
        return (pango_h as f64).max(safe_font_size * 1.35);
    }

    let has_math = spans.iter().any(|s| matches!(s, InlineSpan::Math(_)));
    if !has_math {
        let layout = pangocairo::functions::create_layout(cr);
        let mut desc = pango::FontDescription::new();
        desc.set_family("sans-serif");
        desc.set_size((safe_font_size * pango::SCALE as f64).round() as i32);
        if cfg.is_heading {
            desc.set_weight(pango::Weight::Bold);
        }
        layout.set_font_description(Some(&desc));

        let full_text: String = spans.iter().map(|s| s.content()).collect();
        layout.set_markup(&full_text);
        layout.set_width((cfg.max_text_w * pango::SCALE as f64).round() as i32);
        layout.set_wrap(pango::WrapMode::WordChar);

        if cfg.draw {
            cr.set_source_rgba(cfg.color[0], cfg.color[1], cfg.color[2], cfg.color[3]);
            cr.move_to(cfg.margin_x, cfg.start_y);
            pangocairo::functions::show_layout(cr, &layout);
        }

        let (_, h) = layout.pixel_size();
        return (h as f64).max(safe_font_size * 1.35);
    }

    let layout = pangocairo::functions::create_layout(cr);
    let mut desc = pango::FontDescription::new();
    desc.set_family("sans-serif");
    desc.set_size((safe_font_size * pango::SCALE as f64).round() as i32);
    if cfg.is_heading {
        desc.set_weight(pango::Weight::Bold);
    }
    layout.set_font_description(Some(&desc));

    let (_, pango_h) = layout.pixel_size();
    let default_baseline = layout.baseline() as f64 / pango::SCALE as f64;
    let default_h = (pango_h as f64)
        .max(default_baseline)
        .max(safe_font_size * 1.35);

    let error_palette_colors = error_palette(cfg.color);
    let fallback_markup = |latex: &str| {
        format!(
            "<span foreground=\"{}\">${}$</span>",
            rgb_hex(error_palette_colors.primary_rgb),
            escape_pango(latex)
        )
    };

    let mut tokens: Vec<SpanToken> = Vec::new();
    for span in spans {
        match span {
            InlineSpan::Text(txt) => {
                let word_tokens = split_markup_tokens(txt, false);
                for word_tok in word_tokens {
                    layout.set_markup(&word_tok.markup);
                    let (w, h) = layout.pixel_size();
                    let w_pt = w as f64;
                    let h_pt = h as f64;
                    let base_pt = layout.baseline() as f64 / pango::SCALE as f64;

                    tokens.push(SpanToken {
                        kind: SpanTokenKind::Text(word_tok.markup),
                        width: w_pt,
                        height: h_pt,
                        baseline: base_pt,
                    });
                }
            }
            InlineSpan::Math(latex) => {
                let measured = if cfg.draw {
                    render_latex_styled(latex, safe_font_size, cfg.color, false)
                        .map(|math| (math.width_pt, math.height_pt, math.baseline_pt, Some(math)))
                } else {
                    measure_latex(latex, safe_font_size, false).map(|metrics| {
                        (
                            metrics.width_pt,
                            metrics.height_pt,
                            metrics.baseline_pt,
                            None,
                        )
                    })
                };
                match measured {
                    Ok((width, height, baseline, rendered)) => {
                        let fit = if !width.is_finite() || width <= 0.0 {
                            1.0
                        } else if width > cfg.max_text_w {
                            cfg.max_text_w / width
                        } else {
                            1.0
                        };
                        tokens.push(SpanToken {
                            kind: SpanTokenKind::Math {
                                latex: latex.as_str(),
                                rendered,
                                scale: fit,
                            },
                            width: width * fit,
                            // L'altezza di riga resta quella naturale della formula per preservare
                            // la monotonicità del layout al restringersi della larghezza.
                            height,
                            baseline,
                        });
                    }
                    Err(_) => {
                        let fb_layout = pangocairo::functions::create_layout(cr);
                        let mut fb_desc = pango::FontDescription::new();
                        fb_desc.set_family("monospace");
                        fb_desc.set_size((safe_font_size * 0.9 * pango::SCALE as f64) as i32);
                        fb_layout.set_font_description(Some(&fb_desc));
                        fb_layout.set_markup(&fallback_markup(latex));
                        let (w, h) = fb_layout.pixel_size();
                        let base_pt = fb_layout.baseline() as f64 / pango::SCALE as f64;
                        tokens.push(SpanToken {
                            kind: SpanTokenKind::Math {
                                latex: latex.as_str(),
                                rendered: None,
                                scale: 1.0,
                            },
                            width: w as f64,
                            height: h as f64,
                            baseline: base_pt,
                        });
                    }
                }
            }
        }
    }

    let mut lines: Vec<Vec<SpanToken>> = Vec::new();
    let mut current_line: Vec<SpanToken> = Vec::new();
    let mut current_line_w = 0.0;

    for tok in tokens {
        if current_line_w + tok.width <= cfg.max_text_w {
            current_line_w += tok.width;
            current_line.push(tok);
        } else {
            if !current_line.is_empty() {
                lines.push(std::mem::take(&mut current_line));
                current_line_w = 0.0;
            }
            if tok.width <= cfg.max_text_w {
                current_line_w = tok.width;
                current_line.push(tok);
            } else {
                match tok.kind {
                    SpanTokenKind::Text(word) => {
                        let char_tokens = split_markup_tokens(&word, true);
                        for char_tok in char_tokens {
                            layout.set_markup(&char_tok.markup);
                            let (cw, ch) = layout.pixel_size();
                            let c_base = layout.baseline() as f64 / pango::SCALE as f64;
                            let c_tok = SpanToken {
                                kind: SpanTokenKind::Text(char_tok.markup),
                                width: cw as f64,
                                height: ch as f64,
                                baseline: c_base,
                            };
                            if current_line_w > 0.0 && current_line_w + c_tok.width > cfg.max_text_w
                            {
                                lines.push(std::mem::take(&mut current_line));
                                current_line_w = 0.0;
                            }
                            current_line_w += c_tok.width;
                            current_line.push(c_tok);
                        }
                    }
                    kind @ SpanTokenKind::Math { .. } => {
                        // Fallback formula più largo del box: resta su una riga dedicata.
                        current_line_w = tok.width;
                        current_line.push(SpanToken {
                            kind,
                            width: tok.width,
                            height: tok.height,
                            baseline: tok.baseline,
                        });
                    }
                }
            }
        }
    }
    if !current_line.is_empty() {
        lines.push(current_line);
    }

    let start_y = cfg.start_y;
    let mut cur_y = cfg.start_y;

    for line in lines {
        let mut line_max_above: f64 = default_baseline;
        let mut line_max_below: f64 = default_h - default_baseline;

        for tok in &line {
            line_max_above = line_max_above.max(tok.baseline);
            line_max_below = line_max_below.max(tok.height - tok.baseline);
        }

        let line_h = (line_max_above + line_max_below).max(default_h);
        let line_baseline_y = cur_y + line_max_above;

        if cfg.draw {
            let mut cur_x = cfg.margin_x;
            for tok in line {
                match tok.kind {
                    SpanTokenKind::Text(word) => {
                        let item_y = line_baseline_y - tok.baseline;
                        layout.set_markup(&word);
                        cr.set_source_rgba(cfg.color[0], cfg.color[1], cfg.color[2], cfg.color[3]);
                        cr.move_to(cur_x, item_y);
                        pangocairo::functions::show_layout(cr, &layout);
                        cur_x += tok.width;
                    }
                    SpanTokenKind::Math {
                        latex,
                        rendered,
                        scale,
                    } => {
                        let adv = if let Some(math) = rendered {
                            paint_rendered_math(cr, &math, cur_x, line_baseline_y, scale)
                        } else {
                            draw_inline_math_fallback(
                                cr,
                                latex,
                                cur_x,
                                line_baseline_y,
                                safe_font_size,
                                cfg.color,
                            )
                        };
                        cur_x += adv;
                    }
                }
            }
        }

        cur_y += line_h;
    }

    (cur_y - start_y).max(default_h)
}

/// Riconosce una formula LaTeX "nuda" (senza delimitatori `$`) nel layer di fondo.
///
/// In v0.5.4 lo strumento Formula interpretava l'intero contenuto come LaTeX;
/// in v0.6.0 l'editing inline è diventato anche una superficie di scrittura,
/// quindi le formule miste al testo richiedono `$...$`. Questo helper conserva
/// il caso d'uso rapido "scrivo solo la formula": accetta comandi LaTeX espliciti
/// (`\frac{1}{2}`) e brevi espressioni con operatori (`x^2 + y^2 = 1`,
/// `E=mc^2`), ma rifiuta le frasi di prosa (`Oggi ho 2 esami`).
pub fn bare_math_candidate(text: &str) -> Option<&str> {
    let trimmed = text.trim();
    if trimmed.is_empty()
        || trimmed.contains('$')
        || trimmed.contains('\n')
        || trimmed.chars().count() > 512
    {
        return None;
    }

    // Un comando LaTeX esplicito è già indizio di formula, ma non bypassa il
    // controllo di prosa: `\frac{1}{2} e poi testo` deve restare testo.
    let contains_latex_command = trimmed.contains('\\');
    let has_math_operator = contains_latex_command
        || trimmed.chars().any(|c| {
            matches!(
                c,
                '^' | '_' | '=' | '+' | '-' | '*' | '/' | '<' | '>' | '|' | '{' | '}' | '(' | ')'
            )
        });
    if !has_math_operator {
        return None;
    }

    // Le parole di prosa hanno normalmente più di tre lettere: una formula usa
    // variabili brevi e comandi LaTeX. Il controllo ignora la punteggiatura di
    // contorno (`Ciao!`, `Nota:`, `bene-detto`) e i token con comandi LaTeX.
    let looks_like_prose = trimmed.split_whitespace().any(|word| {
        if word.contains('\\') {
            return false;
        }
        let letters = word.chars().filter(|c| c.is_alphabetic()).count();
        letters > 3
    });
    if looks_like_prose {
        return None;
    }

    Some(trimmed)
}

/// Misura l'altezza del testo semplice (senza interpretazione Markdown/LaTeX),
/// usando la stessa configurazione Pango e lo stesso padding del rendering live.
pub fn measure_plain_text_height(raw_text: &str, font_size: f64, width: f64) -> f64 {
    let base_size = if font_size.is_finite() && font_size > 0.0 {
        font_size.clamp(4.0, 288.0)
    } else {
        14.0
    };
    if raw_text.is_empty() {
        return 28.0;
    }
    let max_text_w = text_item_content_width(width);
    let measured = with_measure_context(|cr| {
        let layout = pangocairo::functions::create_layout(cr);
        let mut desc = pango::FontDescription::new();
        desc.set_family("sans-serif");
        desc.set_size((base_size * pango::SCALE as f64).round() as i32);
        layout.set_font_description(Some(&desc));
        layout.set_text(raw_text);
        layout.set_width((max_text_w * pango::SCALE as f64).round() as i32);
        layout.set_wrap(pango::WrapMode::WordChar);
        let (_, h) = layout.pixel_size();
        h as f64
    });
    match measured {
        Some(h) => (h + 2.0 * TEXT_ITEM_PADDING_PT).max(28.0),
        None => (base_size * 1.4 + 2.0 * TEXT_ITEM_PADDING_PT).max(28.0),
    }
}

/// Calcola l'altezza naturale in punti tipografici di un `TextItem` dato il testo grezzo,
/// la dimensione del font e la larghezza del riquadro, applicando il word-wrapping dinamico
/// con Pango Cairo e `pango::WrapMode::WordChar`.
///
/// Mantiene la semantica del layer `Normal` (formule solo con delimitatori `$`).
#[inline]
pub fn measure_text_item_height(raw_text: &str, font_size: f64, width: f64) -> f64 {
    measure_text_item_height_for_layer(raw_text, font_size, width, TextLayer::Normal)
}

/// Variante di [`measure_text_item_height`] consapevole del layer: sul layer
/// `Underlay` una formula nuda valida viene misurata con le metriche STIX,
/// così il riquadro e il cursore restano coerenti con il disegno.
pub fn measure_text_item_height_for_layer(
    raw_text: &str,
    font_size: f64,
    width: f64,
    layer: TextLayer,
) -> f64 {
    if let Some(plain_text) = plain_edit_preview_content(raw_text) {
        return measure_plain_text_height(plain_text, font_size, width);
    }
    let max_text_w = text_item_content_width(width);
    let base_size = if font_size.is_finite() && font_size > 0.0 {
        font_size.clamp(4.0, 288.0)
    } else {
        14.0
    };

    let trimmed = raw_text.trim();
    if trimmed.is_empty() {
        return 28.0;
    }

    if layer == TextLayer::Underlay {
        if let Some(latex) = bare_math_candidate(raw_text) {
            if let Ok(math) = measure_latex(latex, base_size, true) {
                if math.height_pt.is_finite() && math.height_pt > 0.0 && math.width_pt > 0.0 {
                    return (math.height_pt + 16.0).max(28.0);
                }
            }
        }
    }

    let blocks = parse_text_blocks(raw_text, base_size);
    if blocks.is_empty() {
        return 28.0;
    }

    let measured = with_measure_context(|cr| {
        let mut total_h = 8.0;

        for block in &blocks {
            match block {
                ParsedBlock::MathDisplay { latex } => match measure_latex(latex, base_size, true) {
                    Ok(math) => {
                        total_h += math.height_pt + 16.0;
                    }
                    Err(err_msg) => {
                        let palette = error_palette([0.0, 0.0, 0.0, 1.0]);
                        let layout = pangocairo::functions::create_layout(cr);
                        let mut desc = pango::FontDescription::new();
                        desc.set_family("monospace");
                        desc.set_size((base_size * 0.85 * pango::SCALE as f64).round() as i32);
                        layout.set_font_description(Some(&desc));
                        layout.set_markup(&format!(
                                "<span foreground=\"{}\">$$ {} $$</span>\n<span size=\"smaller\" foreground=\"{}\">{}</span>",
                                rgb_hex(palette.primary_rgb),
                                escape_pango(latex),
                                rgb_hex(palette.detail_rgb),
                                escape_pango(&err_msg)
                            ));
                        layout.set_width((max_text_w * pango::SCALE as f64).round() as i32);
                        layout.set_wrap(pango::WrapMode::WordChar);
                        let (_, h) = layout.pixel_size();
                        total_h += (h as f64) + 24.0;
                    }
                },
                ParsedBlock::Paragraph {
                    spans,
                    font_size: block_font_size,
                    is_heading,
                } => {
                    let cfg = ParagraphRenderConfig {
                        font_size: *block_font_size,
                        is_heading: *is_heading,
                        margin_x: 0.0,
                        start_y: 0.0,
                        max_text_w,
                        color: [0.0, 0.0, 0.0, 1.0],
                        draw: false,
                    };
                    let h = render_or_measure_paragraph_spans(cr, spans, &cfg);
                    total_h += h + 6.0;
                }
                ParsedBlock::Markup {
                    text,
                    font_size: block_font_size,
                    is_heading,
                } => {
                    let safe_block_size = if block_font_size.is_finite() && *block_font_size > 0.0 {
                        block_font_size.clamp(4.0, 288.0)
                    } else {
                        base_size
                    };
                    let layout = pangocairo::functions::create_layout(cr);
                    let mut desc = pango::FontDescription::new();
                    desc.set_family("sans-serif");
                    desc.set_size((safe_block_size * pango::SCALE as f64).round() as i32);
                    if *is_heading {
                        desc.set_weight(pango::Weight::Bold);
                    }
                    layout.set_font_description(Some(&desc));
                    layout.set_markup(text);
                    layout.set_width((max_text_w * pango::SCALE as f64).round() as i32);
                    layout.set_wrap(pango::WrapMode::WordChar);

                    let (_, h) = layout.pixel_size();
                    total_h += (h as f64) + 6.0;
                }
            }
        }
        total_h
    });

    match measured {
        Some(total_h) => total_h.max(28.0),
        None => (blocks.len() as f64 * (base_size * 1.4 + 6.0) + 16.0).max(28.0),
    }
}

/// Colore del testo automatico per il tema chiaro/scuro dell'app.
///
/// Il tema scuro usa un grigio ghiaccio ad alto contrasto sul foglio Deep Slate,
/// quello chiaro un grafite profondo sul foglio accademico caldo.
#[inline]
pub fn theme_text_color(is_dark: bool) -> [f64; 4] {
    if is_dark {
        [0.92, 0.92, 0.94, 1.0]
    } else {
        [0.12, 0.12, 0.14, 1.0]
    }
}

/// Riconosce il colore "automatico" memorizzato negli item testuali.
///
/// - Alpha `0` è il segnale esplicito di automatico introdotto in v0.6.1.
/// - Il nero opaco `[0, 0, 0, 1]` era il default fisso delle build v0.5.4–v0.6.0,
///   quando il colore del testo non seguiva ancora il tema: va quindi trattato
///   come automatico per rendere leggibili i documenti già salvati.
#[inline]
fn is_automatic_text_color(color: [f64; 4]) -> bool {
    if color.iter().any(|channel| !channel.is_finite()) {
        return true;
    }
    let transparent = color[3] <= f64::EPSILON;
    let legacy_black = color[0].abs() <= 1e-6
        && color[1].abs() <= 1e-6
        && color[2].abs() <= 1e-6
        && (color[3] - 1.0).abs() <= 1e-6;
    transparent || legacy_black
}

/// Risolve il colore memorizzato di un `TextItem` nel colore effettivo da disegnare.
///
/// I colori automatici (alpha `0`, oppure il nero ereditato dalle vecchie build)
/// seguono il tema chiaro/scuro; i colori espliciti vengono preservati.
#[inline]
pub fn resolve_text_color(stored: [f64; 4], is_dark: bool) -> [f64; 4] {
    if is_automatic_text_color(stored) {
        theme_text_color(is_dark)
    } else {
        stored
    }
}

/// Disegna un `TextItem` (sia formula di fondo che casella di testo) sul contesto Cairo fornito.
///
/// Il colore segue il tema dell'app quando l'item usa il valore automatico,
/// così testo, Markdown e formule LaTeX restano leggibili sia su foglio chiaro
/// sia su foglio scuro.
pub fn draw_text_item(cr: &cairo::Context, item: &TextItem, is_dark: bool) {
    let bbox = item.bbox.normalized();
    let width = bbox.width();
    let height = bbox.height();
    if !width.is_finite() || !height.is_finite() || width <= 0.0 || height <= 0.0 {
        return;
    }

    let _ = cr.save();

    let color = resolve_text_color(item.text_color, is_dark);

    let safe_item_font_size = if item.font_size.is_finite() && item.font_size > 0.0 {
        item.font_size.clamp(4.0, 288.0)
    } else {
        14.0
    };

    // Anteprima di editing inline: il testo viene reso letteralmente con lo stesso
    // layout Pango usato da caret/click (nessuna trasformazione Markdown/LaTeX).
    if let Some(plain_text) = plain_edit_preview_content(&item.raw_text) {
        draw_plain_text_item(cr, plain_text, &bbox, safe_item_font_size, color);
        let _ = cr.restore();
        return;
    }

    let (margin_x, max_text_w, mut cur_y) = match item.layer {
        TextLayer::Normal => {
            // Disegno sfondo e bordo per caselle normali se presenti (colori sanitizzati)
            if let Some(fill) = item.background_fill.and_then(sanitize_optional_rgba) {
                cr.set_source_rgba(fill[0], fill[1], fill[2], fill[3]);
                let r = 8.0f64.min(width * 0.1).min(height * 0.1);
                draw_rounded_rect(cr, bbox.min_x, bbox.min_y, width, height, r);
                let _ = cr.fill();
            }
            if let Some(border) = item.border_color.and_then(sanitize_optional_rgba) {
                cr.set_source_rgba(border[0], border[1], border[2], border[3]);
                cr.set_line_width(1.0);
                let r = 8.0f64.min(width * 0.1).min(height * 0.1);
                draw_rounded_rect(cr, bbox.min_x, bbox.min_y, width, height, r);
                let _ = cr.stroke();
            }
            (
                bbox.min_x + TEXT_ITEM_PADDING_PT,
                text_item_content_width(width),
                bbox.min_y + TEXT_ITEM_PADDING_PT,
            )
        }
        TextLayer::Underlay => {
            // Underlay non ha sfondo né bordo
            (
                bbox.min_x + TEXT_ITEM_PADDING_PT,
                text_item_content_width(width),
                bbox.min_y + TEXT_ITEM_PADDING_PT,
            )
        }
    };

    // Formule LaTeX "nude" sul layer di fondo (senza delimitatori `$`), incluse
    // espressioni come `x^2 + y^2 = 1` che non iniziano con un comando.
    if item.layer == TextLayer::Underlay {
        if let Some(latex) = bare_math_candidate(&item.raw_text) {
            if let Ok(math) = render_latex_styled(latex, safe_item_font_size, color, true) {
                let surf_w = math.surface.width() as f64;
                let surf_h = math.surface.height() as f64;
                if surf_w > 0.0 && surf_h > 0.0 {
                    let scale_fit = if math.width_pt > max_text_w {
                        max_text_w / math.width_pt
                    } else {
                        1.0
                    };
                    let actual_w = math.width_pt * scale_fit;
                    let actual_h = math.height_pt * scale_fit;
                    let draw_x = bbox.min_x + (width - actual_w) * 0.5;
                    let draw_y = bbox.min_y + (height - actual_h) * 0.5;

                    let _ = cr.save();
                    cr.translate(draw_x, draw_y);
                    cr.scale(
                        (math.width_pt / surf_w) * scale_fit,
                        (math.height_pt / surf_h) * scale_fit,
                    );
                    let _ = cr.set_source_surface(&math.surface, 0.0, 0.0);
                    let pattern = cr.source();
                    pattern.set_filter(cairo::Filter::Bilinear);
                    let _ = cr.paint();
                    let _ = cr.restore();
                    let _ = cr.restore();
                    return;
                }
            }
        }
    }

    let blocks = parse_text_blocks(&item.raw_text, safe_item_font_size);

    for block in blocks {
        match block {
            ParsedBlock::MathDisplay { latex } => {
                let block_h = draw_display_math(
                    cr,
                    &latex,
                    margin_x,
                    cur_y,
                    max_text_w,
                    safe_item_font_size,
                    color,
                );
                cur_y += block_h;
            }
            ParsedBlock::Paragraph {
                spans,
                font_size,
                is_heading,
            } => {
                let cfg = ParagraphRenderConfig {
                    font_size,
                    is_heading,
                    margin_x,
                    start_y: cur_y,
                    max_text_w,
                    color,
                    draw: true,
                };
                let h = render_or_measure_paragraph_spans(cr, &spans, &cfg);
                cur_y += h + 6.0;
            }
            ParsedBlock::Markup {
                text,
                font_size,
                is_heading,
            } => {
                let safe_markup_size = if font_size.is_finite() && font_size > 0.0 {
                    font_size.clamp(4.0, 288.0)
                } else {
                    safe_item_font_size
                };
                let layout = pangocairo::functions::create_layout(cr);
                let mut desc = pango::FontDescription::new();
                desc.set_family("sans-serif");
                desc.set_size((safe_markup_size * pango::SCALE as f64).round() as i32);
                if is_heading {
                    desc.set_weight(pango::Weight::Bold);
                }
                layout.set_font_description(Some(&desc));
                layout.set_markup(&text);
                layout.set_width((max_text_w * pango::SCALE as f64).round() as i32);
                layout.set_wrap(pango::WrapMode::WordChar);

                cr.set_source_rgba(color[0], color[1], color[2], color[3]);
                cr.move_to(margin_x, cur_y);
                pangocairo::functions::show_layout(cr, &layout);

                let (_, h) = layout.pixel_size();
                cur_y += (h as f64) + 6.0;
            }
        }
    }

    let _ = cr.restore();
}

/// Disegna testo semplice (anteprima di editing) con lo stesso layout Pango
/// usato da `InlineTextEditor::create_layout`: sans-serif, wrap WordChar,
/// padding `TEXT_ITEM_PADDING_PT` e larghezza utile condivisa.
fn draw_plain_text_item(
    cr: &cairo::Context,
    raw_text: &str,
    bbox: &uninote_stroke::types::Rect,
    font_size: f64,
    color: [f64; 4],
) {
    let layout = pangocairo::functions::create_layout(cr);
    let mut desc = pango::FontDescription::new();
    desc.set_family("sans-serif");
    desc.set_size((font_size * pango::SCALE as f64).round() as i32);
    layout.set_font_description(Some(&desc));
    layout.set_text(raw_text);
    let width = bbox.width();
    let max_text_w = text_item_content_width(width);
    layout.set_width((max_text_w * pango::SCALE as f64).round() as i32);
    layout.set_wrap(pango::WrapMode::WordChar);

    cr.set_source_rgba(color[0], color[1], color[2], color[3]);
    cr.move_to(
        bbox.min_x + TEXT_ITEM_PADDING_PT,
        bbox.min_y + TEXT_ITEM_PADDING_PT,
    );
    pangocairo::functions::show_layout(cr, &layout);
}

/// Helper per tracciare un rettangolo arrotondato su Cairo.
fn draw_rounded_rect(cr: &cairo::Context, x: f64, y: f64, w: f64, h: f64, r: f64) {
    let pi = std::f64::consts::PI;
    cr.new_sub_path();
    cr.arc(x + w - r, y + r, r, -pi * 0.5, 0.0);
    cr.arc(x + w - r, y + h - r, r, 0.0, pi * 0.5);
    cr.arc(x + r, y + h - r, r, pi * 0.5, pi);
    cr.arc(x + r, y + r, r, pi, pi * 1.5);
    cr.close_path();
}
