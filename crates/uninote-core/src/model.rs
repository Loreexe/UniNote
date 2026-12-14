use crate::coordinates::Rect2D;
use crate::spatial::PageSpatialIndex;
use serde::de::{self, Visitor};
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use std::fmt;
use std::ops::{Deref, DerefMut};
use uninote_stroke::{Rect, Stroke};
use uuid::Uuid;

/// Dimensioni standard foglio A4 in punti tipografici (1 pt = 1/72 pollice).
/// 210 mm x 297 mm = 595.28 pt x 841.89 pt.
pub const A4_WIDTH_PT: f64 = 595.28;
pub const A4_HEIGHT_PT: f64 = 841.89;

/// Formato del documento UniNote.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum DocumentFormat {
    /// Quaderno a pagine discrete A4 a scorrimento verticale continuo.
    #[default]
    Notebook,
    /// Lavagna infinita bidirezionale a coordinate libere (-inf, +inf).
    Whiteboard,
}

/// Modulo serde per `f64` che serializza valori non finiti come stringhe
/// (`"inf"`, `"-inf"`, `"nan"`) invece dei `null` prodotti da `serde_json`.
/// I valori finiti restano numeri JSON, preservando la compatibilità.
mod non_finite_f64 {
    use serde::de::{self, Visitor};
    use serde::{Deserializer, Serializer};
    use std::fmt;

    pub fn serialize<S>(value: &f64, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        if value.is_finite() {
            serializer.serialize_f64(*value)
        } else if *value == f64::INFINITY {
            serializer.serialize_str("inf")
        } else if *value == f64::NEG_INFINITY {
            serializer.serialize_str("-inf")
        } else {
            serializer.serialize_str("nan")
        }
    }

    pub fn deserialize<'de, D>(deserializer: D) -> Result<f64, D::Error>
    where
        D: Deserializer<'de>,
    {
        deserializer.deserialize_any(NonFiniteF64Visitor).map(|v| {
            // `null` viene interpretato come NaN: i chiamanti lo sanificano.
            v.unwrap_or(f64::NAN)
        })
    }

    struct NonFiniteF64Visitor;

    impl<'de> Visitor<'de> for NonFiniteF64Visitor {
        type Value = Option<f64>;

        fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
            formatter.write_str("un numero o una stringa (\"inf\", \"-inf\", \"nan\")")
        }

        fn visit_f64<E: de::Error>(self, value: f64) -> Result<Self::Value, E> {
            Ok(Some(value))
        }

        fn visit_i64<E: de::Error>(self, value: i64) -> Result<Self::Value, E> {
            Ok(Some(value as f64))
        }

        fn visit_u64<E: de::Error>(self, value: u64) -> Result<Self::Value, E> {
            Ok(Some(value as f64))
        }

        fn visit_str<E: de::Error>(self, value: &str) -> Result<Self::Value, E> {
            match value.to_ascii_lowercase().as_str() {
                "inf" | "+inf" | "infinity" | "+infinity" => Ok(Some(f64::INFINITY)),
                "-inf" | "-infinity" => Ok(Some(f64::NEG_INFINITY)),
                "nan" => Ok(Some(f64::NAN)),
                _ => value
                    .parse::<f64>()
                    .map(Some)
                    .map_err(|_| E::custom(format!("valore float non valido: {value}"))),
            }
        }

        fn visit_unit<E: de::Error>(self) -> Result<Self::Value, E> {
            Ok(None)
        }

        fn visit_none<E: de::Error>(self) -> Result<Self::Value, E> {
            Ok(None)
        }
    }
}

/// Sfondo della pagina con parametri grafici.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum PageBackground {
    /// Foglio bianco caldo naturale.
    Blank,
    /// Foglio a righe orizzontali (interlinea tipica 8 mm ≈ 22.68 pt).
    Ruled {
        #[serde(with = "non_finite_f64")]
        line_spacing: f64,
        #[serde(with = "non_finite_f64")]
        margin_left: f64,
    },
    /// Foglio a quadretti (quadratura tipica 5 mm ≈ 14.17 pt).
    Grid {
        #[serde(with = "non_finite_f64")]
        grid_size: f64,
    },
    /// Pagina PDF importata come sfondo vettoriale non distruttivo.
    PdfPage {
        source_path: String,
        page_index: usize,
        #[serde(with = "non_finite_f64")]
        original_width: f64,
        #[serde(with = "non_finite_f64")]
        original_height: f64,
    },
}

impl Default for PageBackground {
    fn default() -> Self {
        Self::Grid { grid_size: 14.17 } // Quadretti 5 mm standard universitario
    }
}

