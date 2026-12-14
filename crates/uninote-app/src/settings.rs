use crate::icons::{create_icon, IconKind};
use crate::preferences::{
    AppPreferences, BarrelButtonAction, FullAppSettingsModel, PressureCurve, StylusSensitivity,
    ThemeMode,
};
use gtk4::cairo::Context;
use gtk4::gdk;
use gtk4::gio;
use gtk4::gio::prelude::FileExtManual;
use gtk4::prelude::*;
use gtk4::{
    Adjustment, Align, Box as GtkBox, Button, DrawingArea, Entry, GestureStylus, Label,
    Orientation, ProgressBar, Scale, SpinButton, Switch,
};
use libadwaita::prelude::*;
use libadwaita::{
    ActionRow, ComboRow, PreferencesGroup, PreferencesPage, PreferencesWindow, SwitchRow,
};
use std::cell::{Cell, RefCell};
use std::cmp::Ordering;
use std::path::PathBuf;
use std::rc::Rc;
use std::time::Duration;

/// Registro di listener di cambio impostazioni (più listener possono coesistere).
type SettingsListener = Rc<dyn Fn(&FullAppSettingsModel)>;
pub type SettingsChangedCallback = Rc<RefCell<Vec<SettingsListener>>>;

/// Funzione di persistenza iniettabile (default: salvataggio sul percorso standard).
type PersistFn = Rc<dyn Fn(&FullAppSettingsModel) -> Result<(), String>>;

/// Callback di riallineamento di un widget al modello.
type UiRefresher = Box<dyn Fn(&FullAppSettingsModel)>;

/// Versione corrente dell'applicazione mostrata nella scheda GitHub.
pub const APP_VERSION: &str = env!("CARGO_PKG_VERSION");

/// Etichetta versione con prefisso `v` (usata nel badge del titolo e nella scheda GitHub).
pub const APP_VERSION_LABEL: &str = concat!("v", env!("CARGO_PKG_VERSION"));

/// URL del repository ufficiale UniNote.
pub const GITHUB_REPO_URL: &str = "https://github.com/Loreexe/UniNote";
/// URL per l'apertura di una nuova segnalazione (bug o feedback).
pub const GITHUB_NEW_ISSUE_URL: &str = "https://github.com/Loreexe/UniNote/issues/new";
/// URL delle note di rilascio ufficiali.
pub const GITHUB_RELEASES_URL: &str = "https://github.com/Loreexe/UniNote/releases";
/// URL del testo integrale della licenza GNU General Public License v3.0.
pub const GPL_3_0_LICENSE_URL: &str = "https://www.gnu.org/licenses/gpl-3.0.html";
/// Endpoint pubblico interrogato dal pulsante "Verifica Aggiornamenti".
const GITHUB_LATEST_RELEASE_API: &str =
    "https://api.github.com/repos/Loreexe/UniNote/releases/latest";

thread_local! {
    static SHARED_SETTINGS_MODEL: RefCell<Option<std::rc::Weak<RefCell<FullAppSettingsModel>>>> =
        const { RefCell::new(None) };
    static UI_REGISTRIES: RefCell<Vec<(usize, std::rc::Weak<UiRefreshRegistry>)>> =
        const { RefCell::new(Vec::new()) };
    static CONTROLLERS: RefCell<Vec<(usize, std::rc::Weak<SettingsControllerInner>)>> =
        const { RefCell::new(Vec::new()) };
}

/// Guardia RAII per il flag di sincronizzazione UI contro callback rientranti.
struct SyncGuard(Rc<Cell<bool>>);

impl Drop for SyncGuard {
    fn drop(&mut self) {
        self.0.set(false);
    }
}

/// Registro dei binding widget→modello per aggiornare la UI quando il modello
/// viene modificato dall'esterno o da un'altra finestra condivisa.
struct UiRefreshRegistry {
    model_ptr: usize,
    syncing: Rc<Cell<bool>>,
    refreshers: RefCell<Vec<UiRefresher>>,
}

impl UiRefreshRegistry {
    fn new(model_ptr: usize, syncing: Rc<Cell<bool>>) -> Rc<Self> {
        Rc::new(Self {
            model_ptr,
            syncing,
            refreshers: RefCell::new(Vec::new()),
        })
    }

    fn add<F>(&self, refresher: F)
    where
        F: Fn(&FullAppSettingsModel) + 'static,
    {
        self.refreshers.borrow_mut().push(Box::new(refresher));
    }

    fn refresh(&self, model: &FullAppSettingsModel) {
        let _guard = SyncGuard(self.syncing.clone());
        self.syncing.set(true);
        let refreshers = self.refreshers.borrow();
        for refresher in refreshers.iter() {
            refresher(model);
        }
    }

    fn register_global(self: &Rc<Self>) {
        UI_REGISTRIES.with(|registries| {
            registries
                .borrow_mut()
                .push((self.model_ptr, Rc::downgrade(self)));
        });
    }
}

struct SettingsControllerInner {
    settings: Rc<RefCell<FullAppSettingsModel>>,
    on_changed: SettingsChangedCallback,
    persist: PersistFn,
    prefs_path: PathBuf,
    tool_prefs: RefCell<Option<AppPreferences>>,
    syncing: Rc<Cell<bool>>,
    dirty: Cell<bool>,
    prefs_dirty: Cell<bool>,
    pending_source: RefCell<Option<glib::SourceId>>,
    last_error: RefCell<Option<String>>,
}

#[derive(Clone)]
struct SettingsController {
    inner: Rc<SettingsControllerInner>,
}

impl SettingsController {
    fn new(
        settings: Rc<RefCell<FullAppSettingsModel>>,
        on_changed: SettingsChangedCallback,
        persist: PersistFn,
        prefs_path: PathBuf,
        tool_prefs: Option<AppPreferences>,
        syncing: Rc<Cell<bool>>,
    ) -> Self {
        let controller = Self {
            inner: Rc::new(SettingsControllerInner {
                settings,
                on_changed,
                persist,
                prefs_path,
                tool_prefs: RefCell::new(tool_prefs),
                syncing,
                dirty: Cell::new(false),
                prefs_dirty: Cell::new(false),
                pending_source: RefCell::new(None),
                last_error: RefCell::new(None),
            }),
        };
        let model_ptr = Rc::as_ptr(&controller.inner.settings) as usize;
        CONTROLLERS.with(|controllers| {
            controllers
                .borrow_mut()
                .push((model_ptr, Rc::downgrade(&controller.inner)));
        });
        controller
    }

    fn settings(&self) -> Rc<RefCell<FullAppSettingsModel>> {
        self.inner.settings.clone()
    }

    fn is_syncing(&self) -> bool {
        self.inner.syncing.get()
    }

    fn last_error(&self) -> Option<String> {
        self.inner.last_error.borrow().clone()
    }

    /// Esegue una mutazione del modello, applica `sanitize()`, pianifica un
    /// salvataggio con debounce e propaga il nuovo snapshot a UI e listener.
    fn update<F>(&self, mutate: F)
    where
        F: FnOnce(&mut FullAppSettingsModel),
    {
        if self.is_syncing() {
            return;
        }
        {
            let mut model = self.inner.settings.borrow_mut();
            mutate(&mut model);
            model.sanitize();
        }
        self.inner.dirty.set(true);
        self.schedule_save();
        let snapshot = self.inner.settings.borrow().clone();
        trigger_model_changed(Rc::as_ptr(&self.inner.settings) as usize, &snapshot);
    }

    /// Applica una modifica alle preferenze strumento in memoria.
    fn update_tool_preferences<F>(&self, mutate: F) -> Result<(), String>
    where
        F: FnOnce(&mut AppPreferences),
    {
        let mut guard = self.inner.tool_prefs.borrow_mut();
        let Some(prefs) = guard.as_mut() else {
            return Err(
                "File preferenze non valido o illeggibile: modifica non salvata.".to_string(),
            );
        };
        mutate(prefs);
        prefs.sanitize_in_place();
        self.inner.prefs_dirty.set(true);
        drop(guard);
        self.schedule_save();
        Ok(())
    }

    fn schedule_save(&self) {
        if self.inner.pending_source.borrow().is_some() {
            return;
        }
        let controller = self.clone();
        let source_id = glib::timeout_add_local_once(Duration::from_millis(250), move || {
            *controller.inner.pending_source.borrow_mut() = None;
            controller.flush();
        });
        *self.inner.pending_source.borrow_mut() = Some(source_id);
    }

    fn flush(&self) {
        if let Some(source_id) = self.inner.pending_source.borrow_mut().take() {
            source_id.remove();
        }
        if self.inner.prefs_dirty.replace(false) {
            let prefs = self.inner.tool_prefs.borrow().clone();
            if let Some(prefs) = prefs {
                if let Err(err) = prefs.save_to_path(&self.inner.prefs_path) {
                    *self.inner.last_error.borrow_mut() =
                        Some(format!("Impossibile salvare preferences.json: {err}"));
                }
            }
        }
        if self.inner.dirty.replace(false) {
            let mut snapshot = self.inner.settings.borrow().clone();
            snapshot.sanitize();
            if let Err(err) = (self.inner.persist)(&snapshot) {
                *self.inner.last_error.borrow_mut() =
                    Some(format!("Impossibile salvare settings.json: {err}"));
            }
        }
    }

    /// Propaga lo stato corrente a UI e listener senza mutare il modello.
    fn refresh_and_notify(&self) {
        let snapshot = self.inner.settings.borrow().clone();
        trigger_model_changed(Rc::as_ptr(&self.inner.settings) as usize, &snapshot);
    }
}

fn refresh_registries_for_model(model_ptr: usize, snapshot: &FullAppSettingsModel) {
    UI_REGISTRIES.with(|registries| {
        let list: Vec<Rc<UiRefreshRegistry>> = {
            let mut entries = registries.borrow_mut();
            entries.retain(|(_, weak)| weak.strong_count() > 0);
            entries
                .iter()
                .filter_map(|(ptr, weak)| {
                    if *ptr == model_ptr {
                        weak.upgrade()
                    } else {
                        None
                    }
                })
                .collect()
        };
        for registry in list {
            registry.refresh(snapshot);
        }
    });
}

