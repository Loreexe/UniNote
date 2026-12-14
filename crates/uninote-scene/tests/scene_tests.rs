//! Test unitari della display list e dell'hit-testing indipendente dalla piattaforma.

use uninote_core::model::{Document, ImageItem, Item, Page, PageBackground, TextItem, TextLayer};
use uninote_scene::display_list::{build_scene, SceneItemKind, SceneMeta};
use uninote_scene::{
    compute_scale_factors, compute_text_reflow_bbox, is_image_selected_by_lasso,
    is_image_selected_by_rect, is_rect_selected_by_lasso, is_rect_selected_by_rect,
    pick_topmost_at, AppSelectionEngine, HandleId,
};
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

fn image_item(page: &Page, id: u64, z: u64, bbox: Rect) -> Item {
    let img = ImageItem::new(page.id, "hash", bbox, 100, 100);
    Item::new_image(id, z, img)
}

fn text_item(page: &Page, id: u64, z: u64, bbox: Rect) -> Item {
    let text = TextItem::new(page.id, "testo", bbox, TextLayer::Normal);
    Item::new_text(id, z, text)
}

#[test]
fn lasso_detects_thin_crossing_over_image_and_text() {
    let doc = Document::new_notebook("Lazo sottile");
    let page_id = doc.pages[0].id;
    let img = ImageItem::new(page_id, "hash", Rect::new(100.0, 100.0, 300.0, 300.0), 1, 1);
    let text_bbox = Rect::new(100.0, 350.0, 300.0, 450.0);
    let text = TextItem::new(page_id, "testo", text_bbox, TextLayer::Normal);

    let thin_image = vec![(50.0, 200.0), (350.0, 200.0), (350.0, 220.0), (50.0, 220.0)];
    assert!(is_image_selected_by_lasso(&img, &thin_image));
    assert!(is_rect_selected_by_lasso(
        &img.bbox.normalized(),
        &thin_image
    ));

    let thin_text = vec![(50.0, 380.0), (350.0, 380.0), (350.0, 400.0), (50.0, 400.0)];
    assert!(is_rect_selected_by_lasso(&text_bbox, &thin_text));
    // Equivalenza tra le due API, anche con bbox invertita.
    let inverted = Rect::new(300.0, 450.0, 100.0, 350.0);
    assert!(is_rect_selected_by_lasso(&inverted, &thin_text));

    // Bordo toccato e lazo esterno.
    let touching = vec![
        (300.0, 100.0),
        (350.0, 100.0),
        (350.0, 150.0),
        (300.0, 150.0),
    ];
    assert!(is_rect_selected_by_lasso(
        &Rect::new(100.0, 100.0, 300.0, 300.0),
        &touching
    ));
    let outside = vec![
        (310.0, 100.0),
        (350.0, 100.0),
        (350.0, 150.0),
        (310.0, 150.0),
    ];
    assert!(!is_rect_selected_by_lasso(
        &Rect::new(100.0, 100.0, 300.0, 300.0),
        &outside
    ));

    // Lazo con vertici non finiti o degeneri: nessuna selezione.
    assert!(!is_rect_selected_by_lasso(
        &Rect::new(0.0, 0.0, 10.0, 10.0),
        &[(0.0, 0.0), (f64::NAN, 5.0), (5.0, 5.0)]
    ));
    assert!(!is_rect_selected_by_lasso(
        &Rect::new(0.0, 0.0, 10.0, 10.0),
        &[(0.0, 0.0), (1.0, 1.0)]
    ));

    // Stessa selezione via AppSelectionEngine con indice popolato e fallback.
    let mut page = doc.pages[0].clone();
    page.add_item(Item::new_image(50, 1, img));
    page.add_item(Item::new_text(51, 2, text));
    let indexed_page = page.clone();
    let (indexed_ids, _) = AppSelectionEngine::select_lasso(&indexed_page, &thin_image);
    page.spatial_index.clear();
    let (fallback_ids, _) = AppSelectionEngine::select_lasso(&page, &thin_image);
    assert_eq!(indexed_ids, vec![50]);
    assert_eq!(fallback_ids, indexed_ids);
}

