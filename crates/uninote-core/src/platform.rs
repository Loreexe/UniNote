//! Interfacce di piattaforma indipendenti dal sistema operativo.
//!
//! Questi trait definiscono i servizi che il core e la display list si aspettano
//! dall'ambiente ospite (desktop Linux/Windows, Android, test): directory applicative,
//! misura del testo e rendering PDF. Le implementazioni concrete vivono nei crate di
//! piattaforma (`uninote-app` usa GTK/glib/Pango/Poppler, Android userà Compose/PdfRenderer),
//! così il core resta compilabile ovunque.

use std::fmt;
use std::path::{Path, PathBuf};

/// Fornisce le directory di base dell'applicazione.
///
/// L'implementazione desktop usa le directory XDG/glib, Windows usa
/// `%APPDATA%`/`%LOCALAPPDATA%`/`%USERPROFILE%\Documents`, Android riceve le
/// directory private dell'app da Kotlin.
pub trait PathsProvider {
    /// Directory di configurazione (`$XDG_CONFIG_HOME` o equivalente).
    fn config_dir(&self) -> PathBuf;
    /// Directory cache (`$XDG_CACHE_HOME` o equivalente).
    fn cache_dir(&self) -> PathBuf;
    /// Directory documenti dell'utente.
    fn documents_dir(&self) -> PathBuf;
    /// Directory temporanea.
    fn temp_dir(&self) -> PathBuf;

    /// Sottodirectory di configurazione dedicata a UniNote (`<config>/uninote`).
    fn app_config_dir(&self) -> PathBuf {
        self.config_dir().join("uninote")
    }

    /// Sottodirectory cache dedicata a UniNote (`<cache>/uninote`).
    fn app_cache_dir(&self) -> PathBuf {
        self.cache_dir().join("uninote")
    }

    /// File di configurazione dentro la directory applicativa.
    fn app_config_file(&self, name: &str) -> PathBuf {
        self.app_config_dir().join(name)
    }

    /// Cartella predefinita dei quaderni (`<documents>/UniNote`).
    fn default_notes_dir(&self) -> PathBuf {
        self.documents_dir().join("UniNote")
    }
}

/// Implementazione semplice e iniettabile di [`PathsProvider`], usata dai test e
/// dai front-end mobili che ricevono le directory dal sistema ospite.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StaticPaths {
    pub config_dir: PathBuf,
    pub cache_dir: PathBuf,
    pub documents_dir: PathBuf,
    pub temp_dir: PathBuf,
}

impl StaticPaths {
    pub fn new(
        config_dir: impl Into<PathBuf>,
        cache_dir: impl Into<PathBuf>,
        documents_dir: impl Into<PathBuf>,
        temp_dir: impl Into<PathBuf>,
    ) -> Self {
        Self {
            config_dir: config_dir.into(),
            cache_dir: cache_dir.into(),
            documents_dir: documents_dir.into(),
            temp_dir: temp_dir.into(),
        }
    }
}

impl PathsProvider for StaticPaths {
    fn config_dir(&self) -> PathBuf {
        self.config_dir.clone()
    }

    fn cache_dir(&self) -> PathBuf {
        self.cache_dir.clone()
    }

    fn documents_dir(&self) -> PathBuf {
        self.documents_dir.clone()
    }

    fn temp_dir(&self) -> PathBuf {
        self.temp_dir.clone()
    }
}

/// Metriche tipografiche di un blocco di testo.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TextMeasurement {
    /// Larghezza occupata dal testo in punti tipografici.
    pub width_pt: f64,
    /// Altezza del blocco (righe inclusi gli a capo).
    pub height_pt: f64,
    /// Distanza dalla sommità alla linea di base della prima riga.
    pub baseline_pt: f64,
}

impl TextMeasurement {
    pub fn new(width_pt: f64, height_pt: f64, baseline_pt: f64) -> Self {
        Self {
            width_pt,
            height_pt,
            baseline_pt,
        }
    }
}

