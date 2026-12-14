use uninote_core::command::{CommandHistory, DocCommand};
use uninote_core::model::{Document, ImageItem, Item, ItemId, ItemKind, TextItem, TextLayer};
use uninote_stroke::types::{PipelineMode, Rect, Stroke, StrokePoint, StrokeStyle};
use uuid::Uuid;

fn make_stroke_item(id: ItemId, z_index: u64) -> Item {
    let mut stroke = Stroke::new(id, StrokeStyle::default(), PipelineMode::CatmullRomSpline);
    stroke.points.push(StrokePoint {
        x: 10.0,
        y: 10.0,
        pressure: 0.5,
        width: 3.0,
        timestamp_ns: 1000,
    });
    stroke.points.push(StrokePoint {
        x: 50.0,
        y: 40.0,
        pressure: 0.5,
        width: 3.0,
        timestamp_ns: 2000,
    });
    stroke.recompute_cache();
    Item::new_stroke(id, z_index, stroke)
}

fn make_image_item(id: ItemId, z_index: u64, page_id: Uuid) -> Item {
    let image = ImageItem::with_id(
        Uuid::new_v4(),
        page_id,
        "asset-hash",
        Rect::new(100.0, 100.0, 200.0, 180.0),
        z_index as i64,
        1.0,
        640,
        480,
    );
    Item::new_image(id, z_index, image)
}

fn make_text_item(id: ItemId, z_index: u64, page_id: Uuid) -> Item {
    let text = TextItem::new(
        page_id,
        "Testo",
        Rect::new(200.0, 200.0, 320.0, 230.0),
        TextLayer::Normal,
    );
    Item::new_text(id, z_index, text)
}

fn populate_mixed_page(doc: &mut Document) -> (Uuid, Vec<ItemId>) {
    let page_id = doc.pages[0].id;
    let items = vec![
        make_stroke_item(1, 1),
        make_image_item(2, 2, page_id),
        make_text_item(3, 3, page_id),
    ];
    for item in &items {
        doc.pages[0].add_item(item.clone());
    }
    (page_id, vec![1, 2, 3])
}

fn stroke_points(item: &Item) -> Vec<(f64, f64)> {
    item.as_stroke()
        .expect("expected stroke")
        .points
        .iter()
        .map(|p| (p.x, p.y))
        .collect()
}

fn assert_points_close(actual: &[(f64, f64)], expected: &[(f64, f64)]) {
    assert_eq!(actual.len(), expected.len());
    for (a, e) in actual.iter().zip(expected.iter()) {
        assert!((a.0 - e.0).abs() < 1e-9, "x mismatch: {a:?} vs {e:?}");
        assert!((a.1 - e.1).abs() < 1e-9, "y mismatch: {a:?} vs {e:?}");
    }
}

#[test]
fn invalid_transform_scales_are_rejected_without_mutating_document() {
    let mut doc = Document::new_notebook("Transform invalid scales");
    let (page_id, item_ids) = populate_mixed_page(&mut doc);
    let before_items = doc.pages[0].items.clone();
    let before_index = doc.pages[0].spatial_index.clone();

    let bad_scales = [
        (0.0, 1.0),
        (1.0, 0.0),
        (0.0, 0.0),
        (1e-10, 1.0),
        (1.0, 1e-10),
        (-0.0, 1.0),
        (f64::MAX, f64::MAX),
        (f64::MAX, 1.0),
        (1.0, -f64::MAX),
        (f64::NAN, 1.0),
        (f64::INFINITY, 1.0),
        (1.0, f64::NEG_INFINITY),
    ];

    for (scale_x, scale_y) in bad_scales {
        let mut history = CommandHistory::new(10);
        history.execute(
            DocCommand::TransformItems {
                page_id,
                item_ids: item_ids.clone(),
                origin_x: 50.0,
                origin_y: 50.0,
                scale_x,
                scale_y,
                rotation_rad: 0.0,
            },
            &mut doc,
        );

        assert_eq!(
            doc.pages[0].items, before_items,
            "items mutated for scale ({scale_x}, {scale_y})"
        );
        assert_eq!(
            doc.pages[0].spatial_index, before_index,
            "spatial index mutated for scale ({scale_x}, {scale_y})"
        );
        assert_eq!(
            doc.pages[0].spatial_index.len(),
            doc.pages[0].items.len(),
            "spatial index desynchronized for scale ({scale_x}, {scale_y})"
        );
        assert!(
            !history.can_undo(),
            "rejected TransformItems must not enter history"
        );
        assert!(!history.can_redo());
    }
}

#[test]
fn finite_overflowing_transform_is_rejected_for_each_item_kind() {
    for (label, build) in [
        (
            "stroke",
            (|_page_id| make_stroke_item(10, 1)) as fn(Uuid) -> Item,
        ),
        ("image", |page_id| make_image_item(10, 1, page_id)),
        ("text", |page_id| make_text_item(10, 1, page_id)),
    ] {
        let mut doc = Document::new_notebook("Transform overflow");
        let page_id = doc.pages[0].id;
        doc.pages[0].add_item(build(page_id));
        let before_items = doc.pages[0].items.clone();
        let before_index = doc.pages[0].spatial_index.clone();

        let mut history = CommandHistory::new(10);
        history.execute(
            DocCommand::TransformItems {
                page_id,
                item_ids: vec![10],
                origin_x: 0.0,
                origin_y: 0.0,
                scale_x: 1e308,
                scale_y: 1e308,
                rotation_rad: 0.0,
            },
            &mut doc,
        );

        assert_eq!(doc.pages[0].items, before_items, "mutated {label}");
        assert_eq!(doc.pages[0].spatial_index, before_index, "index {label}");
        assert_eq!(doc.pages[0].spatial_index.len(), 1);
        assert!(!history.can_undo(), "history accepted rejected {label}");
    }
}

