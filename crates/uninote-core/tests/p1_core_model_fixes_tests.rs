//! Test di regressione P1 per i finding core-model (C-04..C-21, O-01..O-04).

use uninote_core::model::{
    checked_inner_z_index, Document, DocumentFormat, ImageItem, Item, Page, PageBackground,
    TextItem, TextLayer, A4_HEIGHT_PT, A4_WIDTH_PT,
};
use uninote_core::{
    AcademicDatasetGenerator, AcademicScale, CommandHistory, DocCommand, PdfError, Point2D,
    RasterImage, Rect2D, Viewport, PAGE_GAP_PT, PAGE_TOP_MARGIN_PT,
};
use uninote_stroke::types::{PipelineMode, Rect, Stroke, StrokePoint, StrokeStyle};
use uninote_stroke::CubicBezierSegment;
use uuid::Uuid;

fn make_stroke(id: u64, pts: &[(f64, f64)], width: f64) -> Stroke {
    let mut stroke = Stroke::new(id, StrokeStyle::default(), PipelineMode::CatmullRomSpline);
    for (i, &(x, y)) in pts.iter().enumerate() {
        stroke.points.push(StrokePoint {
            x,
            y,
            pressure: 0.5,
            width,
            timestamp_ns: (i as u64 + 1) * 1000,
        });
    }
    stroke.recompute_cache();
    stroke
}

fn make_stroke_item(id: u64, z: u64) -> Item {
    Item::new_stroke(id, z, make_stroke(id, &[(10.0, 10.0), (50.0, 40.0)], 3.0))
}

fn make_image_item(id: u64, z: u64, page_id: Uuid) -> Item {
    let image = ImageItem::with_id(
        Uuid::new_v4(),
        page_id,
        "asset",
        Rect::new(100.0, 100.0, 200.0, 180.0),
        z as i64,
        1.0,
        640,
        480,
    );
    Item::new_image(id, z, image)
}

fn make_text_item(id: u64, z: u64, page_id: Uuid) -> Item {
    Item::new_text(
        id,
        z,
        TextItem::new(
            page_id,
            "Testo",
            Rect::new(200.0, 200.0, 320.0, 230.0),
            TextLayer::Normal,
        ),
    )
}

// ---------------------------------------------------------------------------
// C-04 / C-15: z-index interno Image/Text e cast checked
// ---------------------------------------------------------------------------

#[test]
fn test_c04_reorder_updates_text_and_image_inner_z_with_checked_cast() {
    let mut doc = Document::new_notebook("C04");
    let page_id = doc.pages[0].id;
    doc.pages[0].add_item(make_text_item(1, 1, page_id));
    doc.pages[0].add_item(make_image_item(2, 2, page_id));
    let mut history = CommandHistory::new(10);

    history.execute(
        DocCommand::ReorderItemsZIndex {
            page_id,
            changes: vec![(1, 1, u64::MAX), (2, 2, 7)],
        },
        &mut doc,
    );

    let text = doc.pages[0].item(1).unwrap().as_text().unwrap();
    let image = doc.pages[0].item(2).unwrap().as_image().unwrap();
    assert_eq!(text.z_index, i64::MAX);
    assert_eq!(image.z_index, 7);
    assert_eq!(doc.pages[0].item(1).unwrap().z_index, u64::MAX);
    assert_eq!(checked_inner_z_index(u64::MAX), i64::MAX);
    assert_eq!(doc.pages[0].spatial_index.len(), 2);
    let hits = doc.pages[0]
        .spatial_index
        .locate_in_envelope(0.0, 0.0, 400.0, 400.0);
    assert_eq!(hits.len(), 2);
    assert_eq!(hits.last().unwrap().z_index, u64::MAX);

    assert!(history.undo(&mut doc));
    assert_eq!(doc.pages[0].item(1).unwrap().as_text().unwrap().z_index, 1);
    assert_eq!(doc.pages[0].item(1).unwrap().z_index, 1);
    assert_eq!(doc.pages[0].item(2).unwrap().as_image().unwrap().z_index, 2);

    assert!(history.redo(&mut doc));
    assert_eq!(
        doc.pages[0].item(1).unwrap().as_text().unwrap().z_index,
        i64::MAX
    );
    assert_eq!(doc.pages[0].item(2).unwrap().as_image().unwrap().z_index, 7);
}

#[test]
fn test_c04_add_image_text_constructors_use_checked_cast() {
    let page_id = Uuid::new_v4();
    let img = ImageItem::new(page_id, "a", Rect::new(0.0, 0.0, 10.0, 10.0), 1, 1);
    let text = TextItem::new(
        page_id,
        "x",
        Rect::new(0.0, 0.0, 10.0, 10.0),
        TextLayer::Normal,
    );
    let cmd_img = DocCommand::add_image(page_id, 1, u64::MAX, img);
    match cmd_img {
        DocCommand::AddImage { item, .. } => {
            assert_eq!(item.as_image().unwrap().z_index, i64::MAX);
        }
        _ => panic!("atteso AddImage"),
    }
    let cmd_text = DocCommand::add_text(page_id, 2, u64::MAX, text);
    match cmd_text {
        DocCommand::AddText { item, .. } => {
            assert_eq!(item.as_text().unwrap().z_index, i64::MAX);
        }
        _ => panic!("atteso AddText"),
    }
}