fn trigger_model_changed(model_ptr: usize, snapshot: &FullAppSettingsModel) {
    refresh_registries_for_model(model_ptr, snapshot);
    CONTROLLERS.with(|controllers| {
        let list: Vec<Rc<SettingsControllerInner>> = {
            let mut entries = controllers.borrow_mut();
            entries.retain(|(_, weak)| weak.strong_count() > 0);
            entries
                .iter()
                .filter_map(|(ptr, weak)| {
                    if *ptr == model_ptr {
                        weak.upgrade()
                    } else {
                        None
                    }
                })
                .collect()
        };
        for inner in list {
            let listeners = inner.on_changed.borrow().clone();
            for listener in listeners {
                listener(snapshot);
            }
        }
    });
}

fn compare_prerelease(current: &str, latest: &str) -> Ordering {
    match (current.is_empty(), latest.is_empty()) {
        (true, true) => Ordering::Equal,
        (true, false) => Ordering::Greater,
        (false, true) => Ordering::Less,
        (false, false) => {
            for (a, b) in current.split('.').zip(latest.split('.')) {
                let ordering = match (a.parse::<u64>(), b.parse::<u64>()) {
                    (Ok(na), Ok(nb)) => na.cmp(&nb),
                    (Ok(_), Err(_)) => Ordering::Less,
                    (Err(_), Ok(_)) => Ordering::Greater,
                    (Err(_), Err(_)) => a.cmp(b),
                };
                if ordering != Ordering::Equal {
                    return ordering;
                }
            }
            current.split('.').count().cmp(&latest.split('.').count())
        }
    }
}

fn parse_semver(version: &str) -> Option<(u64, u64, u64, String)> {
    let version = version.trim();
    let version = version
        .strip_prefix('v')
        .or_else(|| version.strip_prefix('V'))
        .unwrap_or(version);
    let version = version.split('+').next().unwrap_or(version);
    let (core, prerelease) = match version.split_once('-') {
        Some((core, pre)) => (core, pre.to_string()),
        None => (version, String::new()),
    };
    let mut parts = core.split('.');
    let major = parts.next()?.parse::<u64>().ok()?;
    let minor = parts.next().unwrap_or("0").parse::<u64>().ok()?;
    let patch = parts.next().unwrap_or("0").parse::<u64>().ok()?;
    if parts.next().is_some() {
        return None;
    }
    Some((major, minor, patch, prerelease))
}

/// Confronta due versioni SemVer (`current` vs `latest`), accettando prefisso `v/V`,
/// componenti minori/patch omessi, build metadata e suffissi pre-release.
pub fn compare_versions(current: &str, latest: &str) -> Option<Ordering> {
    let (cur_major, cur_minor, cur_patch, cur_pre) = parse_semver(current)?;
    let (lat_major, lat_minor, lat_patch, lat_pre) = parse_semver(latest)?;
    Some(
        (cur_major, cur_minor, cur_patch)
            .cmp(&(lat_major, lat_minor, lat_patch))
            .then_with(|| compare_prerelease(&cur_pre, &lat_pre)),
    )
}

/// Finestra preferenze nativa Adwaita / DMS multi-scheda.
pub struct UniNoteSettingsWindow {
    window: PreferencesWindow,
    settings: Rc<RefCell<FullAppSettingsModel>>,
    on_changed: SettingsChangedCallback,
    controller: SettingsController,
    /// Mantiene vivi i binding widget→modello finché la finestra esiste.
    _ui_registry: Rc<UiRefreshRegistry>,
    /// Mantiene vivo lo stato condiviso finché la finestra esiste, evitando cicli
    /// Rc tra switch e stato tramite l'uso di riferimenti deboli nelle closure.
    _advanced: AdvancedState,
}

impl Default for UniNoteSettingsWindow {
    fn default() -> Self {
        Self::new()
    }
}

// ============================================================================
// STATO CONDIVISO DELLA VISTA AVANZATA
// ============================================================================

/// Callback di visibilità registrato dai gruppi tecnici della vista avanzata.
type AdvancedVisibilityHook = Rc<dyn Fn(bool)>;

/// Stato condiviso della modalità "Opzioni Avanzate" tra le schede della finestra.
///
/// Lo switch "Opzioni Avanzate" è replicato in testa alle schede che espongono
/// parametri tecnici: tutte le occorrenze riflettono e aggiornano lo stesso stato.
#[derive(Clone)]
struct AdvancedState {
    enabled: Rc<Cell<bool>>,
    syncing: Rc<Cell<bool>>,
    switches: Rc<RefCell<Vec<SwitchRow>>>,
    hooks: Rc<RefCell<Vec<AdvancedVisibilityHook>>>,
}

/// Riferimento debole allo stato avanzato condiviso, usato dalle closure dei widget
/// per non creare cicli `Rc` con gli switch registrati.
#[derive(Clone)]
struct WeakAdvancedState {
    enabled: std::rc::Weak<Cell<bool>>,
    syncing: std::rc::Weak<Cell<bool>>,
    switches: std::rc::Weak<RefCell<Vec<SwitchRow>>>,
    hooks: std::rc::Weak<RefCell<Vec<AdvancedVisibilityHook>>>,
}

impl WeakAdvancedState {
    fn upgrade(&self) -> Option<AdvancedState> {
        Some(AdvancedState {
            enabled: self.enabled.upgrade()?,
            syncing: self.syncing.upgrade()?,
            switches: self.switches.upgrade()?,
            hooks: self.hooks.upgrade()?,
        })
    }
}

impl AdvancedState {
    /// Crea lo stato inizializzandolo dal valore persistito nel modello.
    fn new(initial: bool) -> Self {
        Self {
            enabled: Rc::new(Cell::new(initial)),
            syncing: Rc::new(Cell::new(false)),
            switches: Rc::new(RefCell::new(Vec::new())),
            hooks: Rc::new(RefCell::new(Vec::new())),
        }
    }

    /// Restituisce `true` se la vista avanzata è attiva.
    fn is_enabled(&self) -> bool {
        self.enabled.get()
    }

    /// Restituisce `true` se lo stato è in fase di propagazione (per evitare cicli).
    fn is_syncing(&self) -> bool {
        self.syncing.get()
    }

    /// Crea un riferimento debole allo stato condiviso.
    fn downgrade(&self) -> WeakAdvancedState {
        WeakAdvancedState {
            enabled: Rc::downgrade(&self.enabled),
            syncing: Rc::downgrade(&self.syncing),
            switches: Rc::downgrade(&self.switches),
            hooks: Rc::downgrade(&self.hooks),
        }
    }

    /// Registra uno switch "Opzioni Avanzate" da tenere allineato allo stato.
    fn register_switch(&self, row: SwitchRow) {
        self.switches.borrow_mut().push(row);
    }

    /// Registra un callback di visibilità per i gruppi tecnici.
    fn register_visibility_hook(&self, hook: AdvancedVisibilityHook) {
        self.hooks.borrow_mut().push(hook);
    }

    /// Propaga il nuovo stato a tutti gli switch registrati e ai gruppi tecnici.
    fn set_enabled(&self, value: bool) {
        self.enabled.set(value);

        let switches: Vec<SwitchRow> = self.switches.borrow().clone();
        self.syncing.set(true);
        for row in switches {
            row.set_active(value);
        }
        self.syncing.set(false);

        let hooks: Vec<AdvancedVisibilityHook> = self.hooks.borrow().clone();
        for hook in hooks {
            hook(value);
        }
    }
}

// ============================================================================
// FUNZIONI DI SUPPORTO
// ============================================================================

/// Traduce una curva di pressione tecnica nell'indice del selettore avanzato.
fn curve_index(curve: PressureCurve) -> u32 {
    match curve {
        PressureCurve::Linear => 0,
        PressureCurve::Soft => 1,
        PressureCurve::Hard => 2,
    }
}

/// Traduce l'indice del selettore avanzato in una curva di pressione tecnica.
fn curve_from_index(index: u32) -> PressureCurve {
    match index {
        1 => PressureCurve::Soft,
        2 => PressureCurve::Hard,
        _ => PressureCurve::Linear,
    }
}

/// Crea una riga `AdwActionRow` con pulsante collegamento verso un URI esterno,
/// esponendo l'eventuale errore di apertura direttamente nel sottotitolo della riga.
pub fn link_row_with_launcher<F>(
    title: &str,
    subtitle: &str,
    uri: &str,
    button_label: &str,
    launcher: F,
) -> ActionRow
where
    F: Fn(&str) -> Result<(), String> + 'static,
{
    let row = ActionRow::builder().title(title).subtitle(subtitle).build();
    let button = Button::builder()
        .label(button_label)
        .valign(Align::Center)
        .css_classes(["dms-settings-btn"])
        .build();

    let uri = uri.to_string();
    let original_subtitle = subtitle.to_string();
    let row_weak = row.downgrade();
    let launcher = Rc::new(launcher);
    button.connect_clicked(move |_| match launcher(&uri) {
        Ok(()) => {
            if let Some(row) = row_weak.upgrade() {
                row.set_subtitle(&original_subtitle);
            }
        }
        Err(err) => {
            eprintln!("UniNote: impossibile aprire l'URI '{uri}': {err}");
            if let Some(row) = row_weak.upgrade() {
                row.set_subtitle(&format!(
                    "{original_subtitle} — Impossibile aprire {uri}: {err}"
                ));
            }
        }
    });
    row.add_suffix(&button);
    row.set_activatable_widget(Some(&button));
    row
}

/// Crea una riga `AdwActionRow` con pulsante collegamento verso un URI esterno.
fn link_row(title: &str, subtitle: &str, uri: &str, button_label: &str) -> ActionRow {
    link_row_with_launcher(title, subtitle, uri, button_label, |uri| {
        gio::AppInfo::launch_default_for_uri(uri, None::<&gio::AppLaunchContext>)
            .map(|_| ())
            .map_err(|err| err.to_string())
    })
}

/// Costruisce lo switch "Opzioni Avanzate" replicato in testa alle schede tecniche.
fn build_advanced_switch(controller: &SettingsController, advanced: &AdvancedState) -> SwitchRow {
    let row = SwitchRow::builder()
        .title("Opzioni Avanzate")
        .subtitle(
            "Mostra i parametri tecnici di calibrazione fine del digitizer (soglie, filtri 1€, anti-hover, palm rejection).",
        )
        .active(advanced.is_enabled())
        .can_focus(false)
        .build();

    let adv_state = advanced.downgrade();
    let ctrl = controller.clone();
    row.connect_active_notify(move |switch_row| {
        if ctrl.is_syncing() {
            return;
        }
        let Some(adv_state) = adv_state.upgrade() else {
            return;
        };
        if adv_state.is_syncing() {
            return;
        }
        let active = switch_row.is_active();
        adv_state.set_enabled(active);
        ctrl.update(|model| model.advanced_options_enabled = active);
    });

    advanced.register_switch(row.clone());
    row
}

