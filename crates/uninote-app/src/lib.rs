#![allow(clippy::new_without_default)]

pub mod canvas;
pub mod clipboard;
pub mod dashboard;
pub mod hud;
pub mod icons;
pub mod image_cache;
pub mod inline_text_editor;
pub mod markdown_renderer;
pub mod math_renderer;
pub mod pdf_cache;
pub mod pdf_export;
pub mod pdf_source;
pub mod platform;
pub mod preferences;
pub mod selection;
pub mod settings;
pub mod window;

pub use canvas::{ActiveTool, NoteCanvas};
pub use clipboard::{
    clear_clipboard, deserialize_clipboard, get_app_clipboard, get_clipboard_data,
    init_system_clipboard_sync, read_clipboard_image_async, serialize_clipboard,
    set_clipboard_data, validate_clipboard_data, ClipboardData, ClipboardImage, APP_CLIPBOARD,
    IMAGE_MIME_TYPES, MAX_CLIPBOARD_IMAGE_BYTES, MAX_CLIPBOARD_IMAGE_PIXELS, MAX_CLIPBOARD_ITEMS,
    MAX_CLIPBOARD_JSON_BYTES, MAX_PASTE_COUNT, MIME_TEXT_PLAIN, MIME_UNINOTE_SELECTION,
};

pub use dashboard::{
    get_or_create_thumbnail_path, render_cairo_thumbnail, render_document_thumbnail,
    render_document_thumbnail_with_store, thumbnail_cache_dir, CreateDocumentDialog,
    UniNoteDashboard,
};
pub use image_cache::{get_global_image_cache, ImageCacheEntry, ImageCacheManager};
pub use pdf_cache::{PdfCacheConfig, PdfCacheError, PdfCacheManager, PdfPageKey};
pub use pdf_export::{
    append_pdf_pages, export_to_pdf, export_to_pdf_with_options, export_to_pdf_with_store,
    import_from_pdf, PdfExportOptions,
};
pub use preferences::{
    AppPreferences, BarrelButtonAction, DashboardRecentStore, EraserMode, FullAppSettingsModel,
    PenSlotConfig, PressureCurve, RecentDocumentMeta, StylusSensitivity, ThemeMode,
};
pub use selection::{is_image_selected_by_lasso, is_image_selected_by_rect, AppSelectionEngine};
pub use settings::{
    UniNoteSettingsWindow, APP_VERSION, APP_VERSION_LABEL, GITHUB_NEW_ISSUE_URL,
    GITHUB_RELEASES_URL, GITHUB_REPO_URL, GPL_3_0_LICENSE_URL,
};
pub use window::UniNoteWindow;

/// Inizializza il provider CSS globale per tutte le finestre dell'applicazione.
///
/// Idempotente: il foglio di stile viene registrato una sola volta per display/processo.
pub fn init_application_style() {
    static STYLE_INSTALLED: std::sync::OnceLock<()> = std::sync::OnceLock::new();
    if let Some(display) = gtk4::gdk::Display::default() {
        STYLE_INSTALLED.get_or_init(|| {
            let css_provider = gtk4::CssProvider::new();
            css_provider.load_from_data(include_str!("style.css"));
            gtk4::style_context_add_provider_for_display(
                &display,
                &css_provider,
                gtk4::STYLE_PROVIDER_PRIORITY_APPLICATION,
            );
        });
    }
}

/// Crea o presenta la finestra principale con Dashboard dell'applicazione UniNote.
pub fn main_open_dashboard(app: &libadwaita::Application) {
    let win = UniNoteWindow::new(app);
    win.present();
}
