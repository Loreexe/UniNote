use gtk4::gio;
use gtk4::prelude::*;
use libadwaita::Application;
use std::cell::RefCell;
use std::rc::Rc;
use uninote_app::preferences::{DashboardRecentStore, FullAppSettingsModel, ThemeMode};
use uninote_app::UniNoteWindow;
use uninote_core::model::{DocumentFormat, PageBackground};

const APP_ID: &str = "org.uninote.UniNote";

thread_local! {
    static MAIN_WINDOW: RefCell<Option<Rc<UniNoteWindow>>> = const { RefCell::new(None) };
}

fn apply_saved_theme() {
    let settings = FullAppSettingsModel::load();
    let sm = libadwaita::StyleManager::default();
    match settings.theme_mode {
        ThemeMode::System => sm.set_color_scheme(libadwaita::ColorScheme::Default),
        ThemeMode::ForceLight => sm.set_color_scheme(libadwaita::ColorScheme::ForceLight),
        ThemeMode::ForceDarkOled => sm.set_color_scheme(libadwaita::ColorScheme::ForceDark),
    }
}

fn current_main_window() -> Option<Rc<UniNoteWindow>> {
    MAIN_WINDOW.with(|cell| cell.borrow().clone())
}

fn install_main_window(win: UniNoteWindow) -> Rc<UniNoteWindow> {
    let rc = Rc::new(win);
    let weak = Rc::downgrade(&rc);
    rc.window().connect_destroy(move |_| {
        MAIN_WINDOW.with(|cell| {
            let is_same = cell.borrow().as_ref().is_some_and(|current| {
                weak.upgrade()
                    .is_some_and(|same_rc| Rc::ptr_eq(current, &same_rc))
            });
            if is_same {
                cell.borrow_mut().take();
            }
        });
    });
    MAIN_WINDOW.with(|cell| *cell.borrow_mut() = Some(rc.clone()));
    rc
}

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
        apply_saved_theme();

        // Riusa e presenta la finestra principale esistente (nessuna finestra duplicata).
        if let Some(existing) = current_main_window() {
            existing.present();
            return;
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
        let win = install_main_window(win);
        win.present();
    });

    app.connect_open(|app, files, _hint| {
        gtk4::Window::set_default_icon_name(APP_ID);
        uninote_app::init_application_style();
        uninote_app::clipboard::init_system_clipboard_sync();
        apply_saved_theme();

        if let Some(path) = files.first().and_then(|file| file.path()) {
            if let Some(existing) = current_main_window() {
                let _ = existing.open_external_file(&path);
                existing.present();
                return;
            }
            let win = UniNoteWindow::open_file(app, &path);
            let win = install_main_window(win);
            win.present();
            return;
        }
        if let Some(existing) = current_main_window() {
            existing.present();
            return;
        }
        let win = UniNoteWindow::new(app);
        let win = install_main_window(win);
        win.present();
    });

    app.run()
}