#[test]
fn selection_rect_and_lasso_are_consistent_between_index_and_fallback() {
    let doc = Document::new_notebook("Coerenza selezione");
    let mut page = doc.pages[0].clone();
    // Inserimento volutamente non ordinato per (z, id): 3/5, 2/2, 2/1.
    page.add_item(Item::new_stroke(3, 5, stroke_at(3, 100.0, 100.0)));
    let t = text_item(&page, 2, 2, Rect::new(120.0, 120.0, 160.0, 160.0));
    page.add_item(t);
    let img = image_item(&page, 1, 2, Rect::new(110.0, 110.0, 140.0, 140.0));
    page.add_item(img);

    let query = Rect::new(50.0, 50.0, 220.0, 220.0);
    let poly = vec![(50.0, 50.0), (220.0, 50.0), (220.0, 220.0), (50.0, 220.0)];
    let (indexed_rect, indexed_rect_bbox) = AppSelectionEngine::select_rect(&page, &query);
    let (indexed_lasso, indexed_lasso_bbox) = AppSelectionEngine::select_lasso(&page, &poly);
    assert_eq!(indexed_rect, vec![1, 2, 3]);
    assert_eq!(indexed_lasso, vec![1, 2, 3]);
    assert_eq!(indexed_rect_bbox, indexed_lasso_bbox);

    page.spatial_index.clear();
    let (fallback_rect, fallback_rect_bbox) = AppSelectionEngine::select_rect(&page, &query);
    let (fallback_lasso, fallback_lasso_bbox) = AppSelectionEngine::select_lasso(&page, &poly);
    assert_eq!(fallback_rect, indexed_rect);
    assert_eq!(fallback_lasso, indexed_lasso);
    assert_eq!(fallback_rect_bbox, indexed_rect_bbox);
    assert_eq!(fallback_lasso_bbox, indexed_lasso_bbox);

    // Predicati rect: sovrapposizione parziale, bordo, esterno, input non finiti.
    let bbox = Rect::new(100.0, 100.0, 200.0, 200.0);
    assert!(is_rect_selected_by_rect(
        &bbox,
        &Rect::new(150.0, 150.0, 250.0, 250.0)
    ));
    assert!(is_rect_selected_by_rect(
        &bbox,
        &Rect::new(200.0, 100.0, 250.0, 150.0)
    ));
    assert!(!is_rect_selected_by_rect(
        &bbox,
        &Rect::new(210.0, 210.0, 250.0, 250.0)
    ));
    assert!(!is_rect_selected_by_rect(
        &bbox,
        &Rect::new(f64::NAN, 0.0, 10.0, 10.0)
    ));
    let img = ImageItem::new(page.id, "hash", Rect::new(200.0, 200.0, 100.0, 100.0), 1, 1);
    assert!(is_image_selected_by_rect(
        &img,
        &Rect::new(150.0, 150.0, 250.0, 250.0)
    ));
}

#[test]
fn scale_factors_degenerate_bboxes_do_not_explode() {
    // Bbox 0x100 con lock_aspect: il trascinamento di un angolo non deve propagare
    // un fattore derivato da 1e-4 all'asse non degenere.
    let zero_width = Rect::new(0.0, 0.0, 0.0, 100.0);
    for handle in HandleId::ALL {
        for lock in [true, false] {
            let (anchor, (sx, sy)) =
                compute_scale_factors(handle, &zero_width, (10.0, 120.0), lock);
            assert!(anchor.0.is_finite() && anchor.1.is_finite());
            assert!(sx.is_finite() && sy.is_finite(), "{handle:?} {lock}");
            assert!(sx >= 0.05 && sy >= 0.05, "{handle:?} {lock}");
        }
    }
    let (_, (sx, sy)) =
        compute_scale_factors(HandleId::BottomRight, &zero_width, (10.0, 120.0), true);
    assert!((sx - 1.2).abs() < 1e-9, "sx inatteso: {sx}");
    assert!((sy - 1.2).abs() < 1e-9, "sy inatteso: {sy}");
    assert!((100.0 * sy - 120.0).abs() < 1e-9);

    // Bbox 1e-5 x 100: nessuna esplosione a milioni di pt.
    let tiny_width = Rect::new(0.0, 0.0, 1e-5, 100.0);
    for lock in [true, false] {
        let (_, (sx, sy)) =
            compute_scale_factors(HandleId::BottomRight, &tiny_width, (10.0, 120.0), lock);
        assert!(sx.is_finite() && sy.is_finite());
        assert!((sx - 1.0).abs() < 1e-3 || (sx - 1.2).abs() < 1e-3);
        assert!((sy - 1.2).abs() < 1e-3);
        assert!(
            1e-5 * sx < 1e-2,
            "larghezza degenerata esplosa: {}",
            1e-5 * sx
        );
        assert!(100.0 * sy < 1000.0, "altezza esplosa: {}", 100.0 * sy);
    }

    // Bbox puntiforme e bbox 1x1: fattori finiti e minimo 5pt preservato dove sensato.
    let point = Rect::new(50.0, 50.0, 50.0, 50.0);
    let (_, (sx, sy)) = compute_scale_factors(HandleId::TopLeft, &point, (10.0, 10.0), true);
    assert!(sx.is_finite() && sy.is_finite());
    assert!(sx >= 0.05 && sy >= 0.05);

    let one = Rect::new(50.0, 50.0, 51.0, 51.0);
    let (_, (sx, sy)) = compute_scale_factors(HandleId::BottomRight, &one, (50.5, 50.5), true);
    assert!(1.0 * sx >= 5.0 - 1e-9);
    assert!(1.0 * sy >= 5.0 - 1e-9);
}

