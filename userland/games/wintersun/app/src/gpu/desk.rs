//! What an engine's frames wait on no one to make: the tiles its grounds are read from
//! and the images its frames are drawn in, asked of a worker as a frame first lacks them
//! and taken up as they are made.
//!
//! A tile takes far longer to make than a frame has, and an image waits for the device's
//! driver to find it memory, so neither is made where frames are drawn, nor is an image
//! let go there, which waits for the driver as well. Until a tile comes its ground lies
//! in a flat tone, and until the images of another size do the window keeps the frames
//! it has.

use alloc::boxed::Box;
use alloc::vec::Vec;

use tairix_gpu::Error;
use tairix_wintersun_art::cache::TileKey;
use tairix_wintersun_art::error::ArtError;
use tairix_wintersun_art::material::{MaterialTile, Quality};

use super::{Engine, Passes, Targets, Tiles};

/// The pixels across and down a frame, then its window.
pub type Extents = ((u32, u32), (u32, u32));

/// What a worker is asked to make.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum Order {
    /// A tile.
    Tile(Quality, TileKey),
    /// The images frames are drawn in.
    Targets(Extents),
}

/// What it made.
#[derive(Debug)]
pub enum Made {
    /// The tile asked for, or why there is none.
    Tile(Quality, TileKey, Result<MaterialTile, ArtError>),
    /// The images asked for, or the device's refusal.
    Targets(Extents, Result<Box<Targets>, Error>),
}

impl Order {
    /// Make it, the images by `passes`: on a thread that owes no frame.
    #[must_use]
    pub fn make(self, passes: &Passes) -> Made {
        match self {
            Self::Tile(quality, key) => {
                let tile = MaterialTile::synthesise(key.ground, key.mip, quality);
                Made::Tile(quality, key, tile)
            }
            Self::Targets(extents @ (extent, window)) => {
                let boxed = |targets| Box::try_new(targets).map_err(|_| Error::OutOfMemory);
                Made::Targets(extents, passes.targets(extent, window).and_then(boxed))
            }
        }
    }
}

/// A tile made and not yet carried to the device.
#[derive(Debug)]
struct Landed {
    quality: Quality,
    key: TileKey,
    tile: MaterialTile,
    /// Whether a frame has read it.
    read: bool,
}

/// What has been asked for, and what has been made of it.
#[derive(Debug, Default)]
pub struct Desk {
    landed: Vec<Landed>,
    asked: Vec<(Quality, TileKey)>,
    lacked: Vec<(Quality, TileKey)>,
    /// Whether a tile could not be made since the last frame.
    refused: bool,
    /// What frames were last to be, and what they will be once the window is a size it is
    /// yet to take.
    drawn: Option<Extents>,
    expected: Option<Extents>,
    /// The images being made, and those made that no frame has been drawn in.
    fitting: Option<Extents>,
    fitted: Option<(Extents, Box<Targets>)>,
    /// Those no frame is drawn in any more, or never was.
    gone: Vec<Targets>,
}

impl Desk {
    /// Nothing asked for.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Have `engine` draw frames of `extents` from here on where their images are made,
    /// answering what is to be asked for where they are not: nothing while any are being
    /// made. Tiles wait for them, so those not begun are withdrawn ([`Self::withdraws`]).
    pub fn fit(&mut self, engine: &mut Engine, extents: Extents) -> Option<Order> {
        self.drawn = Some(extents);
        self.expected = self.expected.filter(|expected| expected.1 != extents.1);
        if engine.fitted() == Some(extents) {
            return None;
        }
        if let Some((_, targets)) = self.fitted.take_if(|(made, _)| *made == extents) {
            let outgrown = engine.fit(*targets);
            self.let_go(outgrown);
            return None;
        }
        self.ask(engine, extents)
    }

    /// What is to be asked for before `engine` draws frames of `extents`, which it will
    /// once the window is that size, so they need not wait for it then: nothing where it
    /// draws them already or they are made, or while any images are being.
    pub fn expect(&mut self, engine: &Engine, extents: Extents) -> Option<Order> {
        self.expected = Some(extents);
        self.ask(engine, extents)
    }

    /// What is to be asked for where what was expected last had to wait for other images
    /// to be made, which now are.
    pub fn expect_still(&mut self, engine: &Engine) -> Option<Order> {
        self.ask(engine, self.expected?)
    }

