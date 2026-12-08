//! Making, removing and renumbering areas (`OS_DynamicArea` 0, 1 and 4).

use core::ops::Range;

use tairix_collections::OrderedMap;
use tairix_riscos_arm::mmu::{Access, Table, PAGE_SIZE};

use super::super::guest::{Guest, Service};
use super::super::layout::{ScreenPlace, HIGH_ZERO_PAGE};
use super::super::{Bits, Memory};
use super::{
    access_privilege, name_key, signature, Area, AreaError, AreaFlags, Copies, Handler, Id, Key,
    Parking, Shape, Title, MOST_AREAS, QUICK, SCREEN, SYSTEM, TITLE,
};

/// The id a reservation carries when it is the kernel's own part of the
/// layout rather than an area's.
pub(super) const KERNEL: Id = Id::MAX;

/// What `OS_DynamicArea` 0 asks for.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Create<'a> {
    /// The number wanted, or none to be given one.
    pub number: Option<u32>,
    /// The initial size.
    pub size: u32,
    /// The base wanted, or none to be given one.
    pub base: Option<u32>,
    /// The flags.
    pub flags: u32,
    /// The maximum, or none for as large as the clamps allow.
    pub max: Option<u32>,
    /// The handler's code, if it has one.
    pub handler: Option<u32>,
    /// The handler's workspace, or none for the area's base.
    pub workspace: Option<u32>,
    /// The title, or none for the number in hex.
    pub title: Option<&'a [u8]>,
    /// A pool's page list length.
    pub pool: u32,
    /// The addressing of the program making it.
    pub caller: Bits,
}

/// An area's parts as made, before it is numbered and entered.
struct Made {
    max: u32,
    base: u32,
    copies: Copies,
    flags: AreaFlags,
    access: Access,
    handler: Option<Handler>,
    shape: Shape,
    reserved: Range<u64>,
}

/// Where an area's base comes from.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Base {
    /// Placed for it in its caller's windows.
    Placed,
    /// Named by its caller, within those windows.
    Named(u32),
    /// A place its layout gives it, outside them.
    Layout(u32),
}

/// A place the layout keeps for an area, and how the area lies in it.
#[derive(Clone, Copy)]
enum Placing<'p> {
    /// One of the kernel's own areas', mapped once up from its start.
    Kept(&'p Range<u32>),
    /// A context's own screen's.
    Screen(&'p ScreenPlace),
}

/// What `OS_DynamicArea` 0 made.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Created {
    /// Its number.
    pub number: u32,
    /// Its base, as RISC OS reports it.
    pub base: u32,
    /// Its maximum.
    pub max: u32,
}

/// The title an area made with none takes: its number in hex.
fn hex_title(number: u32) -> Title {
    let mut title = Title::new();
    for digit in crate::env::hex8(number) {
        let _ = title.try_push(digit);
    }
    title
}

/// A reservation's addresses as the MMU takes them.
pub(super) fn addresses(range: &Range<u64>) -> Range<u32> {
    u32::try_from(range.start).unwrap_or(u32::MAX)..u32::try_from(range.end).unwrap_or(u32::MAX)
}

/// `range` as a reservation is kept.
pub(super) const fn span(range: &Range<u32>) -> Range<u64> {
    range.start as u64..range.end as u64
}

/// The flags an area asked for with `flags` is made with: a sparse area is
/// never doubly mapped, given particular pages or shrunk, and never dragged;
/// a pool is never shrunk, its pages being its own to give back.
const fn normalised(mut flags: AreaFlags) -> AreaFlags {
    if flags.has(AreaFlags::SPARSE) {
        flags.0 &=
            !(AreaFlags::DOUBLY_MAPPED | AreaFlags::NEEDS_SPECIFIC_PAGES | AreaFlags::SHRINKABLE);
        flags.0 |= AreaFlags::NOT_USER_DRAGGABLE;
    }
    if flags.has(AreaFlags::PMP) {
        flags.0 &= !AreaFlags::SHRINKABLE;
    }
    flags
}

