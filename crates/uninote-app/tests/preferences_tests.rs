//! Unit and integration tests for UniNote Sub-Phase 2A Milestone M4:
//! AppPreferences and PenSlotConfig persistence and lifecycle.

#![allow(dead_code, unused_variables)]

#[path = "../src/platform.rs"]
pub mod platform;
#[path = "../src/preferences.rs"]
pub mod preferences;

use preferences::{
    create_available_note_path_in_dir, next_available_note_path_in_dir, AppPreferences,
    DashboardRecentStore, FullAppSettingsModel, PenSlotConfig, RecentDocumentMeta,
};
use std::fs;
use std::path::PathBuf;
use uninote_core::model::DocumentFormat;

fn make_temp_dir(tag: &str) -> PathBuf {
    let mut dir = std::env::temp_dir();
    let nonce = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    dir.push(format!("uninote_test_prefs_{}_{}", tag, nonce));
    fs::create_dir_all(&dir).unwrap();
    dir
}

#[test]
fn test_default_preferences_spec() {
    let prefs = AppPreferences::default();
    assert_eq!(prefs.dock_y, 190.0);
    assert_eq!(prefs.stroke_width, 2.8);
    assert_eq!(prefs.active_slot_index, 0);
    assert_eq!(prefs.slots.len(), 5);

    let expected_slots = [
        ("#6DD2FF", (0.427, 0.824, 1.0, 1.0), "Ciano Elettrico"),
        ("#D9E4EB", (0.850, 0.894, 0.920, 1.0), "Bianco Caldo"),
        ("#FFB4AB", (1.0, 0.706, 0.670, 1.0), "Corallo"),
        ("#79D9A5", (0.475, 0.851, 0.647, 1.0), "Menta"),
        ("#FFD875", (1.0, 0.847, 0.459, 1.0), "Oro Brillante"),
    ];

    for (i, (exp_hex, exp_rgba, exp_name)) in expected_slots.iter().enumerate() {
        let slot = &prefs.slots[i];
        assert_eq!(&slot.hex, exp_hex);
        assert_eq!(&slot.name, exp_name);
        assert!((slot.rgba.0 - exp_rgba.0).abs() < 1e-3);
        assert!((slot.rgba.1 - exp_rgba.1).abs() < 1e-3);
        assert!((slot.rgba.2 - exp_rgba.2).abs() < 1e-3);
        assert!((slot.rgba.3 - exp_rgba.3).abs() < 1e-3);
    }
}

#[test]
fn test_serialization_and_deserialization_roundtrip() {
    let original = AppPreferences::default();
    let serialized = serde_json::to_string_pretty(&original).expect("serialize default");
    assert!(serialized.contains("\"dock_y\": 190.0"));
    assert!(serialized.contains("\"stroke_width\": 2.8"));
    assert!(serialized.contains("Ciano Elettrico"));

    let deserialized: AppPreferences =
        serde_json::from_str(&serialized).expect("deserialize roundtrip");
    assert_eq!(original, deserialized);
}

#[test]
fn test_file_persistence_save_and_load() {
    let temp_dir = make_temp_dir("roundtrip");
    let file_path = temp_dir.join("prefs.json");

    let mut custom = AppPreferences {
        dock_y: 312.5,
        stroke_width: 4.0,
        active_slot_index: 2,
        ..Default::default()
    };
    custom.slots.push(PenSlotConfig::new(
        "#8844AA",
        (0.53, 0.27, 0.67, 1.0),
        "Viola Intenso",
    ));

    custom
        .save_to_path(&file_path)
        .expect("save_to_path should succeed");
    assert!(file_path.exists());

    let loaded = AppPreferences::load_from_path(&file_path).expect("load_from_path should succeed");
    assert_eq!(loaded, custom);
    assert_eq!(loaded.slots.len(), 6);
    assert_eq!(loaded.slots[5].name, "Viola Intenso");
    assert_eq!(loaded.active_slot_index, 2);

    let _ = fs::remove_dir_all(temp_dir);
}

