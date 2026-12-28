//! Rectangles in OS units, as the Wimp's blocks hold them: the bottom-left
//! corner inclusive and the top-right exclusive, so one whose corners meet
//! holds nothing.

use alloc::vec::Vec;

use tairix_riscos_kernel::desktop::{coord, held};

/// A rectangle, `x0,y0` its bottom left and `x1,y1` its top right.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Rect {
    pub(crate) x0: i32,
    pub(crate) y0: i32,
    pub(crate) x1: i32,
    pub(crate) y1: i32,
}

impl Rect {
    pub(crate) const fn new(x0: i32, y0: i32, x1: i32, y1: i32) -> Self {
        Self { x0, y0, x1, y1 }
    }

    /// The rectangle of a program's four words, each held within the
    /// desktop's coordinate bound.
    pub(crate) const fn from_words(words: [u32; 4]) -> Self {
        Self::new(
            coord(words[0]),
            coord(words[1]),
            coord(words[2]),
            coord(words[3]),
        )
    }

    /// It with each coordinate held within the desktop's coordinate bound.
    pub(crate) const fn held(self) -> Self {
        Self::new(held(self.x0), held(self.y0), held(self.x1), held(self.y1))
    }

    pub(crate) const fn words(self) -> [u32; 4] {
        [
            self.x0.cast_unsigned(),
            self.y0.cast_unsigned(),
            self.x1.cast_unsigned(),
            self.y1.cast_unsigned(),
        ]
    }

    pub(crate) const fn is_empty(self) -> bool {
        self.x0 >= self.x1 || self.y0 >= self.y1
    }

    pub(crate) const fn width(self) -> i32 {
        self.x1.saturating_sub(self.x0)
    }

    pub(crate) const fn height(self) -> i32 {
        self.y1.saturating_sub(self.y0)
    }

    /// Where it and `other` overlap, none where they do not.
    pub(crate) fn intersection(self, other: Self) -> Option<Self> {
        let meet = Self::new(
            self.x0.max(other.x0),
            self.y0.max(other.y0),
            self.x1.min(other.x1),
            self.y1.min(other.y1),
        );
        (!meet.is_empty()).then_some(meet)
    }

    /// It moved by `dx`, `dy`.
    pub(crate) const fn moved(self, dx: i32, dy: i32) -> Self {
        Self::new(
            self.x0.saturating_add(dx),
            self.y0.saturating_add(dy),
            self.x1.saturating_add(dx),
            self.y1.saturating_add(dy),
        )
    }

    /// The parts of it outside `cut`, at most four, onto `out`, in the order
    /// RISC OS 5.30 gives them: below it, above, left and right. False where
    /// there is no room for them.
    pub(crate) fn minus(self, cut: Self, out: &mut Vec<Self>) -> bool {
        let Some(cut) = self.intersection(cut) else {
            return tairix_util::fallible::push(out, self);
        };
        let pieces = [
            Self::new(self.x0, self.y0, self.x1, cut.y0),
            Self::new(self.x0, cut.y1, self.x1, self.y1),
            Self::new(self.x0, cut.y0, cut.x0, cut.y1),
            Self::new(cut.x1, cut.y0, self.x1, cut.y1),
        ];
        pieces
            .into_iter()
            .filter(|piece| !piece.is_empty())
            .all(|piece| tairix_util::fallible::push(out, piece))
    }
}

/// The most rectangles a region holds: a task asking for any number of
/// small areas to be drawn again is given the whole of what bounds them
/// instead, so neither the region nor each walk over it grows with the asking.
pub(crate) const RECTS_MOST: usize = 256;

/// A region: rectangles that do not overlap, at most [`RECTS_MOST`] of them.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Region(Vec<Rect>);