impl Memory {
    /// The kernel's own parts of the layout, which it holds so no area is
    /// placed over them. The area made over one — the RMA, the system heap,
    /// a context's screen — takes the hold over, and hands it back as it
    /// goes.
    fn layout_holds(&self) -> [Range<u64>; 6] {
        let layout = self.layout;
        let stacks = layout.stacks.all();
        let low = stacks.iter().map(|stack| stack.start).min().unwrap_or(0);
        let high = stacks.iter().map(|stack| stack.end).max().unwrap_or(0);
        [
            span(&layout.rma),
            span(&layout.system_heap),
            span(&(low..high)),
            span(&layout.host),
            span(layout.screen.range()),
            u64::from(HIGH_ZERO_PAGE)..1 << 32,
        ]
    }

    /// Holds the kernel's own parts of the layout.
    pub(in super::super) fn reserve_layout(&mut self) -> Result<(), AreaError> {
        for part in self.layout_holds() {
            self.areas
                .reserved
                .insert(part, KERNEL)
                .map_err(|_| AreaError::CantAllocateArea)?;
        }
        Ok(())
    }

    /// The number a new area is given: the quick numbers first, then the
    /// next unused past the last one probed for.
    fn next_number(&mut self) -> Result<u32, AreaError> {
        if let Some(number) = self.areas.quick.pop() {
            return Ok(number);
        }
        // No number a caller would read as negative is given out. The walk
        // passes areas, of which there are at most `MOST_AREAS`.
        let mut number = self.areas.probe_from.saturating_add(1).max(QUICK.end);
        while self.areas.numbers.get(&number).is_some() {
            number += 1;
        }
        if i32::try_from(number).is_err() {
            return Err(AreaError::CantAllocateArea);
        }
        Ok(number)
    }

    /// The most an area of `request` made with `flags` may reach: the
    /// clamps, then the guest's RAM, rounded up to a page; at least its
    /// initial size.
    fn area_max(&self, request: &Create<'_>, flags: AreaFlags) -> u32 {
        let clamps = self.areas.clamps;
        let asked = request.max.unwrap_or(u32::MAX);
        let max = if flags.has(AreaFlags::SPARSE) {
            asked.min(clamps.sparse).max(request.size)
        } else {
            let clamp = if request.max.is_none() {
                clamps.unbounded
            } else {
                clamps.bounded
            };
            let ram = u32::try_from(self.ceiling.bytes()).unwrap_or(u32::MAX);
            asked.min(clamp).max(request.size).min(ram)
        };
        // Past the last page's start, rounding up wraps it to nothing, which
        // no area's size fits.
        max.checked_next_multiple_of(PAGE_SIZE).unwrap_or(0)
    }

    /// The windows an area of a `caller`'s may be placed in: upward from the
    /// application-space limit, and for a 26-bit caller the 26-bit window
    /// above every slot.
    fn placements(&self, caller: Bits) -> [Option<Range<u32>>; 2] {
        let areas = &self.layout.areas;
        let window = match (caller, &self.layout.window) {
            (Bits::Bit26, Some(window)) => {
                Some(window.start.max(self.slots.highest_top())..window.end)
            }
            _ => None,
        };
        [
            Some(areas.start.max(self.application_limit())..areas.end),
            window,
        ]
    }

    /// Where an area reserving `span` bytes goes when its caller names no
    /// base: a 26-bit caller's into the window from its top, any other's up
    /// from the application-space limit. Returns the reservation's start.
    fn place(&self, span: u64, caller: Bits) -> Result<u64, AreaError> {
        let [areas, window] = self.placements(caller);
        let span_of = |range: Range<u32>| u64::from(range.start)..u64::from(range.end);
        let found = match window {
            Some(window) => self.areas.reserved.last_free(span_of(window), span),
            None => areas.and_then(|areas| self.areas.reserved.first_free(span_of(areas), span)),
        };
        found.ok_or(AreaError::CantAllocateArea)
    }