/// Interlinea predefinita del foglio a righe (8 mm ≈ 22.68 pt).
pub const DEFAULT_RULED_LINE_SPACING_PT: f64 = 22.68;
/// Margine sinistro predefinito del foglio a righe in punti tipografici.
pub const DEFAULT_RULED_MARGIN_LEFT_PT: f64 = 35.0;
/// Dimensione predefinita della quadrettatura (5 mm ≈ 14.17 pt).
pub const DEFAULT_GRID_SIZE_PT: f64 = 14.17;
/// Passo minimo sicuro per righe/quadretti (evita loop degeneri o milioni di linee).
pub const MIN_BACKGROUND_STEP_PT: f64 = 1.0;
/// Passo massimo sicuro per righe/quadretti.
pub const MAX_BACKGROUND_STEP_PT: f64 = 4096.0;
/// Numero massimo di linee disegnate per direzione in un singolo sfondo.
pub const MAX_BACKGROUND_LINES: usize = 4096;

/// Sanifica un passo di sfondo (interlinea o quadrettatura) garantendo un valore
/// finito, strettamente positivo e limitato a un intervallo sicuro per il rendering.
fn sanitize_background_step(value: f64, fallback: f64) -> f64 {
    if value.is_finite() && value > 0.0 {
        value.clamp(MIN_BACKGROUND_STEP_PT, MAX_BACKGROUND_STEP_PT)
    } else {
        fallback
    }
}

impl PageBackground {
    /// Restituisce un'interlinea sicura (finita, positiva e limitata) con fallback a 22.68 pt.
    pub fn safe_line_spacing(line_spacing: f64) -> f64 {
        sanitize_background_step(line_spacing, DEFAULT_RULED_LINE_SPACING_PT)
    }

    /// Restituisce una quadratura sicura (finita, positiva e limitata) con fallback a 14.17 pt.
    pub fn safe_grid_size(grid_size: f64) -> f64 {
        sanitize_background_step(grid_size, DEFAULT_GRID_SIZE_PT)
    }

    /// Restituisce un margine sinistro finito e in un intervallo sicuro per il rendering.
    pub fn safe_margin_left(margin_left: f64) -> f64 {
        if margin_left.is_finite() {
            margin_left.clamp(0.0, 10_000.0)
        } else {
            DEFAULT_RULED_MARGIN_LEFT_PT
        }
    }

    /// Restituisce `(line_spacing, margin_left)` sanificati per lo sfondo `Ruled`.
    pub fn ruled_metrics(&self) -> Option<(f64, f64)> {
        match self {
            Self::Ruled {
                line_spacing,
                margin_left,
            } => Some((
                Self::safe_line_spacing(*line_spacing),
                Self::safe_margin_left(*margin_left),
            )),
            _ => None,
        }
    }

    /// Restituisce `grid_size` sanificata per lo sfondo `Grid`.
    pub fn grid_metrics(&self) -> Option<f64> {
        match self {
            Self::Grid { grid_size } => Some(Self::safe_grid_size(*grid_size)),
            _ => None,
        }
    }

    /// Restituisce una copia normalizzata dello sfondo con parametri grafici sicuri.
    pub fn sanitized(&self) -> Self {
        match self {
            Self::Blank => Self::Blank,
            Self::Ruled {
                line_spacing,
                margin_left,
            } => Self::Ruled {
                line_spacing: Self::safe_line_spacing(*line_spacing),
                margin_left: Self::safe_margin_left(*margin_left),
            },
            Self::Grid { grid_size } => Self::Grid {
                grid_size: Self::safe_grid_size(*grid_size),
            },
            Self::PdfPage {
                source_path,
                page_index,
                original_width,
                original_height,
            } => Self::PdfPage {
                source_path: source_path.clone(),
                page_index: *page_index,
                original_width: *original_width,
                original_height: *original_height,
            },
        }
    }
}

/// Sanifica una dimensione di pagina: accetta valori finiti positivi e, solo se
/// consentito, `+inf` (lavagna). Qualsiasi altro valore usa il fallback A4.
pub(crate) fn sanitize_page_dimension(value: f64, fallback: f64, allow_infinite: bool) -> f64 {
    if value.is_finite() && value > 0.0 {
        value
    } else if allow_infinite && value == f64::INFINITY {
        f64::INFINITY
    } else {
        fallback
    }
}

/// Restituisce le dimensioni efficaci di una pagina per layout e query,
/// difendendosi da valori corrotti impostati direttamente sui campi pubblici.
pub(crate) fn effective_page_dimensions(page: &Page) -> (f64, f64) {
    (
        sanitize_page_dimension(page.width, A4_WIDTH_PT, true),
        sanitize_page_dimension(page.height, A4_HEIGHT_PT, true),
    )
}

/// Pagina del documento UniNote.
#[derive(Debug, Clone)]
pub struct Page {
    pub id: Uuid,
    pub index: usize,
    pub width: f64,
    pub height: f64,
    pub background: PageBackground,
    /// Elementi della pagina. Le modifiche dirette al vettore (o ai singoli item)
    /// non aggiornano automaticamente `spatial_index`: usare i metodi della pagina
    /// (`add_item`, `remove_item`, `item_mut`, `mutate_item`) oppure chiamare
    /// `rebuild_spatial_index` dopo mutazioni dirette.
    pub items: Vec<Item>,
    pub spatial_index: PageSpatialIndex,
}

