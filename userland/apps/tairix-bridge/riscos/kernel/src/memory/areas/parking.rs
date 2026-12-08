//! Areas set aside while their context is: unnumbered, still holding their
//! pages and their place, until another context's area of the same place
//! needs it. Then the one set aside is taken off its place — its pages
//! unmapped, its frames kept — and put back when its context returns. Each
//! context's screen lies at the layout's one screen place this way, however
//! many contexts there are. The place's record names whichever area holds it
//! and is never given up, so no failure leaves the place to another area.

use tairix_riscos_arm::mmu::Table;

use super::create::{addresses, span, KERNEL};
use super::{name_key, AreaError, Id, Key, Parking, Shape};
use crate::memory::Memory;
use crate::os::len32;

/// A dynamic area [`Memory::park_area`] set aside.
#[derive(Debug, PartialEq, Eq)]
pub struct ParkedArea {
    key: Key,
    shrinkable: bool,
}

impl Memory {
    /// Area `number` set aside, its pages and the addresses it reserves
    /// kept: no number, title or enumeration finds it, nothing shrinks it,
    /// and another may take its number until [`Self::unpark_area`] gives it
    /// back. Another area made or put back at its place takes the place off
    /// it meanwhile.
    ///
    /// # Errors
    ///
    /// No such area.
    pub fn park_area(&mut self, number: u32) -> Result<ParkedArea, AreaError> {
        let areas = &mut self.areas;
        let id = areas.id(number)?;
        let area = areas.area_mut(id).ok_or(AreaError::BadDynamicArea)?;
        area.parking = Parking::Parked;
        let key = Key {
            id,
            sequence: area.sequence,
        };
        let name = name_key(area.title.as_slice(), area.sequence);
        areas.numbers.remove(&number);
        areas.names.remove(&name);
        let shrinkable = areas.shrinkable.contains(&id);
        areas.shrinkable.retain(|&other| other != id);
        Ok(ParkedArea { key, shrinkable })
    }

    /// `parked` given back its number and title, its place first where
    /// another took it, and shrunk again where it was shrinkable.
    ///
    /// # Errors
    ///
    /// "That dynamic area exists already" where its number was taken
    /// meanwhile, a live area lying at its place, or no room to record it or
    /// map it; it stays parked however it fails.
    pub fn unpark_area(&mut self, parked: &ParkedArea) -> Result<(), AreaError> {
        let area = self
            .areas
            .area_at(parked.key)
            .ok_or(AreaError::BadDynamicArea)?;
        let (number, name, parking) = (
            area.number,
            name_key(area.title.as_slice(), area.sequence),
            area.parking,
        );
        let areas = &mut self.areas;
        if areas.numbers.contains_key(&number) {
            return Err(AreaError::AreaAlreadyExists);
        }
        let id = parked.key.id;
        if parked.shrinkable && areas.shrinkable.try_reserve(1).is_err() {
            return Err(AreaError::CantAllocateArea);
        }
        areas
            .numbers
            .try_insert(number, id)
            .map_err(|_| AreaError::CantAllocateArea)?;
        if areas.names.try_insert(name, id).is_err() {
            areas.numbers.remove(&number);
            return Err(AreaError::CantAllocateArea);
        }
        if parking == Parking::Evicted {
            if let Err(error) = self.replace(id) {
                self.areas.numbers.remove(&number);
                self.areas.names.remove(&name);
                return Err(error);
            }
        }
        if let Some(area) = self.areas.area_mut(id) {
            area.parking = Parking::Live;
        }
        if parked.shrinkable {
            self.areas.shrinkable.push(id);
        }
        Ok(())
    }

    /// The bytes `parked` holds.
    #[must_use]
    pub fn parked_area_size(&self, parked: &ParkedArea) -> u32 {
        self.areas.area_at(parked.key).map_or(0, super::Area::size)
    }