    /// Refuses a reservation its caller named that leaves the windows it
    /// could be placed in, or meets another.
    fn may_reserve(&self, range: &Range<u64>, caller: Bits) -> Result<(), AreaError> {
        let inside = self.placements(caller).into_iter().flatten().any(|window| {
            u64::from(window.start) <= range.start && range.end <= u64::from(window.end)
        });
        if !inside {
            return Err(AreaError::OverlappingAreas);
        }
        self.may_overlap_nothing(range)
    }

    /// Refuses a reservation that meets another.
    fn may_overlap_nothing(&self, range: &Range<u64>) -> Result<(), AreaError> {
        if self
            .areas
            .reserved
            .overlapping(range.clone())
            .next()
            .is_some()
        {
            return Err(AreaError::OverlappingAreas);
        }
        Ok(())
    }

    /// Refuses a reservation at one of the layout's places that meets
    /// anything but the layout's own hold on exactly that place, which the
    /// area takes over.
    fn may_take(&self, range: &Range<u64>) -> Result<(), AreaError> {
        let mut met = self.areas.reserved.overlapping(range.clone());
        match (met.next(), met.next()) {
            (None, _) => Ok(()),
            (Some((held, &holder)), None) if held == *range && holder == KERNEL => Ok(()),
            _ => Err(AreaError::OverlappingAreas),
        }
    }

    /// Refuses a number a caller may not make an area with.
    fn check_number(&self, number: u32) -> Result<(), AreaError> {
        if number <= SYSTEM || QUICK.contains(&number) || self.areas.numbers.get(&number).is_some()
        {
            return Err(AreaError::AreaAlreadyExists);
        }
        if i32::try_from(number).is_err() {
            return Err(AreaError::BadDynamicAreaOptions);
        }
        Ok(())
    }

    /// Refuses flags RISC OS 5 refuses, and an access privilege it lacks;
    /// the access the privilege grants.
    fn check_flags(request: &Create<'_>) -> Result<Access, AreaError> {
        let flags = AreaFlags(request.flags);
        let privilege =
            access_privilege(flags.privilege()).ok_or(AreaError::BadDynamicAreaOptions)?;
        let exclusive = AreaFlags::DOUBLY_MAPPED
            | AreaFlags::NEEDS_SPECIFIC_PAGES
            | AreaFlags::SPARSE
            | AreaFlags::NEEDS_DMA;
        let bad_pool = flags.has(AreaFlags::PMP)
            && (flags.0 & exclusive != AreaFlags::NEEDS_SPECIFIC_PAGES
                || request.size != 0
                || request.handler.is_none());
        // A cacheable area mapped twice may not be run, as genuine RISC OS 5
        // refuses it.
        let bad_double = flags.has(AreaFlags::DOUBLY_MAPPED)
            && !flags.has(AreaFlags::NOT_CACHEABLE)
            && privilege.execute;
        let bad_abort = flags.has(AreaFlags::ABORTABLE) && request.handler.is_none();
        if bad_pool || bad_double || bad_abort {
            return Err(AreaError::BadDynamicAreaOptions);
        }
        Ok(privilege)
    }

    /// How an area asked for with `flags` lays its pages out, and its base:
    /// one the layout keeps a place for lies from the place's start; a
    /// context's screen at the layout's screen place, mapped twice about its
    /// middle or, a machine's, below its end; an area that asks is mapped
    /// twice; any other lies from its base.
    fn copies(
        request: &Create<'_>,
        flags: AreaFlags,
        placing: Option<Placing<'_>>,
    ) -> (Copies, Base) {
        let named = request.base.map_or(Base::Placed, Base::Named);
        match placing {
            Some(Placing::Kept(place)) => (Copies::Above, Base::Layout(place.start)),
            Some(Placing::Screen(ScreenPlace::Doubled(range))) => (
                Copies::Twice,
                Base::Layout(range.start + (range.end - range.start) / 2),
            ),
            Some(Placing::Screen(ScreenPlace::Machine(range))) => {
                (Copies::Below, Base::Layout(range.end))
            }
            None if flags.has(AreaFlags::DOUBLY_MAPPED) => (Copies::Twice, named),
            None => (Copies::Above, named),
        }
    }