#[test]
fn test_corrupted_file_error_and_fallback() {
    let temp_dir = make_temp_dir("corrupt");
    let file_path = temp_dir.join("corrupt.json");

    fs::write(&file_path, "{ broken json content !@#$").expect("write broken");

    let result = AppPreferences::load_from_path(&file_path);
    assert!(result.is_err(), "broken json must produce an error");

    let _ = fs::remove_dir_all(temp_dir);
}

#[test]
fn test_update_at_path_does_not_overwrite_corrupted_file() {
    let temp_dir = make_temp_dir("update_corrupt");
    let file_path = temp_dir.join("preferences.json");
    let corrupt = "{ broken json !!!";
    fs::write(&file_path, corrupt).expect("write broken");

    let result = AppPreferences::update_at_path(&file_path, |prefs| {
        prefs.eraser_mode = preferences::EraserMode::Segment;
        prefs.eraser_radius = 30.0;
    });
    assert!(result.is_err(), "update su file corrotto deve fallire");
    assert_eq!(
        fs::read_to_string(&file_path).unwrap(),
        corrupt,
        "Il file corrotto non deve essere sovrascritto con i default"
    );

    let _ = fs::remove_dir_all(temp_dir);
}

#[test]
fn test_update_at_path_preserves_existing_preferences() {
    let temp_dir = make_temp_dir("update_valid");
    let file_path = temp_dir.join("preferences.json");

    let mut custom = AppPreferences {
        dock_y: 312.5,
        stroke_width: 4.0,
        active_slot_index: 1,
        ..Default::default()
    };
    custom.slots = vec![
        PenSlotConfig::new("#112233", (0.1, 0.2, 0.3, 1.0), "Custom A"),
        PenSlotConfig::new("#445566", (0.4, 0.5, 0.6, 1.0), "Custom B"),
    ];
    custom.save_to_path(&file_path).unwrap();

    AppPreferences::update_at_path(&file_path, |prefs| {
        prefs.eraser_radius = 30.0;
    })
    .expect("update su file valido");

    let loaded = AppPreferences::load_from_path(&file_path).unwrap();
    assert_eq!(loaded.eraser_radius, 30.0);
    assert_eq!(loaded.dock_y, 312.5);
    assert_eq!(loaded.stroke_width, 4.0);
    assert_eq!(loaded.active_slot_index, 1);
    assert_eq!(loaded.slots, custom.slots);

    let _ = fs::remove_dir_all(temp_dir);
}

#[test]
fn test_update_at_path_creates_missing_file_from_defaults() {
    let temp_dir = make_temp_dir("update_missing");
    let file_path = temp_dir.join("new_preferences.json");
    assert!(!file_path.exists());

    AppPreferences::update_at_path(&file_path, |prefs| {
        prefs.laser_width = 9.0;
    })
    .expect("update su file mancante deve crearlo");

    let loaded = AppPreferences::load_from_path(&file_path).unwrap();
    assert_eq!(loaded.laser_width, 9.0);
    assert_eq!(loaded.dock_y, AppPreferences::default().dock_y);
    assert_eq!(loaded.slots.len(), 5);

    let _ = fs::remove_dir_all(temp_dir);
}

#[test]
fn test_sanitization_on_empty_slots_and_out_of_bounds_index() {
    let temp_dir = make_temp_dir("sanitize");
    let file_path = temp_dir.join("sanitize.json");

    let raw_json = r#"{
        "dock_y": 250.0,
        "stroke_width": 1.2,
        "slots": [],
        "active_slot_index": 99
    }"#;
    fs::write(&file_path, raw_json).unwrap();

    let loaded = AppPreferences::load_from_path(&file_path).unwrap();
    assert_eq!(
        loaded.slots.len(),
        5,
        "empty slots must recover to default 5 slots"
    );
    assert_eq!(
        loaded.active_slot_index, 0,
        "out-of-bounds index must reset to 0"
    );
    assert_eq!(loaded.dock_y, 250.0);
    assert_eq!(loaded.stroke_width, 1.2);

    let _ = fs::remove_dir_all(temp_dir);
}