#[test]
fn scale_factors_and_handles_normalize_or_reject_invalid_bboxes() {
    let inverted = Rect::new(300.0, 400.0, 100.0, 200.0);
    let normalized = Rect::new(100.0, 200.0, 300.0, 400.0);
    for handle in HandleId::ALL {
        assert_eq!(
            handle.position(&inverted),
            handle.position(&normalized),
            "{handle:?} position"
        );
        assert_eq!(
            handle.anchor_point(&inverted),
            handle.anchor_point(&normalized),
            "{handle:?} anchor"
        );
        for lock in [true, false] {
            let cursor = (150.0, 250.0);
            assert_eq!(
                compute_scale_factors(handle, &inverted, cursor, lock),
                compute_scale_factors(handle, &normalized, cursor, lock),
                "{handle:?} lock={lock}"
            );
        }
    }

    for bad in [
        Rect::new(f64::NAN, 0.0, 10.0, 10.0),
        Rect::new(0.0, f64::INFINITY, 10.0, 10.0),
        Rect::new(0.0, 0.0, f64::NEG_INFINITY, 10.0),
    ] {
        for handle in HandleId::ALL {
            let pos = handle.position(&bad);
            let anchor = handle.anchor_point(&bad);
            assert!(pos.0.is_finite() && pos.1.is_finite());
            assert!(anchor.0.is_finite() && anchor.1.is_finite());
            for lock in [true, false] {
                let (pivot, (sx, sy)) = compute_scale_factors(handle, &bad, (5.0, 5.0), lock);
                assert_eq!((sx, sy), (1.0, 1.0));
                assert!(pivot.0.is_finite() && pivot.1.is_finite());
            }
        }
    }

    // Cursore non finito: fattori neutri finiti e perno finito.
    let bbox = Rect::new(10.0, 20.0, 110.0, 220.0);
    for handle in HandleId::ALL {
        let (pivot, (sx, sy)) =
            compute_scale_factors(handle, &bbox, (f64::NAN, f64::INFINITY), true);
        assert_eq!((sx, sy), (1.0, 1.0));
        assert!(pivot.0.is_finite() && pivot.1.is_finite());
    }
}