    /// The reservation of an area of `max` bytes laid out as `copies` from
    /// `base`; none for an area of no logical size.
    fn reservation(
        &self,
        caller: Bits,
        copies: Copies,
        base: Base,
        max: u32,
    ) -> Result<Range<u64>, AreaError> {
        if max == 0 {
            return Ok(0..0);
        }
        let span = copies.span(max);
        let (Base::Named(at) | Base::Layout(at)) = base else {
            let start = self.place(span, caller)?;
            return Ok(start..start + span);
        };
        if !at.is_multiple_of(PAGE_SIZE) {
            return Err(AreaError::AreaNotOnPageBoundary);
        }
        let start = if copies.below() {
            at.checked_sub(max).ok_or(AreaError::OverlappingAreas)?
        } else {
            at
        };
        let range = u64::from(start)..u64::from(start) + span;
        if range.end > 1 << 32 {
            return Err(AreaError::OverlappingAreas);
        }
        // The layout's places lie outside the windows a program's areas go
        // in.
        if matches!(base, Base::Layout(_)) {
            self.may_take(&range)?;
        } else {
            self.may_reserve(&range, caller)?;
        }
        Ok(range)
    }

    /// `OS_DynamicArea` 0: makes an area and grows it to its initial size,
    /// its handler called as for any grow.
    pub fn create_area<G: Guest + ?Sized>(
        &mut self,
        request: &Create<'_>,
        guest: &mut G,
    ) -> Result<Created, AreaError> {
        if let Some(number) = request.number {
            self.check_number(number)?;
        }
        self.make_area(request, None, guest)
    }

    /// Makes one of the kernel's own areas, numbered among those no program
    /// may ask for: the number only has to be free. One its layout keeps a
    /// place for is made there, its most held to the place.
    pub fn create_kernel_area<G: Guest + ?Sized>(
        &mut self,
        request: &Create<'_>,
        guest: &mut G,
    ) -> Result<Created, AreaError> {
        if request
            .number
            .is_some_and(|number| self.areas.numbers.get(&number).is_some())
        {
            return Err(AreaError::AreaAlreadyExists);
        }
        let layout = self.layout;
        let kept = request
            .number
            .and_then(|number| layout.kept.iter().find(|kept| kept.number == number));
        self.make_area(request, kept.map(|kept| Placing::Kept(&kept.place)), guest)
    }

    /// Makes the current context's own screen, area 2, at the layout's screen
    /// place, as much as the place holds its most: another context's set
    /// aside there is taken off the place.
    pub fn create_screen_area<G: Guest + ?Sized>(
        &mut self,
        request: &Create<'_>,
        guest: &mut G,
    ) -> Result<Created, AreaError> {
        if self.areas.numbers.get(&SCREEN).is_some() {
            return Err(AreaError::AreaAlreadyExists);
        }
        let layout = self.layout;
        let screen = Create {
            number: Some(SCREEN),
            ..*request
        };
        self.make_area(&screen, Some(Placing::Screen(&layout.screen)), guest)
    }

    /// An area made, at the screen place, taken for it, where it is a
    /// screen's.
    fn make_area<G: Guest + ?Sized>(
        &mut self,
        request: &Create<'_>,
        placing: Option<Placing<'_>>,
        guest: &mut G,
    ) -> Result<Created, AreaError> {
        if matches!(placing, Some(Placing::Screen(_))) {
            self.take_screen_place()?;
        }
        self.make_area_in(request, placing, guest)
    }