impl UniNoteSettingsWindow {
    /// Crea una nuova finestra impostazioni caricando le preferenze salvate o i default.
    ///
    /// Le istanze multiple condividono lo stesso modello finché almeno una finestra
    /// è aperta, evitando sovrascritture last-write-wins tra finestre stale.
    pub fn new() -> Self {
        let existing = SHARED_SETTINGS_MODEL
            .with(|slot| slot.borrow().as_ref().and_then(std::rc::Weak::upgrade));
        let settings = if let Some(existing) = existing {
            existing
        } else {
            let mut loaded = FullAppSettingsModel::load();
            let prefs = AppPreferences::load();
            loaded.sync_tool_fields_from_preferences(&prefs);
            let rc = Rc::new(RefCell::new(loaded));
            SHARED_SETTINGS_MODEL.with(|slot| {
                *slot.borrow_mut() = Some(Rc::downgrade(&rc));
            });
            rc
        };
        Self::with_settings(settings)
    }

    /// Crea la finestra impostazioni associata al modello di configurazione fornito.
    pub fn with_settings(settings: Rc<RefCell<FullAppSettingsModel>>) -> Self {
        let persist_path = FullAppSettingsModel::config_path();
        let persist: PersistFn = Rc::new(move |model| {
            model
                .save_atomic(&persist_path)
                .map_err(|err| err.to_string())
        });
        Self::with_settings_internal(settings, persist, AppPreferences::config_path())
    }

    /// Crea la finestra con una funzione di persistenza personalizzata (utile per
    /// test deterministici o storage alternativi).
    pub fn with_settings_and_persister<F>(
        settings: Rc<RefCell<FullAppSettingsModel>>,
        persist: F,
    ) -> Self
    where
        F: Fn(&FullAppSettingsModel) -> Result<(), String> + 'static,
    {
        Self::with_settings_internal(settings, Rc::new(persist), AppPreferences::config_path())
    }

    fn with_settings_internal(
        settings: Rc<RefCell<FullAppSettingsModel>>,
        persist: PersistFn,
        prefs_path: PathBuf,
    ) -> Self {
        let tool_prefs = match prefs_path.try_exists() {
            Ok(false) => Some(AppPreferences::default()),
            Ok(true) => AppPreferences::load_from_path(&prefs_path).ok(),
            Err(_) => None,
        };
        if let Some(prefs) = tool_prefs.as_ref() {
            settings
                .borrow_mut()
                .sync_tool_fields_from_preferences(prefs);
        }

        let window = PreferencesWindow::builder()
            .title("Impostazioni UniNote")
            .default_width(860)
            .default_height(680)
            .css_classes(["uninote-settings-window"])
            .build();
        window.set_size_request(840, 620);

        let on_changed: SettingsChangedCallback = Rc::new(RefCell::new(Vec::new()));
        let sync_flag = Rc::new(Cell::new(false));
        let controller = SettingsController::new(
            settings.clone(),
            on_changed.clone(),
            persist,
            prefs_path,
            tool_prefs,
            sync_flag.clone(),
        );
        let ui_registry = UiRefreshRegistry::new(Rc::as_ptr(&settings) as usize, sync_flag);
        ui_registry.register_global();
        let advanced = AdvancedState::new(settings.borrow().advanced_options_enabled);

        let page_hardware = Self::build_hardware_page(&controller, &ui_registry, &advanced);
        let page_appearance = Self::build_appearance_page(&controller, &ui_registry);
        let page_tools = Self::build_tools_page(&controller, &ui_registry, &advanced);
        let page_shortcuts = Self::build_shortcuts_page(&controller, &ui_registry);
        let page_github = Self::build_github_page();

        window.add(&page_hardware);
        window.add(&page_appearance);
        window.add(&page_tools);
        window.add(&page_shortcuts);
        window.add(&page_github);

        if !libadwaita::StyleManager::default().is_dark() {
            window.add_css_class("light-theme");
        }

        // Riferimento debole: il segnale appartiene al singleton globale StyleManager
        // e non deve mantenere viva la finestra dopo la chiusura.
        let win_theme_sync = window.downgrade();
        libadwaita::StyleManager::default().connect_dark_notify(move |sm| {
            if let Some(window) = win_theme_sync.upgrade() {
                if sm.is_dark() {
                    window.remove_css_class("light-theme");
                } else {
                    window.add_css_class("light-theme");
                }
            }
        });

        // Polling leggero per riflettere mutazioni esterne del modello Rc<RefCell<...>>
        // che non passano dal controller della finestra.
        let poll_controller = controller.clone();
        let poll_last = Rc::new(RefCell::new(settings.borrow().clone()));
        let win_weak = window.downgrade();
        glib::timeout_add_local(Duration::from_millis(150), move || {
            if win_weak.upgrade().is_none() {
                return glib::ControlFlow::Break;
            }
            let current = poll_controller.settings().borrow().clone();
            if current != *poll_last.borrow() {
                *poll_last.borrow_mut() = current.clone();
                refresh_registries_for_model(
                    Rc::as_ptr(&poll_controller.inner.settings) as usize,
                    &current,
                );
            }
            glib::ControlFlow::Continue
        });

        let close_ctrl = controller.clone();
        window.connect_close_request(move |_| {
            close_ctrl.flush();
            glib::Propagation::Proceed
        });
        let destroy_ctrl = controller.clone();
        window.connect_destroy(move |_| {
            destroy_ctrl.flush();
        });

        Self {
            window,
            settings,
            on_changed,
            controller,
            _ui_registry: ui_registry,
            _advanced: advanced,
        }
    }

