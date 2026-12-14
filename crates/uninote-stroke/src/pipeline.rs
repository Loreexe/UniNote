use crate::filter::{OneEuroConfig, OneEuroPointFilter, OneEuroScalar};
use crate::geometry::{compute_width, dot_max_travel, is_discrete_dot};
pub use crate::types::PipelineMode;
use crate::types::{DeviceKind, InputPhase, InputSample, Rect, Stroke, StrokePoint, StrokeStyle};

/// Soglia predefinita del filtro anti-blip/anti-hover, allineata a RULES §2.2 (< 0.065).
pub const DEFAULT_ANTI_HOVER_BLIP_THRESHOLD: f64 = 0.065;

/// Configurazione della pipeline di acquisizione del tratto.
///
/// I valori predefiniti rispecchiano RULES §2.2 (soglia anti-blip 0.065, filtro attivo).
/// Il collegamento alle preferenze utente (`anti_hover_enabled`,
/// `anti_hover_blip_threshold`) verrà effettuato nel chiamante applicativo.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct StrokeConfig {
    /// Abilita il filtro anti-hover/anti-blip su pressione assente o sotto soglia.
    pub anti_hover_enabled: bool,
    /// Soglia minima di pressione per accettare un contatto reale (default 0.065).
    pub anti_hover_blip_threshold: f64,
}

impl Default for StrokeConfig {
    fn default() -> Self {
        Self {
            anti_hover_enabled: true,
            anti_hover_blip_threshold: DEFAULT_ANTI_HOVER_BLIP_THRESHOLD,
        }
    }
}

impl StrokeConfig {
    /// Normalizza valori non validi riportando la soglia al default di progetto.
    fn sanitized(self) -> Self {
        if !self.anti_hover_blip_threshold.is_finite() || self.anti_hover_blip_threshold < 0.0 {
            Self {
                anti_hover_blip_threshold: DEFAULT_ANTI_HOVER_BLIP_THRESHOLD,
                ..self
            }
        } else {
            Self {
                anti_hover_blip_threshold: self.anti_hover_blip_threshold.clamp(0.0, 1.0),
                ..self
            }
        }
    }

    /// Verifica se il campione rappresenta un contatto accettabile secondo la configurazione.
    #[inline]
    fn accepts_pressure(&self, device_kind: DeviceKind, pressure: Option<f64>) -> bool {
        if !self.anti_hover_enabled {
            // Filtro disattivato esplicitamente: si scartano solo pressioni non finite.
            return match pressure {
                Some(p) => p.is_finite(),
                None => true,
            };
        }
        match pressure {
            Some(p) => p.is_finite() && p >= self.anti_hover_blip_threshold,
            // Gli stilo senza pressione sono eventi aerei/hover: mai contatto.
            None => device_kind != DeviceKind::Stylus,
        }
    }
}

/// Costruttore di un singolo tratto a partire dal flusso di campioni di input.
pub struct StrokeBuilder {
    pub stroke: Stroke,
    mode: PipelineMode,
    config: StrokeConfig,
    point_filter: OneEuroPointFilter,
    pressure_filter: OneEuroScalar,
    /// `Down` ricevuto ma non ancora promosso a contatto reale (pending_down).
    pending_down: bool,
    samples_received: u64,
    samples_dropped: u64,
}

impl StrokeBuilder {
    pub fn new(id: u64, style: StrokeStyle, mode: PipelineMode) -> Self {
        Self::with_config(id, style, mode, StrokeConfig::default())
    }

    /// Costruttore con configurazione esplicita (soglie anti-blip e flag anti-hover).
    pub fn with_config(
        id: u64,
        style: StrokeStyle,
        mode: PipelineMode,
        config: StrokeConfig,
    ) -> Self {
        let point_filter = OneEuroPointFilter::new(OneEuroConfig::default());
        let pressure_filter = OneEuroScalar::new(OneEuroConfig {
            min_cutoff: 3.0,
            beta: 0.02,
            d_cutoff: 1.0,
        });

        Self {
            stroke: Stroke::new(id, style, mode),
            mode,
            config: config.sanitized(),
            point_filter,
            pressure_filter,
            pending_down: false,
            samples_received: 0,
            samples_dropped: 0,
        }
    }

    /// Configurazione effettiva usata dalla pipeline.
    pub fn config(&self) -> StrokeConfig {
        self.config
    }

    /// Indica se è in corso un `Down` in attesa di superare la soglia di contatto.
    pub fn has_pending_down(&self) -> bool {
        self.pending_down
    }