    /// `parked`, a screen's, gone: its pages freed and its place given back,
    /// asking no handler and telling no one, since no number names it.
    #[expect(
        clippy::needless_pass_by_value,
        reason = "taking the token is what spends it: nothing puts the area back"
    )]
    pub fn discard_parked_area(&mut self, parked: ParkedArea) {
        if self.areas.area_at(parked.key).is_some() {
            self.discard_pages(parked.key.id);
            self.unlink(parked.key.id);
        }
    }

    /// Room made for `count` areas more to be numbered and titled, so as
    /// many can be made or put back with nothing further asked of the host.
    ///
    /// # Errors
    ///
    /// No room to be had.
    pub fn make_room_for_areas(&mut self, count: usize) -> Result<(), AreaError> {
        self.areas
            .numbers
            .try_reserve(count)
            .and_then(|()| self.areas.names.try_reserve(count))
            .map_err(|_| AreaError::CantAllocateArea)
    }

    /// The layout's screen place made free for a screen to take: the area
    /// set aside there, if any, taken off it.
    ///
    /// # Errors
    ///
    /// A live area lies there.
    pub(super) fn take_screen_place(&mut self) -> Result<(), AreaError> {
        let place = span(self.layout.screen.range());
        let holder = self
            .areas
            .reserved
            .get(place.start)
            .filter(|(held, _)| *held == place)
            .map(|(_, &holder)| holder)
            .ok_or(AreaError::OverlappingAreas)?;
        if holder == KERNEL {
            return Ok(());
        }
        if self
            .areas
            .area(holder)
            .is_some_and(|area| area.parking == Parking::Parked)
        {
            self.evict(holder);
            return Ok(());
        }
        Err(AreaError::OverlappingAreas)
    }

    /// Area `id`, set aside at the screen place, taken off it: its pages
    /// unmapped and their frames held for it, and the place the layout's
    /// again.
    fn evict(&mut self, id: Id) {
        let Self { areas, mmu, .. } = self;
        let Some(area) = areas.area_mut(id) else {
            return;
        };
        let Shape::Pages(list) = &area.shape else {
            return;
        };
        let count = len32(list.len());
        for (index, &frame) in (0u32..).zip(list) {
            let _ = mmu.hold(frame);
            for address in area
                .copies
                .places(area.base, count, index)
                .into_iter()
                .flatten()
            {
                let _ = mmu.unmap(Table::Global, address);
            }
        }
        area.parking = Parking::Evicted;
        let reserved = area.reserved.clone();
        mmu.unreserve(Table::Global, addresses(&reserved));
        if let Some((_, holder)) = areas.reserved.get_mut(reserved.start) {
            *holder = KERNEL;
        }
    }

    /// Area `id`, taken off the screen place, put back there: the place
    /// taken from whatever was set aside there since, and its pages mapped
    /// again. On failure it stays off its place.
    fn replace(&mut self, id: Id) -> Result<(), AreaError> {
        let reserved = self
            .areas
            .area(id)
            .ok_or(AreaError::BadDynamicArea)?
            .reserved
            .clone();
        self.take_screen_place()?;
        self.mmu
            .reserve(Table::Global, addresses(&reserved))
            .map_err(|_| AreaError::CantAllocateLevel2)?;
        let mapped = self.map_again(id);
        if mapped.is_err() {
            self.mmu.unreserve(Table::Global, addresses(&reserved));
            return mapped;
        }
        if let Some((_, holder)) = self.areas.reserved.get_mut(reserved.start) {
            *holder = id;
        }
        Ok(())
    }

    /// Area `id`'s pages, which it kept unmapped, mapped where they lay,
    /// their frames no longer held for it; none of them mapped where any
    /// cannot be.
    fn map_again(&mut self, id: Id) -> Result<(), AreaError> {
        let Self { areas, mmu, .. } = self;
        let Some(area) = areas.area(id) else {
            return Err(AreaError::BadDynamicArea);
        };
        let Shape::Pages(list) = &area.shape else {
            return Err(AreaError::BadDynamicArea);
        };
        let count = len32(list.len());
        let places = |index| {
            area.copies
                .places(area.base, count, index)
                .into_iter()
                .flatten()
        };
        let mapped = (0u32..).zip(list).try_for_each(|(index, &frame)| {
            places(index)
                .try_for_each(|address| mmu.map(Table::Global, address, frame, area.access))
        });
        if mapped.is_err() {
            for index in (0u32..).take(list.len()) {
                for address in places(index) {
                    let _ = mmu.unmap(Table::Global, address);
                }
            }
            return Err(AreaError::NotAllMoved);
        }
        for &frame in list {
            let _ = mmu.release(frame);
        }
        Ok(())
    }
}