#[test]
fn spatial_index_falls_back_when_incomplete_or_stale() {
    // Item aggiunto direttamente a page.items senza aggiornare l'indice.
    let mut doc = Document::new_notebook("Indice incompleto");
    doc.pages[0].add_item(Item::new_stroke(1, 1, stroke_at(1, 100.0, 100.0)));
    doc.pages[0]
        .items
        .push(Item::new_stroke(2, 2, stroke_at(2, 105.0, 105.0)));
    assert_eq!(doc.pages[0].spatial_index.len(), 1);

    let mut out = Vec::new();
    build_scene(&doc, 0, Rect::new(0.0, 0.0, 400.0, 400.0), &mut out).expect("scene");
    let ids: Vec<u64> = out.iter().map(|it| it.id).collect();
    assert_eq!(ids, vec![1, 2]);
    assert_eq!(
        pick_topmost_at(&doc, 0, (108.0, 108.0)).map(|it| it.id),
        Some(2)
    );
    let (selected, _) =
        AppSelectionEngine::select_rect(&doc.pages[0], &Rect::new(0.0, 0.0, 400.0, 400.0));
    assert_eq!(selected, vec![1, 2]);

    // Item modificato con item_mut senza rebuild: bbox/z stale nell'indice.
    let mut doc = Document::new_notebook("Indice stale");
    doc.pages[0].add_item(Item::new_stroke(1, 1, stroke_at(1, 100.0, 100.0)));
    doc.pages[0]
        .item_mut(1)
        .expect("item")
        .translate(300.0, 0.0);
    doc.pages[0].item_mut(1).expect("item").z_index = 7;

    let new_view = Rect::new(390.0, 90.0, 430.0, 130.0);
    let mut out = Vec::new();
    build_scene(&doc, 0, new_view, &mut out).expect("scene");
    assert_eq!(out.len(), 1);
    assert_eq!(out[0].id, 1);
    assert_eq!(out[0].z_index, 7);
    assert_eq!(
        pick_topmost_at(&doc, 0, (405.0, 105.0)).map(|it| it.id),
        Some(1)
    );
    let (selected, _) = AppSelectionEngine::select_rect(&doc.pages[0], &new_view);
    assert_eq!(selected, vec![1]);
    // Posizione vecchia non deve piu' selezionare l'item spostato.
    let old_view = Rect::new(90.0, 90.0, 130.0, 130.0);
    let (selected_old, _) = AppSelectionEngine::select_rect(&doc.pages[0], &old_view);
    assert!(selected_old.is_empty());
}

#[test]
fn culling_normalizes_inverted_bboxes_for_index_and_fallback() {
    let mut doc = Document::new_notebook("Bbox invertita");
    let inverted_img = Rect::new(300.0, 300.0, 100.0, 100.0);
    let inverted_text = Rect::new(300.0, 350.0, 100.0, 320.0);
    let img_item = image_item(&doc.pages[0], 5, 1, inverted_img);
    doc.pages[0].add_item(img_item);
    let txt_item = text_item(&doc.pages[0], 6, 2, inverted_text);
    doc.pages[0].add_item(txt_item);

    let visible = Rect::new(150.0, 150.0, 250.0, 250.0);
    let mut indexed_out = Vec::new();
    let indexed_meta = build_scene(&doc, 0, visible, &mut indexed_out).expect("indexed");
    assert_eq!(indexed_meta.visible_items, 1);
    assert_eq!(indexed_out[0].id, 5);
    assert_eq!(
        indexed_out[0].bounds(),
        Some(Rect::new(100.0, 100.0, 300.0, 300.0))
    );
    let indexed_ids: Vec<u64> = indexed_out.iter().map(|it| it.id).collect();
    drop(indexed_out);

    doc.pages[0].spatial_index.clear();
    let mut fallback_out = Vec::new();
    let fallback_meta = build_scene(&doc, 0, visible, &mut fallback_out).expect("fallback");
    assert_eq!(fallback_meta.visible_items, indexed_meta.visible_items);
    let fallback_ids: Vec<u64> = fallback_out.iter().map(|it| it.id).collect();
    assert_eq!(fallback_ids, indexed_ids);
    drop(fallback_out);
    // Anche il bounds del testo invertito e' normalizzato.
    let mut text_out = Vec::new();
    build_scene(&doc, 0, Rect::new(90.0, 310.0, 310.0, 360.0), &mut text_out).expect("text");
    assert_eq!(text_out.len(), 1);
    assert_eq!(
        text_out[0].bounds(),
        Some(Rect::new(100.0, 320.0, 300.0, 350.0))
    );
}

