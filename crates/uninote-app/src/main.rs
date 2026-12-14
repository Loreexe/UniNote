use gtk4::gio;
use libadwaita::prelude::*;
use libadwaita::Application;
use uninote_app::preferences::{DashboardRecentStore, RecentDocumentMeta};
use uninote_app::UniNoteWindow;
use uninote_core::model::{DocumentFormat, PageBackground};

const APP_ID: &str = "org.uninote.UniNote";

fn main() -> glib::ExitCode {
    // Gestione flag CLI standard (--version / -V)
    let args: Vec<String> = std::env::args().collect();
    if args.iter().any(|arg| arg == "--version" || arg == "-V") {
        println!("uninote {}", env!("CARGO_PKG_VERSION"));
        return glib::ExitCode::SUCCESS;
    }

    // Inizializza e verifica la cartella predefinita per gli appunti ($XDG_DOCUMENTS_DIR/UniNote)
    let recent_store = DashboardRecentStore::load();
    let _ = recent_store.ensure_default_notes_dir();

    // Supporta sia l'avvio standard (Dashboard) che l'avvio con argomenti file (apertura diretta documento)
    let app = Application::builder()
        .application_id(APP_ID)
        .flags(gio::ApplicationFlags::HANDLES_OPEN)
        .build();

    app.connect_activate(|app| {
        gtk4::Window::set_default_icon_name(APP_ID);
        uninote_app::init_application_style();
        uninote_app::clipboard::init_system_clipboard_sync();

        // Applica modalità tema salvata
        let settings = uninote_app::preferences::FullAppSettingsModel::load();
        let sm = libadwaita::StyleManager::default();
        match settings.theme_mode {
            uninote_app::preferences::ThemeMode::System => {
                sm.set_color_scheme(libadwaita::ColorScheme::Default)
            }
            uninote_app::preferences::ThemeMode::ForceLight => {
                sm.set_color_scheme(libadwaita::ColorScheme::ForceLight)
            }
            uninote_app::preferences::ThemeMode::ForceDarkOled => {
                sm.set_color_scheme(libadwaita::ColorScheme::ForceDark)
            }
        }

        // Azioni desktop (org.uninote.UniNote.desktop): creano subito un documento vuoto.
        let wants_notebook = std::env::args().any(|arg| arg == "--new-notebook");
        let wants_whiteboard = std::env::args().any(|arg| arg == "--new-whiteboard");

        let win = if wants_notebook || wants_whiteboard {
            let store = DashboardRecentStore::load();
            let _ = store.ensure_default_notes_dir();
            let (title, _) = store.next_available_note_path();
            let (format, background) = if wants_whiteboard {
                (DocumentFormat::Whiteboard, PageBackground::Blank)
            } else {
                (
                    DocumentFormat::Notebook,
                    PageBackground::Ruled {
                        line_spacing: 22.68,
                        margin_left: 35.0,
                    },
                )
            };
            UniNoteWindow::create_document(app, &title, format, background)
        } else {
            // Presenta la finestra principale persistente (la quale include dashboard.connect_import_pdf internamente)
            UniNoteWindow::new(app)
        };
        win.present();
    });

    app.connect_open(|app, files, _hint| {
        gtk4::Window::set_default_icon_name(APP_ID);
        uninote_app::clipboard::init_system_clipboard_sync();
        if let Some(file) = files.first() {
            if let Some(path) = file.path() {
                let is_pdf = path
                    .extension()
                    .and_then(|ext| ext.to_str())
                    .map(|ext| ext.eq_ignore_ascii_case("pdf"))
                    .unwrap_or(false);

                // Un PDF viene importato con un file `.uninote` di backing: il percorso reale
                // viene registrato nei recenti da `create_from_pdf` dopo la creazione del file.
                if !is_pdf {
                    let mut store = DashboardRecentStore::load();
                    let title = path
                        .file_stem()
                        .and_then(|s| s.to_str())
                        .unwrap_or("Documento")
                        .to_string();

                    let meta = RecentDocumentMeta {
                        file_path: path.to_string_lossy().to_string(),
                        title,
                        format: DocumentFormat::Notebook,
                        last_modified_timestamp: std::time::SystemTime::now()
                            .duration_since(std::time::UNIX_EPOCH)
                            .map(|d| d.as_secs())
                            .unwrap_or(0),
                        page_count: 1,
                        thumbnail_path: None,
                    };
                    store.add_recent(meta);
                    let _ = store.save();
                }

                let win = UniNoteWindow::open_file(app, &path);
                win.present();
                return;
            }
        }
        let win = UniNoteWindow::new(app);
        win.present();
    });

    app.run()
}
