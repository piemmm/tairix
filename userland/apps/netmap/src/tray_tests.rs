use super::*;
use alloc::vec::Vec;

use crate::layout::CARD_HEIGHT;

const PAGE: (u32, u32) = (900, 800);

fn card(x: i32, y: i32) -> Rect {
    Rect::new(x, y, CARD_WIDTH, CARD_HEIGHT)
}

#[test]
fn a_list_opens_under_its_card_and_over_it_near_the_pages_foot() {
    let high = card(100, 100);
    let under = Tray::beside(high, 3, PAGE);
    assert!(under.rect.top() >= high.bottom());
    let low = card(100, 700);
    let over = Tray::beside(low, 3, PAGE);
    assert!(over.rect.bottom() <= low.top());
    for tray in [under, over] {
        assert_eq!(tray.on_page(PAGE), PAGE, "neither reaches off the page");
    }
}

#[test]
fn a_list_with_room_on_neither_side_makes_the_page_longer() {
    let host = card(100, 60);
    let tray = Tray::beside(host, 6, (900, 200));
    assert!(tray.rect.top() >= host.bottom());
    let page = tray.on_page((900, 200));
    assert!(i64::from(page.1) > i64::from(tray.rect.bottom()));
    assert_eq!(page.0, 900);
}

#[test]
fn a_list_beside_the_pages_trailing_edge_stays_on_the_page() {
    let tray = Tray::beside(card(680, 100), 12, PAGE);
    assert!(tray.rect.right() <= 900, "{tray:?}");
    let wide = Tray::beside(card(20, 100), 256, (500, 800));
    assert!(
        wide.rect.left() >= 0,
        "one wider than the page starts on it"
    );
}

#[test]
fn every_service_has_a_row_of_its_own_inside_the_list() {
    for services in [1, 2, 6, 7, 20, 21, 90, 256] {
        let tray = Tray::beside(card(100, 100), services, PAGE);
        let rows: Vec<Rect> = (0..services).map(|index| tray.row(index)).collect();
        for (index, row) in rows.iter().enumerate() {
            assert_eq!(row.intersection(&tray.rect), *row, "{services}: #{index}");
            assert!(
                rows[index + 1..]
                    .iter()
                    .all(|other| row.intersection(other).is_empty()),
                "{services}: #{index} overlaps another"
            );
        }
        let (width, height) = (tray.rect.width, tray.rect.height);
        assert!(
            height < width * 2 || services <= 6,
            "{services}: {width}x{height}"
        );
    }
}

#[test]
fn a_list_unrolls_from_its_cards_edge() {
    for (host, above) in [(card(100, 100), false), (card(100, 700), true)] {
        let tray = Tray::beside(host, 4, PAGE);
        assert!(tray.unrolled(0).is_empty());
        assert_eq!(tray.unrolled(u8::MAX), tray.rect);
        let half = tray.unrolled(128);
        assert!(half.height < tray.rect.height);
        let near = |rect: Rect| if above { rect.bottom() } else { rect.top() };
        assert_eq!(near(half), near(tray.rect), "the near edge stays put");
        let (from, to) = tray.stem(host);
        assert_eq!(from.x, to.x);
        assert_eq!(to.y, near(tray.rect), "and the stem reaches it");
    }
}