#[test]
fn test_c15_paste_syncs_page_id_and_inner_z_index() {
    let mut doc = Document::new_notebook("C15");
    let page_id = doc.pages[0].id;
    let source_page = Uuid::new_v4();
    let mut image = ImageItem::with_id(
        Uuid::new_v4(),
        source_page,
        "asset",
        Rect::new(10.0, 10.0, 110.0, 110.0),
        99,
        1.0,
        10,
        10,
    );
    image.z_index = 99;
    let mut image_item = Item::new_image(5, 7, image);
    image_item.as_image_mut().unwrap().z_index = 99;
    let mut text = TextItem::new(
        source_page,
        "incollato",
        Rect::new(20.0, 20.0, 120.0, 60.0),
        TextLayer::Normal,
    );
    text.z_index = -42;
    let mut text_item = Item::new_text(6, 8, text);
    text_item.as_text_mut().unwrap().z_index = -42;

    let mut history = CommandHistory::new(10);
    history.execute(
        DocCommand::PasteItems {
            page_id,
            items: vec![image_item, text_item],
        },
        &mut doc,
    );

    let img = doc.pages[0].item(5).unwrap().as_image().unwrap();
    assert_eq!(img.page_id, page_id);
    assert_eq!(img.z_index, 7);
    let txt = doc.pages[0].item(6).unwrap().as_text().unwrap();
    assert_eq!(txt.page_id, page_id);
    assert_eq!(txt.z_index, 8);
    assert_eq!(doc.pages[0].spatial_index.len(), 2);

    assert!(history.undo(&mut doc));
    assert!(doc.pages[0].items.is_empty());
    assert_eq!(doc.pages[0].spatial_index.len(), 0);
}

// ---------------------------------------------------------------------------
// C-05: ModifyItemsStyle riscala le larghezze dei punti
// ---------------------------------------------------------------------------

#[test]
fn test_c05_modify_style_scales_point_and_bezier_widths_and_reverts() {
    let mut doc = Document::new_notebook("C05");
    let page_id = doc.pages[0].id;
    let stroke = make_stroke(1, &[(10.0, 10.0), (60.0, 30.0), (90.0, 80.0)], 4.0);
    let old_style = stroke.style.clone();
    let original_widths: Vec<f64> = stroke.points.iter().map(|p| p.width).collect();
    let mut history = CommandHistory::new(10);
    history.execute(
        DocCommand::AddStroke {
            page_id,
            stroke,
            item_id: None,
        },
        &mut doc,
    );
    let item_id = doc.pages[0].items[0].id;

    let target_base_width = old_style.base_width * 2.0;
    let mut new_style = old_style.clone();
    new_style.base_width = target_base_width;
    new_style.color = (0.9, 0.1, 0.1, 1.0);
    history.execute(
        DocCommand::ModifyItemsStyle {
            page_id,
            items_style: vec![(item_id, old_style.clone(), new_style.clone())],
        },
        &mut doc,
    );

    let modified = doc.pages[0].item(item_id).unwrap().as_stroke().unwrap();
    assert_eq!(modified.style.base_width, target_base_width);
    for (p, original) in modified.points.iter().zip(original_widths.iter()) {
        assert!((p.width - original * 2.0).abs() < 1e-9);
    }
    assert!(!modified.cached_bezier.is_empty());
    for seg in &modified.cached_bezier {
        assert!(seg.width0 > 0.0);
    }
    assert_eq!(doc.pages[0].spatial_index.len(), 1);

    assert!(history.undo(&mut doc));
    let undone = doc.pages[0].item(item_id).unwrap().as_stroke().unwrap();
    assert_eq!(undone.style.base_width, old_style.base_width);
    for (p, original) in undone.points.iter().zip(original_widths.iter()) {
        assert!((p.width - original).abs() < 1e-9);
    }

    assert!(history.redo(&mut doc));
    let redone = doc.pages[0].item(item_id).unwrap().as_stroke().unwrap();
    assert_eq!(redone.style.base_width, target_base_width);
    for (p, original) in redone.points.iter().zip(original_widths.iter()) {
        assert!((p.width - original * 2.0).abs() < 1e-9);
    }
}

// ---------------------------------------------------------------------------
// C-06 / C-07: serde whiteboard e ricostruzione spatial_index
// ---------------------------------------------------------------------------