    fn make_area_in<G: Guest + ?Sized>(
        &mut self,
        request: &Create<'_>,
        placing: Option<Placing<'_>>,
        guest: &mut G,
    ) -> Result<Created, AreaError> {
        let access = Self::check_flags(request)?;
        if self.areas.count() >= MOST_AREAS {
            return Err(AreaError::CantAllocateArea);
        }
        // Its initial grow is a resize, which no other may interleave with.
        if request.size != 0 && self.areas.resizing {
            return Err(AreaError::NotAllMoved);
        }
        let mut flags = normalised(AreaFlags(request.flags));
        let (copies, base) = Self::copies(request, flags, placing);
        let mut max = self.area_max(request, flags);
        match placing {
            // A kept place holds one copy, up from its start.
            Some(Placing::Kept(_)) if flags.has(AreaFlags::DOUBLY_MAPPED) => {
                return Err(AreaError::BadDynamicAreaOptions);
            }
            // A screen's pages lie page by page about its place.
            Some(Placing::Screen(_))
                if flags.has(AreaFlags::SPARSE) || flags.has(AreaFlags::PMP) =>
            {
                return Err(AreaError::BadDynamicAreaOptions);
            }
            Some(Placing::Kept(place)) => max = max.min(place.end - place.start),
            // A screen reserves its place whole, whatever the guest's RAM.
            Some(Placing::Screen(place)) => {
                max = place.most();
                flags.0 = match place {
                    ScreenPlace::Doubled(_) => flags.0 | AreaFlags::DOUBLY_MAPPED,
                    ScreenPlace::Machine(_) => flags.0 & !AreaFlags::DOUBLY_MAPPED,
                };
            }
            None => {}
        }
        // An initial size past the most it may reach is refused as its grow
        // would refuse it, before anything is reserved.
        let size = request
            .size
            .checked_next_multiple_of(PAGE_SIZE)
            .filter(|&size| size <= max)
            .ok_or(AreaError::NotAllMoved)?;
        let reserved = self.reservation(request.caller, copies, base, max)?;
        let base = u32::try_from(if copies.below() {
            reserved.start + u64::from(max)
        } else {
            reserved.start
        })
        .map_err(|_| AreaError::OverlappingAreas)?;
        let sparse = flags.has(AreaFlags::SPARSE);
        let handler = request
            .handler
            .map(|code| Handler {
                code,
                workspace: request.workspace.unwrap_or(base),
                bits: request.caller,
            })
            .filter(|_| !sparse || flags.has(AreaFlags::ABORTABLE));
        let shape = if flags.has(AreaFlags::PMP) {
            Shape::Pmp(super::pmp::Pool::new(
                request.pool.min(self.ceiling.pages()),
            ))
        } else {
            Shape::Pages(alloc::vec::Vec::new())
        };
        if !reserved.is_empty() {
            self.mmu
                .reserve(Table::Global, addresses(&reserved))
                .map_err(|_| AreaError::CantAllocateLevel2)?;
        }
        let made = Made {
            max,
            base,
            copies,
            flags,
            access,
            handler,
            shape,
            reserved: reserved.clone(),
        };
        let key = match self.link(request, made) {
            Ok(key) => key,
            Err(error) => {
                if !reserved.is_empty() {
                    self.mmu.unreserve(Table::Global, addresses(&reserved));
                }
                return Err(error);
            }
        };
        let number = self.areas.area_at(key).map_or(0, |area| area.number);
        if let Err(error) = self.fill(key, size, flags, guest) {
            // Guest code run on the way may have removed it already; the
            // handler that refused is not asked again.
            if self.areas.area_at(key).is_some() {
                self.discard_pages(key.id);
                self.unlink(key.id);
            }
            return Err(error);
        }
        guest.service(self, Service::DynamicAreaCreate { area: number });
        self.areas.note(number, signature::CREATED);
        let base = self.areas.area_at(key).map_or(base, Area::reported_base);
        Ok(Created { number, base, max })
    }