impl Region {
    pub(crate) const fn new() -> Self {
        Self(Vec::new())
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    pub(crate) fn rects(&self) -> &[Rect] {
        &self.0
    }

    pub(crate) fn clear(&mut self) {
        self.0.clear();
    }

    /// `rect` added, only what the region did not hold already: false where
    /// there is no room, or the region would hold more than [`RECTS_MOST`],
    /// the region then left holding all of `bound`, where the caller asks for
    /// everything within it to be drawn again.
    pub(crate) fn add(&mut self, rect: Rect, bound: Rect) -> bool {
        let Some(rect) = rect.intersection(bound) else {
            return true;
        };
        let mut fresh = Vec::new();
        let mut room = tairix_util::fallible::push(&mut fresh, rect);
        for held in &self.0 {
            if !room {
                break;
            }
            let mut left = Vec::new();
            room = fresh.iter().all(|piece| piece.minus(*held, &mut left));
            fresh = left;
        }
        if !room
            || self.0.len() + fresh.len() > RECTS_MOST
            || self.0.try_reserve(fresh.len()).is_err()
        {
            return self.whole(bound);
        }
        self.0.extend(fresh);
        true
    }

    /// The region made all of `bound`.
    fn whole(&mut self, bound: Rect) -> bool {
        self.0.clear();
        if bound.is_empty() {
            return true;
        }
        let _ = tairix_util::fallible::push(&mut self.0, bound);
        false
    }

    /// The region kept only within `bound`.
    pub(crate) fn clip(&mut self, bound: Rect) {
        self.0.retain_mut(|rect| match rect.intersection(bound) {
            Some(within) => {
                *rect = within;
                true
            }
            None => false,
        });
    }

    /// The region moved by `dx`, `dy`.
    pub(crate) fn shift(&mut self, dx: i32, dy: i32) {
        for rect in &mut self.0 {
            *rect = rect.moved(dx, dy);
        }
    }

    /// Its first rectangle, taken from it.
    pub(crate) fn take_first(&mut self) -> Option<Rect> {
        (!self.0.is_empty()).then(|| self.0.remove(0))
    }

    /// `cut` taken out of it: false where there was no room for what is
    /// left, or it would be more than [`RECTS_MOST`] rectangles, the region
    /// then as it was.
    pub(crate) fn subtract(&mut self, cut: Rect) -> bool {
        if !self.0.iter().any(|rect| rect.intersection(cut).is_some()) {
            return true;
        }
        let mut left = Vec::new();
        if !self.0.iter().all(|rect| rect.minus(cut, &mut left)) || left.len() > RECTS_MOST {
            return false;
        }
        self.0 = left;
        true
    }

    /// The region kept only within `other`: false where there was no room,
    /// the region then as it was.
    pub(crate) fn intersect_region(&mut self, other: &Self) -> bool {
        let mut kept = Vec::new();
        for &rect in &self.0 {
            for &bound in &other.0 {
                if let Some(both) = rect.intersection(bound) {
                    if kept.len() == RECTS_MOST || !tairix_util::fallible::push(&mut kept, both) {
                        return false;
                    }
                }
            }
        }
        self.0 = kept;
        true
    }

    /// Every rectangle of `other` taken out of it: false where there was no
    /// room, the region then as far as it got.
    pub(crate) fn subtract_region(&mut self, other: &Self) -> bool {
        other.0.iter().all(|&cut| self.subtract(cut))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn area(region: &Region) -> i64 {
        region
            .rects()
            .iter()
            .map(|rect| i64::from(rect.width()) * i64::from(rect.height()))
            .sum()
    }

    #[test]
    fn a_region_asked_for_too_many_rectangles_holds_their_bound_instead() {
        let bound = Rect::new(0, 0, 1000, 1000);
        let mut region = Region::new();
        let dots = (0..1000).map(|n| Rect::new(2 * n, 2 * n, 2 * n + 1, 2 * n + 1));
        let held: alloc::vec::Vec<bool> = dots.map(|dot| region.add(dot, bound)).collect();
        assert!(held[..RECTS_MOST].iter().all(|&kept| kept));
        assert!(!held[RECTS_MOST], "the next is past the most");
        assert!(region.rects().len() <= RECTS_MOST);
        assert!(
            region.rects().contains(&bound),
            "what it holds covers every dot asked for"
        );
    }

    #[test]
    fn a_region_holds_each_point_once() {
        let bound = Rect::new(0, 0, 100, 100);
        let mut region = Region::new();
        assert!(region.add(Rect::new(0, 0, 50, 50), bound));
        assert!(region.add(Rect::new(25, 25, 75, 75), bound));
        assert_eq!(area(&region), 2500 + 2500 - 625);
        for (n, a) in region.rects().iter().enumerate() {
            for b in &region.rects()[n + 1..] {
                assert!(a.intersection(*b).is_none(), "{a:?} {b:?}");
            }
        }
    }

    #[test]
    fn a_region_is_clipped_to_its_bound_and_to_what_it_is_kept_within() {
        let bound = Rect::new(0, 0, 100, 100);
        let mut region = Region::new();
        assert!(region.add(Rect::new(-50, -50, 50, 50), bound));
        assert_eq!(region.rects(), [Rect::new(0, 0, 50, 50)]);
        region.clip(Rect::new(0, 0, 10, 100));
        assert_eq!(area(&region), 500);
    }

    #[test]
    fn subtracting_leaves_what_the_cut_does_not_cover_once() {
        let bound = Rect::new(0, 0, 100, 100);
        let mut region = Region::new();
        assert!(region.add(Rect::new(0, 0, 60, 60), bound));
        assert!(region.add(Rect::new(40, 40, 100, 100), bound));
        assert!(region.subtract(Rect::new(30, 30, 70, 70)));
        // The cut's two corners outside both squares take nothing.
        assert_eq!(area(&region), 3600 + 3600 - 400 - (1600 - 200));
        assert!(region
            .rects()
            .iter()
            .all(|rect| rect.intersection(Rect::new(30, 30, 70, 70)).is_none()));
        let mut cuts = Region::new();
        assert!(cuts.add(Rect::new(0, 0, 100, 10), bound));
        assert!(region.subtract_region(&cuts));
        assert_eq!(area(&region), 3600 + 3600 - 400 - (1600 - 200) - 600);
        assert!(
            region.subtract(Rect::new(200, 200, 300, 300)),
            "a cut missing it"
        );
        let mut within = Region::new();
        assert!(within.add(Rect::new(0, 0, 50, 100), bound));
        assert!(region.intersect_region(&within));
        assert!(region.rects().iter().all(|rect| rect.x1 <= 50));
    }

    #[test]
    fn a_rect_minus_one_inside_it_leaves_its_frame() {
        let mut out = Vec::new();
        assert!(Rect::new(0, 0, 30, 30).minus(Rect::new(10, 10, 20, 20), &mut out));
        assert_eq!(out.len(), 4);
        assert_eq!(
            out.iter().map(|r| r.width() * r.height()).sum::<i32>(),
            900 - 100
        );
    }
}