#[test]
fn test_c06_whiteboard_and_nonfinite_background_json_roundtrip() {
    let mut page = Page::new_whiteboard(PageBackground::Ruled {
        line_spacing: f64::NAN,
        margin_left: f64::INFINITY,
    });
    page.add_item(make_stroke_item(1, 1));
    let page_json = serde_json::to_string(&page).expect("serializzazione whiteboard");
    assert!(
        !page_json.contains("null"),
        "nessun float non finito come null"
    );
    let restored: Page = serde_json::from_str(&page_json).expect("deserializzazione whiteboard");
    assert_eq!(restored.width, f64::INFINITY);
    assert_eq!(restored.height, f64::INFINITY);
    assert_eq!(restored.items.len(), 1);
    assert_eq!(restored.spatial_index.len(), 1);

    let mut doc = Document::new_whiteboard(PageBackground::Grid {
        grid_size: f64::INFINITY,
    });
    doc.pages[0].add_item(make_stroke_item(2, 1));
    let doc_json = serde_json::to_string(&doc).expect("serializzazione documento whiteboard");
    let restored_doc: Document =
        serde_json::from_str(&doc_json).expect("deserializzazione documento whiteboard");
    assert_eq!(restored_doc.format, DocumentFormat::Whiteboard);
    assert_eq!(restored_doc.pages.len(), 1);
    assert!(restored_doc.pages[0].width.is_infinite());
    assert!(restored_doc.pages[0].height.is_infinite());
    assert_eq!(restored_doc.pages[0].spatial_index.len(), 1);
    assert_eq!(
        restored_doc.pages[0].background.grid_metrics(),
        Some(uninote_core::model::DEFAULT_GRID_SIZE_PT)
    );
}

#[test]
fn test_c07_deserialized_page_supports_partial_commands_with_full_index() {
    let mut doc = Document::new_notebook("C07");
    let page_id = doc.pages[0].id;
    doc.pages[0].add_item(make_stroke_item(1, 1));
    doc.pages[0].add_item(make_image_item(2, 2, page_id));
    doc.pages[0].add_item(make_text_item(3, 3, page_id));
    doc.pages[0].rebuild_spatial_index();

    let json = serde_json::to_string(&doc).unwrap();
    let mut restored: Document = serde_json::from_str(&json).unwrap();
    assert_eq!(restored.pages[0].spatial_index.len(), 3);

    let mut history = CommandHistory::new(10);
    let page_id = restored.pages[0].id;
    history.execute(
        DocCommand::MoveItems {
            page_id,
            item_ids: vec![1],
            delta_x: 500.0,
            delta_y: 500.0,
        },
        &mut restored,
    );
    assert_eq!(restored.pages[0].spatial_index.len(), 3);
    let hits = restored.pages[0]
        .spatial_index
        .locate_in_envelope(0.0, 0.0, 1000.0, 1000.0);
    assert_eq!(hits.len(), 3);
    let ids: Vec<u64> = hits.iter().map(|it| it.item_id).collect();
    assert!(ids.contains(&1) && ids.contains(&2) && ids.contains(&3));
}

// ---------------------------------------------------------------------------
// C-08 / C-09: TextItem::scale simmetrico e rotazione su Image/Text
// ---------------------------------------------------------------------------

#[test]
fn test_c08_text_font_scale_is_symmetric_across_bounds() {
    for (scale, expected) in [(10.0, 160.0), (0.2, 3.2)] {
        let mut doc = Document::new_notebook("C08");
        let page_id = doc.pages[0].id;
        doc.pages[0].add_item(make_text_item(1, 1, page_id));
        let mut history = CommandHistory::new(10);
        history.execute(
            DocCommand::TransformItems {
                page_id,
                item_ids: vec![1],
                origin_x: 0.0,
                origin_y: 0.0,
                scale_x: scale,
                scale_y: scale,
                rotation_rad: 0.0,
            },
            &mut doc,
        );
        let scaled = doc.pages[0].item(1).unwrap().as_text().unwrap().font_size;
        assert!((scaled - expected).abs() < 1e-9, "scaled={scaled}");

        for _ in 0..3 {
            assert!(history.undo(&mut doc));
            let undone = doc.pages[0].item(1).unwrap().as_text().unwrap().font_size;
            assert!((undone - 16.0).abs() < 1e-9, "undone={undone}");
            assert_eq!(doc.pages[0].spatial_index.len(), 1);
            assert!(history.redo(&mut doc));
            let redone = doc.pages[0].item(1).unwrap().as_text().unwrap().font_size;
            assert!((redone - expected).abs() < 1e-9, "redone={redone}");
        }
    }
}