impl Serialize for Page {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        use serde::ser::SerializeStruct;
        let mut state = serializer.serialize_struct("Page", 6)?;
        state.serialize_field("id", &self.id)?;
        state.serialize_field("index", &self.index)?;
        state.serialize_field("width", &SerdeDimension(self.width))?;
        state.serialize_field("height", &SerdeDimension(self.height))?;
        state.serialize_field("background", &self.background)?;
        state.serialize_field("items", &self.items)?;
        state.end()
    }
}

struct SerdeDimension(f64);

impl Serialize for SerdeDimension {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        if self.0.is_finite() {
            serializer.serialize_f64(self.0)
        } else if self.0 == f64::INFINITY {
            serializer.serialize_str("inf")
        } else if self.0 == f64::NEG_INFINITY {
            serializer.serialize_str("-inf")
        } else {
            serializer.serialize_str("nan")
        }
    }
}

fn deserialize_optional_dimension<'de, D>(deserializer: D) -> Result<Option<f64>, D::Error>
where
    D: Deserializer<'de>,
{
    struct OptionalDimensionVisitor;

    impl<'de> Visitor<'de> for OptionalDimensionVisitor {
        type Value = Option<f64>;

        fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
            formatter.write_str("un numero o una stringa (\"inf\", \"-inf\", \"nan\")")
        }

        fn visit_f64<E: de::Error>(self, value: f64) -> Result<Self::Value, E> {
            Ok(Some(value))
        }

        fn visit_i64<E: de::Error>(self, value: i64) -> Result<Self::Value, E> {
            Ok(Some(value as f64))
        }

        fn visit_u64<E: de::Error>(self, value: u64) -> Result<Self::Value, E> {
            Ok(Some(value as f64))
        }

        fn visit_str<E: de::Error>(self, value: &str) -> Result<Self::Value, E> {
            match value.to_ascii_lowercase().as_str() {
                "inf" | "+inf" | "infinity" | "+infinity" => Ok(Some(f64::INFINITY)),
                "-inf" | "-infinity" => Ok(Some(f64::NEG_INFINITY)),
                "nan" => Ok(Some(f64::NAN)),
                _ => value
                    .parse::<f64>()
                    .map(Some)
                    .map_err(|_| E::custom(format!("dimensione pagina non valida: {value}"))),
            }
        }

        fn visit_unit<E: de::Error>(self) -> Result<Self::Value, E> {
            Ok(None)
        }

        fn visit_none<E: de::Error>(self) -> Result<Self::Value, E> {
            Ok(None)
        }
    }

    deserializer.deserialize_any(OptionalDimensionVisitor)
}

impl<'de> Deserialize<'de> for Page {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        #[derive(Deserialize)]
        struct PageWire {
            id: Uuid,
            index: usize,
            #[serde(default, deserialize_with = "deserialize_optional_dimension")]
            width: Option<f64>,
            #[serde(default, deserialize_with = "deserialize_optional_dimension")]
            height: Option<f64>,
            #[serde(default)]
            background: PageBackground,
            #[serde(default)]
            items: Vec<Item>,
        }

        let wire = PageWire::deserialize(deserializer)?;
        let width = sanitize_page_dimension(wire.width.unwrap_or(A4_WIDTH_PT), A4_WIDTH_PT, true);
        let height =
            sanitize_page_dimension(wire.height.unwrap_or(A4_HEIGHT_PT), A4_HEIGHT_PT, true);
        let mut page = Self {
            id: wire.id,
            index: wire.index,
            width,
            height,
            background: wire.background,
            items: wire.items,
            spatial_index: PageSpatialIndex::empty(),
        };
        // C-07: l'indice spaziale non è serializzato, ma va sempre ricostruito
        // alla deserializzazione per evitare indici vuoti o parziali.
        page.rebuild_spatial_index();
        Ok(page)
    }
}

/// Mutatore sicuro per un singolo item: al `Drop` aggiorna l'indice spaziale
/// rimuovendo la vecchia entry e inserendo quella aggiornata (bbox/z-index).
pub struct ItemMut<'a> {
    page: &'a mut Page,
    index: usize,
    old_id: ItemId,
}

impl Deref for ItemMut<'_> {
    type Target = Item;

    fn deref(&self) -> &Self::Target {
        &self.page.items[self.index]
    }
}

impl DerefMut for ItemMut<'_> {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.page.items[self.index]
    }
}

impl Drop for ItemMut<'_> {
    fn drop(&mut self) {
        self.page.spatial_index.remove_by_id(self.old_id);
        self.page.spatial_index.insert(&self.page.items[self.index]);
    }
}

impl Default for Page {
    fn default() -> Self {
        Self::new_a4(0, PageBackground::default())
    }
}