    // =========================================================================
    // SCHEDA 1: HARDWARE MPP & DIGITIZER
    // =========================================================================
    fn build_hardware_page(
        controller: &SettingsController,
        ui: &UiRefreshRegistry,
        advanced: &AdvancedState,
    ) -> PreferencesPage {
        let settings = controller.settings();
        let page = PreferencesPage::builder()
            .title("Hardware")
            .icon_name("input-tablet-symbolic")
            .build();

        // ---------------------------------------------------------------------
        // GRUPPO 0: VISTA BASE + SWITCH "OPZIONI AVANZATE"
        // ---------------------------------------------------------------------
        let grp_quick = PreferencesGroup::builder()
            .title("Configurazione Rapida")
            .description(
                "Preset intuitivi per la scrittura a mano. Attiva 'Opzioni Avanzate' per i parametri tecnici di calibrazione fine.",
            )
            .build();

        let row_advanced = build_advanced_switch(controller, advanced);
        grp_quick.add(&row_advanced);

        // 1.1 Preset di Sensibilità dello Stilo (Morbida / Media / Dura)
        let row_sensitivity = ComboRow::builder()
            .title("Sensibilità dello Stilo")
            .subtitle("Calibrazione rapida della risposta alla pressione.")
            .model(&gtk4::StringList::new(&StylusSensitivity::LABELS))
            .build();

        row_sensitivity.set_selected(settings.borrow().stylus_sensitivity.index());

        // 1.2 Curva di Pressione Tecnica (vista avanzata, allineata al preset base)
        let row_curve = ComboRow::builder()
            .title("Curva di Risposta alla Pressione")
            .subtitle("Curva tecnica grezza applicata alla pressione grezza del digitizer.")
            .model(&gtk4::StringList::new(&[
                "Lineare (Naturale)",
                "Morbida (Alta Sensibilità)",
                "Dura (Tratto Marcato)",
            ]))
            .build();

        row_curve.set_selected(curve_index(settings.borrow().pressure_curve));

        // Sincronizzazione bidirezionale preservata dai binding di refresh (UI↔modello).
        let ctrl_sens = controller.clone();
        row_sensitivity.connect_selected_notify(move |combo| {
            if ctrl_sens.is_syncing() {
                return;
            }
            let sensitivity = StylusSensitivity::from_index(combo.selected());
            ctrl_sens.update(|model| model.set_stylus_sensitivity(sensitivity));
        });

        let ctrl_curve = controller.clone();
        row_curve.connect_selected_notify(move |combo| {
            if ctrl_curve.is_syncing() {
                return;
            }
            let curve = curve_from_index(combo.selected());
            ctrl_curve.update(|model| model.set_pressure_curve(curve));
        });

        grp_quick.add(&row_sensitivity);

        // 1.3 Barra di Prova Live Pressione
        let row_live = ActionRow::builder()
            .title("Test Pressione dal Vivo")
            .subtitle("Premi con lo stilo su quest'area per verificare la risposta del digitizer.")
            .build();

        let progress_live = ProgressBar::builder()
            .fraction(0.0)
            .show_text(true)
            .text("0.000")
            .width_request(100)
            .css_classes(["dms-pressure-bar"])
            .build();

        let live_area = DrawingArea::builder()
            .width_request(130)
            .height_request(28)
            .css_classes(["dms-pressure-test-area"])
            .build();

        let live_pressure = Rc::new(Cell::new(0.0f64));
        let live_p_draw = live_pressure.clone();
        live_area.set_draw_func(move |_, cr: &Context, w, h| {
            let is_dark = libadwaita::StyleManager::default().is_dark();
            let width = w as f64;
            let height = h as f64;
            let radius = 7.0;

            cr.new_sub_path();
            cr.arc(
                width - radius,
                radius,
                radius,
                -std::f64::consts::FRAC_PI_2,
                0.0,
            );
            cr.arc(
                width - radius,
                height - radius,
                radius,
                0.0,
                std::f64::consts::FRAC_PI_2,
            );
            cr.arc(
                radius,
                height - radius,
                radius,
                std::f64::consts::FRAC_PI_2,
                std::f64::consts::PI,
            );
            cr.arc(
                radius,
                radius,
                radius,
                std::f64::consts::PI,
                3.0 * std::f64::consts::FRAC_PI_2,
            );
            cr.close_path();

            if is_dark {
                cr.set_source_rgb(0.125, 0.173, 0.196);
            } else {
                cr.set_source_rgb(0.914, 0.925, 0.937);
            }
            let _ = cr.fill_preserve();

            if is_dark {
                cr.set_source_rgba(0.427, 0.824, 1.0, 0.35);
            } else {
                cr.set_source_rgba(0.0, 0.40, 0.54, 0.35);
            }
            cr.set_line_width(1.0);
            let _ = cr.stroke();

            let p = live_p_draw.get();
            if p > 0.01 {
                let max_r = (width.min(height) / 2.0) * (0.4 + 0.6 * p);
                cr.arc(
                    width / 2.0,
                    height / 2.0,
                    max_r,
                    0.0,
                    2.0 * std::f64::consts::PI,
                );
                if is_dark {
                    cr.set_source_rgba(0.427, 0.824, 1.0, 0.25 + 0.5 * p);
                } else {
                    cr.set_source_rgba(0.0, 0.40, 0.54, 0.20 + 0.4 * p);
                }
                let _ = cr.fill();
            } else {
                cr.select_font_face(
                    "Sans",
                    gtk4::cairo::FontSlant::Normal,
                    gtk4::cairo::FontWeight::Bold,
                );
                cr.set_font_size(10.0);
                if is_dark {
                    cr.set_source_rgba(0.85, 0.89, 0.92, 0.65);
                } else {
                    cr.set_source_rgba(0.20, 0.25, 0.28, 0.65);
                }
                if let Ok(ext) = cr.text_extents("Tocca con stilo") {
                    cr.move_to(
                        (width - ext.width()) / 2.0,
                        (height + ext.height()) / 2.0 - 1.0,
                    );
                    let _ = cr.show_text("Tocca con stilo");
                }
            }
        });

        let stylus_ctrl = GestureStylus::new();

        let p_bar_down = progress_live.clone();
        let s_sens_down = settings.clone();
        let live_p_down = live_pressure.clone();
        let live_area_down = live_area.downgrade();
        stylus_ctrl.connect_down(move |gesture, _x, _y| {
            let raw_p = gesture
                .axis(gdk::AxisUse::Pressure)
                .unwrap_or(0.0)
                .clamp(0.0, 1.0);
            let sensitivity = s_sens_down.borrow().stylus_sensitivity;
            let calibrated = sensitivity.apply(raw_p);
            p_bar_down.set_fraction(calibrated);
            p_bar_down.set_text(Some(&format!("{:.3}", calibrated)));
            live_p_down.set(calibrated);
            if let Some(area) = live_area_down.upgrade() {
                area.queue_draw();
            }
        });

        let p_bar_motion = progress_live.clone();
        let s_sens_motion = settings.clone();
        let live_p_motion = live_pressure.clone();
        let live_area_motion = live_area.downgrade();
        stylus_ctrl.connect_motion(move |gesture, _x, _y| {
            let raw_p = gesture
                .axis(gdk::AxisUse::Pressure)
                .unwrap_or(0.0)
                .clamp(0.0, 1.0);
            let sensitivity = s_sens_motion.borrow().stylus_sensitivity;
            let calibrated = sensitivity.apply(raw_p);
            p_bar_motion.set_fraction(calibrated);
            p_bar_motion.set_text(Some(&format!("{:.3}", calibrated)));
            live_p_motion.set(calibrated);
            if let Some(area) = live_area_motion.upgrade() {
                area.queue_draw();
            }
        });

        let reset_live_pressure: Rc<dyn Fn()> = {
            let p_bar = progress_live.clone();
            let live_p = live_pressure.clone();
            let live_area_weak = live_area.downgrade();
            Rc::new(move || {
                p_bar.set_fraction(0.0);
                p_bar.set_text(Some("0.000"));
                live_p.set(0.0);
                if let Some(area) = live_area_weak.upgrade() {
                    area.queue_draw();
                }
            })
        };
        let reset_up = reset_live_pressure.clone();
        stylus_ctrl.connect_up(move |_gesture, _x, _y| {
            reset_up();
        });
        let reset_cancel = reset_live_pressure.clone();
        stylus_ctrl.connect_cancel(move |_gesture, _sequence| {
            reset_cancel();
        });

        live_area.add_controller(stylus_ctrl);

        let live_box = GtkBox::builder()
            .orientation(Orientation::Horizontal)
            .spacing(8)
            .valign(Align::Center)
            .build();
        live_box.append(&live_area);
        live_box.append(&progress_live);
        row_live.add_suffix(&live_box);
        grp_quick.add(&row_live);

        // 1.4 Protezione Palmo (toggle accessibile nella vista base)
        let row_palm_toggle = SwitchRow::builder()
            .title("Protezione Palmo (Palm Rejection)")
            .subtitle("Ignora il contatto della mano sul touchscreen mentre scrivi con lo stilo.")
            .active(settings.borrow().palm_rejection_enabled)
            .build();

        let ctrl_palm_toggle = controller.clone();
        row_palm_toggle.connect_active_notify(move |switch_row| {
            if ctrl_palm_toggle.is_syncing() {
                return;
            }
            let active = switch_row.is_active();
            ctrl_palm_toggle.update(|model| model.palm_rejection_enabled = active);
        });
        grp_quick.add(&row_palm_toggle);

        page.add(&grp_quick);

        // ---------------------------------------------------------------------
        // GRUPPO 1 (AVANZATO): CALIBRAZIONE DIGITIZER
        // ---------------------------------------------------------------------
        let grp_digitizer = PreferencesGroup::builder()
            .title("Calibrazione Digitizer MPP Avanzata")
            .description("Soglie numeriche di contatto, cutoff di distacco stilo e curva grezza.")
            .build();

        // Soglia numerica di pressione di contatto
        let row_threshold = ActionRow::builder()
            .title("Soglia Minima di Contatto")
            .subtitle("Pressione minima per avviare il tratto inchiostro ed evitare spike in aria.")
            .build();

        let initial_thresh = settings.borrow().min_contact_pressure;
        let adj_thresh = Adjustment::new(initial_thresh, 0.01, 0.50, 0.005, 0.05, 0.0);
        let scale_thresh = Scale::builder()
            .adjustment(&adj_thresh)
            .digits(3)
            .draw_value(true)
            .value_pos(gtk4::PositionType::Right)
            .width_request(180)
            .build();

        let ctrl_thresh = controller.clone();
        scale_thresh.connect_value_changed(move |scale| {
            if ctrl_thresh.is_syncing() {
                return;
            }
            let val = scale.value();
            ctrl_thresh.update(|model| model.min_contact_pressure = val);
        });
        row_threshold.add_suffix(&scale_thresh);
        grp_digitizer.add(&row_threshold);

        // Cutoff di distacco stilo dal vetro
        let adj_lift_off = Adjustment::new(
            settings.borrow().stylus_lift_off_cutoff,
            0.01,
            0.20,
            0.005,
            0.01,
            0.0,
        );
        let row_lift_off = ActionRow::builder()
            .title("Cutoff di Distacco Stilo")
            .subtitle("Pressione sotto la quale il contatto viene considerato staccato dal vetro.")
            .build();

        let spin_lift_off = SpinButton::builder()
            .adjustment(&adj_lift_off)
            .digits(3)
            .climb_rate(0.005)
            .valign(Align::Center)
            .build();

        let ctrl_lift_off = controller.clone();
        spin_lift_off.connect_value_changed(move |spin| {
            if ctrl_lift_off.is_syncing() {
                return;
            }
            let val = spin.value();
            ctrl_lift_off.update(|model| model.stylus_lift_off_cutoff = val);
        });
        row_lift_off.add_suffix(&spin_lift_off);
        grp_digitizer.add(&row_lift_off);

        // Curva di pressione tecnica
        grp_digitizer.add(&row_curve);
        page.add(&grp_digitizer);

        // ---------------------------------------------------------------------
        // GRUPPO 2 (AVANZATO): FILTRO ADATTIVO 1 EURO
        // ---------------------------------------------------------------------
        let grp_one_euro = PreferencesGroup::builder()
            .title("Filtro Adattivo 1€ (One Euro Filter)")
            .description("Smoothing dinamico adattivo per azzerare jitter e tremolio.")
            .build();

        let row_one_euro = SwitchRow::builder()
            .title("Filtro Adattivo 1€ (One Euro Filter)")
            .subtitle("Smoothing dinamico adattivo per azzerare jitter e tremolio.")
            .active(settings.borrow().one_euro_filter_enabled)
            .build();

        let ctrl_oe = controller.clone();
        row_one_euro.connect_active_notify(move |switch_row| {
            if ctrl_oe.is_syncing() {
                return;
            }
            let active = switch_row.is_active();
            ctrl_oe.update(|model| model.one_euro_filter_enabled = active);
        });
        grp_one_euro.add(&row_one_euro);

        // Cutoff Frequenza 1€
        let adj_oe_cutoff = Adjustment::new(
            settings.borrow().one_euro_cutoff_hz,
            0.1,
            10.0,
            0.1,
            1.0,
            0.0,
        );
        let row_oe_cutoff = ActionRow::builder()
            .title("Cutoff Frequenza 1€ (Hz)")
            .subtitle("Frequenza di taglio per il filtraggio del rumore ad alta velocità.")
            .build();

        let spin_oe = SpinButton::builder()
            .adjustment(&adj_oe_cutoff)
            .digits(2)
            .climb_rate(0.1)
            .valign(Align::Center)
            .build();

        let ctrl_cutoff = controller.clone();
        spin_oe.connect_value_changed(move |spin| {
            if ctrl_cutoff.is_syncing() {
                return;
            }
            let val = spin.value();
            ctrl_cutoff.update(|model| model.one_euro_cutoff_hz = val);
        });
        row_oe_cutoff.add_suffix(&spin_oe);
        grp_one_euro.add(&row_oe_cutoff);

        // Coefficiente di velocità beta
        let adj_oe_beta =
            Adjustment::new(settings.borrow().one_euro_beta, 0.0, 1.0, 0.005, 0.01, 0.0);
        let row_oe_beta = ActionRow::builder()
            .title("Coefficiente di Velocità β (1€)")
            .subtitle(
                "Adattamento del cutoff alla velocità del tratto: valori alti riducono il ritardo.",
            )
            .build();

        let spin_beta = SpinButton::builder()
            .adjustment(&adj_oe_beta)
            .digits(3)
            .climb_rate(0.005)
            .valign(Align::Center)
            .build();

        let ctrl_beta = controller.clone();
        spin_beta.connect_value_changed(move |spin| {
            if ctrl_beta.is_syncing() {
                return;
            }
            let val = spin.value();
            ctrl_beta.update(|model| model.one_euro_beta = val);
        });
        row_oe_beta.add_suffix(&spin_beta);
        grp_one_euro.add(&row_oe_beta);
        page.add(&grp_one_euro);

        // ---------------------------------------------------------------------
        // GRUPPO 3 (AVANZATO): FILTRI ANTI-HOVER E ANTI-BLIP
        // ---------------------------------------------------------------------
        let grp_filters = PreferencesGroup::builder()
            .title("Filtri Anti-Hover e Anti-Blip")
            .description("Protezione da campioni spuri capacitivi ed eliminazione spike.")
            .build();

        let row_anti_hover = SwitchRow::builder()
            .title("Filtro Anti-Hover MPP")
            .subtitle(
                "Scarta i campioni in aria a pressione sub-soglia durante l'hover dello stilo.",
            )
            .active(settings.borrow().anti_hover_enabled)
            .build();

        let ctrl_ah = controller.clone();
        row_anti_hover.connect_active_notify(move |switch_row| {
            if ctrl_ah.is_syncing() {
                return;
            }
            let active = switch_row.is_active();
            ctrl_ah.update(|model| model.anti_hover_enabled = active);
        });
        grp_filters.add(&row_anti_hover);

        // Soglia Anti-Blip
        let row_blip = ActionRow::builder()
            .title("Soglia Filtro Anti-Blip")
            .subtitle(
                "Scarta campioni capacitivi transitori privi di reale pressione (default 0.065).",
            )
            .build();

        let initial_blip = settings.borrow().anti_hover_blip_threshold;
        let adj_blip = Adjustment::new(initial_blip, 0.02, 0.20, 0.005, 0.02, 0.0);
        let scale_blip = Scale::builder()
            .adjustment(&adj_blip)
            .digits(3)
            .draw_value(true)
            .value_pos(gtk4::PositionType::Right)
            .width_request(180)
            .build();

        let ctrl_blip = controller.clone();
        scale_blip.connect_value_changed(move |scale| {
            if ctrl_blip.is_syncing() {
                return;
            }
            let val = scale.value();
            ctrl_blip.update(|model| model.anti_hover_blip_threshold = val);
        });
        row_blip.add_suffix(&scale_blip);
        grp_filters.add(&row_blip);
        page.add(&grp_filters);

        // ---------------------------------------------------------------------
        // GRUPPO 4 (AVANZATO): PROTEZIONE PALMO AVANZATA
        // ---------------------------------------------------------------------
        let grp_palm = PreferencesGroup::builder()
            .title("Protezione Palmo Avanzata (Timeout &amp; Cooldown)")
            .description("Parametri temporali della macchina a stati anti-palmo su touchscreen.")
            .build();

        let adj_palm_timeout = Adjustment::new(
            settings.borrow().palm_proximity_timeout_ms as f64,
            50.0,
            2000.0,
            50.0,
            100.0,
            0.0,
        );
        let row_palm_timeout = ActionRow::builder()
            .title("Timeout Auto-Scadenza Prossimità (ms)")
            .subtitle(
                "Durata massima dell'inibizione touch dopo il distacco stilo (default 300ms).",
            )
            .build();

        let spin_pt = SpinButton::builder()
            .adjustment(&adj_palm_timeout)
            .digits(0)
            .valign(Align::Center)
            .build();

        let ctrl_pt = controller.clone();
        spin_pt.connect_value_changed(move |spin| {
            if ctrl_pt.is_syncing() {
                return;
            }
            let val = spin.value() as u64;
            ctrl_pt.update(|model| model.palm_proximity_timeout_ms = val);
        });
        row_palm_timeout.add_suffix(&spin_pt);
        grp_palm.add(&row_palm_timeout);

        let adj_cooldown = Adjustment::new(
            settings.borrow().palm_cooldown_ms as f64,
            50.0,
            1000.0,
            25.0,
            50.0,
            0.0,
        );
        let row_cooldown = ActionRow::builder()
            .title("Durata Cooldown Palmo (ms)")
            .subtitle(
                "Intervallo di guardia prima di riabilitare il tocco multitouch (default 200ms).",
            )
            .build();

        let spin_cd = SpinButton::builder()
            .adjustment(&adj_cooldown)
            .digits(0)
            .valign(Align::Center)
            .build();

        let ctrl_cd = controller.clone();
        spin_cd.connect_value_changed(move |spin| {
            if ctrl_cd.is_syncing() {
                return;
            }
            let val = spin.value() as u64;
            ctrl_cd.update(|model| model.palm_cooldown_ms = val);
        });
        row_cooldown.add_suffix(&spin_cd);
        grp_palm.add(&row_cooldown);
        page.add(&grp_palm);

        // ---------------------------------------------------------------------
        // GRUPPO 5 (AVANZATO): TELEMETRIA DIAGNOSTICA
        // ---------------------------------------------------------------------
        let grp_diagnostics = PreferencesGroup::builder()
            .title("Diagnostica e Telemetria")
            .description("Overlay di diagnostica a schermo per il monitoraggio del digitizer.")
            .build();

        let row_hud = SwitchRow::builder()
            .title("Overlay Telemetria Diagnostica (F12)")
            .subtitle("Mostra frequenza Hz, tempo rendering e statistiche hardware a schermo.")
            .active(settings.borrow().hud_telemetry_enabled)
            .build();

        let ctrl_hud = controller.clone();
        row_hud.connect_active_notify(move |switch_row| {
            if ctrl_hud.is_syncing() {
                return;
            }
            let val = switch_row.is_active();
            ctrl_hud.update(|model| model.hud_telemetry_enabled = val);
        });
        grp_diagnostics.add(&row_hud);
        page.add(&grp_diagnostics);

        // ---------------------------------------------------------------------
        // VISIBILITÀ DEI GRUPPI TECNICI (espansa solo al toggle)
        // ---------------------------------------------------------------------
        let advanced_groups = [
            grp_digitizer.clone(),
            grp_one_euro.clone(),
            grp_filters.clone(),
            grp_palm.clone(),
            grp_diagnostics.clone(),
        ];

        for group in &advanced_groups {
            group.set_visible(advanced.is_enabled());
        }

        advanced.register_visibility_hook(Rc::new(move |visible| {
            for group in &advanced_groups {
                group.set_visible(visible);
            }
        }));

        let adv_weak = advanced.downgrade();
        let sens_bind = row_sensitivity.downgrade();
        let curve_bind = row_curve.downgrade();
        let palm_toggle_bind = row_palm_toggle.downgrade();
        let thresh_adj = adj_thresh.clone();
        let lift_off_adj = adj_lift_off.clone();
        let oe_bind = row_one_euro.downgrade();
        let cutoff_adj = adj_oe_cutoff.clone();
        let beta_adj = adj_oe_beta.clone();
        let ah_bind = row_anti_hover.downgrade();
        let blip_adj = adj_blip.clone();
        let pt_adj = adj_palm_timeout.clone();
        let cd_adj = adj_cooldown.clone();
        let hud_bind = row_hud.downgrade();
        ui.add(move |model| {
            if let Some(adv) = adv_weak.upgrade() {
                if adv.is_enabled() != model.advanced_options_enabled {
                    adv.set_enabled(model.advanced_options_enabled);
                }
            }
            if let Some(row) = sens_bind.upgrade() {
                row.set_selected(model.stylus_sensitivity.index());
            }
            if let Some(row) = curve_bind.upgrade() {
                row.set_selected(curve_index(model.pressure_curve));
            }
            if let Some(row) = palm_toggle_bind.upgrade() {
                row.set_active(model.palm_rejection_enabled);
            }
            thresh_adj.set_value(model.min_contact_pressure);
            lift_off_adj.set_value(model.stylus_lift_off_cutoff);
            if let Some(row) = oe_bind.upgrade() {
                row.set_active(model.one_euro_filter_enabled);
            }
            cutoff_adj.set_value(model.one_euro_cutoff_hz);
            beta_adj.set_value(model.one_euro_beta);
            if let Some(row) = ah_bind.upgrade() {
                row.set_active(model.anti_hover_enabled);
            }
            blip_adj.set_value(model.anti_hover_blip_threshold);
            pt_adj.set_value(model.palm_proximity_timeout_ms as f64);
            cd_adj.set_value(model.palm_cooldown_ms as f64);
            if let Some(row) = hud_bind.upgrade() {
                row.set_active(model.hud_telemetry_enabled);
            }
        });

        page
    }