#[test]
fn test_c09_rotation_rejected_atomically_for_image_and_text() {
    let mut doc = Document::new_notebook("C09");
    let page_id = doc.pages[0].id;
    doc.pages[0].add_item(make_stroke_item(1, 1));
    doc.pages[0].add_item(make_image_item(2, 2, page_id));
    doc.pages[0].add_item(make_text_item(3, 3, page_id));
    let before = doc.pages[0].items.clone();
    let before_index = doc.pages[0].spatial_index.clone();
    let mut history = CommandHistory::new(10);

    history.execute(
        DocCommand::TransformItems {
            page_id,
            item_ids: vec![1, 2, 3],
            origin_x: 0.0,
            origin_y: 0.0,
            scale_x: 1.0,
            scale_y: 1.0,
            rotation_rad: std::f64::consts::FRAC_PI_2,
        },
        &mut doc,
    );
    assert_eq!(doc.pages[0].items, before);
    assert_eq!(doc.pages[0].spatial_index, before_index);
    assert!(!history.can_undo());

    // Solo stroke: rotazione ammessa.
    history.execute(
        DocCommand::TransformItems {
            page_id,
            item_ids: vec![1],
            origin_x: 0.0,
            origin_y: 0.0,
            scale_x: 1.0,
            scale_y: 1.0,
            rotation_rad: std::f64::consts::FRAC_PI_2,
        },
        &mut doc,
    );
    assert!(history.can_undo());
    assert_ne!(doc.pages[0].item(1).unwrap(), &before[0]);
}

// ---------------------------------------------------------------------------
// C-10: undo/redo con batch attivo
// ---------------------------------------------------------------------------

#[test]
fn test_c10_undo_and_redo_with_active_batch_revision_single_bump() {
    let mut doc = Document::new_notebook("C10");
    let page_id = doc.pages[0].id;
    let mut history = CommandHistory::new(10);

    history.begin_batch();
    history.execute(
        DocCommand::add_stroke(page_id, make_stroke(1, &[(0.0, 0.0), (10.0, 0.0)], 2.0)),
        &mut doc,
    );
    history.execute(
        DocCommand::add_stroke(page_id, make_stroke(2, &[(20.0, 0.0), (30.0, 0.0)], 2.0)),
        &mut doc,
    );
    assert_eq!(doc.pages[0].items.len(), 2);
    assert_eq!(history.current_revision, 0);

    assert!(history.undo(&mut doc));
    assert_eq!(history.current_revision, 1);
    assert!(doc.pages[0].items.is_empty());
    assert!(!history.is_batch_active());
    assert!(history.can_redo());
    assert!(!history.can_undo());

    assert!(history.redo(&mut doc));
    assert_eq!(history.current_revision, 2);
    assert_eq!(doc.pages[0].items.len(), 2);
    assert!(!history.can_redo());
    assert!(history.can_undo());
}

#[test]
fn test_c10_redo_rejected_with_nonempty_active_batch_without_mutation() {
    let mut doc = Document::new_notebook("C10 redo");
    let page_id = doc.pages[0].id;
    let mut history = CommandHistory::new(10);
    history.execute(
        DocCommand::add_stroke(page_id, make_stroke(1, &[(0.0, 0.0), (10.0, 0.0)], 2.0)),
        &mut doc,
    );
    assert!(history.undo(&mut doc));
    assert!(history.can_redo());
    let rev = history.current_revision;

    history.begin_batch();
    history.execute(
        DocCommand::add_stroke(page_id, make_stroke(2, &[(40.0, 0.0), (50.0, 0.0)], 2.0)),
        &mut doc,
    );
    let before_items = doc.pages[0].items.clone();
    assert!(!history.redo(&mut doc));
    assert!(history.is_batch_active());
    assert_eq!(history.current_revision, rev);
    assert_eq!(doc.pages[0].items, before_items);

    history.end_batch();
    assert_eq!(history.current_revision, rev + 1);
}

// ---------------------------------------------------------------------------
// C-11: ItemId duplicati e PasteItems
// ---------------------------------------------------------------------------

#[test]
fn test_c11_paste_colliding_id_regenerates_and_undo_keeps_original() {
    let mut doc = Document::new_notebook("C11");
    let page_id = doc.pages[0].id;
    let original = Item::new_stroke(1, 1, make_stroke(10, &[(0.0, 0.0), (20.0, 20.0)], 2.0));
    doc.pages[0].add_item(original);
    let original_before = doc.pages[0].item(1).unwrap().clone();
    let collide = Item::new_stroke(
        1,
        2,
        make_stroke(11, &[(100.0, 100.0), (140.0, 140.0)], 2.0),
    );
    let mut history = CommandHistory::new(10);
    history.execute(
        DocCommand::PasteItems {
            page_id,
            items: vec![collide],
        },
        &mut doc,
    );
    assert_eq!(doc.pages[0].items.len(), 2);
    assert_eq!(doc.pages[0].spatial_index.len(), 2);
    let pasted_id = doc.pages[0].items.iter().find(|it| it.id != 1).unwrap().id;
    assert_ne!(pasted_id, 1);

    assert!(history.undo(&mut doc));
    assert_eq!(doc.pages[0].items.len(), 1);
    assert_eq!(doc.pages[0].item(1).unwrap(), &original_before);
    assert!(doc.pages[0].item(pasted_id).is_none());
    assert_eq!(doc.pages[0].spatial_index.len(), 1);
}