#[test]
fn test_config_path_structure() {
    let path = AppPreferences::config_path();
    let path_str = path.to_string_lossy();
    assert!(path_str.ends_with("uninote/preferences.json"));
}

#[cfg(unix)]
#[test]
fn test_f06_atomic_save_permissions_and_no_tmp_residue() {
    use std::os::unix::fs::PermissionsExt;

    let temp_dir = make_temp_dir("atomic_permissions");
    let nested = temp_dir.join("config").join("uninote");
    let file_path = nested.join("settings.json");

    let model = FullAppSettingsModel::default();
    model.save_atomic(&file_path).expect("save_atomic");

    let file_mode = fs::metadata(&file_path).unwrap().permissions().mode() & 0o777;
    assert_eq!(
        file_mode, 0o600,
        "Il file impostazioni deve avere permessi 0600"
    );
    let dir_mode = fs::metadata(&nested).unwrap().permissions().mode() & 0o777;
    assert_eq!(
        dir_mode, 0o700,
        "La directory configurazione creata deve avere permessi 0700"
    );

    let residues: Vec<_> = fs::read_dir(&nested)
        .unwrap()
        .filter_map(|e| e.ok())
        .filter(|e| e.file_name().to_string_lossy().contains(".tmp."))
        .collect();
    assert!(
        residues.is_empty(),
        "Nessun file .tmp residuo dopo il salvataggio"
    );

    let _ = fs::remove_dir_all(temp_dir);
}

#[cfg(unix)]
#[test]
fn test_f07_non_utf8_target_path_roundtrip() {
    use std::ffi::OsString;
    use std::os::unix::ffi::OsStringExt;

    let temp_dir = make_temp_dir("non_utf8_path");
    let file_name = OsString::from_vec(b"prefs_\xFF\xFE.json".to_vec());
    let file_path = temp_dir.join(file_name);

    let prefs = AppPreferences {
        dock_y: 250.0,
        ..Default::default()
    };
    prefs
        .save_to_path(&file_path)
        .expect("save su percorso non UTF-8");
    let loaded = AppPreferences::load_from_path(&file_path).expect("load percorso non UTF-8");
    assert_eq!(loaded.dock_y, 250.0);

    let _ = fs::remove_dir_all(temp_dir);
}

#[test]
fn test_f10_recent_load_limits_dedups_and_cleans() {
    let temp_dir = make_temp_dir("recent_limits");
    let mut entries = Vec::new();
    let mut paths = Vec::new();
    for i in 0..35 {
        let path = temp_dir.join(format!("doc_{i:02}.uninote"));
        fs::write(&path, b"x").unwrap();
        paths.push(path.clone());
        entries.push(RecentDocumentMeta {
            file_path: path.to_string_lossy().to_string(),
            title: format!("Doc {i:02}"),
            format: DocumentFormat::Notebook,
            last_modified_timestamp: i as u64,
            page_count: 1,
            thumbnail_path: None,
        });
    }
    // Duplicati equivalenti (stesso file via ./) inseriti in testa.
    let mut duplicate_via_relative = entries[0].clone();
    duplicate_via_relative.title = "Duplicato".to_string();
    duplicate_via_relative.file_path = temp_dir
        .join(".")
        .join("doc_00.uninote")
        .to_string_lossy()
        .to_string();
    entries.insert(1, duplicate_via_relative);

    let store = DashboardRecentStore {
        default_notes_dir: temp_dir.to_string_lossy().to_string(),
        recent_files: entries,
    };
    let config = temp_dir.join("recent_documents.json");
    fs::write(&config, serde_json::to_string_pretty(&store).unwrap()).unwrap();

    let loaded = DashboardRecentStore::load_or_default(&config);
    assert_eq!(
        loaded.recent_files.len(),
        DashboardRecentStore::MAX_RECENT_ITEMS
    );
    let mut unique = std::collections::HashSet::new();
    for meta in &loaded.recent_files {
        assert!(
            unique.insert(meta.file_path.clone()),
            "Percorso duplicato: {}",
            meta.file_path
        );
        assert!(PathBuf::from(&meta.file_path).exists());
    }
    assert_eq!(
        loaded.recent_files[0].title, "Doc 00",
        "La prima occorrenza valida deve mantenere l'ordine"
    );

    let _ = fs::remove_dir_all(temp_dir);
}