    // =========================================================================
    // SCHEDA 2: ASPETTO, TEMA E DMS
    // =========================================================================
    fn build_appearance_page(
        controller: &SettingsController,
        ui: &UiRefreshRegistry,
    ) -> PreferencesPage {
        let settings = controller.settings();
        let page = PreferencesPage::builder()
            .title("Aspetto")
            .icon_name("preferences-desktop-theme-symbolic")
            .build();

        let grp_theme = PreferencesGroup::builder()
            .title("Design System DMS e Modalità Tema")
            .description(
                "Personalizza la tavolozza colori e l'adattamento ottico al tema di sistema.",
            )
            .build();

        let row_theme = ActionRow::builder()
            .title("Modalità Tema")
            .subtitle("Seleziona il tema dell'interfaccia: Sistema, Chiaro o Scuro.")
            .build();

        let slider_box = GtkBox::builder()
            .orientation(Orientation::Horizontal)
            .spacing(4)
            .valign(Align::Center)
            .css_classes(["dms-theme-slider"])
            .build();

        let btn_system = Button::builder()
            .icon_name("display-symbolic")
            .tooltip_text("Sincronizza con Sistema (Computer)")
            .css_classes(["dms-theme-btn"])
            .build();

        let btn_light = Button::builder()
            .icon_name("weather-clear-symbolic")
            .tooltip_text("Forza Tema Chiaro Naturale (Sole)")
            .css_classes(["dms-theme-btn"])
            .build();

        let btn_dark = Button::builder()
            .icon_name("weather-clear-night-symbolic")
            .tooltip_text("Forza Tema Scuro OLED (Luna)")
            .css_classes(["dms-theme-btn"])
            .build();

        let update_pill_classes = {
            // Riferimenti deboli per evitare il ciclo pulsante -> closure -> pulsante.
            let b_sys = btn_system.downgrade();
            let b_light = btn_light.downgrade();
            let b_dark = btn_dark.downgrade();
            move |mode: ThemeMode| {
                let (Some(b_sys), Some(b_light), Some(b_dark)) =
                    (b_sys.upgrade(), b_light.upgrade(), b_dark.upgrade())
                else {
                    return;
                };
                b_sys.remove_css_class("active");
                b_light.remove_css_class("active");
                b_dark.remove_css_class("active");
                match mode {
                    ThemeMode::System => b_sys.add_css_class("active"),
                    ThemeMode::ForceLight => b_light.add_css_class("active"),
                    ThemeMode::ForceDarkOled => b_dark.add_css_class("active"),
                }
            }
        };

        let initial_mode = settings.borrow().theme_mode;
        update_pill_classes(initial_mode);

        let apply_theme = {
            let ctrl = controller.clone();
            move |mode: ThemeMode| {
                ctrl.update(|model| model.theme_mode = mode);

                let sm = libadwaita::StyleManager::default();
                match mode {
                    ThemeMode::System => sm.set_color_scheme(libadwaita::ColorScheme::Default),
                    ThemeMode::ForceLight => {
                        sm.set_color_scheme(libadwaita::ColorScheme::ForceLight)
                    }
                    ThemeMode::ForceDarkOled => {
                        sm.set_color_scheme(libadwaita::ColorScheme::ForceDark)
                    }
                }
            }
        };

        let apply_sys = apply_theme.clone();
        btn_system.connect_clicked(move |_| {
            apply_sys(ThemeMode::System);
        });

        let apply_lt = apply_theme.clone();
        btn_light.connect_clicked(move |_| {
            apply_lt(ThemeMode::ForceLight);
        });

        let apply_dk = apply_theme.clone();
        btn_dark.connect_clicked(move |_| {
            apply_dk(ThemeMode::ForceDarkOled);
        });

        slider_box.append(&btn_system);
        slider_box.append(&btn_light);
        slider_box.append(&btn_dark);

        row_theme.add_suffix(&slider_box);
        grp_theme.add(&row_theme);

        // Adattamento Inchiostri Rec. 709
        let row_rec709 = ActionRow::builder()
            .title("Adattamento Percettivo Inchiostri (Rec. 709)")
            .subtitle("Eleva automaticamente la luminosità dei tratti scuri quando si scrive su fogli scuri.")
            .build();

        let switch_rec = Switch::builder()
            .active(settings.borrow().adapt_ink_rec709)
            .valign(Align::Center)
            .build();

        let ctrl_rec = controller.clone();
        switch_rec.connect_active_notify(move |switch| {
            if ctrl_rec.is_syncing() {
                return;
            }
            let active = switch.is_active();
            ctrl_rec.update(|model| model.adapt_ink_rec709 = active);
        });
        row_rec709.add_suffix(&switch_rec);
        row_rec709.set_activatable_widget(Some(&switch_rec));
        grp_theme.add(&row_rec709);

        // Contrasto Rigature Fogli Scuri
        let row_contrast = ActionRow::builder()
            .title("Contrasto Rigature e Griglie su Fogli Scuri")
            .subtitle("Calibrazione visiva dell'intensità di righe e quadretti su sfondo scuro.")
            .build();

        let adj_contrast = Adjustment::new(
            settings.borrow().dark_sheet_ruling_contrast,
            0.05,
            0.50,
            0.01,
            0.05,
            0.0,
        );
        let scale_contrast = Scale::builder()
            .adjustment(&adj_contrast)
            .digits(2)
            .draw_value(true)
            .value_pos(gtk4::PositionType::Right)
            .width_request(180)
            .build();

        let ctrl_contrast = controller.clone();
        scale_contrast.connect_value_changed(move |scale| {
            if ctrl_contrast.is_syncing() {
                return;
            }
            let val = scale.value();
            ctrl_contrast.update(|model| model.dark_sheet_ruling_contrast = val);
        });
        row_contrast.add_suffix(&scale_contrast);
        grp_theme.add(&row_contrast);

        // Opacità Barre Flottanti DMS
        let row_opacity = ActionRow::builder()
            .title("Opacità Barre Flottanti DMS")
            .subtitle("Trasparenza ed elevazione delle isole degli strumenti a schermo.")
            .build();

        let adj_opacity = Adjustment::new(
            settings.borrow().floating_bars_opacity,
            0.50,
            1.00,
            0.01,
            0.05,
            0.0,
        );
        let scale_opacity = Scale::builder()
            .adjustment(&adj_opacity)
            .digits(2)
            .draw_value(true)
            .value_pos(gtk4::PositionType::Right)
            .width_request(180)
            .build();

        let ctrl_opacity = controller.clone();
        scale_opacity.connect_value_changed(move |scale| {
            if ctrl_opacity.is_syncing() {
                return;
            }
            let val = scale.value();
            ctrl_opacity.update(|model| model.floating_bars_opacity = val);
        });
        row_opacity.add_suffix(&scale_opacity);
        grp_theme.add(&row_opacity);
        page.add(&grp_theme);

        let upd_pills = update_pill_classes.clone();
        let rec_bind = switch_rec.downgrade();
        let contrast_adj = adj_contrast.clone();
        let opacity_adj = adj_opacity.clone();
        ui.add(move |model| {
            upd_pills(model.theme_mode);
            if let Some(switch) = rec_bind.upgrade() {
                switch.set_active(model.adapt_ink_rec709);
            }
            contrast_adj.set_value(model.dark_sheet_ruling_contrast);
            opacity_adj.set_value(model.floating_bars_opacity);
        });

        page
    }

