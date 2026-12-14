//! Test di regressione P1 per C-03: geometria delle pagine eterogenee.
//!
//! `Viewport::page_rect` / `Viewport::find_page_index_at_y` restano helper legacy
//! per quaderni A4 uniformi; il documento reale (e il canvas) devono usare
//! `Document::page_rect` / `Document::find_page_index_at_y` oppure le varianti
//! document-aware esposte su `Viewport`.

use uninote_core::{
    Document, PageBackground, Viewport, A4_HEIGHT_PT, A4_WIDTH_PT, PAGE_GAP_PT, PAGE_TOP_MARGIN_PT,
};

#[test]
fn test_c03_document_geometry_heterogeneous_vs_legacy_viewport_a4() {
    let mut doc = Document::new_notebook("Slide Deck");
    // Pagina 0: A4 di default.
    let p0 = doc.page_rect(0).expect("pagina 0");
    assert_eq!(p0.width, A4_WIDTH_PT);
    assert_eq!(p0.height, A4_HEIGHT_PT);

    // Pagina 1: slide PDF 16:9 (960x540).
    doc.add_pdf_page("/tmp/deck.pdf", 0, 960.0, 540.0);
    // Pagina 2: Letter (612x792).
    doc.add_pdf_page("/tmp/letter.pdf", 1, 612.0, 792.0);

    let p1 = doc.page_rect(1).expect("pagina 1");
    let p2 = doc.page_rect(2).expect("pagina 2");

    let expected_p1_top = PAGE_TOP_MARGIN_PT + A4_HEIGHT_PT + PAGE_GAP_PT;
    assert_eq!(p1.y, expected_p1_top);
    assert_eq!(p1.width, 960.0);
    assert_eq!(p1.height, 540.0);

    let expected_p2_top = expected_p1_top + 540.0 + PAGE_GAP_PT;
    assert_eq!(p2.y, expected_p2_top);
    assert_eq!(p2.width, 612.0);
    assert_eq!(p2.height, 792.0);

    // Le varianti document-aware di Viewport sono coerenti con Document.
    assert_eq!(Viewport::page_rect_in_document(&doc, 1), Some(p1));
    assert_eq!(Viewport::page_rect_in_document(&doc, 2), Some(p2));
    assert_eq!(Viewport::page_rect_in_document(&doc, 3), None);

    // Un punto nella parte iniziale della pagina 2: il documento lo mappa alla
    // pagina 2, mentre l'helper legacy A4 lo mappa ancora alla pagina 1.
    let y_on_page2 = p2.y + 10.0;
    assert_eq!(doc.find_page_index_at_y(y_on_page2), Some(2));
    assert_eq!(
        Viewport::find_page_index_at_y_in_document(&doc, y_on_page2),
        Some(2)
    );
    assert_eq!(Viewport::find_page_index_at_y(y_on_page2, 3), Some(1));

    // La pagina 1 reale non è A4: il legacy Viewport non può rappresentarla.
    let legacy_p1 = Viewport::page_rect(1);
    assert_eq!(legacy_p1.width, A4_WIDTH_PT);
    assert_eq!(legacy_p1.height, A4_HEIGHT_PT);
    assert_ne!(legacy_p1, p1);
    assert_ne!(legacy_p1.y + legacy_p1.height, p1.y + p1.height);
}

#[test]
fn test_c03_heterogeneous_page_gap_and_clamping() {
    let mut doc = Document::new_notebook("Gap");
    doc.add_pdf_page("/tmp/slide.pdf", 0, 800.0, 300.0);

    let p0 = doc.page_rect(0).unwrap();
    let p1 = doc.page_rect(1).unwrap();
    assert_eq!(p1.y, p0.y + A4_HEIGHT_PT + PAGE_GAP_PT);

    // Il bordo superiore/inferiore reale della pagina 1 viene rispettato.
    assert_eq!(doc.find_page_index_at_y(p1.y), Some(1));
    assert_eq!(doc.find_page_index_at_y(p1.y + p1.height), Some(1));
    // Oltre l'ultima pagina il documento clampa all'ultima pagina.
    assert_eq!(doc.find_page_index_at_y(p1.y + p1.height + 500.0), Some(1));

    // Pagina aggiunta via API con background Blank: resta A4 e coerente.
    doc.add_page(PageBackground::Blank);
    let p2 = doc.page_rect(2).unwrap();
    assert_eq!(p2.y, p1.y + p1.height + PAGE_GAP_PT);
    assert_eq!(p2.width, A4_WIDTH_PT);
    assert_eq!(p2.height, A4_HEIGHT_PT);
}
