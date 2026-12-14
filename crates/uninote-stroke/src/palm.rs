use crate::types::{DeviceKind, InputPhase, InputSample};
use std::collections::HashSet;

/// Modalità di gestione del touchscreen.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TouchMode {
    /// Qualsiasi input touch viene ignorato a livello di canvas (nessun disegno, nessun gesto).
    Off,
    /// Il tocco è riservato esclusivamente ai gesti a due dita (pan/zoom), mai al disegno.
    GesturesOnly,
}

/// Stato corrente della macchina a stati di protezione dal palmo.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PalmState {
    /// Nessun contatto attivo.
    Idle,
    /// La penna è nel raggio di prossimità del digitizer ma non tocca il vetro.
    PenProximity,
    /// La penna è fisicamente in contatto e sta tracciando.
    PenDrawing,
    /// La penna si è appena sollevata; periodo di guardia attivo per evitare rimbalzi del palmo.
    PenCooldown,
}

/// Decisione presa dalla macchina a stati per un determinato campione di input.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InputDisposition {
    /// Il campione è accettato per il disegno (penna o mouse consentito).
    AcceptDraw,
    /// Il campione è accettato per i gesti (solo touch valido in modalità gesti).
    AcceptGesture,
    /// Il campione è rigettato e soppresso (palmo o tocco non consentito).
    Suppress,
}

/// Timeout automatico di prossimità hardware (300 ms): se lo stilo non invia campioni per 300 ms mentre è in PenProximity,
/// lo stato decade automaticamente a Idle per evitare di bloccare indefinitamente le gesture touch.
pub const PROXIMITY_TIMEOUT_NS: u64 = 300_000_000; // 300ms

/// Timeout di sicurezza per PenDrawing (500 ms): se lo stilo non invia più campioni mentre è a contatto
/// (es. Up/Cancel persi per perdita di focus o gesture del compositor), lo stato decade a Idle per
/// evitare un blocco permanente di touch e mouse.
pub const DRAWING_TIMEOUT_NS: u64 = 500_000_000; // 500ms

/// Soglia minima di pressione per considerare un campione Stylus a contatto reale col vetro.
/// Coerente con il filtro anti-blip di RULES §2.2 (< 0.065): i campioni hover o con pressione
/// assente/zero vengono trattati come prossimità e non come disegno.
const STYLUS_CONTACT_MIN_PRESSURE: f64 = 0.065;

#[inline]
fn stylus_has_contact(sample: &InputSample) -> bool {
    matches!(sample.pressure, Some(p) if p.is_finite() && p >= STYLUS_CONTACT_MIN_PRESSURE)
}

/// Motore di rifiuto del palmo con macchina a stati esplicita e tracciamento slot touch.
pub struct PalmRejectionEngine {
    state: PalmState,
    touch_mode: TouchMode,
    cooldown_ns: u64,
    last_pen_time_ns: u64,
    /// Slot touch attualmente attivi a contatto fisico con lo schermo.
    active_touch_slots: HashSet<u64>,
    /// Slot touch che sono iniziati durante un periodo di soppressione e devono essere ignorati fino al rilascio fisico.
    suppressed_touch_slots: HashSet<u64>,
    // Statistiche diagnostiche
    pub total_pen_events: u64,
    pub total_touch_events: u64,
    pub suppressed_touch_events: u64,
    pub accepted_touch_events: u64,
}

impl PalmRejectionEngine {
    pub fn new(touch_mode: TouchMode) -> Self {
        Self {
            state: PalmState::Idle,
            touch_mode,
            cooldown_ns: 200_000_000, // 200 ms di finestra di guardia predefinita
            last_pen_time_ns: 0,
            active_touch_slots: HashSet::new(),
            suppressed_touch_slots: HashSet::new(),
            total_pen_events: 0,
            total_touch_events: 0,
            suppressed_touch_events: 0,
            accepted_touch_events: 0,
        }
    }
}

impl Default for PalmRejectionEngine {
    fn default() -> Self {
        Self::new(TouchMode::GesturesOnly)
    }
}