    // =========================================================================
    // SCHEDA 3: STRUMENTI & RICONOSCIMENTO FORME
    // =========================================================================
    fn build_tools_page(
        controller: &SettingsController,
        ui: &UiRefreshRegistry,
        advanced: &AdvancedState,
    ) -> PreferencesPage {
        let settings = controller.settings();
        let page = PreferencesPage::builder()
            .title("Strumenti")
            .icon_name("draw-polygon-symbolic")
            .build();

        let tool_error_label = Label::builder()
            .label("")
            .visible(false)
            .wrap(true)
            .halign(Align::Start)
            .css_classes(["dms-tool-error"])
            .build();
        let tool_error_group = PreferencesGroup::builder().build();
        tool_error_group.add(&tool_error_label);

        let grp_switch = PreferencesGroup::builder()
            .title("Configurazione Rapida")
            .description(
                "Attiva 'Opzioni Avanzate' per mostrare le tolleranze geometriche di calibrazione.",
            )
            .build();

        let row_advanced = build_advanced_switch(controller, advanced);
        grp_switch.add(&row_advanced);
        page.add(&grp_switch);

        let grp_shapes = PreferencesGroup::builder()
            .title("Tolleranze Geometriche Poligoni (RDP &amp; Snap)")
            .description(
                "Tolleranze per la sintesi vettoriale di linee rette, rettangoli e poligoni.",
            )
            .build();

        // 3.1 Snap Ortogonale Linee
        let adj_ortho = Adjustment::new(
            settings.borrow().orthogonal_snap_tolerance_deg,
            2.0,
            25.0,
            1.0,
            5.0,
            0.0,
        );
        let row_ortho = ActionRow::builder()
            .title("Tolleranza Snap Ortogonale (°)")
            .subtitle("Angolo massimo per raddrizzare automaticamente linee quasi orizzontali o verticali.")
            .build();

        let spin_ortho = SpinButton::builder()
            .adjustment(&adj_ortho)
            .digits(1)
            .valign(Align::Center)
            .build();

        let ctrl_ortho = controller.clone();
        spin_ortho.connect_value_changed(move |spin| {
            if ctrl_ortho.is_syncing() {
                return;
            }
            let val = spin.value();
            ctrl_ortho.update(|model| model.orthogonal_snap_tolerance_deg = val);
        });
        row_ortho.add_suffix(&spin_ortho);
        grp_shapes.add(&row_ortho);

        // 3.2 Tolleranza Ramer-Douglas-Peucker
        let adj_rdp = Adjustment::new(
            settings.borrow().rdp_epsilon_factor,
            0.01,
            0.15,
            0.005,
            0.02,
            0.0,
        );
        let row_rdp = ActionRow::builder()
            .title("Fattore Epsilon RDP Poligoni")
            .subtitle(
                "Sensibilità della semplificazione poligonale scalata sulla diagonale del tratto.",
            )
            .build();

        let spin_rdp = SpinButton::builder()
            .adjustment(&adj_rdp)
            .digits(3)
            .climb_rate(0.005)
            .valign(Align::Center)
            .build();

        let ctrl_rdp = controller.clone();
        spin_rdp.connect_value_changed(move |spin| {
            if ctrl_rdp.is_syncing() {
                return;
            }
            let val = spin.value();
            ctrl_rdp.update(|model| model.rdp_epsilon_factor = val);
        });
        row_rdp.add_suffix(&spin_rdp);
        grp_shapes.add(&row_rdp);
        page.add(&grp_shapes);

        // Gruppo Strumento Gomma
        let grp_eraser = PreferencesGroup::builder()
            .title("Strumento Gomma")
            .description("Modalità di cancellazione e dimensione predefinita del cursore.")
            .build();

        let row_eraser_mode = ComboRow::builder()
            .title("Modalità di Cancellazione")
            .subtitle(
                "Scegli se eliminare l'intero tratto oppure frammentarlo analiticamente al tocco.",
            )
            .model(&gtk4::StringList::new(&[
                "Tratto Intero (Stroke)",
                "Per Segmento (Analitico)",
            ]))
            .build();

        row_eraser_mode.set_selected(match settings.borrow().eraser_mode {
            crate::preferences::EraserMode::WholeStroke => 0,
            crate::preferences::EraserMode::Segment => 1,
        });

        let ctrl_em = controller.clone();
        let err_em = tool_error_label.clone();
        row_eraser_mode.connect_selected_notify(move |combo| {
            if ctrl_em.is_syncing() {
                return;
            }
            let mode = match combo.selected() {
                1 => crate::preferences::EraserMode::Segment,
                _ => crate::preferences::EraserMode::WholeStroke,
            };
            match ctrl_em.update_tool_preferences(|prefs| prefs.eraser_mode = mode) {
                Ok(()) => {
                    err_em.set_visible(false);
                    ctrl_em.update(|model| model.eraser_mode = mode);
                }
                Err(err) => {
                    err_em.set_label(&err);
                    err_em.set_visible(true);
                }
            }
        });
        grp_eraser.add(&row_eraser_mode);

        let adj_eraser_r =
            Adjustment::new(settings.borrow().eraser_radius, 4.0, 64.0, 1.0, 4.0, 0.0);
        let row_eraser_r = ActionRow::builder()
            .title("Raggio Gomma Predefinito (pt)")
            .subtitle("Dimensione dell'indicatore circolare di cancellazione.")
            .build();
        let scale_eraser_r = Scale::builder()
            .adjustment(&adj_eraser_r)
            .digits(0)
            .draw_value(true)
            .value_pos(gtk4::PositionType::Right)
            .width_request(160)
            .valign(Align::Center)
            .build();
        let ctrl_er = controller.clone();
        let err_er = tool_error_label.clone();
        scale_eraser_r.connect_value_changed(move |scale| {
            if ctrl_er.is_syncing() {
                return;
            }
            let val = scale.value();
            match ctrl_er.update_tool_preferences(|prefs| prefs.eraser_radius = val) {
                Ok(()) => {
                    err_er.set_visible(false);
                    ctrl_er.update(|model| model.eraser_radius = val);
                }
                Err(err) => {
                    err_er.set_label(&err);
                    err_er.set_visible(true);
                }
            }
        });
        row_eraser_r.add_suffix(&scale_eraser_r);
        grp_eraser.add(&row_eraser_r);
        page.add(&grp_eraser);

        // Gruppo Puntatore Laser
        let grp_laser = PreferencesGroup::builder()
            .title("Puntatore Laser")
            .description("Spessore della scia fluorescente volatile.")
            .build();

        let adj_laser_w = Adjustment::new(settings.borrow().laser_width, 1.5, 24.0, 0.5, 2.0, 0.0);
        let row_laser_w = ActionRow::builder()
            .title("Calibro Scia Laser (pt)")
            .subtitle("Spessore del raggio luminoso neon proiettato sulla lavagna.")
            .build();
        let scale_laser_w = Scale::builder()
            .adjustment(&adj_laser_w)
            .digits(1)
            .draw_value(true)
            .value_pos(gtk4::PositionType::Right)
            .width_request(160)
            .valign(Align::Center)
            .build();
        let ctrl_lw = controller.clone();
        let err_lw = tool_error_label.clone();
        scale_laser_w.connect_value_changed(move |scale| {
            if ctrl_lw.is_syncing() {
                return;
            }
            let val = scale.value();
            match ctrl_lw.update_tool_preferences(|prefs| prefs.laser_width = val) {
                Ok(()) => {
                    err_lw.set_visible(false);
                    ctrl_lw.update(|model| model.laser_width = val);
                }
                Err(err) => {
                    err_lw.set_label(&err);
                    err_lw.set_visible(true);
                }
            }
        });
        row_laser_w.add_suffix(&scale_laser_w);
        grp_laser.add(&row_laser_w);
        page.add(&grp_laser);

        // Gruppo Preset Dock Penne
        let grp_dock = PreferencesGroup::builder()
            .title("Preset e Palette Dock Penne")
            .description("Gestione e ripristino rapido della tavolozza colori predefinita.")
            .build();

        let row_reset_colors = ActionRow::builder()
            .title("Colori Inchiostro di Default")
            .subtitle(
                "Ripristina i 5 colori accademici ufficiali (Ciano, Bianco, Corallo, Menta, Oro).",
            )
            .build();

        let btn_reset_colors = Button::builder()
            .label("Ripristina Predefiniti")
            .css_classes(["dms-settings-btn"])
            .valign(Align::Center)
            .build();

        let ctrl_colors = controller.clone();
        let err_colors = tool_error_label.clone();
        btn_reset_colors.connect_clicked(move |_| {
            // Ripristina i 5 slot di default solo se preferences.json è valido o
            // assente, evitando di sovrascrivere un file corrotto con i default.
            match ctrl_colors.update_tool_preferences(|prefs| {
                prefs.slots = AppPreferences::default().slots;
                prefs.active_slot_index = 0;
            }) {
                Ok(()) => {
                    err_colors.set_visible(false);
                    ctrl_colors.refresh_and_notify();
                }
                Err(err) => {
                    err_colors.set_label(&err);
                    err_colors.set_visible(true);
                }
            }
        });
        row_reset_colors.add_suffix(&btn_reset_colors);
        grp_dock.add(&row_reset_colors);
        page.add(&grp_dock);

        page.add(&tool_error_group);

        // Il gruppo delle tolleranze geometriche è visibile solo in modalità avanzata
        grp_shapes.set_visible(advanced.is_enabled());
        let shapes_group = grp_shapes.clone();
        advanced.register_visibility_hook(Rc::new(move |visible| {
            shapes_group.set_visible(visible);
        }));

        let adv_weak = advanced.downgrade();
        let ortho_adj = adj_ortho.clone();
        let rdp_adj = adj_rdp.clone();
        let eraser_mode_bind = row_eraser_mode.downgrade();
        let eraser_adj = adj_eraser_r.clone();
        let laser_adj = adj_laser_w.clone();
        ui.add(move |model| {
            if let Some(adv) = adv_weak.upgrade() {
                if adv.is_enabled() != model.advanced_options_enabled {
                    adv.set_enabled(model.advanced_options_enabled);
                }
            }
            ortho_adj.set_value(model.orthogonal_snap_tolerance_deg);
            rdp_adj.set_value(model.rdp_epsilon_factor);
            if let Some(combo) = eraser_mode_bind.upgrade() {
                combo.set_selected(match model.eraser_mode {
                    crate::preferences::EraserMode::WholeStroke => 0,
                    crate::preferences::EraserMode::Segment => 1,
                });
            }
            eraser_adj.set_value(model.eraser_radius);
            laser_adj.set_value(model.laser_width);
        });

        page
    }