impl Page {
    pub fn new(index: usize, background: PageBackground) -> Self {
        Self::new_a4(index, background)
    }

    pub fn new_a4(index: usize, background: PageBackground) -> Self {
        Self {
            id: Uuid::new_v4(),
            index,
            width: A4_WIDTH_PT,
            height: A4_HEIGHT_PT,
            background,
            items: Vec::new(),
            spatial_index: PageSpatialIndex::empty(),
        }
    }

    pub fn new_whiteboard(background: PageBackground) -> Self {
        Self {
            id: Uuid::new_v4(),
            index: 0,
            width: f64::INFINITY,
            height: f64::INFINITY,
            background,
            items: Vec::new(),
            spatial_index: PageSpatialIndex::empty(),
        }
    }

    /// Crea una nuova pagina a partire da una pagina PDF con dimensioni native.
    /// Dimensioni non finite o non positive ricadono sul formato A4.
    pub fn new_pdf_page(
        index: usize,
        source_path: impl Into<String>,
        page_index: usize,
        width: f64,
        height: f64,
    ) -> Self {
        let source_path = source_path.into();
        let width = sanitize_page_dimension(width, A4_WIDTH_PT, false);
        let height = sanitize_page_dimension(height, A4_HEIGHT_PT, false);
        Self {
            id: Uuid::new_v4(),
            index,
            width,
            height,
            background: PageBackground::PdfPage {
                source_path,
                page_index,
                original_width: width,
                original_height: height,
            },
            items: Vec::new(),
            spatial_index: PageSpatialIndex::empty(),
        }
    }

    /// Inserisce un nuovo elemento nella pagina e nel relativo indice spaziale R-Tree.
    /// Un `ItemId` già presente viene ignorato per preservare l'unicità dell'indice.
    pub fn add_item(&mut self, item: Item) {
        if self.items.iter().any(|it| it.id == item.id) {
            return;
        }
        self.spatial_index.insert(&item);
        self.items.push(item);
    }

    /// Rimuove un elemento dalla pagina tramite il suo ItemId, aggiornando l'indice spaziale.
    pub fn remove_item(&mut self, id: ItemId) -> Option<Item> {
        if let Some(pos) = self.items.iter().position(|it| it.id == id) {
            let item = self.items.remove(pos);
            self.spatial_index.remove_by_id(item.id);
            Some(item)
        } else {
            None
        }
    }

    /// Trova un riferimento all'elemento con l'ID specificato.
    pub fn item(&self, id: ItemId) -> Option<&Item> {
        self.items.iter().find(|it| it.id == id)
    }

    /// Trova un riferimento mutabile all'elemento con l'ID specificato.
    /// L'indice spaziale viene aggiornato automaticamente quando il guard viene rilasciato.
    pub fn item_mut(&mut self, id: ItemId) -> Option<ItemMut<'_>> {
        let index = self.items.iter().position(|it| it.id == id)?;
        Some(ItemMut {
            page: self,
            index,
            old_id: id,
        })
    }

    /// Applica una mutazione a un elemento aggiornando automaticamente l'indice spaziale.
    /// Restituisce `true` se l'elemento esiste ed è stato mutato.
    pub fn mutate_item<F>(&mut self, id: ItemId, mutate: F) -> bool
    where
        F: FnOnce(&mut Item),
    {
        if let Some(mut item) = self.item_mut(id) {
            mutate(&mut item);
            true
        } else {
            false
        }
    }

    /// Garantisce che l'indice spaziale sia popolato se la pagina contiene item
    /// ma l'indice è vuoto (es. pagina costruita direttamente o caricata legacy).
    pub(crate) fn ensure_spatial_index_ready(&mut self) {
        if self.spatial_index.is_empty() && !self.items.is_empty() {
            self.rebuild_spatial_index();
        }
    }

    /// Itera su tutti i tratti presenti nella pagina.
    pub fn strokes(&self) -> impl Iterator<Item = &Stroke> {
        self.items.iter().filter_map(|it| it.as_stroke())
    }

    /// Itera su tutte le immagini presenti nella pagina.
    pub fn images(&self) -> impl Iterator<Item = &ImageItem> {
        self.items.iter().filter_map(|it| it.as_image())
    }

    /// Itera su tutti gli elementi di testo o formule matematiche presenti nella pagina.
    pub fn texts(&self) -> impl Iterator<Item = &TextItem> {
        self.items.iter().filter_map(|it| it.as_text())
    }

    /// Ricostruisce l'indice spaziale 2D R-Tree a partire da tutti gli elementi della pagina.
    pub fn rebuild_spatial_index(&mut self) {
        self.spatial_index = PageSpatialIndex::bulk_load(&self.items);
    }
}

/// Identificatore univoco di un elemento grafico.
pub type ItemId = u64;

/// Rappresentazione di un'immagine raster posizionata su una pagina di UniNote.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ImageItem {
    pub id: Uuid,
    pub page_id: Uuid,
    pub asset_hash: String,
    pub bbox: Rect,
    pub z_index: i64,
    pub opacity: f64,
    pub original_width: u32,
    pub original_height: u32,
}