#[test]
fn test_f11_recent_unicode_dedup_rename_thumbnail_and_folder() {
    let base = make_temp_dir("recent_dedup").to_string_lossy().to_string();
    let mut store = DashboardRecentStore::new();

    let nfc = format!("{base}/Caf\u{00e9}.uninote");
    let nfd = format!("{base}/Cafe\u{0301}.uninote");
    let meta_nfc = RecentDocumentMeta {
        file_path: nfc.clone(),
        title: "NFC".into(),
        format: DocumentFormat::Notebook,
        last_modified_timestamp: 1,
        page_count: 1,
        thumbnail_path: None,
    };
    let mut meta_nfd = meta_nfc.clone();
    meta_nfd.file_path = nfd;
    meta_nfd.title = "NFD".into();
    store.add_recent(meta_nfc);
    store.add_recent(meta_nfd);
    assert_eq!(store.recent_files.len(), 1, "NFC e NFD devono deduplicare");

    let old_path = format!("{base}/old.uninote");
    let new_path = format!("{base}/new.uninote");
    store.add_recent(RecentDocumentMeta {
        file_path: old_path.clone(),
        title: "Old".into(),
        format: DocumentFormat::Notebook,
        last_modified_timestamp: 1,
        page_count: 2,
        thumbnail_path: Some(format!("{base}/old.png")),
    });
    store.add_recent(RecentDocumentMeta {
        file_path: new_path.clone(),
        title: "New existing".into(),
        format: DocumentFormat::Notebook,
        last_modified_timestamp: 2,
        page_count: 3,
        thumbnail_path: Some(format!("{base}/new.png")),
    });
    store.rename_recent(&old_path, &new_path, "New renamed");
    let matching: Vec<_> = store
        .recent_files
        .iter()
        .filter(|r| r.file_path == new_path)
        .collect();
    assert_eq!(matching.len(), 1, "rename_recent non deve creare duplicati");
    assert_eq!(matching[0].title, "New renamed");
    assert_eq!(
        matching[0].thumbnail_path, None,
        "La miniatura stale deve essere azzerata"
    );

    let old_folder = PathBuf::from(&base).join("OldDir");
    let new_folder = PathBuf::from(&base).join("NewDir");
    let old_doc = old_folder.join("Lezione.uninote");
    store.add_recent(RecentDocumentMeta {
        file_path: old_doc.to_string_lossy().to_string(),
        title: "Lezione".into(),
        format: DocumentFormat::Notebook,
        last_modified_timestamp: 1,
        page_count: 1,
        thumbnail_path: Some(old_folder.join("thumb.png").to_string_lossy().to_string()),
    });
    store.update_folder_rename(&old_folder, &new_folder);
    let renamed = store
        .recent_files
        .iter()
        .find(|r| r.title == "Lezione")
        .unwrap();
    assert_eq!(
        renamed.file_path,
        new_folder.join("Lezione.uninote").to_string_lossy()
    );
    assert_eq!(renamed.thumbnail_path, None);

    let _ = fs::remove_dir_all(base);
}

#[test]
fn test_f12_next_available_scan_and_exclusive_creation() {
    let dir = make_temp_dir("next_note");
    for i in 1..=5 {
        fs::write(dir.join(format!("Nuova nota {i}.uninote")), b"x").unwrap();
    }
    let (title, path) = next_available_note_path_in_dir(&dir);
    assert_eq!(title, "Nuova nota 6");
    assert_eq!(path, dir.join("Nuova nota 6.uninote"));

    let mut handles = Vec::new();
    for _ in 0..8 {
        let target = dir.clone();
        handles.push(std::thread::spawn(move || {
            create_available_note_path_in_dir(&target).expect("create_available")
        }));
    }
    let mut created = Vec::new();
    for handle in handles {
        let (_, path) = handle.join().unwrap();
        assert!(path.exists(), "Il file riservato deve esistere");
        created.push(path);
    }
    created.sort();
    created.dedup();
    assert_eq!(
        created.len(),
        8,
        "Le creazioni concorrenti devono essere univoche"
    );

    let _ = fs::remove_dir_all(dir);
}