    /// Crea il punto geometrico a partire dal campione accettato, uniformando pressione e larghezza.
    fn emit_point(&mut self, sample: &InputSample) -> StrokePoint {
        let (x, y) = match self.mode {
            PipelineMode::Baseline | PipelineMode::CatmullRomSpline => sample.position,
            PipelineMode::OneEuroFiltered => {
                self.point_filter
                    .filter(sample.position.0, sample.position.1, sample.timestamp_ns)
            }
        };

        let effective_pressure = match sample.pressure {
            Some(p) => {
                let clamped = p.clamp(0.0, 1.0);
                match self.mode {
                    PipelineMode::Baseline => clamped,
                    PipelineMode::CatmullRomSpline | PipelineMode::OneEuroFiltered => {
                        let t_s = (sample.timestamp_ns as f64) / 1_000_000_000.0;
                        self.pressure_filter.filter(clamped, t_s)
                    }
                }
            }
            None => 0.5,
        };

        // La larghezza deriva dalla stessa pressione effettiva registrata nel punto,
        // evitando incoerenze tra pressione filtrata e spessore (SC-05).
        let width = match sample.pressure {
            Some(_) => compute_width(Some(effective_pressure), &self.stroke.style),
            None => compute_width(None, &self.stroke.style),
        };

        let pt = StrokePoint {
            x,
            y,
            pressure: effective_pressure,
            width,
            timestamp_ns: sample.timestamp_ns,
        };

        let pt_box = Rect::from_point(pt.x, pt.y, pt.width / 2.0);
        self.stroke.cached_bbox = Some(match self.stroke.cached_bbox {
            Some(existing) => existing.union(&pt_box),
            None => pt_box,
        });
        self.stroke.points.push(pt.clone());
        pt
    }

    /// Riceve un nuovo campione di input ed emette il punto geometrico corrispondente se valido.
    pub fn process_sample(&mut self, sample: InputSample) -> Option<StrokePoint> {
        self.samples_received += 1;
        self.stroke.raw_samples.push(sample.clone());

        match sample.phase {
            InputPhase::Down => {
                self.point_filter.reset();
                self.pressure_filter.reset();

                // Ancoraggio pending_down: il contatto non nasce finché la pressione non
                // supera la soglia configurata (anti-hover/anti-blip, RULES §2.2).
                if !self
                    .config
                    .accepts_pressure(sample.device_kind, sample.pressure)
                {
                    self.pending_down = true;
                    self.samples_dropped += 1;
                    return None;
                }

                self.pending_down = false;
                Some(self.emit_point(&sample))
            }

            InputPhase::Move => {
                // Controllo duplicati esatti consecutivi: scarta solo se posizione E pressione sono invariate
                if let Some(last_raw) = self
                    .stroke
                    .raw_samples
                    .get(self.stroke.raw_samples.len().saturating_sub(2))
                {
                    if (last_raw.position.0 - sample.position.0).abs() < 1e-4
                        && (last_raw.position.1 - sample.position.1).abs() < 1e-4
                        && last_raw.pressure == sample.pressure
                    {
                        self.samples_dropped += 1;
                        return None;
                    }
                }

                // Controllo stacco punta/anti-hover: applica la soglia configurata
                // (default 0.065 come RULES §2.2) invece di costanti hardcoded.
                if !self
                    .config
                    .accepts_pressure(sample.device_kind, sample.pressure)
                {
                    self.samples_dropped += 1;
                    return None;
                }

                self.pending_down = false;
                Some(self.emit_point(&sample))
            }

            InputPhase::Up => {
                self.pending_down = false;
                // Finalizzazione del tratto: calcola soglia dinamica proporzionale al calibro base della penna
                let max_travel = dot_max_travel(self.stroke.style.base_width);
                self.stroke.is_dot = is_discrete_dot(&self.stroke.points, max_travel);
                None
            }

            InputPhase::Cancel => {
                self.pending_down = false;
                self.stroke.points.clear();
                None
            }
        }
    }

    /// Conclude il tratto e restituisce la struttura Stroke completa.
    pub fn finish(mut self) -> Stroke {
        // Un singolo punto sotto soglia non deve mai diventare un dot visibile.
        if self.config.anti_hover_enabled && self.stroke.points.len() == 1 {
            let below_threshold = self.stroke.points[0].pressure
                < self.config.anti_hover_blip_threshold
                || !self.stroke.points[0].pressure.is_finite();
            if below_threshold {
                self.stroke.points.clear();
            }
        }

        // Rifilatura delle code aeree (Tail Trimming): usa la soglia anti-blip configurata
        // (default RULES 0.065) per eliminare sbavature terminali di hover/rilascio.
        let tail_threshold = if self.config.anti_hover_enabled {
            self.config.anti_hover_blip_threshold
        } else {
            0.05
        };
        while self.stroke.points.len() > 1 {
            if let Some(last) = self.stroke.points.last() {
                if last.pressure <= tail_threshold {
                    self.stroke.points.pop();
                    continue;
                }
            }
            break;
        }

        let max_travel = dot_max_travel(self.stroke.style.base_width);
        self.stroke.is_dot = is_discrete_dot(&self.stroke.points, max_travel);
        self.stroke.recompute_cache();
        self.stroke
    }

    pub fn samples_stats(&self) -> (u64, u64) {
        (self.samples_received, self.samples_dropped)
    }
}