impl ImageItem {
    /// Costruisce una nuova istanza con ID autogenerato, opacità predefinita (1.0) e z_index (0).
    pub fn new(
        page_id: Uuid,
        asset_hash: impl Into<String>,
        bbox: Rect,
        original_width: u32,
        original_height: u32,
    ) -> Self {
        Self {
            id: Uuid::new_v4(),
            page_id,
            asset_hash: asset_hash.into(),
            bbox,
            z_index: 0,
            opacity: 1.0,
            original_width,
            original_height,
        }
    }

    /// Costruttore completo con tutti i parametri espliciti.
    #[allow(clippy::too_many_arguments)]
    pub fn with_id(
        id: Uuid,
        page_id: Uuid,
        asset_hash: impl Into<String>,
        bbox: Rect,
        z_index: i64,
        opacity: f64,
        original_width: u32,
        original_height: u32,
    ) -> Self {
        let opacity = if opacity.is_finite() {
            opacity.clamp(0.0, 1.0)
        } else {
            1.0
        };
        Self {
            id,
            page_id,
            asset_hash: asset_hash.into(),
            bbox,
            z_index,
            opacity,
            original_width,
            original_height,
        }
    }

    /// Larghezza corrente in punti del bounding box.
    #[inline]
    pub fn width(&self) -> f64 {
        self.bbox.width()
    }

    /// Altezza corrente in punti del bounding box.
    #[inline]
    pub fn height(&self) -> f64 {
        self.bbox.height()
    }

    /// Rapporto d'aspetto originale (larghezza / altezza).
    #[inline]
    pub fn aspect_ratio(&self) -> f64 {
        if self.original_width > 0 && self.original_height > 0 {
            self.original_width as f64 / self.original_height as f64
        } else {
            let norm = self.bbox.normalized();
            if norm.width() > 0.0 && norm.height() > 0.0 {
                let ratio = norm.width() / norm.height();
                if ratio > 0.0 && ratio.is_finite() {
                    ratio
                } else {
                    1.0
                }
            } else {
                1.0
            }
        }
    }

    /// Trasla il bounding box in-place con zero allocazioni heap.
    #[inline]
    pub fn translate(&mut self, dx: f64, dy: f64) {
        if !dx.is_finite() || !dy.is_finite() {
            return;
        }
        self.bbox = self.bbox.translate(dx, dy);
    }

    /// Scala il bounding box rispetto al perno (origin_x, origin_y).
    pub fn scale(&mut self, sx: f64, sy: f64, origin_x: f64, origin_y: f64) {
        if !sx.is_finite() || !sy.is_finite() || !origin_x.is_finite() || !origin_y.is_finite() {
            return;
        }
        let x1 = origin_x + (self.bbox.min_x - origin_x) * sx;
        let x2 = origin_x + (self.bbox.max_x - origin_x) * sx;
        let y1 = origin_y + (self.bbox.min_y - origin_y) * sy;
        let y2 = origin_y + (self.bbox.max_y - origin_y) * sy;
        self.bbox = Rect::new(x1.min(x2), y1.min(y2), x1.max(x2), y1.max(y2));
    }

    /// Scala proporzionale uniforme attorno al perno preservando il rapporto d'aspetto.
    #[inline]
    pub fn scale_proportional(&mut self, scale: f64, origin_x: f64, origin_y: f64) {
        self.scale(scale, scale, origin_x, origin_y);
    }

    /// Imposta l'opacità con saturazione sicura in [0.0, 1.0].
    #[inline]
    pub fn set_opacity(&mut self, opacity: f64) {
        if opacity.is_finite() {
            self.opacity = opacity.clamp(0.0, 1.0);
        }
    }
}

/// Livello gerarchico di un elemento di testo nella pagina.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum TextLayer {
    /// Formula sul layer di fondo (sotto inchiostro, evidenziatori e immagini per annotarvi sopra)
    Underlay,
    /// Casella di testo ordinaria (condivide lo z-index con tratti e immagini)
    #[default]
    Normal,
}

fn default_font_size() -> f64 {
    16.0
}

fn default_text_color() -> [f64; 4] {
    // Alpha 0 = colore automatico: il renderer usa il colore del tema chiaro/scuro.
    [0.0, 0.0, 0.0, 0.0]
}

/// Rappresentazione di una casella di testo o formula matematica.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TextItem {
    pub id: Uuid,
    pub page_id: Uuid,
    pub bbox: Rect,
    pub z_index: i64,
    pub raw_text: String,
    #[serde(default)]
    pub layer: TextLayer,
    #[serde(default = "default_font_size")]
    pub font_size: f64,
    #[serde(default = "default_text_color")]
    pub text_color: [f64; 4],
    #[serde(default)]
    pub background_fill: Option<[f64; 4]>,
    #[serde(default)]
    pub border_color: Option<[f64; 4]>,
}

