//! Regression tests for C-01: `AddStroke` must preserve its resolved `ItemId`
//! across undo/redo and undo must remove the item by `Item.id`, not `Stroke.id`.

use uninote_core::{CommandHistory, DocCommand, Document, Item, ItemId, ItemKind, Page};
use uninote_stroke::types::{PipelineMode, Stroke, StrokePoint, StrokeStyle};

fn make_test_stroke(id: u64, pts: &[(f64, f64)]) -> Stroke {
    let mut stroke = Stroke::new(id, StrokeStyle::default(), PipelineMode::CatmullRomSpline);
    for (i, &(x, y)) in pts.iter().enumerate() {
        stroke.points.push(StrokePoint {
            x,
            y,
            pressure: 0.5,
            width: 3.0,
            timestamp_ns: (i as u64 + 1) * 1000,
        });
    }
    stroke.recompute_cache();
    stroke
}

fn make_item(id: ItemId, z_index: u64, stroke: Stroke) -> Item {
    Item {
        id,
        z_index,
        kind: ItemKind::Stroke(stroke),
    }
}

fn item_points(page: &Page, item_id: ItemId) -> Vec<(f64, f64)> {
    page.item(item_id)
        .expect("item presente")
        .as_stroke()
        .expect("item deve essere uno stroke")
        .points
        .iter()
        .map(|p| (p.x, p.y))
        .collect()
}

fn assert_points_close(actual: &[(f64, f64)], expected: &[(f64, f64)]) {
    assert_eq!(
        actual.len(),
        expected.len(),
        "numero di punti diverso: {actual:?} vs {expected:?}"
    );
    for (a, e) in actual.iter().zip(expected.iter()) {
        assert!(
            (a.0 - e.0).abs() < 1e-5 && (a.1 - e.1).abs() < 1e-5,
            "punto {a:?} diverso da atteso {e:?}"
        );
    }
}

fn assert_spatial_invariant(page: &Page) {
    assert_eq!(
        page.spatial_index.len(),
        page.items.len(),
        "spatial_index.len() deve restare sincronizzato con items.len()"
    );
}

