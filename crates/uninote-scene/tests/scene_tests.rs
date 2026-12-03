//! Test unitari della display list e dell'hit-testing indipendente dalla piattaforma.

use uninote_core::model::{Document, Item, PageBackground, TextItem, TextLayer};
use uninote_scene::display_list::{build_scene, SceneItemKind};
use uninote_scene::pick_topmost_at;
use uninote_stroke::{Rect, Stroke, StrokePoint, StrokeStyle};

fn stroke_at(id: u64, x: f64, y: f64) -> Stroke {
    let points = vec![
        StrokePoint {
            x,
            y,
            pressure: 0.5,
            width: 2.0,
            timestamp_ns: 0,
        },
        StrokePoint {
            x: x + 10.0,
            y: y + 10.0,
            pressure: 0.5,
            width: 2.0,
            timestamp_ns: 1,
        },
    ];
    Stroke::with_points(id, StrokeStyle::default(), points)
}

fn page_rect(doc: &Document, index: usize) -> Rect {
    let rect = doc.page_rect(index).expect("page must exist");
    Rect::new(rect.x, rect.y, rect.x + rect.width, rect.y + rect.height)
}

fn two_page_document() -> Document {
    let mut doc = Document::new_notebook("Test");
    doc.add_page(PageBackground::Blank);
    doc
}

#[test]
fn build_scene_filters_by_page() {
    let mut doc = two_page_document();
    doc.pages[0].add_item(Item::new_stroke(1, 1, stroke_at(1, 100.0, 100.0)));

    let y1 = doc.page_rect(1).expect("page 1").y;
    doc.pages[1].add_item(Item::new_stroke(2, 1, stroke_at(2, 100.0, y1 + 100.0)));

    let mut out = Vec::new();
    let meta = build_scene(&doc, 1, page_rect(&doc, 1), &mut out).expect("scene");

    assert_eq!(meta.page_index, 1);
    assert_eq!(meta.total_items, 1);
    assert_eq!(meta.visible_items, 1);
    assert_eq!(out.len(), 1);
    assert_eq!(out[0].id, 2);
    assert_eq!(out[0].page_index, 1);
}

#[test]
fn build_scene_culls_outside_viewport() {
    let mut doc = Document::new_notebook("Culling");
    doc.pages[0].add_item(Item::new_stroke(1, 1, stroke_at(1, 100.0, 100.0)));
    doc.pages[0].add_item(Item::new_stroke(2, 2, stroke_at(2, 500.0, 700.0)));

    let visible = Rect::new(50.0, 50.0, 220.0, 220.0);
    let mut out = Vec::new();
    let meta = build_scene(&doc, 0, visible, &mut out).expect("scene");

    assert_eq!(meta.total_items, 2);
    assert_eq!(meta.visible_items, 1);
    assert_eq!(out.len(), 1);
    assert_eq!(out[0].id, 1);
    assert!((meta.culled_ratio() - 0.5).abs() < 1e-12);
}

#[test]
fn build_scene_orders_by_z_then_id() {
    let mut doc = Document::new_notebook("Ordine");
    doc.pages[0].add_item(Item::new_stroke(1, 5, stroke_at(1, 100.0, 100.0)));
    doc.pages[0].add_item(Item::new_stroke(2, 1, stroke_at(2, 110.0, 110.0)));
    doc.pages[0].add_item(Item::new_stroke(3, 1, stroke_at(3, 120.0, 120.0)));

    let visible = Rect::new(0.0, 0.0, 400.0, 400.0);
    let mut out = Vec::new();
    build_scene(&doc, 0, visible, &mut out).expect("scene");

    let ids: Vec<u64> = out.iter().map(|item| item.id).collect();
    assert_eq!(ids, vec![2, 3, 1]);
}

#[test]
fn build_scene_resolves_items_inserted_out_of_order() {
    let mut doc = Document::new_notebook("Non ordinato");
    // z_index 5, 1, 3: `page.items` non è ordinato, il fallback di resolve_item deve coprire.
    doc.pages[0].add_item(Item::new_stroke(10, 5, stroke_at(10, 100.0, 100.0)));
    doc.pages[0].add_item(Item::new_stroke(11, 1, stroke_at(11, 110.0, 110.0)));
    doc.pages[0].add_item(Item::new_stroke(12, 3, stroke_at(12, 120.0, 120.0)));

    let visible = Rect::new(0.0, 0.0, 400.0, 400.0);
    let mut out = Vec::new();
    build_scene(&doc, 0, visible, &mut out).expect("scene");

    let ids: Vec<u64> = out.iter().map(|item| item.id).collect();
    assert_eq!(ids, vec![11, 12, 10]);
}