#[test]
fn rejected_transform_keeps_history_symmetric_and_valid_transform_reversible() {
    let mut doc = Document::new_notebook("Transform history symmetry");
    let page_id = doc.pages[0].id;
    let mut history = CommandHistory::new(10);

    let initial_stroke = make_stroke_item(1, 1);
    let initial_points = stroke_points(&initial_stroke);
    history.execute(
        DocCommand::AddStroke {
            page_id,
            stroke: initial_stroke.as_stroke().unwrap().clone(),
            item_id: None,
        },
        &mut doc,
    );
    let item_id = doc.pages[0].items[0].id;
    let after_add = doc.pages[0].items[0].clone();

    for (scale_x, scale_y) in [(0.0, 1.0), (1e-10, 1.0), (f64::MAX, f64::MAX)] {
        history.execute(
            DocCommand::TransformItems {
                page_id,
                item_ids: vec![item_id],
                origin_x: 0.0,
                origin_y: 0.0,
                scale_x,
                scale_y,
                rotation_rad: 0.0,
            },
            &mut doc,
        );
        assert_eq!(doc.pages[0].items[0], after_add);
        assert_eq!(doc.pages[0].spatial_index.len(), 1);
    }

    // Undo should revert the last accepted command (AddStroke), not a rejected no-op.
    assert!(history.undo(&mut doc));
    assert!(doc.pages[0].items.is_empty());
    assert_eq!(doc.pages[0].spatial_index.len(), 0);

    assert!(history.redo(&mut doc));
    assert_eq!(doc.pages[0].items.len(), 1);
    assert_eq!(doc.pages[0].items[0], after_add);
    assert_eq!(doc.pages[0].spatial_index.len(), 1);

    let before_valid = doc.pages[0].items[0].clone();
    let before_index = doc.pages[0].spatial_index.clone();
    history.execute(
        DocCommand::TransformItems {
            page_id,
            item_ids: vec![item_id],
            origin_x: 0.0,
            origin_y: 0.0,
            scale_x: 2.0,
            scale_y: 2.0,
            rotation_rad: 0.0,
        },
        &mut doc,
    );
    assert_ne!(doc.pages[0].items[0], before_valid);
    assert_eq!(doc.pages[0].spatial_index.len(), 1);
    let bbox = doc.pages[0].items[0].bounding_box().unwrap();
    let hits = doc.pages[0]
        .spatial_index
        .locate_in_envelope(bbox.min_x, bbox.min_y, bbox.max_x, bbox.max_y);
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].item_id, item_id);

    assert!(history.undo(&mut doc));
    assert_eq!(doc.pages[0].items[0], before_valid);
    assert_points_close(&stroke_points(&doc.pages[0].items[0]), &initial_points);
    assert_eq!(doc.pages[0].spatial_index, before_index);
    assert!(doc.pages[0].items[0].is_stroke());

    assert!(history.redo(&mut doc));
    assert_ne!(doc.pages[0].items[0], before_valid);
    assert_eq!(doc.pages[0].spatial_index.len(), 1);
}

#[test]
fn transform_rotation_only_still_works_on_valid_items() {
    let mut doc = Document::new_notebook("Transform rotation");
    let page_id = doc.pages[0].id;
    let mut history = CommandHistory::new(10);
    let stroke = make_stroke_item(7, 1);
    let initial_points = stroke_points(&stroke);
    doc.pages[0].add_item(stroke);
    let before_index_len = doc.pages[0].spatial_index.len();

    history.execute(
        DocCommand::TransformItems {
            page_id,
            item_ids: vec![7],
            origin_x: 0.0,
            origin_y: 0.0,
            scale_x: 1.0,
            scale_y: 1.0,
            rotation_rad: std::f64::consts::FRAC_PI_2,
        },
        &mut doc,
    );
    let rotated = stroke_points(&doc.pages[0].items[0]);
    assert!((rotated[0].0 - -10.0).abs() < 1e-9);
    assert!((rotated[0].1 - 10.0).abs() < 1e-9);
    assert_eq!(doc.pages[0].spatial_index.len(), before_index_len);

    assert!(history.undo(&mut doc));
    assert_points_close(&stroke_points(&doc.pages[0].items[0]), &initial_points);
    assert_eq!(doc.pages[0].spatial_index.len(), before_index_len);
    let hits = doc.pages[0]
        .spatial_index
        .locate_in_envelope(0.0, 0.0, 100.0, 100.0);
    assert_eq!(hits.len(), 1);
    assert!(matches!(doc.pages[0].items[0].kind, ItemKind::Stroke(_)));
}