#[test]
fn test_add_stroke_preserves_item_id_across_undo_redo_with_following_commands() {
    let mut doc = Document::new_notebook("AddStroke Redo ItemId");
    let page_id = doc.pages[0].id;
    let mut history = CommandHistory::new(100);

    let initial = make_test_stroke(77, &[(100.0, 100.0), (140.0, 100.0)]);
    history.execute(DocCommand::add_stroke(page_id, initial.clone()), &mut doc);

    let added_id = doc.pages[0].items[0].id;
    let geom_initial = item_points(&doc.pages[0], added_id);
    assert_spatial_invariant(&doc.pages[0]);

    history.execute(
        DocCommand::MoveItems {
            page_id,
            item_ids: vec![added_id],
            delta_x: 25.0,
            delta_y: -15.0,
        },
        &mut doc,
    );
    let geom_moved = item_points(&doc.pages[0], added_id);
    assert_ne!(geom_initial, geom_moved);
    assert_spatial_invariant(&doc.pages[0]);

    history.execute(
        DocCommand::TransformItems {
            page_id,
            item_ids: vec![added_id],
            origin_x: 100.0,
            origin_y: 100.0,
            scale_x: 1.5,
            scale_y: 1.5,
            rotation_rad: std::f64::consts::FRAC_PI_2,
        },
        &mut doc,
    );
    let geom_transformed = item_points(&doc.pages[0], added_id);
    assert_ne!(geom_moved, geom_transformed);
    assert_spatial_invariant(&doc.pages[0]);

    let original_item = doc.pages[0].items[0].clone();
    assert_eq!(original_item.id, added_id);

    let frag1_id = history.alloc_item_id();
    let frag2_id = history.alloc_item_id();
    let frag1 = make_item(
        frag1_id,
        original_item.z_index,
        make_test_stroke(frag1_id, &[(100.0, 100.0), (100.0, 120.0)]),
    );
    let frag2 = make_item(
        frag2_id,
        original_item.z_index,
        make_test_stroke(frag2_id, &[(100.0, 140.0), (100.0, 160.0)]),
    );

    history.execute(
        DocCommand::SliceStroke {
            page_id,
            original_stroke: original_item,
            new_strokes: vec![frag1, frag2],
        },
        &mut doc,
    );
    assert_eq!(doc.pages[0].items.len(), 2);
    assert_eq!(doc.pages[0].items[0].id, frag1_id);
    assert_eq!(doc.pages[0].items[1].id, frag2_id);
    assert_spatial_invariant(&doc.pages[0]);

    let next_id_after_setup = history.next_item_id();

    for _ in 0..2 {
        // Undo SliceStroke -> originale trasformato con lo stesso ItemId
        assert!(history.undo(&mut doc));
        assert_eq!(doc.pages[0].items.len(), 1);
        assert_eq!(doc.pages[0].items[0].id, added_id);
        assert_points_close(&item_points(&doc.pages[0], added_id), &geom_transformed);
        assert_spatial_invariant(&doc.pages[0]);

        // Undo TransformItems -> geometria spostata
        assert!(history.undo(&mut doc));
        assert_eq!(doc.pages[0].items.len(), 1);
        assert_eq!(doc.pages[0].items[0].id, added_id);
        assert_points_close(&item_points(&doc.pages[0], added_id), &geom_moved);
        assert_spatial_invariant(&doc.pages[0]);

        // Undo MoveItems -> geometria iniziale
        assert!(history.undo(&mut doc));
        assert_eq!(doc.pages[0].items.len(), 1);
        assert_eq!(doc.pages[0].items[0].id, added_id);
        assert_points_close(&item_points(&doc.pages[0], added_id), &geom_initial);
        assert_spatial_invariant(&doc.pages[0]);

        // Undo AddStroke -> pagina vuota
        assert!(history.undo(&mut doc));
        assert!(doc.pages[0].items.is_empty());
        assert_spatial_invariant(&doc.pages[0]);

        // Redo AddStroke -> stesso ItemId, nessuna nuova allocazione
        assert!(history.redo(&mut doc));
        assert_eq!(doc.pages[0].items.len(), 1);
        assert_eq!(doc.pages[0].items[0].id, added_id);
        assert_points_close(&item_points(&doc.pages[0], added_id), &geom_initial);
        assert_spatial_invariant(&doc.pages[0]);
        assert_eq!(
            history.next_item_id(),
            next_id_after_setup,
            "il redo di AddStroke non deve riallocare un nuovo ItemId"
        );

        // Redo MoveItems -> deve trovare l'item con lo stesso ItemId
        assert!(history.redo(&mut doc));
        assert_eq!(doc.pages[0].items.len(), 1);
        assert_eq!(doc.pages[0].items[0].id, added_id);
        assert_points_close(&item_points(&doc.pages[0], added_id), &geom_moved);
        assert_spatial_invariant(&doc.pages[0]);

        // Redo TransformItems
        assert!(history.redo(&mut doc));
        assert_eq!(doc.pages[0].items.len(), 1);
        assert_eq!(doc.pages[0].items[0].id, added_id);
        assert_points_close(&item_points(&doc.pages[0], added_id), &geom_transformed);
        assert_spatial_invariant(&doc.pages[0]);

        // Redo SliceStroke -> frammenti ripristinati, originale rimosso
        assert!(history.redo(&mut doc));
        assert_eq!(doc.pages[0].items.len(), 2);
        assert_eq!(doc.pages[0].items[0].id, frag1_id);
        assert_eq!(doc.pages[0].items[1].id, frag2_id);
        assert_spatial_invariant(&doc.pages[0]);
        assert_eq!(
            history.next_item_id(),
            next_id_after_setup,
            "nessun comando nel ciclo di redo deve allocare ItemId"
        );
    }
}