#[test]
fn test_c11_history_syncs_next_id_with_existing_document_items() {
    let mut doc = Document::new_notebook("C11 sync");
    let page_id = doc.pages[0].id;
    doc.pages[0].add_item(make_stroke_item(1, 1));
    doc.pages[0].add_item(make_stroke_item(2, 2));
    doc.pages[0].add_item(make_stroke_item(3, 3));
    let mut history = CommandHistory::new(10);
    history.execute(
        DocCommand::add_stroke(page_id, make_stroke(50, &[(0.0, 0.0), (5.0, 5.0)], 2.0)),
        &mut doc,
    );
    assert_eq!(doc.pages[0].items.len(), 4);
    let added_id = doc.pages[0].items.last().unwrap().id;
    assert!(added_id > 3);
    assert_eq!(doc.pages[0].spatial_index.len(), 4);
    assert!(history.undo(&mut doc));
    assert_eq!(doc.pages[0].items.len(), 3);
    assert_eq!(doc.pages[0].spatial_index.len(), 3);
}

#[test]
fn test_c11_add_text_with_colliding_id_is_rejected_and_page_add_item_guards() {
    let mut doc = Document::new_notebook("C11 dup");
    let page_id = doc.pages[0].id;
    doc.pages[0].add_item(make_stroke_item(1, 1));
    doc.pages[0].add_item(make_stroke_item(1, 1));
    assert_eq!(doc.pages[0].items.len(), 1);
    assert_eq!(doc.pages[0].spatial_index.len(), 1);

    let mut history = CommandHistory::new(10);
    let text = TextItem::new(
        page_id,
        "dup",
        Rect::new(0.0, 0.0, 10.0, 10.0),
        TextLayer::Normal,
    );
    history.execute(DocCommand::add_text(page_id, 1, 2, text), &mut doc);
    assert_eq!(doc.pages[0].items.len(), 1);
    assert_eq!(doc.pages[0].spatial_index.len(), 1);
    assert!(!history.can_undo());
}

// ---------------------------------------------------------------------------
// C-13: page_rect whiteboard con coordinate negative / infinite
// ---------------------------------------------------------------------------

#[test]
fn test_c13_whiteboard_page_rect_contains_negative_and_infinite_points() {
    let doc = Document::new_whiteboard(PageBackground::Blank);
    let rect = doc.page_rect(0).expect("pagina whiteboard");
    assert!(rect.contains(Point2D::new(-100.0, -100.0)));
    assert!(rect.contains(Point2D::new(-1e12, -1e12)));
    assert!(rect.contains(Point2D::new(0.0, 0.0)));
    assert!(rect.contains(Point2D::new(1e12, 1e12)));
    assert!(!rect.contains(Point2D::new(f64::NAN, 0.0)));
    assert!(rect.intersects(&Rect2D::new(-500.0, -500.0, 10.0, 10.0)));
}

// ---------------------------------------------------------------------------
// C-14: Viewport validazione NaN/Inf/0 e serde
// ---------------------------------------------------------------------------