    fn ask(&mut self, engine: &Engine, extents: Extents) -> Option<Order> {
        let made = self
            .fitted
            .as_ref()
            .is_some_and(|(made, _)| *made == extents);
        if made || self.fitting.is_some() {
            return None;
        }
        let unused = self.fitted.take().map(|(_, targets)| *targets);
        self.let_go(unused);
        if engine.fitted() == Some(extents) {
            return None;
        }
        self.fitting = Some(extents);
        Some(Order::Targets(extents))
    }

    /// Have `engine` draw in nothing, and expect no frame until one is to be drawn again:
    /// every image there is, and any still being made, is let go.
    pub fn leave(&mut self, engine: &mut Engine) {
        (self.drawn, self.expected) = (None, None);
        let unused = self.fitted.take().map(|(_, targets)| *targets);
        self.let_go(unused);
        self.let_go(engine.unfit());
    }

    /// Keep `targets` for [`Self::gone`], where there is memory to.
    fn let_go(&mut self, targets: Option<Targets>) {
        if let Some(targets) = targets {
            if self.gone.try_reserve(1).is_ok() {
                self.gone.push(targets);
            }
        }
    }

    /// The images there is no more use for, to be dropped by a worker.
    pub fn gone(&mut self) -> Vec<Targets> {
        core::mem::take(&mut self.gone)
    }

    /// Whether a frame has something here that the last did not: a tile made that none
    /// has read, or one to ask for again, which there was no memory for.
    #[must_use]
    pub fn has_news(&self) -> bool {
        self.refused || self.landed.iter().any(|landed| !landed.read)
    }

    /// Whether a tile the last frame lacked could not be made.
    #[must_use]
    pub const fn refused(&self) -> bool {
        self.refused
    }

    /// Whether `order`, which a worker has not begun, is a tile's: withdrawn, to be asked
    /// for again as a frame lacks it.
    pub fn withdraws(&mut self, order: &Order) -> bool {
        let Order::Tile(quality, key) = *order else {
            return false;
        };
        self.asked.retain(|asked| *asked != (quality, key));
        true
    }

    /// The next tile to ask for that the last frame lacked, the coarsest first: it is the
    /// least to make and covers the most ground.
    pub fn next_tile(&mut self) -> Option<Order> {
        self.landed.retain(|landed| !landed.read);
        if self.asked.try_reserve(1).is_err() {
            return None;
        }
        let coarsest = (0..self.lacked.len()).max_by_key(|&at| self.lacked[at].1.mip)?;
        let (quality, key) = self.lacked.swap_remove(coarsest);
        self.asked.push((quality, key));
        Some(Order::Tile(quality, key))
    }

    /// Take what a worker `made` of an order. Images of a size frames were to be and are no
    /// more go unused, and a refusal of them is nothing to anyone.
    ///
    /// # Errors
    ///
    /// The device's refusal of the images asked for.
    pub fn land(&mut self, made: Made) -> Result<(), Error> {
        match made {
            Made::Tile(quality, key, tile) => {
                self.asked.retain(|asked| *asked != (quality, key));
                // One there was no memory for is asked for again by the next frame.
                if let (Ok(tile), Ok(())) = (tile, self.landed.try_reserve(1)) {
                    self.landed.push(Landed {
                        quality,
                        key,
                        tile,
                        read: false,
                    });
                } else {
                    self.refused = true;
                }
                Ok(())
            }
            Made::Targets(extents, targets) => {
                self.fitting = None;
                if [self.drawn, self.expected].contains(&Some(extents)) {
                    self.fitted = Some((extents, targets?));
                } else {
                    self.let_go(targets.ok().map(|targets| *targets));
                }
                Ok(())
            }
        }
    }
}

impl Tiles for Desk {
    /// What the last frame lacked is lacked no more unless this one asks too, and a tile
    /// of another quality is let go.
    fn begin(&mut self, quality: Quality) {
        self.refused = false;
        self.lacked.clear();
        self.landed.retain(|landed| landed.quality == quality);
    }

    fn tile(&mut self, quality: Quality, key: TileKey) -> Option<&MaterialTile> {
        let wanted = (quality, key);
        let landed = |landed: &Landed| (landed.quality, landed.key) == wanted;
        if let Some(at) = self.landed.iter().position(landed) {
            let landed = &mut self.landed[at];
            landed.read = true;
            return Some(&landed.tile);
        }
        if !self.asked.contains(&wanted) && self.lacked.try_reserve(1).is_ok() {
            self.lacked.push(wanted);
        }
        None
    }
}
