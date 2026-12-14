use crate::palm::{InputDisposition, PalmRejectionEngine, TouchMode};
use crate::pipeline::{PipelineMode, StrokeBuilder};
use crate::types::{DeviceKind, InputPhase, InputSample, Stroke, StrokeStyle};
use serde::{Deserialize, Serialize};

/// Sessione registrata di campioni di input grezzi per riproduzione e test deterministici.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RecordedSession {
    pub name: String,
    pub samples: Vec<InputSample>,
}

impl RecordedSession {
    pub fn new(name: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            samples: Vec::new(),
        }
    }

    pub fn record_sample(&mut self, sample: InputSample) {
        self.samples.push(sample);
    }

    pub fn to_json(&self) -> Result<String, serde_json::Error> {
        serde_json::to_string_pretty(self)
    }

    pub fn from_json(json_str: &str) -> Result<Self, serde_json::Error> {
        serde_json::from_str(json_str)
    }

    /// Riproduce l'intera sessione attraverso la pipeline con una modalità specificata,
    /// applicando la stessa palm rejection del runtime e instradando i campioni per
    /// dispositivo/sorgente (SC-16).
    pub fn replay(&self, mode: PipelineMode, style: StrokeStyle) -> Vec<Stroke> {
        let mut strokes = Vec::new();
        let mut current_builder: Option<StrokeBuilder> = None;
        let mut current_source: Option<(DeviceKind, u64)> = None;
        let mut stroke_id = 1u64;
        let mut engine = PalmRejectionEngine::new(TouchMode::GesturesOnly);

        for sample in &self.samples {
            let disposition = engine.evaluate_sample(sample);
            if disposition != InputDisposition::AcceptDraw {
                continue;
            }
            let sample_source = (sample.device_kind, sample.source_id);

            match sample.phase {
                InputPhase::Down => {
                    // Un nuovo Down mentre un tratto è ancora aperto finalizza il precedente
                    // invece di perderlo silenziosamente.
                    if let Some(previous) = current_builder.take() {
                        strokes.push(previous.finish());
                    }
                    let mut builder = StrokeBuilder::new(stroke_id, style.clone(), mode);
                    stroke_id += 1;
                    builder.process_sample_ref(sample);
                    current_builder = Some(builder);
                    current_source = Some(sample_source);
                }
                InputPhase::Move => {
                    if current_source == Some(sample_source) {
                        if let Some(ref mut builder) = current_builder {
                            builder.process_sample_ref(sample);
                        }
                    }
                }
                InputPhase::Up => {
                    if current_source == Some(sample_source) {
                        if let Some(mut builder) = current_builder.take() {
                            builder.process_sample_ref(sample);
                            strokes.push(builder.finish());
                        }
                        current_source = None;
                    }
                }
                InputPhase::Cancel => {
                    if current_source == Some(sample_source) {
                        if let Some(mut builder) = current_builder.take() {
                            // Inoltra il Cancel al builder prima di scartarlo.
                            builder.process_sample_ref(sample);
                        }
                        current_source = None;
                    }
                }
            }
        }

        if let Some(builder) = current_builder {
            strokes.push(builder.finish());
        }

        strokes
    }
}