    // =========================================================================
    // SCHEDA 4: SCORCIATOIE DA TASTIERA & GESTI
    // =========================================================================
    fn build_shortcuts_page(
        controller: &SettingsController,
        ui: &UiRefreshRegistry,
    ) -> PreferencesPage {
        let settings = controller.settings();
        let page = PreferencesPage::builder()
            .title("Scorciatoie")
            .icon_name("input-keyboard-symbolic")
            .build();

        let grp_barrel = PreferencesGroup::builder()
            .title("Pulsanti Barilotto Stilo MPP")
            .description("Assegna la funzione rapida richiamabile premendo il pulsante laterale della penna.")
            .build();

        let barrel_strings = [
            "Gomma Istantanea al Tocco",
            "Strumento Selezione Lazo",
            "Selettore Colore Inchiostro",
        ];
        let row_barrel = ComboRow::builder()
            .title("Pulsante Barilotto Primario")
            .subtitle("Comportamento quando la punta tocca il vetro con il pulsante premuto.")
            .model(&gtk4::StringList::new(&barrel_strings))
            .build();

        let initial_barrel_idx = match settings.borrow().barrel_button_action {
            BarrelButtonAction::InstantEraser => 0,
            BarrelButtonAction::LassoSelect => 1,
            BarrelButtonAction::ColorPicker => 2,
        };
        row_barrel.set_selected(initial_barrel_idx);

        let ctrl_barrel = controller.clone();
        row_barrel.connect_selected_notify(move |combo| {
            if ctrl_barrel.is_syncing() {
                return;
            }
            let action = match combo.selected() {
                1 => BarrelButtonAction::LassoSelect,
                2 => BarrelButtonAction::ColorPicker,
                _ => BarrelButtonAction::InstantEraser,
            };
            ctrl_barrel.update(|model| model.barrel_button_action = action);
        });
        grp_barrel.add(&row_barrel);
        page.add(&grp_barrel);

        let grp_keys = PreferencesGroup::builder()
            .title("Tabella Scorciatoie da Tastiera")
            .description(
                "Configurazione delle scorciatoie native attive durante lo studio e l'annotazione. Svuota un campo per disattivare la scorciatoia.",
            )
            .build();

        let shortcut_error_label = Label::builder()
            .label("")
            .visible(false)
            .wrap(true)
            .halign(Align::Start)
            .css_classes(["dms-tool-error"])
            .build();
        let shortcut_error_group = PreferencesGroup::builder().build();
        shortcut_error_group.add(&shortcut_error_label);

        // Pulsante globale di ripristino scorciatoie
        let row_reset_all = ActionRow::builder()
            .title("Ripristina Tutte le Scorciatoie")
            .subtitle("Ripristina le combinazioni di tasti native predefinite della suite.")
            .build();

        let btn_reset_all = Button::builder()
            .label("Ripristina Default")
            .css_classes(["dms-settings-btn"])
            .valign(Align::Center)
            .build();

        let mut entry_bindings: Vec<(Entry, String)> = Vec::new();

        for &(action_id, desc, subtitle, _default_val) in FullAppSettingsModel::SHORTCUT_SPECS {
            let current_val = settings.borrow().get_shortcut(action_id);

            let row = ActionRow::builder().title(desc).subtitle(subtitle).build();

            let entry = Entry::builder()
                .text(&current_val)
                .valign(Align::Center)
                .width_chars(16)
                .css_classes(["dms-entry", "dms-shortcut-entry"])
                .build();

            let ctrl_entry = controller.clone();
            let err_entry = shortcut_error_label.clone();
            let act_id = action_id.to_string();
            let entry_weak = entry.downgrade();
            let commit: Rc<dyn Fn()> = Rc::new(move || {
                if ctrl_entry.is_syncing() {
                    return;
                }
                let Some(entry) = entry_weak.upgrade() else {
                    return;
                };
                let text = entry.text().trim().to_string();
                let model = ctrl_entry.settings();
                if model.borrow().get_shortcut(&act_id) == text {
                    entry.remove_css_class("error");
                    return;
                }
                if !text.is_empty() && gtk4::accelerator_parse(&text).is_none() {
                    entry.add_css_class("error");
                    entry.set_tooltip_text(Some("Combinazione di tasti non valida"));
                    err_entry.set_label(&format!(
                        "Scorciatoia non valida per {act_id}: '{text}' non è un acceleratore GTK."
                    ));
                    err_entry.set_visible(true);
                    return;
                }
                if let Some(conflict) = model.borrow().shortcut_conflict(&act_id, &text) {
                    entry.add_css_class("error");
                    entry.set_tooltip_text(Some("Combinazione già assegnata a un'altra azione"));
                    err_entry.set_label(&format!(
                        "Conflitto: '{text}' è già assegnata all'azione '{conflict}'."
                    ));
                    err_entry.set_visible(true);
                    return;
                }
                entry.remove_css_class("error");
                entry.set_tooltip_text(None);
                err_entry.set_visible(false);
                ctrl_entry.update(|m| m.set_shortcut(&act_id, &text));
            });

            let commit_activate = commit.clone();
            entry.connect_activate(move |_| commit_activate());
            let commit_focus = commit.clone();
            let focus = gtk4::EventControllerFocus::new();
            focus.connect_leave(move |_| commit_focus());
            entry.add_controller(focus);

            // Pulsante di ripristino per la singola riga
            let btn_reset_single = Button::builder()
                .label("↺")
                .tooltip_text("Ripristina combinazione predefinita")
                .css_classes(["dms-btn-icon-round", "flat"])
                .valign(Align::Center)
                .build();

            let ctrl_single = controller.clone();
            let act_id_single = action_id.to_string();
            btn_reset_single.connect_clicked(move |_| {
                let act = act_id_single.clone();
                ctrl_single.update(|model| model.reset_shortcut(&act));
            });

            let box_suffix = GtkBox::builder()
                .orientation(Orientation::Horizontal)
                .spacing(8)
                .valign(Align::Center)
                .build();
            box_suffix.append(&entry);
            box_suffix.append(&btn_reset_single);

            row.add_suffix(&box_suffix);
            grp_keys.add(&row);

            entry_bindings.push((entry, action_id.to_string()));
        }

        let ctrl_all = controller.clone();
        btn_reset_all.connect_clicked(move |_| {
            ctrl_all.update(|model| model.reset_all_shortcuts());
        });

        row_reset_all.add_suffix(&btn_reset_all);
        grp_keys.add(&row_reset_all);

        page.add(&grp_keys);
        page.add(&shortcut_error_group);

        let barrel_bind = row_barrel.downgrade();
        ui.add(move |model| {
            if let Some(combo) = barrel_bind.upgrade() {
                combo.set_selected(match model.barrel_button_action {
                    BarrelButtonAction::InstantEraser => 0,
                    BarrelButtonAction::LassoSelect => 1,
                    BarrelButtonAction::ColorPicker => 2,
                });
            }
            for (entry, action_id) in &entry_bindings {
                let value = model.get_shortcut(action_id);
                if entry.text().as_str() != value {
                    entry.set_text(&value);
                }
            }
        });

        page
    }

