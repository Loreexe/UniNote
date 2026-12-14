//! Test di regressione P0 security: titoli/percorsi documento e sfondi degeneri
//! (finding DASH-01, DASH-02, A-02, DASH-03, AC-04, PDF-11).

use std::fs;
use std::path::PathBuf;
use std::sync::mpsc;
use std::thread;
use std::time::Duration;

use gtk4::cairo::{Context, Format, ImageSurface};
use uninote_app::canvas::{draw_notebook_background, dynamic_grid_spec, NoteCanvas};
use uninote_app::dashboard::{
    rename_document_safely, render_document_thumbnail, safe_new_document_path,
    validate_document_title,
};
use uninote_app::pdf_export::{export_to_pdf_with_options, PdfExportOptions};
use uninote_core::model::{Document, PageBackground};
use uninote_core::Viewport;

fn temp_dir(prefix: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("uninote_p0_{}_{}", prefix, uuid::Uuid::new_v4()));
    fs::create_dir_all(&dir).expect("creazione directory temporanea");
    dir
}

fn temp_file(prefix: &str, ext: &str) -> PathBuf {
    std::env::temp_dir().join(format!(
        "uninote_p0_{}_{}.{}",
        prefix,
        uuid::Uuid::new_v4(),
        ext
    ))
}

fn run_with_timeout<F, R>(name: &str, timeout: Duration, f: F) -> R
where
    F: FnOnce() -> R + Send + 'static,
    R: Send + 'static,
{
    let (tx, rx) = mpsc::channel();
    let handle = thread::Builder::new()
        .name(name.to_string())
        .spawn(move || {
            let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(f));
            let _ = tx.send(result);
        })
        .expect("spawn thread test");
    match rx.recv_timeout(timeout) {
        Ok(Ok(value)) => {
            let _ = handle.join();
            value
        }
        Ok(Err(payload)) => {
            let _ = handle.join();
            std::panic::resume_unwind(payload);
        }
        Err(_) => panic!("operazione '{name}' non terminata entro {:?}", timeout),
    }
}

fn invalid_backgrounds() -> Vec<PageBackground> {
    let values = [
        0.0,
        -14.17,
        f64::NAN,
        f64::INFINITY,
        f64::NEG_INFINITY,
        f64::from_bits(1),
        1e-300,
    ];
    let mut backgrounds = Vec::new();
    for v in values {
        backgrounds.push(PageBackground::Ruled {
            line_spacing: v,
            margin_left: 35.0,
        });
        backgrounds.push(PageBackground::Ruled {
            line_spacing: 22.68,
            margin_left: v,
        });
        backgrounds.push(PageBackground::Grid { grid_size: v });
    }
    backgrounds
}

// ============================================================================
// 1. VALIDAZIONE TITOLI E PERCORSI SICURI
// ============================================================================

#[test]
fn test_validate_document_title_rejects_unsafe_titles() {
    for invalid in [
        "",
        "   ",
        ".",
        "..",
        "../escape",
        "/tmp/x",
        "a/b",
        "a\\b",
        "C:\\evil",
        "con\0nul",
        "nome\ncon\nnewline",
        "nome\ttab",
        "nome:due",
        "a*b",
        "a?b",
        "a\"b",
        "a<b",
        "a>b",
        "a|b",
        ".nascosto",
        "nome.",
    ] {
        assert!(
            validate_document_title(invalid).is_err(),
            "il titolo {invalid:?} deve essere rifiutato"
        );
    }

    assert!(validate_document_title("è").is_ok());
    let max_utf8 = "è".repeat(100); // 200 byte UTF-8
    assert_eq!(validate_document_title(&max_utf8).unwrap(), max_utf8);
    let too_long_utf8 = "è".repeat(101); // 202 byte
    assert!(validate_document_title(&too_long_utf8).is_err());
    assert!(validate_document_title(&"a".repeat(201)).is_err());

    assert_eq!(
        validate_document_title("  Appunti di Analisi 1  ").unwrap(),
        "Appunti di Analisi 1"
    );
}