    /// Grows the area just linked as `key` to its initial `size` and enrols
    /// it where its `flags` ask; on failure its maker removes it.
    fn fill<G: Guest + ?Sized>(
        &mut self,
        key: Key,
        size: u32,
        flags: AreaFlags,
        guest: &mut G,
    ) -> Result<(), AreaError> {
        if size != 0 {
            self.grow_area(key, size, false, guest)
                .map_err(|failure| failure.error)?;
        }
        if self.areas.area_at(key).is_none() {
            return Err(AreaError::BadDynamicArea);
        }
        if flags.has(AreaFlags::SPARSE) {
            self.make_sparse(key.id)
                .map_err(|_| AreaError::CantAllocateArea)?;
        }
        if flags.has(AreaFlags::SHRINKABLE) {
            self.areas
                .shrinkable
                .try_reserve(1)
                .map_err(|_| AreaError::CantAllocateArea)?;
            self.areas.shrinkable.push(key.id);
        }
        Ok(())
    }

    /// Makes one of the kernel's own areas — the system heap or the RMA —
    /// numbered `number` over `range`, which the layout keeps for it, grown
    /// to `size` with `handler` called as for any grow. RISC OS 5 makes both
    /// with no flags at all, User mode reading and writing them.
    pub fn create_system_area<G: Guest + ?Sized>(
        &mut self,
        number: u32,
        range: Range<u32>,
        title: &[u8],
        handler: Handler,
        size: u32,
        guest: &mut G,
    ) -> Result<(), AreaError> {
        let max = range.end - range.start;
        let flags = AreaFlags(0);
        let request = Create {
            number: Some(number),
            size,
            base: Some(range.start),
            flags: flags.0,
            max: Some(max),
            handler: Some(handler.code),
            workspace: Some(handler.workspace),
            title: Some(title),
            pool: 0,
            caller: handler.bits,
        };
        let access = Self::check_flags(&request)?;
        let size = size
            .checked_next_multiple_of(PAGE_SIZE)
            .filter(|&size| size <= max)
            .ok_or(AreaError::NotAllMoved)?;
        let reserved = span(&range);
        self.may_take(&reserved)?;
        self.mmu
            .reserve(Table::Global, range.clone())
            .map_err(|_| AreaError::CantAllocateLevel2)?;
        let made = Made {
            max,
            base: range.start,
            copies: Copies::Above,
            flags,
            access,
            handler: Some(handler),
            shape: Shape::Pages(alloc::vec::Vec::new()),
            reserved,
        };
        let key = match self.link(&request, made) {
            Ok(key) => key,
            Err(error) => {
                self.mmu.unreserve(Table::Global, range);
                return Err(error);
            }
        };
        if size != 0 {
            self.grow_area(key, size, false, guest)
                .map_err(|failure| failure.error)?;
        }
        Ok(())
    }