impl TextItem {
    /// Costruisce una nuova casella di testo con ID autogenerato.
    pub fn new(page_id: Uuid, raw_text: impl Into<String>, bbox: Rect, layer: TextLayer) -> Self {
        Self {
            id: Uuid::new_v4(),
            page_id,
            bbox,
            z_index: 0,
            raw_text: raw_text.into(),
            layer,
            font_size: default_font_size(),
            text_color: default_text_color(),
            background_fill: None,
            border_color: None,
        }
    }

    /// Costruttore completo con tutti i parametri espliciti.
    #[allow(clippy::too_many_arguments)]
    pub fn with_id(
        id: Uuid,
        page_id: Uuid,
        raw_text: impl Into<String>,
        bbox: Rect,
        z_index: i64,
        layer: TextLayer,
        font_size: f64,
        text_color: [f64; 4],
        background_fill: Option<[f64; 4]>,
        border_color: Option<[f64; 4]>,
    ) -> Self {
        Self {
            id,
            page_id,
            bbox,
            z_index,
            raw_text: raw_text.into(),
            layer,
            font_size: if font_size.is_finite() && font_size > 0.0 {
                font_size
            } else {
                default_font_size()
            },
            text_color,
            background_fill,
            border_color,
        }
    }

    /// Larghezza corrente in punti del bounding box.
    #[inline]
    pub fn width(&self) -> f64 {
        self.bbox.width()
    }

    /// Altezza corrente in punti del bounding box.
    #[inline]
    pub fn height(&self) -> f64 {
        self.bbox.height()
    }

    /// Restituisce `true` se il testo appartiene al livello di fondo (sotto i tratti).
    #[inline]
    pub fn is_underlay(&self) -> bool {
        self.layer == TextLayer::Underlay
    }

    /// Trasla il bounding box in-place con zero allocazioni heap.
    #[inline]
    pub fn translate(&mut self, dx: f64, dy: f64) {
        if !dx.is_finite() || !dy.is_finite() {
            return;
        }
        self.bbox = self.bbox.translate(dx, dy);
    }

    /// Scala il bounding box rispetto al perno (origin_x, origin_y).
    pub fn scale(&mut self, sx: f64, sy: f64, origin_x: f64, origin_y: f64) {
        if !sx.is_finite() || !sy.is_finite() || !origin_x.is_finite() || !origin_y.is_finite() {
            return;
        }
        let x1 = origin_x + (self.bbox.min_x - origin_x) * sx;
        let x2 = origin_x + (self.bbox.max_x - origin_x) * sx;
        let y1 = origin_y + (self.bbox.min_y - origin_y) * sy;
        let y2 = origin_y + (self.bbox.max_y - origin_y) * sy;
        self.bbox = Rect::new(x1.min(x2), y1.min(y2), x1.max(x2), y1.max(y2));
        if sx.is_finite() && sx > 0.0 && sx == sy {
            let scaled = self.font_size * sx;
            // Nessun clamp mutante: il range tipografico è applicato solo in rendering,
            // così scala e scala inversa (undo/redo) restano simmetriche.
            if scaled.is_finite() && scaled > 0.0 {
                self.font_size = scaled;
            }
        }
    }

    /// Scala proporzionale uniforme attorno al perno.
    #[inline]
    pub fn scale_proportional(&mut self, scale: f64, origin_x: f64, origin_y: f64) {
        self.scale(scale, scale, origin_x, origin_y);
    }
}

/// Converte `Item.z_index` (`u64`) nel campo interno `i64` con saturazione
/// controllata, evitando wrap negativi per valori superiori a `i64::MAX`.
#[inline]
pub fn checked_inner_z_index(z_index: u64) -> i64 {
    i64::try_from(z_index).unwrap_or(i64::MAX)
}

/// Elemento grafico presente su una pagina.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Item {
    pub id: ItemId,
    pub z_index: u64,
    pub kind: ItemKind,
}

impl Item {
    pub fn new_stroke(id: ItemId, z_index: u64, stroke: Stroke) -> Self {
        Self {
            id,
            z_index,
            kind: ItemKind::Stroke(stroke),
        }
    }

    pub fn new_image(id: ItemId, z_index: u64, mut image: ImageItem) -> Self {
        image.z_index = checked_inner_z_index(z_index);
        Self {
            id,
            z_index,
            kind: ItemKind::Image(image),
        }
    }

    pub fn new_text(id: ItemId, z_index: u64, mut text: TextItem) -> Self {
        text.z_index = checked_inner_z_index(z_index);
        Self {
            id,
            z_index,
            kind: ItemKind::Text(text),
        }
    }

    /// Aggiorna `Item.z_index` e sincronizza il campo duplicato interno di Image/Text.
    pub fn set_z_index(&mut self, z_index: u64) {
        self.z_index = z_index;
        let inner = checked_inner_z_index(z_index);
        match &mut self.kind {
            ItemKind::Image(image) => image.z_index = inner,
            ItemKind::Text(text) => text.z_index = inner,
            ItemKind::Stroke(_) => {}
        }
    }