#[test]
fn test_f13_move_or_rename_recent_missing_file_does_not_create_db() {
    let dir = make_temp_dir("move_missing");
    let mut store = DashboardRecentStore::new();
    let new_path = dir.join("fantasma.uninote");
    store.move_or_rename_recent(
        &dir.join("inesistente.uninote").to_string_lossy(),
        &new_path.to_string_lossy(),
        "Fantasma",
    );
    assert!(
        !new_path.exists(),
        "move_or_rename_recent non deve creare un database SQLite sul percorso mancante"
    );
    assert_eq!(store.recent_files.len(), 1);
    assert_eq!(store.recent_files[0].format, DocumentFormat::Notebook);

    let _ = fs::remove_dir_all(dir);
}

#[test]
fn test_f21_cross_validation_lift_off_not_above_contact_threshold() {
    let mut model = FullAppSettingsModel {
        min_contact_pressure: 0.01,
        stylus_lift_off_cutoff: 0.20,
        ..Default::default()
    };
    model.sanitize();
    assert!(
        model.stylus_lift_off_cutoff <= model.min_contact_pressure,
        "stylus_lift_off_cutoff {} deve essere <= min_contact_pressure {}",
        model.stylus_lift_off_cutoff,
        model.min_contact_pressure
    );

    let mut valid = FullAppSettingsModel {
        min_contact_pressure: 0.05,
        stylus_lift_off_cutoff: 0.045,
        ..Default::default()
    };
    valid.sanitize();
    assert_eq!(valid.min_contact_pressure, 0.05);
    assert_eq!(valid.stylus_lift_off_cutoff, 0.045);
}

#[test]
fn test_f22_app_preferences_sanitizes_rgba_and_numeric_fields() {
    let dir = make_temp_dir("sanitize_rgba");
    let path = dir.join("prefs.json");
    let json = r##"{
        "dock_y": 99999.0,
        "stroke_width": -5.0,
        "slots": [{"hex": "#112233", "rgba": [2.0, -1.0, 0.5, 1.5], "name": "Slot"}],
        "active_slot_index": 0,
        "eraser_radius": 999.0,
        "laser_width": -3.0
    }"##;
    fs::write(&path, json).unwrap();
    let loaded = AppPreferences::load_from_path(&path).unwrap();
    assert_eq!(loaded.dock_y, 600.0);
    assert_eq!(loaded.stroke_width, 0.5);
    assert_eq!(loaded.slots[0].rgba, (1.0, 0.0, 0.5, 1.0));
    assert_eq!(loaded.eraser_radius, 64.0);
    assert_eq!(loaded.laser_width, 1.5);

    let _ = fs::remove_dir_all(dir);
}

#[test]
fn test_recent_meta_serde_defaults_and_unknown_format() {
    let dir = make_temp_dir("recent_meta_serde");
    let existing = dir.join("doc.uninote");
    fs::write(&existing, b"x").unwrap();
    let config = dir.join("recent_documents.json");
    let payload = serde_json::json!({
        "default_notes_dir": dir.to_string_lossy(),
        "recent_files": [{
            "file_path": existing.to_string_lossy(),
            "format": "FutureFormat",
            "title": "Parziale"
        }]
    });
    fs::write(&config, payload.to_string()).unwrap();

    let store = DashboardRecentStore::load_or_default(&config);
    assert_eq!(store.recent_files.len(), 1);
    let meta = &store.recent_files[0];
    assert_eq!(meta.format, DocumentFormat::Notebook);
    assert_eq!(meta.page_count, 1);
    assert_eq!(meta.title, "Parziale");
    assert_eq!(meta.last_modified_timestamp, 0);
    assert_eq!(meta.thumbnail_path, None);

    let _ = fs::remove_dir_all(dir);
}