impl PalmRejectionEngine {
    pub fn set_touch_mode(&mut self, mode: TouchMode) {
        if self.touch_mode != mode || mode == TouchMode::Off {
            // Riconcilia i set di slot al cambio modalità o all'ingresso in Off (SC-10).
            self.active_touch_slots.clear();
            self.suppressed_touch_slots.clear();
        }
        self.touch_mode = mode;
    }

    pub fn touch_mode(&self) -> TouchMode {
        self.touch_mode
    }

    pub fn current_state(&self) -> PalmState {
        self.state
    }

    pub fn active_touch_slots_count(&self) -> usize {
        self.active_touch_slots.len()
    }

    pub fn suppressed_touch_slots_count(&self) -> usize {
        self.suppressed_touch_slots.len()
    }

    pub fn is_pen_active(&self) -> bool {
        matches!(
            self.state,
            PalmState::PenDrawing | PalmState::PenProximity | PalmState::PenCooldown
        )
    }

    /// Copia gli slot touch già attivi tra quelli soppressi: un dito o palmo appoggiato
    /// prima della penna deve restare soppresso fino al rilascio fisico completo (SC-02).
    fn suppress_active_touch_slots(&mut self) {
        if self.active_touch_slots.is_empty() {
            return;
        }
        self.suppressed_touch_slots
            .extend(self.active_touch_slots.iter().copied());
    }

    /// Segnala l'ingresso o l'uscita della penna dal raggio di prossimità hardware.
    pub fn on_pen_proximity(&mut self, in_proximity: bool, timestamp_ns: u64) {
        if in_proximity {
            // Non degradare PenDrawing a PenProximity: il contatto attivo ha priorità sulla prossimità.
            if self.state != PalmState::PenDrawing {
                self.state = PalmState::PenProximity;
            }
            self.suppress_active_touch_slots();
            self.last_pen_time_ns = timestamp_ns;
        } else if matches!(self.state, PalmState::PenProximity | PalmState::PenDrawing) {
            self.suppress_active_touch_slots();
            self.state = PalmState::PenCooldown;
            self.last_pen_time_ns = timestamp_ns;
        }
    }

    /// Aggiorna il timestamp dell'ultima attività dello stilo durante un contatto attivo.
    ///
    /// Il canvas chiama questo metodo a ogni evento Motion dello stilo: senza aggiornamento
    /// un tratto lungo potrebbe superare `DRAWING_TIMEOUT_NS` e far decadere `PenDrawing`
    /// a `Idle` a metà scrittura.
    pub fn note_pen_activity(&mut self, timestamp_ns: u64) {
        if self.state == PalmState::PenDrawing {
            self.last_pen_time_ns = timestamp_ns;
        }
    }

    /// Segnala la fine del contatto dello stilo (sollevamento/pressione sotto soglia).
    /// Se lo stato è PenDrawing lo porta in PenCooldown così il timeout di disegno non resta armato.
    pub fn end_stylus_contact(&mut self, timestamp_ns: u64) {
        if self.state == PalmState::PenDrawing {
            self.state = PalmState::PenCooldown;
            self.last_pen_time_ns = timestamp_ns;
        }
    }

    /// Verifica e applica la decadenza automatica a Idle di PenProximity (300ms), PenDrawing (500ms)
    /// e PenCooldown (200ms).
    #[inline]
    fn update_timeouts(&mut self, timestamp_ns: u64) {
        if self.state == PalmState::PenProximity
            && timestamp_ns.saturating_sub(self.last_pen_time_ns) >= PROXIMITY_TIMEOUT_NS
        {
            self.state = PalmState::Idle;
        }
        if self.state == PalmState::PenDrawing
            && timestamp_ns.saturating_sub(self.last_pen_time_ns) >= DRAWING_TIMEOUT_NS
        {
            self.state = PalmState::Idle;
        }
        if self.state == PalmState::PenCooldown
            && timestamp_ns.saturating_sub(self.last_pen_time_ns) >= self.cooldown_ns
        {
            self.state = PalmState::Idle;
        }
    }