    /// Sincronizza metadati interni ridondanti (`page_id`, `z_index`) con l'Item.
    pub fn sync_inner_metadata(&mut self, page_id: Uuid) {
        let inner_z = checked_inner_z_index(self.z_index);
        match &mut self.kind {
            ItemKind::Image(image) => {
                image.page_id = page_id;
                image.z_index = inner_z;
            }
            ItemKind::Text(text) => {
                text.page_id = page_id;
                text.z_index = inner_z;
            }
            ItemKind::Stroke(_) => {}
        }
    }

    /// Restituisce il bounding box 2D dell'elemento a prescindere dal tipo.
    #[inline]
    pub fn bounding_box(&self) -> Option<Rect> {
        self.kind.bounding_box()
    }

    /// Trasla l'elemento in-place.
    #[inline]
    pub fn translate(&mut self, dx: f64, dy: f64) {
        self.kind.translate(dx, dy);
    }

    /// Scala l'elemento rispetto al perno indicato.
    #[inline]
    pub fn scale(&mut self, sx: f64, sy: f64, origin_x: f64, origin_y: f64) {
        self.kind.scale(sx, sy, origin_x, origin_y);
    }

    #[inline]
    pub fn as_stroke(&self) -> Option<&Stroke> {
        self.kind.as_stroke()
    }

    #[inline]
    pub fn as_stroke_mut(&mut self) -> Option<&mut Stroke> {
        self.kind.as_stroke_mut()
    }

    #[inline]
    pub fn as_image(&self) -> Option<&ImageItem> {
        self.kind.as_image()
    }

    #[inline]
    pub fn as_image_mut(&mut self) -> Option<&mut ImageItem> {
        self.kind.as_image_mut()
    }

    #[inline]
    pub fn as_text(&self) -> Option<&TextItem> {
        self.kind.as_text()
    }

    #[inline]
    pub fn as_text_mut(&mut self) -> Option<&mut TextItem> {
        self.kind.as_text_mut()
    }

    #[inline]
    pub fn is_stroke(&self) -> bool {
        matches!(self.kind, ItemKind::Stroke(_))
    }

    #[inline]
    pub fn is_image(&self) -> bool {
        matches!(self.kind, ItemKind::Image(_))
    }

    #[inline]
    pub fn is_text(&self) -> bool {
        matches!(self.kind, ItemKind::Text(_))
    }
}

/// Tipologia di contenuto di un Item.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum ItemKind {
    Stroke(Stroke),
    Image(ImageItem),
    Text(TextItem),
}

impl ItemKind {
    /// Restituisce il bounding box 2D dell'elemento a prescindere dal tipo.
    pub fn bounding_box(&self) -> Option<Rect> {
        match self {
            ItemKind::Stroke(s) => s.bounding_box(),
            ItemKind::Image(img) => Some(img.bbox),
            ItemKind::Text(t) => Some(t.bbox),
        }
    }

    /// Trasla il contenuto dell'elemento in-place.
    pub fn translate(&mut self, dx: f64, dy: f64) {
        match self {
            ItemKind::Stroke(s) => s.translate(dx, dy),
            ItemKind::Image(img) => img.translate(dx, dy),
            ItemKind::Text(t) => t.translate(dx, dy),
        }
    }

    /// Scala il contenuto dell'elemento rispetto al perno indicato.
    pub fn scale(&mut self, sx: f64, sy: f64, origin_x: f64, origin_y: f64) {
        match self {
            ItemKind::Stroke(s) => s.scale(sx, sy, origin_x, origin_y),
            ItemKind::Image(img) => img.scale(sx, sy, origin_x, origin_y),
            ItemKind::Text(t) => t.scale(sx, sy, origin_x, origin_y),
        }
    }

    #[inline]
    pub fn as_stroke(&self) -> Option<&Stroke> {
        match self {
            ItemKind::Stroke(s) => Some(s),
            _ => None,
        }
    }

    #[inline]
    pub fn as_stroke_mut(&mut self) -> Option<&mut Stroke> {
        match self {
            ItemKind::Stroke(s) => Some(s),
            _ => None,
        }
    }

    #[inline]
    pub fn as_image(&self) -> Option<&ImageItem> {
        match self {
            ItemKind::Image(img) => Some(img),
            _ => None,
        }
    }

    #[inline]
    pub fn as_image_mut(&mut self) -> Option<&mut ImageItem> {
        match self {
            ItemKind::Image(img) => Some(img),
            _ => None,
        }
    }

    #[inline]
    pub fn as_text(&self) -> Option<&TextItem> {
        match self {
            ItemKind::Text(t) => Some(t),
            _ => None,
        }
    }