#[test]
fn test_safe_new_document_path_blocks_traversal_and_never_overwrites() {
    let root = temp_dir("create");
    let sibling_escape = root.parent().unwrap().join("escape.uninote");
    let _ = fs::remove_file(&sibling_escape);

    for invalid in ["../escape", "/tmp/x", "a/b", "a\\b", "..", ".", "a\0b"] {
        assert!(
            safe_new_document_path(&root, invalid).is_err(),
            "safe_new_document_path deve rifiutare {invalid:?}"
        );
    }
    assert!(!sibling_escape.exists());

    // Titolo vuoto: numerazione automatica.
    let (auto_title, auto_path) = safe_new_document_path(&root, "   ").unwrap();
    assert_eq!(auto_title, "Nuova nota 1");
    assert_eq!(auto_path, root.join("Nuova nota 1.uninote"));

    // Titolo valido.
    let (clean, path) = safe_new_document_path(&root, "  Appunti  ").unwrap();
    assert_eq!(clean, "Appunti");
    assert_eq!(path.parent(), Some(root.as_path()));
    assert_eq!(path, root.join("Appunti.uninote"));

    // Nome duplicato: genera percorso univoco senza sovrascrivere l'esistente.
    let existing = root.join("Appunti.uninote");
    fs::write(&existing, b"contenuto originale").unwrap();
    let (dup_title, dup_path) = safe_new_document_path(&root, "Appunti").unwrap();
    assert_eq!(dup_title, "Appunti");
    assert_eq!(dup_path.parent(), Some(root.as_path()));
    assert_ne!(dup_path, existing);
    assert!(!dup_path.exists());
    fs::write(&dup_path, b"nuovo contenuto").unwrap();
    assert_eq!(
        fs::read(&existing).unwrap(),
        b"contenuto originale".to_vec()
    );

    let _ = fs::remove_dir_all(&root);
}

#[test]
fn test_rename_document_safely_rejects_traversal_and_existing_destination() {
    let root = temp_dir("rename");
    let old_path = root.join("Vecchio.uninote");
    fs::write(&old_path, b"contenuto vecchio").unwrap();
    let existing = root.join("Esistente.uninote");
    fs::write(&existing, b"contenuto esistente").unwrap();

    let sibling_escape = root.parent().unwrap().join("escape.uninote");
    let absolute_escape = root.parent().unwrap().join("evil.uninote");
    let _ = fs::remove_file(&sibling_escape);
    let _ = fs::remove_file(&absolute_escape);

    for invalid in ["../escape", "/tmp/x", "a/b", "a\\b", "..", ".", "", "a\0b"] {
        assert!(
            rename_document_safely(&old_path, "Vecchio", invalid).is_err(),
            "rename_document_safely deve rifiutare {invalid:?}"
        );
        assert!(old_path.exists(), "il file originale deve restare intatto");
        assert_eq!(fs::read(&old_path).unwrap(), b"contenuto vecchio".to_vec());
    }
    assert!(
        rename_document_safely(&old_path, "Vecchio", &absolute_escape.to_string_lossy()).is_err()
    );
    assert!(!sibling_escape.exists());
    assert!(!absolute_escape.exists());
    assert!(old_path.exists());

    // Stesso nome o destinazione esistente: errore, nessuna modifica.
    assert!(rename_document_safely(&old_path, "Vecchio", "Vecchio").is_err());
    assert!(rename_document_safely(&old_path, "Vecchio", "  Vecchio  ").is_err());
    assert!(rename_document_safely(&old_path, "Vecchio", "Esistente").is_err());
    assert_eq!(
        fs::read(&existing).unwrap(),
        b"contenuto esistente".to_vec()
    );
    assert_eq!(fs::read(&old_path).unwrap(), b"contenuto vecchio".to_vec());

    // Rinomina valida: il file viene spostato restando nella stessa cartella.
    let (clean_title, new_path) =
        rename_document_safely(&old_path, "Vecchio", "  Nuovo Titolo  ").unwrap();
    assert_eq!(clean_title, "Nuovo Titolo");
    assert_eq!(new_path.parent(), Some(root.as_path()));
    assert_eq!(new_path, root.join("Nuovo Titolo.uninote"));
    assert!(!old_path.exists());
    assert_eq!(fs::read(&new_path).unwrap(), b"contenuto vecchio".to_vec());

    let _ = fs::remove_dir_all(&root);
}