    /// Verifica rapida per decidere se un evento touch generico deve essere soppresso a livello Capture.
    pub fn should_suppress_raw_touch(
        &mut self,
        is_down: bool,
        slot_id: u64,
        timestamp_ns: u64,
    ) -> bool {
        self.total_touch_events += 1;

        if is_down {
            self.active_touch_slots.insert(slot_id);
        }

        self.update_timeouts(timestamp_ns);

        if self.touch_mode == TouchMode::Off {
            self.suppressed_touch_events += 1;
            return true;
        }

        if self.is_pen_active() {
            // Anche un Move (o il rilascio) di un dito già attivo prima della penna va
            // marcato come soppresso, così non riemerge dopo il cooldown (SC-02).
            self.suppressed_touch_slots.insert(slot_id);
            self.suppressed_touch_events += 1;
            return true;
        }

        if self.suppressed_touch_slots.contains(&slot_id) {
            self.suppressed_touch_events += 1;
            return true;
        }

        false
    }

    pub fn on_touch_release(&mut self, slot_id: u64) {
        self.active_touch_slots.remove(&slot_id);
        self.suppressed_touch_slots.remove(&slot_id);
        if self.active_touch_slots.is_empty() {
            self.suppressed_touch_slots.clear();
        }
    }

    /// Valuta un campione di input e determina se deve essere elaborato o soppresso.
    pub fn evaluate_sample(&mut self, sample: &InputSample) -> InputDisposition {
        self.update_timeouts(sample.timestamp_ns);

        match sample.device_kind {
            DeviceKind::Stylus => {
                self.total_pen_events += 1;
                self.last_pen_time_ns = sample.timestamp_ns;

                match sample.phase {
                    InputPhase::Down | InputPhase::Move => {
                        if stylus_has_contact(sample) {
                            self.state = PalmState::PenDrawing;
                        } else {
                            // Hover o campione aereo: prossimità, non disegno attivo.
                            self.state = PalmState::PenProximity;
                        }
                    }
                    InputPhase::Up | InputPhase::Cancel => {
                        self.state = PalmState::PenCooldown;
                    }
                }

                // Qualsiasi contatto touch preesistente resta soppresso fino al rilascio.
                self.suppress_active_touch_slots();

                InputDisposition::AcceptDraw
            }

            DeviceKind::Mouse => {
                // Il mouse è consentito per il disegno SOLO se la penna non è attiva/prossimità/cooldown
                if self.is_pen_active() {
                    InputDisposition::Suppress
                } else {
                    InputDisposition::AcceptDraw
                }
            }

            DeviceKind::Touch => {
                self.total_touch_events += 1;
                let is_release = matches!(sample.phase, InputPhase::Up | InputPhase::Cancel);

                if sample.phase == InputPhase::Down {
                    self.active_touch_slots.insert(sample.source_id);
                }

                // 1. In modalità TouchMode::Off tutto il touch è sempre bloccato,
                // ma i rilasci devono comunque rimuovere gli slot attivi (SC-10).
                if self.touch_mode == TouchMode::Off {
                    if is_release {
                        self.on_touch_release(sample.source_id);
                    }
                    self.suppressed_touch_events += 1;
                    return InputDisposition::Suppress;
                }

                // 2. Se la penna sta disegnando, è in prossimità o è in cooldown, sopprimi il tocco
                let pen_blocking = self.is_pen_active();

                if pen_blocking {
                    if is_release {
                        self.on_touch_release(sample.source_id);
                    } else {
                        // Registra questo slot touch (anche su Move) per ignorarlo fino al rilascio fisico completo
                        self.suppressed_touch_slots.insert(sample.source_id);
                    }
                    self.suppressed_touch_events += 1;
                    return InputDisposition::Suppress;
                }

                // 4. Se lo slot touch è iniziato mentre la penna bloccava, continua a sopprimerlo
                if self.suppressed_touch_slots.contains(&sample.source_id) {
                    if is_release {
                        self.on_touch_release(sample.source_id);
                    }
                    self.suppressed_touch_events += 1;
                    return InputDisposition::Suppress;
                }

                if is_release {
                    self.on_touch_release(sample.source_id);
                }

                // 5. In TouchMode::GesturesOnly, il tocco è ammesso SOLO come gesto, mai come disegno
                self.accepted_touch_events += 1;
                InputDisposition::AcceptGesture
            }

            DeviceKind::Unknown => InputDisposition::Suppress,
        }
    }
}