    /// Enters a new area in every table, numbered and titled.
    fn link(&mut self, request: &Create<'_>, made: Made) -> Result<Key, AreaError> {
        let areas = &mut self.areas;
        areas
            .entries
            .try_reserve(1)
            .map_err(|_| AreaError::CantAllocateArea)?;
        areas
            .free_ids
            .try_reserve(1)
            .map_err(|_| AreaError::CantAllocateArea)?;
        areas
            .quick
            .try_reserve(1)
            .map_err(|_| AreaError::CantAllocateArea)?;
        let number = match request.number {
            Some(number) => number,
            None => self.next_number()?,
        };
        let areas = &mut self.areas;
        let title = match request.title {
            Some(title) => {
                let mut kept = Title::new();
                for &byte in title.iter().take(TITLE) {
                    let _ = kept.try_push(byte);
                }
                kept
            }
            None => hex_title(number),
        };
        areas.sequence += 1;
        let sequence = areas.sequence;
        let key = name_key(title.as_slice(), sequence);
        let id = match areas.free_ids.pop() {
            Some(id) => id,
            None => Id::try_from(areas.entries.len()).map_err(|_| AreaError::CantAllocateArea)?,
        };
        let entered = areas
            .numbers
            .try_insert(number, id)
            .map_err(|_| AreaError::CantAllocateArea)
            .and_then(|_| {
                areas
                    .names
                    .try_insert(key, id)
                    .map_err(|_| AreaError::CantAllocateArea)
            })
            .and_then(|_| {
                if made.reserved.is_empty() {
                    return Ok(());
                }
                let held = areas
                    .reserved
                    .get_mut(made.reserved.start)
                    .filter(|(held, holder)| *held == made.reserved && **holder == KERNEL);
                if let Some((_, holder)) = held {
                    *holder = id;
                    return Ok(());
                }
                areas
                    .reserved
                    .insert(made.reserved.clone(), id)
                    .map_err(|_| AreaError::OverlappingAreas)
            });
        if let Err(error) = entered {
            areas.numbers.remove(&number);
            areas.names.remove(&key);
            areas.free_ids.push(id);
            if QUICK.contains(&number) {
                areas.quick.push(number);
            }
            return Err(error);
        }
        let area = Area {
            number,
            title,
            base: made.base,
            copies: made.copies,
            max: made.max,
            flags: made.flags,
            access: made.access,
            handler: made.handler,
            sequence,
            reserved: made.reserved,
            shape: made.shape,
            parking: Parking::Live,
        };
        match areas.entries.get_mut(id as usize) {
            Some(slot) => *slot = Some(area),
            None => areas.entries.push(Some(area)),
        }
        if number >= QUICK.end {
            areas.probe_from = areas.probe_from.saturating_add(1);
        }
        Ok(Key { id, sequence })
    }

    /// Takes an area out of every table, its number and its tables free.
    pub(super) fn unlink(&mut self, id: Id) {
        let Some(area) = self
            .areas
            .entries
            .get_mut(id as usize)
            .and_then(Option::take)
        else {
            return;
        };
        let reserved = area.reserved.clone();
        // One taken off its place holds no reservation of its own.
        if !reserved.is_empty() && area.parking != Parking::Evicted {
            self.mmu.unreserve(Table::Global, addresses(&reserved));
            let layout_holds = self.layout_holds().contains(&reserved);
            match self.areas.reserved.get_mut(reserved.start) {
                Some((_, holder)) if *holder == id && layout_holds => *holder = KERNEL,
                Some((_, holder)) if *holder == id => {
                    self.areas.reserved.remove(reserved.start);
                }
                _ => {}
            }
        }
        // One set aside gave its number and title up when it was.
        if self.areas.numbers.get(&area.number) == Some(&id) {
            self.areas.numbers.remove(&area.number);
        }
        let name = name_key(area.title.as_slice(), area.sequence);
        if self.areas.names.get(&name) == Some(&id) {
            self.areas.names.remove(&name);
        }
        self.areas.shrinkable.retain(|&other| other != id);
        if self.areas.free_ids.try_reserve(1).is_ok() {
            self.areas.free_ids.push(id);
        }
        if QUICK.contains(&area.number) && self.areas.quick.try_reserve(1).is_ok() {
            self.areas.quick.push(area.number);
        }
    }

    /// Unmaps and frees every page of an area laid out page by page, asking
    /// no handler: one taken off its place lets go of the frames it held
    /// unmapped.
    pub(super) fn discard_pages(&mut self, id: Id) {
        let Some(area) = self.areas.area_mut(id) else {
            return;
        };
        let (base, copies, evicted) = (area.base, area.copies, area.parking == Parking::Evicted);
        let Shape::Pages(list) = &mut area.shape else {
            return;
        };
        let pages = core::mem::take(list);
        let count = u32::try_from(pages.len()).unwrap_or(0);
        for (index, &frame) in (0u32..).zip(&pages) {
            if evicted {
                let _ = self.mmu.release(frame);
            } else {
                for address in copies.places(base, count, index).into_iter().flatten() {
                    let _ = self.mmu.unmap(Table::Global, address);
                }
            }
            self.pages.free(frame);
        }
    }