/// Misura il testo per il reflow, il caret e il rendering tipografico.
///
/// L'implementazione desktop usa Pango (`pangocairo`), quella Android userà
/// `StaticLayout`/Compose; il core si limita a consumare le metriche.
pub trait TextMeasurer {
    /// Misura `text` con a capo automatico entro `max_width_pt`.
    ///
    /// `font_size_pt` è la dimensione base richiesta dal chiamante; l'implementazione
    /// può applicare il proprio font di sistema senza alterare la semantica.
    fn measure(&self, text: &str, font_size_pt: f64, max_width_pt: f64) -> TextMeasurement;
}

/// Immagine raster RGBA8888 prodotta dal rendering PDF.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RasterImage {
    pub width: u32,
    pub height: u32,
    /// Numero di byte per riga (`width * 4`).
    pub stride: usize,
    /// Pixel in ordine RGBA, riga per riga, senza padding.
    pub rgba: Vec<u8>,
}

impl RasterImage {
    /// Costruisce un'immagine validando che il buffer contenga esattamente
    /// `width * height * 4` byte.
    pub fn from_rgba(width: u32, height: u32, rgba: Vec<u8>) -> Result<Self, PdfError> {
        if width == 0 || height == 0 {
            return Err(PdfError::Render(format!(
                "dimensioni raster non valide: {width}x{height}"
            )));
        }
        let stride = usize::try_from(width)
            .ok()
            .and_then(|w| w.checked_mul(4))
            .ok_or_else(|| PdfError::Render("dimensioni raster troppo grandi".to_string()))?;
        let expected = stride
            .checked_mul(
                usize::try_from(height)
                    .map_err(|_| PdfError::Render("dimensioni raster troppo grandi".to_string()))?,
            )
            .ok_or_else(|| PdfError::Render("dimensioni raster troppo grandi".to_string()))?;
        if rgba.len() != expected {
            return Err(PdfError::Render(format!(
                "buffer RGBA di {} byte, attesi {expected} per {width}x{height}",
                rgba.len()
            )));
        }
        Ok(Self {
            width,
            height,
            stride,
            rgba,
        })
    }
}

/// Errori del backend PDF.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PdfError {
    /// Il file non è leggibile.
    Io(String),
    /// Il documento non è un PDF valido o è corrotto.
    InvalidDocument(String),
    /// Indice di pagina fuori intervallo.
    PageOutOfRange { index: usize, page_count: usize },
    /// Errore durante il rendering della pagina.
    Render(String),
}

impl fmt::Display for PdfError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            PdfError::Io(message) => write!(f, "errore I/O PDF: {message}"),
            PdfError::InvalidDocument(message) => write!(f, "documento PDF non valido: {message}"),
            PdfError::PageOutOfRange { index, page_count } => {
                write!(f, "pagina PDF {index} fuori intervallo (0..{page_count})")
            }
            PdfError::Render(message) => write!(f, "errore di rendering PDF: {message}"),
        }
    }
}

impl std::error::Error for PdfError {}

/// Backend comune per leggere, misurare e rasterizzare pagine PDF.
///
/// L'esportazione vettoriale (reiniezione delle pagine nello stesso contesto
/// grafico) resta specifica del backend desktop e non fa parte di questo contratto:
/// su Android l'export usa l'API PDF nativa.
pub trait PdfEngine {
    /// Numero di pagine del documento.
    fn page_count(&self, source: &Path) -> Result<usize, PdfError>;

    /// Dimensioni della pagina in punti tipografici (`width`, `height`).
    fn page_size_pt(&self, source: &Path, page_index: usize) -> Result<(f64, f64), PdfError>;

    /// Rasterizza una pagina a `scale` volte la dimensione nativa.
    ///
    /// `scale` deve essere finito e positivo; le implementazioni possono applicare un
    /// clamp difensivo e restituire [`PdfError::Render`] per input non validi.
    fn render_page_rgba(
        &self,
        source: &Path,
        page_index: usize,
        scale: f64,
    ) -> Result<RasterImage, PdfError>;
}