#[test]
fn test_undo_add_stroke_removes_by_item_id_not_stroke_id() {
    let mut doc = Document::new_notebook("AddStroke Duplicate StrokeId");
    let page_id = doc.pages[0].id;
    let mut history = CommandHistory::with_next_id(50, 100);

    let duplicate_stroke_id = 42;
    let stroke = make_test_stroke(duplicate_stroke_id, &[(10.0, 10.0), (30.0, 30.0)]);

    // Item preesistente con lo stesso Stroke.id.
    doc.pages[0].add_item(make_item(5, 1, stroke.clone()));

    history.execute(
        DocCommand::AddStroke {
            page_id,
            stroke: stroke.clone(),
            item_id: None,
        },
        &mut doc,
    );
    let added_id = doc.pages[0].items[1].id;
    assert_eq!(added_id, 100);

    // Un secondo item con lo stesso Stroke.id viene inserito in coda dopo l'AddStroke:
    // un undo basato su `rposition(Stroke.id)` rimuoverebbe questo invece dell'item aggiunto.
    doc.pages[0].add_item(make_item(101, 3, stroke));
    assert_eq!(doc.pages[0].items.len(), 3);
    assert_spatial_invariant(&doc.pages[0]);

    assert!(history.undo(&mut doc));

    let page = &doc.pages[0];
    assert_eq!(page.items.len(), 2);
    assert!(
        page.items.iter().all(|it| it.id != added_id),
        "l'item aggiunto con ItemId {added_id} deve essere rimosso"
    );
    assert!(
        page.items.iter().any(|it| it.id == 5),
        "l'item preesistente con lo stesso Stroke.id deve restare"
    );
    assert!(
        page.items.iter().any(|it| it.id == 101),
        "l'item in coda con lo stesso Stroke.id deve restare"
    );
    assert_spatial_invariant(page);
    assert!(
        page.spatial_index
            .locate_in_envelope(0.0, 0.0, 40.0, 40.0)
            .iter()
            .all(|it| it.item_id != added_id),
        "l'item rimosso non deve restare nell'indice spaziale"
    );
}

#[test]
fn test_add_stroke_legacy_serde_without_item_id_roundtrip_and_redo() {
    let mut doc = Document::new_notebook("AddStroke Legacy Serde");
    let page_id = doc.pages[0].id;
    let stroke = make_test_stroke(9, &[(10.0, 10.0), (50.0, 10.0)]);

    let cmd = DocCommand::add_stroke(page_id, stroke.clone());
    let mut value = serde_json::to_value(&cmd).expect("serialize command");
    value
        .get_mut("AddStroke")
        .and_then(|v| v.as_object_mut())
        .expect("variante AddStroke")
        .remove("item_id");
    let legacy: DocCommand = serde_json::from_value(value).expect("deserialize legacy command");

    let mut history = CommandHistory::with_next_id(10, 1);
    history.execute(legacy, &mut doc);
    let item_id = doc.pages[0].items[0].id;
    assert_eq!(item_id, 1);
    assert!(history.undo(&mut doc));
    assert!(doc.pages[0].items.is_empty());
    assert!(history.redo(&mut doc));
    assert_eq!(doc.pages[0].items[0].id, item_id);
    assert_spatial_invariant(&doc.pages[0]);
}

#[test]
fn test_add_stroke_in_batch_preserves_item_id_on_undo_redo() {
    let mut doc = Document::new_notebook("AddStroke Batch Redo");
    let page_id = doc.pages[0].id;
    let mut history = CommandHistory::with_next_id(10, 200);

    history.begin_batch();
    history.execute(
        DocCommand::add_stroke(page_id, make_test_stroke(1, &[(0.0, 0.0), (20.0, 0.0)])),
        &mut doc,
    );
    let added_id = doc.pages[0].items[0].id;
    assert_eq!(added_id, 200);
    history.execute(
        DocCommand::MoveItems {
            page_id,
            item_ids: vec![added_id],
            delta_x: 30.0,
            delta_y: 0.0,
        },
        &mut doc,
    );
    history.end_batch();

    let moved_points = item_points(&doc.pages[0], added_id);
    assert!(history.undo(&mut doc));
    assert!(doc.pages[0].items.is_empty());
    assert!(history.redo(&mut doc));
    assert_eq!(doc.pages[0].items.len(), 1);
    assert_eq!(doc.pages[0].items[0].id, added_id);
    assert_points_close(&item_points(&doc.pages[0], added_id), &moved_points);
    assert_spatial_invariant(&doc.pages[0]);
}

#[test]
fn test_add_stroke_explicit_item_id_advances_next_item_id() {
    let mut doc = Document::new_notebook("AddStroke Explicit Id");
    let page_id = doc.pages[0].id;
    let mut history = CommandHistory::with_next_id(10, 1);

    history.execute(
        DocCommand::AddStroke {
            page_id,
            stroke: make_test_stroke(5, &[(0.0, 0.0), (10.0, 0.0)]),
            item_id: Some(500),
        },
        &mut doc,
    );
    assert_eq!(doc.pages[0].items[0].id, 500);
    assert!(
        history.next_item_id() >= 501,
        "next_item_id deve avanzare oltre un item_id esplicito"
    );
    let next_id = history.alloc_item_id();
    assert!(next_id > 500);
    assert_ne!(next_id, 500);
}