    /// Turns a newly grown area's pages into a sparse area's, mapped where
    /// they are; refused, changing nothing, if the host has no memory for
    /// its map.
    fn make_sparse(&mut self, id: Id) -> Result<(), AreaError> {
        let Some(area) = self.areas.area_mut(id) else {
            return Err(AreaError::BadDynamicArea);
        };
        let Shape::Pages(list) = &area.shape else {
            return Err(AreaError::BadDynamicArea);
        };
        let mut pages = OrderedMap::new();
        for (index, &frame) in (0u32..).zip(list.iter()) {
            pages
                .try_insert(index, frame)
                .map_err(|_| AreaError::CantAllocateArea)?;
        }
        let high_water = area.base + area.size();
        area.shape = Shape::Sparse { pages, high_water };
        Ok(())
    }

    /// `OS_DynamicArea` 1: removes an area, giving its memory back.
    pub fn remove_area<G: Guest + ?Sized>(
        &mut self,
        number: u32,
        guest: &mut G,
    ) -> Result<(), AreaError> {
        if number <= SYSTEM {
            return Err(AreaError::BadDynamicArea);
        }
        self.unmake_area(number, guest)
    }

    /// Removes one of the kernel's own areas, numbered among those no
    /// program may remove, as its owner does when it is finalised.
    pub fn remove_kernel_area<G: Guest + ?Sized>(
        &mut self,
        number: u32,
        guest: &mut G,
    ) -> Result<(), AreaError> {
        self.unmake_area(number, guest)
    }

    fn unmake_area<G: Guest + ?Sized>(
        &mut self,
        number: u32,
        guest: &mut G,
    ) -> Result<(), AreaError> {
        if self.areas.resizing {
            return Err(AreaError::NotAllMoved);
        }
        let id = self.areas.id(number)?;
        let key = self.areas.key(id).ok_or(AreaError::BadDynamicArea)?;
        let area = self.areas.area_at(key).ok_or(AreaError::BadDynamicArea)?;
        let size = area.size();
        match &area.shape {
            Shape::Sparse { .. } => self.release_sparse(id),
            Shape::Pmp(_) => self.empty_pool(id)?,
            Shape::Pages(_) => {
                if let Err(failure) = self.shrink_area(key, size, false, guest) {
                    let restore =
                        size.saturating_sub(self.areas.area_at(key).map_or(0, Area::size));
                    let _ = self.grow_area(key, restore, false, guest);
                    return Err(failure.error);
                }
                // Its PostShrink handler may have grown it again: it stays,
                // rather than its pages going with it. Or it may have
                // removed it, and another area taken its id.
                match self.areas.area_at(key) {
                    Some(area) if area.size() != 0 => return Err(AreaError::NotAllMoved),
                    Some(_) => {}
                    None => return Ok(()),
                }
            }
        }
        self.unlink(id);
        guest.service(self, Service::DynamicAreaRemove { area: number });
        self.areas.note(number, signature::REMOVED);
        Ok(())
    }

    /// `OS_DynamicArea` 4: renumbers an area.
    pub fn renumber_area<G: Guest + ?Sized>(
        &mut self,
        old: u32,
        new: u32,
        guest: &mut G,
    ) -> Result<(), AreaError> {
        let refused = |number: u32| {
            number <= SYSTEM || QUICK.contains(&number) || i32::try_from(number).is_err()
        };
        if refused(old) || refused(new) {
            return Err(AreaError::IllegalRenumber);
        }
        let id = self.areas.id(old)?;
        if self.areas.numbers.get(&new).is_some() {
            return Err(AreaError::AreaAlreadyExists);
        }
        self.areas
            .numbers
            .try_insert(new, id)
            .map_err(|_| AreaError::CantAllocateArea)?;
        self.areas.numbers.remove(&old);
        if let Some(area) = self.areas.area_mut(id) {
            area.number = new;
        }
        guest.service(self, Service::DynamicAreaRenumber { old, new });
        self.areas.note(old, signature::RENUMBERED);
        Ok(())
    }
}