#[test]
fn build_scene_supports_infinite_whiteboard() {
    let mut doc = Document::new_whiteboard(PageBackground::Blank);
    doc.pages[0].add_item(Item::new_stroke(
        1,
        1,
        stroke_at(1, 1_000_000.0, -1_000_000.0),
    ));

    let visible = Rect::new(900_000.0, -1_100_000.0, 1_100_000.0, -900_000.0);
    let mut out = Vec::new();
    let meta = build_scene(&doc, 0, visible, &mut out).expect("scene");

    assert_eq!(out.len(), 1);
    assert!(meta.page_bounds.min_x.is_infinite());
    assert!(meta.page_bounds.max_y.is_infinite());
}

#[test]
fn build_scene_returns_none_for_missing_page() {
    let doc = Document::new_notebook("Vuoto");
    let mut out = Vec::new();
    assert!(build_scene(&doc, 99, Rect::new(0.0, 0.0, 10.0, 10.0), &mut out).is_none());
}

#[test]
fn build_scene_reuses_output_buffer() {
    let mut doc = Document::new_notebook("Buffer");
    doc.pages[0].add_item(Item::new_stroke(1, 1, stroke_at(1, 100.0, 100.0)));
    doc.pages[0].add_item(Item::new_stroke(2, 2, stroke_at(2, 200.0, 200.0)));

    let mut out = Vec::new();
    build_scene(&doc, 0, Rect::new(0.0, 0.0, 400.0, 400.0), &mut out).expect("prima scena");
    assert_eq!(out.len(), 2);

    build_scene(&doc, 0, Rect::new(80.0, 80.0, 140.0, 140.0), &mut out).expect("seconda scena");
    assert_eq!(out.len(), 1);
    assert_eq!(out[0].id, 1);
}

#[test]
fn culled_ratio_is_zero_for_empty_page() {
    let doc = Document::new_notebook("Vuoto");
    let mut out = Vec::new();
    let meta = build_scene(&doc, 0, Rect::new(0.0, 0.0, 100.0, 100.0), &mut out).expect("scene");
    assert_eq!(meta.visible_items, 0);
    assert_eq!(meta.culled_ratio(), 0.0);
}

#[test]
fn scene_item_exposes_underlay_text() {
    let mut doc = Document::new_notebook("Testo");
    let page_id = doc.pages[0].id;
    let text = TextItem::new(
        page_id,
        "x^2 + y^2 = 1",
        Rect::new(60.0, 60.0, 300.0, 90.0),
        TextLayer::Underlay,
    );
    doc.pages[0].add_item(Item::new_text(7, 1, text));

    let mut out = Vec::new();
    build_scene(&doc, 0, Rect::new(0.0, 0.0, 400.0, 400.0), &mut out).expect("scene");

    assert_eq!(out.len(), 1);
    assert!(out[0].is_text_underlay());
    assert!(matches!(out[0].kind, SceneItemKind::Text(_)));
}

#[test]
fn pick_topmost_at_returns_highest_z() {
    let mut doc = Document::new_notebook("Hit");
    doc.pages[0].add_item(Item::new_stroke(1, 1, stroke_at(1, 100.0, 100.0)));
    doc.pages[0].add_item(Item::new_stroke(2, 7, stroke_at(2, 102.0, 102.0)));
    doc.pages[0].add_item(Item::new_stroke(3, 3, stroke_at(3, 104.0, 104.0)));

    let item = pick_topmost_at(&doc, 0, (105.0, 105.0)).expect("hit");
    assert_eq!(item.id, 2);
}

#[test]
fn pick_topmost_at_ignores_items_outside_bounds() {
    let mut doc = Document::new_notebook("Miss");
    doc.pages[0].add_item(Item::new_stroke(1, 1, stroke_at(1, 100.0, 100.0)));

    assert!(pick_topmost_at(&doc, 0, (900.0, 900.0)).is_none());
    assert!(pick_topmost_at(&doc, 0, (f64::NAN, 100.0)).is_none());
    assert!(pick_topmost_at(&doc, 99, (100.0, 100.0)).is_none());
}

#[test]
fn pick_topmost_at_works_with_unsorted_items() {
    let mut doc = Document::new_notebook("Hit non ordinato");
    doc.pages[0].add_item(Item::new_stroke(1, 9, stroke_at(1, 100.0, 100.0)));
    doc.pages[0].add_item(Item::new_stroke(2, 2, stroke_at(2, 101.0, 101.0)));

    let item = pick_topmost_at(&doc, 0, (105.0, 105.0)).expect("hit");
    assert_eq!(item.id, 1);
}