    // =========================================================================
    // SCHEDA 5: GITHUB, LICENZA E AGGIORNAMENTI
    // =========================================================================
    fn build_github_page() -> PreferencesPage {
        let page = PreferencesPage::builder()
            .title("GitHub")
            .icon_name("applications-internet-symbolic")
            .build();

        // ---------------------------------------------------------------------
        // GRUPPO 1: BADGE PROGETTO
        // ---------------------------------------------------------------------
        let grp_project = PreferencesGroup::builder()
            .title("UniNote")
            .description(
                "Suite accademica Linux nativa per appunti a mano libera con stilo (MPP/ELAN).",
            )
            .build();

        let row_badge = ActionRow::builder()
            .title("UniNote")
            .subtitle(format!("Versione {}", APP_VERSION_LABEL))
            .build();

        let app_logo = create_icon(IconKind::AppLogo, 40, None);
        row_badge.add_prefix(&app_logo);

        let ver_label = Label::builder()
            .label(APP_VERSION_LABEL)
            .valign(Align::Center)
            .css_classes(["dms-thick-chip"])
            .build();
        row_badge.add_suffix(&ver_label);
        grp_project.add(&row_badge);

        let row_license = link_row(
            "Licenza Open Source",
            "GNU General Public License v3.0 (GPL-3.0)",
            GPL_3_0_LICENSE_URL,
            "Apri",
        );
        grp_project.add(&row_license);
        page.add(&grp_project);

        // ---------------------------------------------------------------------
        // GRUPPO 2: COLLEGAMENTI UFFICIALI
        // ---------------------------------------------------------------------
        let grp_links = PreferencesGroup::builder()
            .title("Collegamenti Ufficiali")
            .description(
                "Risorse del progetto su GitHub: sorgenti, segnalazioni e note di rilascio.",
            )
            .build();

        let row_repo = link_row(
            "Repository Ufficiale",
            GITHUB_REPO_URL,
            GITHUB_REPO_URL,
            "Apri",
        );
        grp_links.add(&row_repo);

        let row_issue = link_row(
            "Segnala un Bug o Feedback",
            GITHUB_NEW_ISSUE_URL,
            GITHUB_NEW_ISSUE_URL,
            "Segnala",
        );
        grp_links.add(&row_issue);

        let row_releases = link_row(
            "Note di Rilascio / Changelog",
            GITHUB_RELEASES_URL,
            GITHUB_RELEASES_URL,
            "Apri",
        );
        grp_links.add(&row_releases);
        page.add(&grp_links);

        // ---------------------------------------------------------------------
        // GRUPPO 3: VERIFICA AGGIORNAMENTI
        // ---------------------------------------------------------------------
        let grp_updates = PreferencesGroup::builder()
            .title("Aggiornamenti")
            .description("Verifica in modo sicuro l'ultima release pubblicata su GitHub.")
            .build();

        let row_check = ActionRow::builder()
            .title("Verifica Aggiornamenti")
            .subtitle(format!(
                "Interroga l'API pubblica di GitHub e confronta il risultato con la versione installata ({}).",
                APP_VERSION_LABEL
            ))
            .build();

        let btn_check = Button::builder()
            .label("Verifica Aggiornamenti")
            .valign(Align::Center)
            .css_classes(["dms-settings-btn"])
            .build();

        row_check.add_suffix(&btn_check);
        grp_updates.add(&row_check);

        let row_status = ActionRow::builder()
            .title("Stato della Verifica")
            .subtitle("Nessuna verifica eseguita.")
            .build();
        grp_updates.add(&row_status);

        let status_weak = row_status.downgrade();
        let btn_weak = btn_check.downgrade();
        let active_cancellable: Rc<RefCell<Option<gio::Cancellable>>> = Rc::new(RefCell::new(None));
        let generation = Rc::new(Cell::new(0u64));
        btn_check.connect_clicked(move |_| {
            if active_cancellable.borrow().is_some() {
                return;
            }
            let (Some(status_row), Some(btn)) = (status_weak.upgrade(), btn_weak.upgrade()) else {
                return;
            };
            status_row.set_subtitle("Verifica in corso…");
            btn.set_sensitive(false);
            let next_gen = generation.get().wrapping_add(1);
            generation.set(next_gen);

            let cancellable = gio::Cancellable::new();
            *active_cancellable.borrow_mut() = Some(cancellable.clone());

            let timed_out = Rc::new(Cell::new(false));
            {
                let cancel_timeout = cancellable.clone();
                let timed_out_flag = timed_out.clone();
                glib::timeout_add_seconds_local_once(15, move || {
                    timed_out_flag.set(true);
                    cancel_timeout.cancel();
                });
            }

            let file = gio::File::for_uri(GITHUB_LATEST_RELEASE_API);
            let status_weak_cb = status_weak.clone();
            let btn_weak_cb = btn_weak.clone();
            let active_cb = active_cancellable.clone();
            let generation_cb = generation.clone();
            file.load_contents_async(Some(&cancellable), move |result| {
                if generation_cb.get() != next_gen {
                    return;
                }
                *active_cb.borrow_mut() = None;
                let message = match result {
                    Ok((contents, _etag)) => {
                        let body = String::from_utf8_lossy(&contents).to_string();
                        match serde_json::from_str::<serde_json::Value>(&body) {
                            Ok(json) => {
                                let tag = json
                                    .get("tag_name")
                                    .and_then(|value| value.as_str())
                                    .unwrap_or_default()
                                    .trim()
                                    .to_string();
                                let clean_tag = tag
                                    .strip_prefix('v')
                                    .or_else(|| tag.strip_prefix('V'))
                                    .unwrap_or(tag.as_str());
                                if clean_tag.is_empty() {
                                    "Risposta inattesa dal server GitHub: apri le Note di Rilascio per la verifica manuale.".to_string()
                                } else {
                                    match compare_versions(APP_VERSION, &tag) {
                                        Some(Ordering::Equal) => format!(
                                            "Sei aggiornato: l'ultima release pubblicata è v{}.",
                                            clean_tag
                                        ),
                                        Some(Ordering::Less) => format!(
                                            "Nuova release disponibile: v{} (versione installata: v{}).",
                                            clean_tag, APP_VERSION
                                        ),
                                        Some(Ordering::Greater) => format!(
                                            "Versione installata (v{}) più recente dell'ultima release (v{}).",
                                            APP_VERSION, clean_tag
                                        ),
                                        None => format!(
                                            "Formato versione non riconosciuto ('{}'): apri le Note di Rilascio per la verifica manuale.",
                                            tag
                                        ),
                                    }
                                }
                            }
                            Err(err) => format!(
                                "Risposta di GitHub non interpretabile ({}). Apri le Note di Rilascio.",
                                err
                            ),
                        }
                    }
                    Err(err) => {
                        if timed_out.get() {
                            "Verifica scaduta (timeout): controlla la connessione e riprova.".to_string()
                        } else if err.matches(gio::IOErrorEnum::Cancelled) {
                            "Verifica annullata.".to_string()
                        } else {
                            format!(
                                "Impossibile contattare GitHub ({}). Apri le Note di Rilascio per la verifica manuale.",
                                err
                            )
                        }
                    }
                };

                if let Some(btn) = btn_weak_cb.upgrade() {
                    btn.set_sensitive(true);
                }
                if let Some(status_row) = status_weak_cb.upgrade() {
                    status_row.set_subtitle(&message);
                }
            });
        });

        page.add(&grp_updates);

        page
    }

    /// Presenta la finestra a schermo.
    pub fn present(&self) {
        self.window.present();
    }

    /// Restituisce il widget AdwPreferencesWindow sottostante.
    pub fn window(&self) -> &PreferencesWindow {
        &self.window
    }

    /// Restituisce il riferimento condiviso al modello di impostazioni.
    pub fn settings(&self) -> Rc<RefCell<FullAppSettingsModel>> {
        self.settings.clone()
    }

    /// Imposta la finestra genitore per il rendering modale/transiente.
    pub fn set_transient_for<P: glib::object::IsA<gtk4::Window>>(&self, parent: Option<&P>) {
        self.window.set_transient_for(parent);
    }

    /// Imposta se la finestra è modale.
    pub fn set_modal(&self, modal: bool) {
        self.window.set_modal(modal);
    }

    /// Registra un listener invocato ad ogni variazione dei parametri.
    ///
    /// È possibile registrare più listener; ciascuno viene invocato con uno
    /// snapshot del modello dopo il rilascio di ogni borrow `RefCell`.
    pub fn connect_changed<F>(&self, callback: F)
    where
        F: Fn(&FullAppSettingsModel) + 'static,
    {
        self.on_changed.borrow_mut().push(Rc::new(callback));
    }

    /// Forza il salvataggio immediato delle modifiche in attesa di debounce.
    pub fn flush_pending_saves(&self) {
        self.controller.flush();
    }

    /// Riallinea tutti i widget al modello corrente (utile dopo mutazioni esterne).
    pub fn refresh_from_model(&self) {
        self.controller.refresh_and_notify();
    }

    /// Ultimo errore di persistenza registrato, se presente.
    pub fn last_persistence_error(&self) -> Option<String> {
        self.controller.last_error()
    }
}