#[test]
fn extreme_whiteboard_coordinates_filter_clamped_false_candidates() {
    let mut doc = Document::new_whiteboard(PageBackground::Blank);
    let far = 1.5e12;
    let far_pos = image_item(&doc.pages[0], 1, 1, Rect::new(far, 0.0, far + 10.0, 10.0));
    doc.pages[0].add_item(far_pos);
    let far_neg = image_item(&doc.pages[0], 2, 2, Rect::new(-far, 0.0, -far + 10.0, 10.0));
    doc.pages[0].add_item(far_neg);

    // Viewport disgiunti ma oltre il clamp R-Tree ±1e12.
    let mut out = Vec::new();
    let meta = build_scene(
        &doc,
        0,
        Rect::new(2.0e12, 0.0, 2.0e12 + 100.0, 10.0),
        &mut out,
    )
    .expect("scene");
    assert_eq!(meta.visible_items, 0);
    assert!(out.is_empty());

    let meta = build_scene(
        &doc,
        0,
        Rect::new(-2.0e12, 0.0, -2.0e12 + 100.0, 10.0),
        &mut out,
    )
    .expect("scene");
    assert_eq!(meta.visible_items, 0);
    assert!(out.is_empty());

    // Viewport che contiene davvero l'item oltre 1e12: deve essere incluso.
    let near_far = Rect::new(1.4e12, -10.0, 1.6e12, 20.0);
    let meta = build_scene(&doc, 0, near_far, &mut out).expect("scene");
    assert_eq!(meta.visible_items, 1);
    assert_eq!(out[0].id, 1);
    let (selected, _) = AppSelectionEngine::select_rect(&doc.pages[0], &near_far);
    assert_eq!(selected, vec![1]);

    // Anche pick_topmost_at oltre il clamp trova l'item giusto.
    assert_eq!(
        pick_topmost_at(&doc, 0, (far + 5.0, 5.0)).map(|it| it.id),
        Some(1)
    );
}

#[test]
fn page_bounds_handles_single_infinite_axis_and_following_pages() {
    let mut doc = Document::new_notebook("Infinito parziale");
    doc.pages[0].width = f64::INFINITY;
    doc.pages[0].height = 842.0;

    let mut out = Vec::new();
    let meta = build_scene(&doc, 0, Rect::new(-500.0, 40.0, 100.0, 100.0), &mut out)
        .expect("scena pagina infinita in x");
    assert!(meta.page_bounds.min_x.is_infinite());
    assert!(meta.page_bounds.max_x.is_infinite());
    assert!(meta.page_bounds.min_y.is_finite());
    assert!(meta.page_bounds.max_y.is_finite());

    // Pagina con altezza infinita seguita da una pagina A4: la successiva resta finita.
    let mut doc = Document::new_notebook("Altezza infinita");
    doc.pages[0].height = f64::INFINITY;
    doc.add_page(PageBackground::Blank);
    let meta =
        build_scene(&doc, 0, Rect::new(10.0, 10.0, 100.0, 100.0), &mut out).expect("pagina 0");
    assert!(meta.page_bounds.min_y.is_infinite());
    assert!(meta.page_bounds.max_y.is_infinite());

    let meta1 =
        build_scene(&doc, 1, Rect::new(10.0, 65.0, 100.0, 120.0), &mut out).expect("pagina 1");
    assert!(meta1.page_bounds.min_y.is_finite());
    assert!(meta1.page_bounds.max_y.is_finite());
    assert!(meta1.page_bounds.min_y < meta1.page_bounds.max_y);
}

#[test]
fn culled_ratio_excludes_non_renderable_and_stays_in_range() {
    let mut doc = Document::new_notebook("Ratio");
    doc.pages[0].add_item(Item::new_stroke(1, 1, stroke_at(1, 100.0, 100.0)));
    let empty = Stroke::with_points(2, StrokeStyle::default(), Vec::new());
    assert!(empty.bounding_box().is_none());
    doc.pages[0].add_item(Item::new_stroke(2, 2, empty));

    let mut out = Vec::new();
    let meta = build_scene(&doc, 0, Rect::new(0.0, 0.0, 400.0, 400.0), &mut out).expect("scene");
    assert_eq!(meta.total_items, 1);
    assert_eq!(meta.visible_items, 1);
    assert_eq!(meta.culled_ratio(), 0.0);

    // Forzare visible_items > total_items non produce ratio negativo.
    let forced = SceneMeta {
        page_index: 0,
        page_bounds: Rect::new(0.0, 0.0, 10.0, 10.0),
        total_items: 1,
        visible_items: 3,
    };
    assert_eq!(forced.culled_ratio(), 0.0);
    let all_culled = SceneMeta {
        visible_items: 0,
        ..forced
    };
    assert_eq!(all_culled.culled_ratio(), 1.0);

    // Voce duplicata in page.items (inserimento diretto fuori indice):
    // il fallback evita duplicati consecutivi nella scena e ratio resta in [0,1].
    let mut doc = Document::new_notebook("Duplicato");
    let item = Item::new_stroke(1, 1, stroke_at(1, 100.0, 100.0));
    doc.pages[0].add_item(item.clone());
    doc.pages[0].items.push(item);
    let meta = build_scene(&doc, 0, Rect::new(0.0, 0.0, 400.0, 400.0), &mut out).expect("scene");
    assert_eq!(meta.visible_items, 1);
    assert!((0.0..=1.0).contains(&meta.culled_ratio()));
}

