//! How the processor reaches memory.
//!
//! Every access the processor makes is naturally aligned: it applies its
//! profile's alignment rule, faulting or rotating, before the bus sees the
//! address. Whether a page may be read, written or executed, and from which
//! privilege, is the bus's to say.

/// The width of a data access.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum Width {
    /// A byte.
    Byte,
    /// A halfword.
    Half,
    /// A word.
    Word,
}

impl Width {
    /// The access's size in bytes.
    #[must_use]
    pub const fn bytes(self) -> u32 {
        match self {
            Self::Byte => 1,
            Self::Half => 2,
            Self::Word => 4,
        }
    }

    /// The bits of a value the access carries.
    #[must_use]
    pub const fn mask(self) -> u32 {
        match self {
            Self::Byte => 0xFF,
            Self::Half => 0xFFFF,
            Self::Word => u32::MAX,
        }
    }
}

/// Why the bus refused an access.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum Abort {
    /// No page is mapped there.
    Translation,
    /// The page's permissions forbid the access.
    Permission,
    /// The memory system failed the access.
    External,
    /// The memory system does not model the access: the processor stops at
    /// the instruction, writing no core register and taking no abort, for
    /// its session to say why. The accesses it made before this one stand.
    Unmodelled,
}

/// An instruction word and where it came from.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Fetch {
    /// The word.
    pub word: u32,
    /// Whether the word is on a host page, where a `UDF` calls the host
    /// rather than taking the undefined instruction exception.
    pub host: bool,
    /// The page of memory the word is in, by number: the physical page where
    /// the bus translates. The processor keeps its decodings by it, so each
    /// task's code at a shared address keeps its own.
    pub page: u32,
}

/// The accesses a [`Watch`] concerns.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum Watching {
    /// A write.
    Writes,
    /// A read or a write.
    Accesses,
}

/// A range of memory and the accesses in it that matter: a debugger's
/// watch, or a guard whose accesses the memory system does not model.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub struct Watch {
    /// Its first byte's address.
    pub start: u32,
    /// Its bytes, at least one.
    pub length: u32,
    /// The accesses it concerns.
    pub watching: Watching,
}

impl Watch {
    /// Whether it shares a byte with the `length` bytes from `address`.
    #[must_use]
    pub const fn overlaps(&self, address: u32, length: u32) -> bool {
        let start = self.start as u64;
        let first = address as u64;
        first < start + self.length as u64 && first + length as u64 > start
    }

    /// Whether `access` trips it.
    #[must_use]
    pub const fn trips(&self, access: Watched) -> bool {
        (access.write || matches!(self.watching, Watching::Accesses))
            && self.overlaps(access.address, access.length)
    }
}

/// An access a watch saw.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub struct Watched {
    /// The first byte's address.
    pub address: u32,
    /// The bytes accessed, at least one.
    pub length: u32,
    /// Whether it was a write.
    pub write: bool,
}

/// The memory a processor runs in.
pub trait Bus {
    /// The instruction word at `address`, a multiple of four, fetched with
    /// the given privilege.
    fn fetch(&mut self, address: u32, privileged: bool) -> Result<Fetch, Abort>;

    /// The `width` at `address`, a multiple of the width, zero-extended.
    fn read(&mut self, address: u32, width: Width, privileged: bool) -> Result<u32, Abort>;

    /// Stores `value`'s low `width` at `address`, a multiple of the width.
    fn write(
        &mut self,
        address: u32,
        width: Width,
        value: u32,
        privileged: bool,
    ) -> Result<(), Abort>;

    /// The first watched access since the last asked; a bus that watches
    /// nothing has none.
    fn watched(&mut self) -> Option<Watched> {
        None
    }
}