// ============================================================================
// 2. SFONDI DEGENERI: NESSUN LOOP INFINITO
// ============================================================================

#[test]
fn test_thumbnail_render_invalid_backgrounds_terminates() {
    run_with_timeout("thumbnail-invalid-bg", Duration::from_secs(10), || {
        for (idx, bg) in invalid_backgrounds().into_iter().enumerate() {
            let mut doc = Document::new_notebook("Sfondo Test");
            doc.pages[0].background = bg;
            let out = temp_file(&format!("thumb_bg_{idx}"), "png");
            render_document_thumbnail(&doc, &out)
                .expect("render miniatura con sfondo degenere deve riuscire");
            assert!(out.exists(), "la miniatura deve essere creata");
            assert!(
                fs::metadata(&out).unwrap().len() > 100,
                "la miniatura deve contenere PNG valido"
            );
            let _ = fs::remove_file(&out);
        }
    });
}

#[test]
fn test_canvas_background_render_invalid_backgrounds_terminates() {
    run_with_timeout("canvas-invalid-bg", Duration::from_secs(10), || {
        let surface = ImageSurface::create(Format::ARgb32, 400, 500).expect("surface");
        let cr = Context::new(&surface).expect("context");

        for bg in invalid_backgrounds() {
            for is_dark in [false, true] {
                draw_notebook_background(
                    &cr,
                    &bg,
                    uninote_core::Rect2D::new(10.0, 10.0, 300.0, 400.0),
                    1.0,
                    is_dark,
                );
                assert!(cr.status().is_ok());
            }
        }

        let vp = Viewport::new(0.0, 0.0, 1.0);
        let spec = dynamic_grid_spec(f64::NAN);
        for bg in invalid_backgrounds() {
            for is_dark in [false, true] {
                NoteCanvas::draw_whiteboard_background(&cr, 400.0, 500.0, &vp, spec, &bg, is_dark);
                assert!(cr.status().is_ok());
            }
        }
        assert!(surface.status().is_ok());
    });
}

#[test]
fn test_pdf_export_invalid_backgrounds_both_themes_terminates() {
    run_with_timeout("pdf-export-invalid-bg", Duration::from_secs(15), || {
        for (theme_idx, is_dark) in [false, true].into_iter().enumerate() {
            let mut doc = Document::new_notebook("Export Sfondo Test");
            doc.pages[0].background = PageBackground::Ruled {
                line_spacing: 0.0,
                margin_left: f64::NAN,
            };
            for bg in invalid_backgrounds().into_iter().skip(1) {
                let _ = doc.add_page(bg);
            }
            let _ = doc.add_page(PageBackground::Grid { grid_size: 14.17 });

            let out = temp_file(&format!("bg_export_{theme_idx}"), "pdf");
            export_to_pdf_with_options(&doc, &out, &PdfExportOptions { is_dark })
                .expect("export PDF con sfondi degeneri deve riuscire");
            let bytes = fs::read(&out).expect("lettura PDF esportato");
            assert!(bytes.len() > 200, "PDF esportato non valido/vuoto");
            assert!(
                bytes.starts_with(b"%PDF"),
                "il file esportato deve avere header PDF valido"
            );
            let _ = fs::remove_file(&out);
        }
    });
}