#[test]
fn text_reflow_integration_is_idempotent_and_handles_fallbacks() {
    let bbox = Rect::new(100.0, 100.0, 300.0, 200.0);
    let measure = |w: f64| 1000.0 / w.max(1.0);
    let cur = (175.0, 175.0);
    for handle in HandleId::ALL {
        if !uninote_scene::handle_resizes_text_width(handle) {
            assert!(compute_text_reflow_bbox(handle, &bbox, cur, 60.0, measure).is_none());
            continue;
        }
        let first =
            compute_text_reflow_bbox(handle, &bbox, cur, 60.0, measure).expect("primo reflow");
        let second =
            compute_text_reflow_bbox(handle, &first, cur, 60.0, measure).expect("secondo reflow");
        assert_eq!(first, second, "{handle:?} reflow non idempotente");
        assert_eq!(first.normalized(), first);
    }

    // Bbox invertita normalizzata.
    let inverted = Rect::new(300.0, 200.0, 100.0, 100.0);
    let out = compute_text_reflow_bbox(
        HandleId::RightMiddle,
        &inverted,
        (160.0, 150.0),
        60.0,
        measure,
    )
    .expect("bbox invertita");
    assert_eq!(out.min_x, 100.0);
    assert_eq!(out.max_x, 160.0);

    // Misura non valida con altezza degenere: fallback 28pt.
    let degenerate = Rect::new(100.0, 100.0, 300.0, 100.0);
    let out = compute_text_reflow_bbox(
        HandleId::RightMiddle,
        &degenerate,
        (200.0, 100.0),
        60.0,
        |_| f64::NAN,
    )
    .expect("fallback altezza");
    assert!((out.height() - 28.0).abs() < 1e-9);

    // Input non finiti -> None.
    assert!(compute_text_reflow_bbox(
        HandleId::RightMiddle,
        &bbox,
        (f64::NAN, 150.0),
        60.0,
        measure
    )
    .is_none());
}

#[test]
fn build_scene_stable_order_and_buffer_capacity_preserved() {
    let mut doc = Document::new_notebook("Ordine stabile");
    doc.pages[0].add_item(Item::new_stroke(7, 3, stroke_at(7, 100.0, 100.0)));
    doc.pages[0].add_item(Item::new_stroke(4, 3, stroke_at(4, 110.0, 110.0)));
    doc.pages[0].add_item(Item::new_stroke(9, 1, stroke_at(9, 120.0, 120.0)));

    let mut out = Vec::with_capacity(128);
    build_scene(&doc, 0, Rect::new(0.0, 0.0, 400.0, 400.0), &mut out).expect("scena");
    let ids: Vec<u64> = out.iter().map(|it| it.id).collect();
    assert_eq!(ids, vec![9, 4, 7]);
    let capacity = out.capacity();
    let ptr = out.as_ptr();
    assert!(capacity >= 128);
    assert_eq!(out.len(), 3);

    // Il buffer conserva capacita' e puntatore quando la scena successiva e' piu' piccola.
    build_scene(&doc, 0, Rect::new(112.0, 112.0, 116.0, 116.0), &mut out).expect("seconda scena");
    assert_eq!(out.len(), 1);
    assert_eq!(out.capacity(), capacity);
    assert_eq!(out.as_ptr(), ptr);

    // Anche il fallback lineare (indice vuoto) mantiene lo stesso ordine.
    drop(out);
    doc.pages[0].spatial_index.clear();
    let mut out = Vec::new();
    build_scene(&doc, 0, Rect::new(0.0, 0.0, 400.0, 400.0), &mut out).expect("fallback");
    let ids: Vec<u64> = out.iter().map(|it| it.id).collect();
    assert_eq!(ids, vec![9, 4, 7]);
}