    #[inline]
    pub fn as_text_mut(&mut self) -> Option<&mut TextItem> {
        match self {
            ItemKind::Text(t) => Some(t),
            _ => None,
        }
    }
}

/// Documento completo UniNote.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Document {
    pub id: Uuid,
    pub title: String,
    pub version: u32,
    #[serde(default)]
    pub format: DocumentFormat,
    pub pages: Vec<Page>,
}

impl Document {
    pub fn new_empty(title: impl Into<String>) -> Self {
        Self::new_notebook(title)
    }

    pub fn new_notebook(title: impl Into<String>) -> Self {
        let mut doc = Self {
            id: Uuid::new_v4(),
            title: title.into(),
            version: 1,
            format: DocumentFormat::Notebook,
            pages: Vec::new(),
        };
        // Aggiunge di default la prima pagina A4
        doc.pages.push(Page::new_a4(0, PageBackground::default()));
        doc
    }

    pub fn new_whiteboard(background: PageBackground) -> Self {
        Self::new_whiteboard_with_title("Lavagna Senza Titolo", background)
    }

    pub fn new_whiteboard_with_title(title: impl Into<String>, background: PageBackground) -> Self {
        let mut doc = Self {
            id: Uuid::new_v4(),
            title: title.into(),
            version: 1,
            format: DocumentFormat::Whiteboard,
            pages: Vec::new(),
        };
        doc.pages.push(Page::new_whiteboard(background));
        doc
    }

    pub fn get_page(&self, page_id: Uuid) -> Option<&Page> {
        self.pages.iter().find(|p| p.id == page_id)
    }

    pub fn get_page_mut(&mut self, page_id: Uuid) -> Option<&mut Page> {
        self.pages.iter_mut().find(|p| p.id == page_id)
    }

    pub fn add_page(&mut self, background: PageBackground) -> Uuid {
        let index = self.pages.len();
        let page = Page::new_a4(index, background);
        let id = page.id;
        self.pages.push(page);
        id
    }

    /// Calcola il rettangolo globale di una pagina considerando altezze eterogenee.
    pub fn page_rect(&self, page_index: usize) -> Option<Rect2D> {
        if page_index >= self.pages.len() {
            return None;
        }
        let mut top = crate::coordinates::PAGE_TOP_MARGIN_PT;
        for page in self.pages.iter().take(page_index) {
            let (_, height) = effective_page_dimensions(page);
            top += height + crate::coordinates::PAGE_GAP_PT;
        }
        let (width, height) = effective_page_dimensions(&self.pages[page_index]);
        Some(Rect2D::new(0.0, top, width, height))
    }

    /// Calcola in un'unica passata i rettangoli di tutte le pagine (O(P)).
    /// Utile ai renderer per evitare chiamate ripetute a `page_rect` (O(P²)).
    pub fn page_rects(&self) -> Vec<Rect2D> {
        let mut rects = Vec::with_capacity(self.pages.len());
        let mut top = crate::coordinates::PAGE_TOP_MARGIN_PT;
        for page in &self.pages {
            let (width, height) = effective_page_dimensions(page);
            rects.push(Rect2D::new(0.0, top, width, height));
            top += height + crate::coordinates::PAGE_GAP_PT;
        }
        rects
    }

    /// Trova l'indice della pagina alla coordinata Y del documento con altezze eterogenee.
    /// Restituisce `None` per documenti vuoti o coordinate `NaN`.
    pub fn find_page_index_at_y(&self, doc_y: f64) -> Option<usize> {
        if self.pages.is_empty() || doc_y.is_nan() {
            return None;
        }
        let mut top = crate::coordinates::PAGE_TOP_MARGIN_PT;
        for (i, page) in self.pages.iter().enumerate() {
            let (_, height) = effective_page_dimensions(page);
            let next_top = top + height + crate::coordinates::PAGE_GAP_PT;
            if doc_y < next_top || i == self.pages.len() - 1 {
                return Some(i);
            }
            top = next_top;
        }
        Some(self.pages.len() - 1)
    }

    /// Aggiunge una pagina PDF in coda al documento.
    pub fn add_pdf_page(
        &mut self,
        source_path: impl Into<String>,
        page_index: usize,
        width: f64,
        height: f64,
    ) -> Uuid {
        let index = self.pages.len();
        let page = Page::new_pdf_page(index, source_path, page_index, width, height);
        let id = page.id;
        self.pages.push(page);
        id
    }

    /// Restituisce il valore massimo di ItemId presente in tutte le pagine del documento,
    /// oppure 0 se il documento non contiene ancora elementi.
    pub fn max_item_id(&self) -> u64 {
        self.pages
            .iter()
            .flat_map(|p| p.items.iter().map(|item| item.id))
            .max()
            .unwrap_or(0)
    }

    /// Ricostruisce gli indici spaziali 2D R-Tree per tutte le pagine del documento.
    pub fn rebuild_spatial_indices(&mut self) {
        for page in &mut self.pages {
            page.rebuild_spatial_index();
        }
    }
}