#[test]
fn test_c14_viewport_sanitizes_nan_and_zero_operations_and_serde() {
    let vp = Viewport::new(f64::NAN, f64::INFINITY, f64::NAN);
    assert!(vp.offset_x.is_finite() && vp.offset_y.is_finite());
    assert!(vp.zoom >= uninote_core::coordinates::MIN_ZOOM);
    assert!(vp.zoom <= uninote_core::coordinates::MAX_ZOOM);

    let mut vp = Viewport::new(10.0, 20.0, 0.0);
    assert_eq!(vp.zoom, uninote_core::coordinates::MIN_ZOOM);
    let before = vp;
    vp.pan(f64::NAN, 5.0);
    assert_eq!(vp.offset_x, before.offset_x);
    assert_eq!(vp.offset_y, before.offset_y + 5.0);
    vp.pan(f64::INFINITY, f64::NEG_INFINITY);
    assert!(vp.offset_x.is_finite() && vp.offset_y.is_finite());

    let before_zoom = vp;
    vp.zoom_at((f64::NAN, 0.0), 2.0);
    assert_eq!(vp, before_zoom);
    vp.zoom_at((0.0, 0.0), f64::NAN);
    assert_eq!(vp, before_zoom);
    vp.zoom_at((f64::INFINITY, 0.0), 2.0);
    assert_eq!(vp, before_zoom);
    vp.zoom_at((0.0, 0.0), 0.0);
    assert_eq!(vp, before_zoom);

    let zero_zoom: Viewport =
        serde_json::from_str(r#"{"offset_x": 0.0, "offset_y": 0.0, "zoom": 0.0}"#).unwrap();
    assert_eq!(zero_zoom.zoom, uninote_core::coordinates::MIN_ZOOM);

    let nan_zoom: Viewport =
        serde_json::from_str(r#"{"offset_x": null, "offset_y": "inf", "zoom": "nan"}"#).unwrap();
    assert!(nan_zoom.offset_x.is_finite());
    assert!(nan_zoom.offset_y.is_finite());
    assert!(nan_zoom.zoom.is_finite());
    assert!(nan_zoom.zoom >= uninote_core::coordinates::MIN_ZOOM);
    assert!(nan_zoom.zoom <= uninote_core::coordinates::MAX_ZOOM);
}

// ---------------------------------------------------------------------------
// C-16: AddPage normalizza index, id univoco, undo rimuove solo la nuova pagina
// ---------------------------------------------------------------------------

#[test]
fn test_c16_add_page_normalizes_index_and_undo_removes_only_inserted() {
    let mut doc = Document::new_notebook("C16");
    doc.add_page(PageBackground::Blank);
    assert_eq!(doc.pages.len(), 2);
    let existing_ids: Vec<Uuid> = doc.pages.iter().map(|p| p.id).collect();
    let mut history = CommandHistory::new(10);

    let new_page = Page::new_a4(0, PageBackground::Grid { grid_size: 20.0 });
    let requested_id = new_page.id;
    history.execute(DocCommand::AddPage { page: new_page }, &mut doc);
    assert_eq!(doc.pages.len(), 3);
    assert_eq!(doc.pages[2].index, 2);
    assert_eq!(doc.pages[2].id, requested_id);

    assert!(history.undo(&mut doc));
    assert_eq!(doc.pages.len(), 2);
    assert_eq!(
        doc.pages.iter().map(|p| p.id).collect::<Vec<_>>(),
        existing_ids
    );

    assert!(history.redo(&mut doc));
    assert_eq!(doc.pages.len(), 3);
    assert_eq!(doc.pages[2].index, 2);

    // Collisione di id pagina: viene generato un id univoco e l'undo rimuove solo la nuova.
    let duplicate = doc.pages[1].clone();
    let duplicate_id = duplicate.id;
    history.execute(DocCommand::AddPage { page: duplicate }, &mut doc);
    assert_eq!(doc.pages.len(), 4);
    assert_ne!(doc.pages[3].id, duplicate_id);
    assert_eq!(doc.pages[3].index, 3);
    let added_id = doc.pages[3].id;
    assert!(history.undo(&mut doc));
    assert_eq!(doc.pages.len(), 3);
    assert!(doc.pages.iter().all(|p| p.id != added_id));
    assert!(doc.pages.iter().any(|p| p.id == duplicate_id));
}

// ---------------------------------------------------------------------------
// C-17: AcademicScale::Custom(0)
// ---------------------------------------------------------------------------

#[test]
fn test_c17_custom_zero_scale_keeps_at_least_one_page() {
    let mut gen = AcademicDatasetGenerator::new();
    let scale = AcademicScale::Custom(0);
    let nb = gen.generate_notebook(scale);
    assert_eq!(nb.pages.len(), 1);
    assert!(nb.pages[0].items.is_empty());
    let nb_doc = gen.generate_document(DocumentFormat::Notebook, scale);
    assert_eq!(nb_doc.pages.len(), 1);
    let wb = gen.generate_whiteboard(scale);
    assert_eq!(wb.pages.len(), 1);
    assert!(wb.pages[0].items.is_empty());
    let wb_doc = gen.generate_document(DocumentFormat::Whiteboard, scale);
    assert_eq!(wb_doc.pages.len(), 1);
}

// ---------------------------------------------------------------------------
// C-18: RasterImage::from_rgba overflow/zero
// ---------------------------------------------------------------------------

#[test]
fn test_c18_raster_from_rgba_rejects_stride_overflow_and_zero_dimensions() {
    for (w, h) in [(u32::MAX, 0), (0, u32::MAX), (u32::MAX, 1), (1, 0), (0, 1)] {
        let err = RasterImage::from_rgba(w, h, Vec::new()).expect_err("deve fallire");
        assert!(matches!(err, PdfError::Render(_)));
    }
}

// ---------------------------------------------------------------------------
// C-19: find_page_index_at_y NaN / 0 pagine / infiniti
// ---------------------------------------------------------------------------

#[test]
fn test_c19_find_page_index_at_y_nan_infinity_and_empty() {
    let mut doc = Document::new_notebook("C19");
    doc.add_page(PageBackground::Blank);
    assert_eq!(doc.find_page_index_at_y(f64::NAN), None);
    assert_eq!(doc.find_page_index_at_y(f64::NEG_INFINITY), Some(0));
    assert_eq!(doc.find_page_index_at_y(f64::INFINITY), Some(1));

    let mut empty = Document::new_notebook("empty");
    empty.pages.clear();
    assert_eq!(empty.find_page_index_at_y(0.0), None);
    assert_eq!(empty.page_rect(0), None);

    assert_eq!(Viewport::find_page_index_at_y(f64::NAN, 3), None);
    assert_eq!(Viewport::find_page_index_at_y(0.0, 0), None);
    assert_eq!(
        Viewport::find_page_index_at_y(f64::NEG_INFINITY, 3),
        Some(0)
    );
    assert_eq!(Viewport::find_page_index_at_y(f64::INFINITY, 3), Some(2));
}

// ---------------------------------------------------------------------------
// C-20: dimensioni pagina non validate
// ---------------------------------------------------------------------------

#[test]
fn test_c20_pdf_page_dimensions_sanitized_and_layout_defensive() {
    for (w, expected_w, h, expected_h) in [
        (0.0, A4_WIDTH_PT, 100.0, 100.0),
        (-10.0, A4_WIDTH_PT, 100.0, 100.0),
        (f64::NAN, A4_WIDTH_PT, 100.0, 100.0),
        (f64::INFINITY, A4_WIDTH_PT, 100.0, 100.0),
        (100.0, 100.0, 0.0, A4_HEIGHT_PT),
        (100.0, 100.0, -5.0, A4_HEIGHT_PT),
        (100.0, 100.0, f64::NAN, A4_HEIGHT_PT),
        (100.0, 100.0, f64::NEG_INFINITY, A4_HEIGHT_PT),
    ] {
        let page = Page::new_pdf_page(0, "/tmp/x.pdf", 0, w, h);
        assert_eq!(page.width, expected_w);
        assert_eq!(page.height, expected_h);
        assert_eq!(page.background.sanitized(), page.background);
    }

    let mut doc = Document::new_notebook("C20");
    doc.add_pdf_page("/tmp/x.pdf", 0, f64::NAN, 540.0);
    doc.add_pdf_page("/tmp/y.pdf", 0, 960.0, -1.0);
    let p1 = doc.page_rect(1).unwrap();
    assert!(p1.width.is_finite() && p1.width > 0.0);
    assert!(p1.height.is_finite() && p1.height > 0.0);
    let p2 = doc.page_rect(2).unwrap();
    assert!(p2.y.is_finite());
    assert_eq!(p1.y + p1.height + PAGE_GAP_PT, p2.y);
    assert_eq!(doc.find_page_index_at_y(p1.y + 1.0), Some(1));

    // Mutazione diretta corrompe i campi: layout resta finito e coerente.
    doc.pages[0].height = f64::NAN;
    doc.pages[0].width = -100.0;
    let p0 = doc.page_rect(0).unwrap();
    assert_eq!(p0.width, A4_WIDTH_PT);
    assert_eq!(p0.height, A4_HEIGHT_PT);
    let corrupted_p1 = doc.page_rect(1).unwrap();
    assert_eq!(
        corrupted_p1.y,
        PAGE_TOP_MARGIN_PT + A4_HEIGHT_PT + PAGE_GAP_PT
    );
}

// ---------------------------------------------------------------------------
// C-21: item_mut / mutate_item aggiornano l'indice spaziale
// ---------------------------------------------------------------------------

#[test]
fn test_c21_item_mut_and_mutate_item_keep_spatial_index_synced() {
    let mut doc = Document::new_notebook("C21");
    let page = &mut doc.pages[0];
    page.add_item(make_stroke_item(1, 1));

    {
        let mut item = page.item_mut(1).expect("item presente");
        item.translate(1000.0, 1000.0);
    }
    assert_eq!(page.spatial_index.len(), 1);
    assert!(page
        .spatial_index
        .locate_in_envelope(0.0, 0.0, 100.0, 100.0)
        .is_empty());
    let moved = page
        .spatial_index
        .locate_in_envelope(900.0, 900.0, 1200.0, 1200.0);
    assert_eq!(moved.len(), 1);
    assert_eq!(moved[0].item_id, 1);

    assert!(page.mutate_item(1, |item| item.set_z_index(42)));
    let hits = page
        .spatial_index
        .locate_in_envelope(900.0, 900.0, 1200.0, 1200.0);
    assert_eq!(hits[0].z_index, 42);
    assert!(page.item(1).unwrap().is_stroke());
}

// ---------------------------------------------------------------------------
// O-01/O-02/O-03/O-04: ottimizzazioni e invarianti
// ---------------------------------------------------------------------------

#[test]
fn test_o01_page_rects_matches_page_rect_including_invalid_and_heterogeneous() {
    let mut doc = Document::new_notebook("O01");
    doc.add_pdf_page("/tmp/slide.pdf", 0, 960.0, 540.0);
    doc.add_page(PageBackground::Blank);
    let rects = doc.page_rects();
    assert_eq!(rects.len(), doc.pages.len());
    for (i, rect) in rects.iter().enumerate() {
        assert_eq!(doc.page_rect(i).unwrap(), *rect);
    }
}

#[test]
fn test_o02_paste_merge_sorted_and_reorder_index_subset_consistency() {
    let mut doc = Document::new_notebook("O02");
    let page_id = doc.pages[0].id;
    for i in 1..=10 {
        doc.pages[0].add_item(make_stroke_item(i, i * 2));
    }
    let mut history = CommandHistory::new(10);
    let pasted: Vec<Item> = (11..=20).map(|i| make_stroke_item(i, i)).collect();
    history.execute(
        DocCommand::PasteItems {
            page_id,
            items: pasted,
        },
        &mut doc,
    );
    assert!(doc.pages[0]
        .items
        .windows(2)
        .all(|w| w[0].z_index <= w[1].z_index));
    assert_eq!(doc.pages[0].items.len(), 20);
    assert_eq!(doc.pages[0].spatial_index.len(), 20);

    history.execute(
        DocCommand::ReorderItemsZIndex {
            page_id,
            changes: vec![(1, 2, 100), (20, 20, 0)],
        },
        &mut doc,
    );
    assert_eq!(doc.pages[0].item(1).unwrap().z_index, 100);
    assert_eq!(doc.pages[0].item(20).unwrap().z_index, 0);
    assert_eq!(doc.pages[0].spatial_index.len(), 20);
    let hits = doc.pages[0]
        .spatial_index
        .locate_in_envelope(-100.0, -100.0, 1000.0, 1000.0);
    assert_eq!(hits.len(), 20);
    assert_eq!(hits.last().unwrap().z_index, 100);

    // ModifyItemsStyle su molti item mantiene l'indice coerente.
    let mut updates = Vec::new();
    for id in 1..=20 {
        let old_style = doc.pages[0]
            .item(id)
            .unwrap()
            .as_stroke()
            .unwrap()
            .style
            .clone();
        let mut new_style = old_style.clone();
        new_style.base_width = 6.0;
        updates.push((id, old_style, new_style));
    }
    history.execute(
        DocCommand::ModifyItemsStyle {
            page_id,
            items_style: updates,
        },
        &mut doc,
    );
    assert_eq!(doc.pages[0].spatial_index.len(), 20);
}

#[test]
fn test_o03_history_vecdeque_depth_and_max_depth_zero() {
    let mut doc = Document::new_notebook("O03");
    let page_id = doc.pages[0].id;
    let mut history = CommandHistory::new(1000);
    for i in 0..1200 {
        history.execute(
            DocCommand::add_stroke(
                page_id,
                make_stroke(i + 1, &[(i as f64, 0.0), (i as f64 + 5.0, 5.0)], 2.0),
            ),
            &mut doc,
        );
    }
    assert_eq!(doc.pages[0].items.len(), 1200);
    let mut undo_count = 0;
    while history.undo(&mut doc) {
        undo_count += 1;
    }
    assert_eq!(undo_count, 1000);
    assert_eq!(doc.pages[0].items.len(), 200);
    assert_eq!(doc.pages[0].spatial_index.len(), 200);

    let mut zero_doc = Document::new_notebook("zero");
    let zero_page = zero_doc.pages[0].id;
    let mut zero_history = CommandHistory::new(0);
    zero_history.execute(
        DocCommand::add_stroke(zero_page, make_stroke(1, &[(0.0, 0.0), (5.0, 5.0)], 2.0)),
        &mut zero_doc,
    );
    assert_eq!(zero_doc.pages[0].items.len(), 1);
    assert!(!zero_history.can_undo());
}

#[test]
fn test_o04_spatial_remove_by_id_ignores_stale_bbox_and_partial_eq_is_order_independent() {
    use uninote_core::PageSpatialIndex;

    let item = make_stroke_item(1, 1);
    let mut index = PageSpatialIndex::empty();
    index.insert(&item);
    assert_eq!(index.len(), 1);
    // Anche con bbox stantia la rimozione usa la mappa esatta per ItemId.
    assert!(index.remove(1, &Rect::new(5000.0, 5000.0, 5010.0, 5010.0)));
    assert_eq!(index.len(), 0);
    assert!(!index.remove_by_id(1));

    // Re-inserimento stesso id sostituisce senza duplicare.
    index.insert(&item);
    let mut moved = item.clone();
    moved.as_stroke_mut().unwrap().translate(100.0, 0.0);
    index.insert(&moved);
    assert_eq!(index.len(), 1);
    assert_eq!(index.locate_in_envelope(100.0, 0.0, 200.0, 100.0).len(), 1);

    let a = make_stroke_item(10, 1);
    let b = make_image_item(11, 2, Uuid::new_v4());
    let mut idx1 = PageSpatialIndex::empty();
    idx1.insert(&a);
    idx1.insert(&b);
    let mut idx2 = PageSpatialIndex::empty();
    idx2.insert(&b);
    idx2.insert(&a);
    assert_eq!(idx1, idx2);

    let mut idx3 = idx2.clone();
    idx3.clear();
    assert_ne!(idx1, idx3);
}

#[test]
fn test_stroke_bezier_segment_type_import_compiles() {
    // Piccola verifica che i tipi pubblici usati nei test siano coerenti.
    let seg = CubicBezierSegment {
        p0: (0.0, 0.0),
        cp1: (1.0, 1.0),
        cp2: (2.0, 1.0),
        p1: (3.0, 0.0),
        width0: 1.0,
        width1: 1.0,
    };
    assert!(seg.is_finite());
}
