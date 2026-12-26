//! Selection of a vertex stage (`plans/GPU.md` GP9.8 decisions 2, 3 and 5):
//! the numbers the hardware counts read from the VPM, each attribute it reads
//! fetched through the TMU from the element its lane names and decoded, and
//! at its end each vertex's place and varyings written to the VPM.

use alloc::vec::Vec;

use tairix_collections::OrderedMap;
use tairix_shaderir::ir::{Carries, Fixed, Num, Shader};
use tairix_spirv::Component;

use super::image::{Kind, Packing};
use super::mach::{Loc, MInst, Op, Sig, Src, ROW};
use super::math::ONE;
use super::select::{narrow, Held, Kept, Sel};
use super::{imm, push, Refusal};
use crate::program::{
    Attribute, Gives, Uniform, VertexForm, VertexSetting, ViewportTerm, MAX_POINT_SIZE,
    MAX_VARYINGS,
};
use crate::qpu::{AddOp, Magic, Push, SmallImm};

/// What `shader` runs as in a pipeline fixing `setting`: its outputs cut to
/// those the setting gives first, with all only they needed.
pub(super) fn form(shader: &mut Shader, setting: &VertexSetting) -> Result<VertexForm, Refusal> {
    let varyings = match &setting.gives {
        Gives::Place => &[][..],
        Gives::Shaded(varyings) => varyings,
    };
    if varyings.len() > MAX_VARYINGS as usize {
        return Err(Refusal::Budget);
    }
    shader.keep_outputs(|carries| match carries {
        Carries::Fixed(Fixed::Position) => true,
        Carries::Fixed(which) => which == Fixed::PointSize && setting.points,
        Carries::Located {
            location,
            component,
            ..
        } => {
            u8::try_from(component).is_ok_and(|component| varyings.contains(&(location, component)))
        }
    })?;
    let mut form = VertexForm::default();
    for port in &shader.inputs {
        match port.carries {
            Carries::Fixed(Fixed::VertexIndex) => form.vertex = true,
            Carries::Fixed(Fixed::InstanceIndex) => form.instance = true,
            Carries::Fixed(_) => return Err(Refusal::Malformed),
            Carries::Located { location, .. } => {
                let (_, attribute) = attribute_at(setting, location)?;
                // Every element of a stride of nought is the first.
                let numbered = attribute.stride != 0;
                form.instance |= numbered && attribute.instanced;
                form.vertex |= numbered && !attribute.instanced;
            }
        }
    }
    Ok(form)
}

/// The attribute feeding `location`, and its place among `setting`'s.
fn attribute_at(setting: &VertexSetting, location: u32) -> Result<(u32, &Attribute), Refusal> {
    (0u32..)
        .zip(&setting.attributes)
        .find(|(_, attribute)| attribute.location == location)
        .ok_or(Refusal::Malformed)
}

/// Where a channel lies in its element: its word, its bits there, and what
/// they hold.
#[derive(Copy, Clone)]
struct Channel {
    word: u32,
    low: u32,
    bits: u32,
    holds: Holds,
}

/// What a channel's bits hold.
#[derive(Copy, Clone)]
enum Holds {
    /// What the stage reads, whole.
    Itself,
    /// An integer, signed or not.
    Integer { signed: bool },
    /// A share of the largest its bits hold.
    Share { signed: bool },
    /// The high bits of a half float past its sign.
    Small,
    /// A half float.
    Half,
}

impl Channel {
    /// Channel `channel` of an element of `format`; `None` for one it lacks.
    fn of(attribute: &Attribute, channel: u32) -> Result<Option<Self>, Refusal> {
        let format = attribute
            .format
            .storage_format()
            .ok_or(Refusal::Malformed)?;
        let integer = Holds::Integer {
            signed: attribute.format.component() == Component::Sint,
        };
        let packed = |low, bits, holds| Self {
            word: 0,
            low,
            bits,
            holds,
        };
        Ok(match Packing::of(format)? {
            Packing::Words(n) => (channel < n).then_some(Self {
                word: channel,
                low: 0,
                bits: 32,
                holds: Holds::Itself,
            }),
            Packing::Channels { n, bits, kind } => (channel < n).then_some(Self {
                word: channel * bits / 32,
                low: channel * bits % 32,
                bits,
                holds: match kind {
                    Kind::Int => integer,
                    Kind::Unorm => Holds::Share { signed: false },
                    Kind::Snorm => Holds::Share { signed: true },
                },
            }),
            Packing::Halves(n) => (channel < n).then_some(Self {
                word: channel / 2,
                low: channel % 2 * 16,
                bits: 16,
                holds: Holds::Half,
            }),
            Packing::TenTenTenTwo { normalized } => {
                let holds = if normalized {
                    Holds::Share { signed: false }
                } else {
                    integer
                };
                (channel < 4).then(|| packed(10 * channel, if channel < 3 { 10 } else { 2 }, holds))
            }
            Packing::ElevenElevenTen => (channel < 3).then(|| {
                packed(
                    11 * channel,
                    if channel < 2 { 11 } else { 10 },
                    Holds::Small,
                )
            }),
        })
    }
}

/// An attribute's words as they were fetched, each once where any input
/// needs it.
#[derive(Copy, Clone, Default)]
struct Fetched {
    words: [Option<Piece>; 4],
}

/// Where one word of an element was loaded: whole, or as the words holding
/// its first and its last byte, and the bits the first lies up its word.
#[derive(Copy, Clone)]
enum Piece {
    Whole(Src),
    Split { first: Src, last: Src, up: Src },
}

/// A channel of an attribute, read into a word of an input.
#[derive(Copy, Clone)]
struct Read {
    /// The attribute, by its place among the pipeline's.
    attribute: u32,
    /// Which of its channels, and where in its element that lies: nowhere for
    /// one its format has none of.
    component: u32,
    channel: Option<Channel>,
    into: Held,
    /// Whether the input is of 16 bits.
    narrow: bool,
}

impl Sel<'_> {
    /// The number the hardware counts in row `row`, from what `base` names.
    fn number(&mut self, row: u32, base: Uniform) -> Result<Src, Refusal> {
        let row = SmallImm::of_value(row).ok_or(Refusal::Malformed)?;
        let counted = self.vpm_row(row)?;
        let base = self.uniform(base)?;
        self.add(AddOp::Add, counted, base)
    }

    /// A row of what the hardware gave each vertex.
    fn vpm_row(&mut self, row: SmallImm) -> Result<Src, Refusal> {
        let t = self.temp()?;
        self.temps
            .get_mut(t as usize)
            .ok_or(Refusal::Malformed)?
            .kept = Kept::File;
        self.emit(MInst::alu(
            Op::Add(AddOp::LdVpmVIn),
            Some(Loc::Temp(t)),
            Some(Src::Imm(row)),
            None,
        ))?;
        Ok(Src::Loc(Loc::Temp(t)))
    }

    /// Each input given: the vertex's and instance's numbers, and the
    /// channels of attributes, every one fetched before any is decoded.
    pub(super) fn fetch(
        &mut self,
        setting: &VertexSetting,
        form: VertexForm,
    ) -> Result<(), Refusal> {
        let instance = form
            .instance
            .then(|| self.number(VertexForm::INSTANCE_ROW, Uniform::InstanceBase))
            .transpose()?;
        let vertex = form
            .vertex
            .then(|| self.number(form.vertex_row(), Uniform::VertexBase))
            .transpose()?;
        let shader = self.shader;
        let mut reads: Vec<Read> = Vec::new();
        for port in &shader.inputs {
            for (word, at) in (0..port.words).zip(port.first..) {
                let into = *self.private.get(at as usize).ok_or(Refusal::Malformed)?;
                match port.carries {
                    Carries::Fixed(which) => {
                        let number = if which == Fixed::InstanceIndex {
                            instance
                        } else {
                            vertex
                        };
                        self.give(into, number.ok_or(Refusal::Malformed)?)?;
                    }
                    Carries::Located {
                        location,
                        component,
                        ..
                    } => {
                        let (place, attribute) = attribute_at(setting, location)?;
                        let component = component + word;
                        let read = Read {
                            attribute: place,
                            component,
                            channel: Channel::of(attribute, component)?,
                            into,
                            narrow: narrow(self.point.inputs(), location, component).is_some(),
                        };
                        push(&mut reads, read)?;
                    }
                }
            }
        }
        let mut fetched = Vec::new();
        let mut scaled = OrderedMap::new();
        for (place, attribute) in (0u32..).zip(&setting.attributes) {
            let mut wanted = [false; 4];
            let of = reads.iter().filter(|read| read.attribute == place);
            for channel in of.filter_map(|read| read.channel) {
                *wanted
                    .get_mut(channel.word as usize)
                    .ok_or(Refusal::Malformed)? = true;
            }
            let index = if attribute.instanced {
                instance
            } else {
                vertex
            };
            let words = if wanted.contains(&true) {
                self.fetch_attribute((place, attribute), index, wanted, &mut scaled)?
            } else {
                Fetched::default()
            };
            push(&mut fetched, words)?;
        }
        self.flush()?;
        for read in reads {
            let at = read.attribute as usize;
            let (Some(words), Some(attribute)) = (fetched.get(at), setting.attributes.get(at))
            else {
                return Err(Refusal::Malformed);
            };
            let kind = attribute.format.component();
            let value = match read.channel {
                Some(channel) if read.narrow => self.decoded_narrow(words, channel, kind)?,
                Some(channel) => self.decoded(words, channel)?,
                None => {
                    let value = missing(attribute, read.component)?;
                    if read.narrow && kind == Component::Float {
                        self.rounded(Num::F16, value)?
                    } else {
                        value
                    }
                }
            };
            self.give(read.into, value)?;
        }
        Ok(())
    }

    /// The words `wanted` of the element of an attribute each lane's `index`
    /// names loaded: of zeros where its buffer does not hold the element
    /// whole. `scaled` keeps each index already multiplied by a stride.
    fn fetch_attribute(
        &mut self,
        (place, attribute): (u32, &Attribute),
        index: Option<Src>,
        wanted: [bool; 4],
        scaled: &mut OrderedMap<(bool, u32), Src>,
    ) -> Result<Fetched, Refusal> {
        let first = self.uniform(Uniform::Attribute(place))?;
        let at = if attribute.stride == 0 {
            first
        } else {
            let index = index.ok_or(Refusal::Malformed)?;
            let key = (attribute.instanced, attribute.stride);
            let offset = if let Some(&offset) = scaled.get(&key) {
                offset
            } else {
                let offset = self.scale(index, attribute.stride)?;
                scaled
                    .try_insert(key, offset)
                    .map_err(|_| Refusal::OutOfMemory)?;
                offset
            };
            let element = self.add(AddOp::Add, first, offset)?;
            let last = self.uniform(Uniform::AttributeLast(place))?;
            let zeros = self.uniform(Uniform::Zeros)?;
            // Past the last element its buffer holds.
            self.flags(Op::Add(AddOp::Sub), last, Some(index), Push::C)?;
            self.pick(zeros, element)?
        };
        let mut fetched = Fetched::default();
        for ((word, slot), wanted) in (0u32..).zip(&mut fetched.words).zip(wanted) {
            if !wanted {
                continue;
            }
            *slot = Some(if attribute.aligned {
                Piece::Whole(self.load_word(at, word * 4)?)
            } else {
                self.load_split(attribute, at, word * 4)?
            });
        }
        Ok(fetched)
    }

    /// `index * stride`.
    fn scale(&mut self, index: Src, stride: u32) -> Result<Src, Refusal> {
        if stride.is_power_of_two() {
            let by = self.konst(stride.trailing_zeros())?;
            return self.add(AddOp::Shl, index, by);
        }
        let stride = self.konst(stride)?;
        self.imul(index, stride)
    }

    /// The word `byte` past `at` queued.
    fn load_word(&mut self, at: Src, byte: u32) -> Result<Src, Refusal> {
        let t = self.temp()?;
        self.room(1, &[at])?;
        let byte = self.konst(byte)?;
        self.load_at((at, byte), t)?;
        Ok(Src::Loc(Loc::Temp(t)))
    }

    /// The four bytes `byte` past `at`, which starts at any byte, queued as
    /// the words holding the first and the last of them the element has.
    fn load_split(&mut self, attribute: &Attribute, at: Src, byte: u32) -> Result<Piece, Refusal> {
        let taken = element_bytes(attribute)?.saturating_sub(byte).min(4);
        let whole = self.konst(!3)?;
        let mut starts = [at; 2];
        for (start, by) in starts
            .iter_mut()
            .zip([byte, byte + taken.saturating_sub(1)])
        {
            let by = self.konst(by)?;
            let to = self.add(AddOp::Add, at, by)?;
            *start = self.add(AddOp::And, to, whole)?;
        }
        let three = Src::Imm(imm(3)?);
        let up = self.add(AddOp::Shl, at, three)?;
        let [first, last] = starts;
        Ok(Piece::Split {
            first: self.load_word(first, 0)?,
            last: self.load_word(last, 0)?,
            up,
        })
    }

    /// A fetched word's bits, those of the element from its lowest.
    fn joined(&mut self, piece: Piece) -> Result<Src, Refusal> {
        let (first, last, up) = match piece {
            Piece::Whole(word) => return Ok(word),
            Piece::Split { first, last, up } => (first, last, up),
        };
        // A shift takes its count's low five bits, so an element starting its
        // word takes the word twice over.
        let low = self.add(AddOp::Shr, first, up)?;
        let down = self.add1(AddOp::Neg, up)?;
        let high = self.add(AddOp::Shl, last, down)?;
        self.add(AddOp::Or, low, high)
    }

    /// The word of the element `fetched` holds that `channel` lies in.
    fn word_of(&mut self, fetched: &Fetched, channel: Channel) -> Result<Src, Refusal> {
        let piece = fetched
            .words
            .get(channel.word as usize)
            .copied()
            .flatten()
            .ok_or(Refusal::Malformed)?;
        self.joined(piece)
    }

    /// `channel` of the element `fetched` holds, as a stage reads it in 16
    /// bits of what `component` says: a half as it is held, any other float
    /// rounded to one, an integer's low half.
    fn decoded_narrow(
        &mut self,
        fetched: &Fetched,
        channel: Channel,
        component: Component,
    ) -> Result<Src, Refusal> {
        match channel.holds {
            Holds::Half => {
                let word = self.word_of(fetched, channel)?;
                self.field(word, (channel.low, channel.bits), false)
            }
            Holds::Small => {
                let word = self.word_of(fetched, channel)?;
                self.small_half(word, channel)
            }
            Holds::Integer { signed: false } => self.decoded(fetched, channel),
            Holds::Itself | Holds::Integer { signed: true } | Holds::Share { .. } => {
                let value = self.decoded(fetched, channel)?;
                if component == Component::Float {
                    self.rounded(Num::F16, value)
                } else {
                    self.cut(value)
                }
            }
        }
    }

    /// The half whose magnitude the small float `channel` of `word` cuts short.
    fn small_half(&mut self, word: Src, channel: Channel) -> Result<Src, Refusal> {
        let code = self.field(word, (channel.low, channel.bits), false)?;
        let up = self.konst(15 - channel.bits)?;
        self.add(AddOp::Shl, code, up)
    }

    /// `channel` of the element `fetched` holds, as the stage reads it.
    fn decoded(&mut self, fetched: &Fetched, channel: Channel) -> Result<Src, Refusal> {
        let word = self.word_of(fetched, channel)?;
        let Channel {
            low, bits, holds, ..
        } = channel;
        match holds {
            Holds::Itself => Ok(word),
            Holds::Integer { signed } => self.field(word, (low, bits), signed),
            Holds::Share { signed } => {
                let code = self.field(word, (low, bits), signed)?;
                self.share(code, bits, signed)
            }
            Holds::Half => self.unpack_half(word, low != 0),
            Holds::Small => {
                let half = self.small_half(word, channel)?;
                self.unpack_half(half, false)
            }
        }
    }

    /// Bits `low..low + bits` of `word`, extended.
    fn field(&mut self, word: Src, (low, bits): (u32, u32), signed: bool) -> Result<Src, Refusal> {
        if low == 0 && !signed {
            let mask = self.konst(u32::MAX >> (32 - bits))?;
            return self.add(AddOp::And, word, mask);
        }
        let above = 32 - low - bits;
        let top = if above == 0 {
            word
        } else {
            let above = self.konst(above)?;
            self.add(AddOp::Shl, word, above)?
        };
        let down = self.konst(32 - bits)?;
        self.add(if signed { AddOp::Asr } else { AddOp::Shr }, top, down)
    }

    /// `value` in 256ths of a pixel from the viewport's centre, along the
    /// axis `scale` scales. The hardware rounds what it is given to 64ths, so
    /// this rounds down, that the two round once between them.
    fn placed(&mut self, value: Src, scale: ViewportTerm, over_w: Src) -> Result<Src, Refusal> {
        let scale = self.uniform(Uniform::Viewport(scale))?;
        let scaled = self.fmul(value, scale)?;
        let on_screen = self.fmul(scaled, over_w)?;
        let floor = self.add1(AddOp::FFloor, on_screen)?;
        self.add1(AddOp::FToIz, floor)
    }

    /// Each vertex's place and varyings written to the VPM, over the rows it
    /// was given, and the last segment entered to wait for them.
    pub(super) fn give_vertices(&mut self, setting: &VertexSetting) -> Result<(), Refusal> {
        let zero = Src::Imm(imm(0)?);
        let mut position = [zero; 4];
        for (slot, value) in position.iter_mut().zip(self.left_fixed(Fixed::Position)?) {
            *slot = value;
        }
        let size = if setting.points {
            self.left_fixed(Fixed::PointSize)?.first().copied()
        } else {
            None
        };
        let mut varyings = Vec::new();
        if let Gives::Shaded(components) = &setting.gives {
            for &(location, component) in components {
                let component = component.into();
                let value = self.left_at(location, component)?.unwrap_or(zero);
                let held = narrow(self.point.outputs(), location, component);
                push(&mut varyings, (value, held == Some(Component::Float)))?;
            }
        }
        self.flush()?;
        let [x, y, z, w] = position;
        let over_w = self.recip(w)?;
        let mut rows = Vec::new();
        if matches!(setting.gives, Gives::Place) {
            for value in position {
                push(&mut rows, value)?;
            }
        }
        push(&mut rows, self.placed(x, ViewportTerm::XScale, over_w)?)?;
        push(&mut rows, self.placed(y, ViewportTerm::YScale, over_w)?)?;
        if matches!(setting.gives, Gives::Shaded(_)) {
            let scale = self.uniform(Uniform::Viewport(ViewportTerm::ZScale))?;
            let scaled = self.fmul(z, scale)?;
            let depth = self.fmul(scaled, over_w)?;
            let offset = self.uniform(Uniform::Viewport(ViewportTerm::ZOffset))?;
            push(&mut rows, self.add(AddOp::FAdd, depth, offset)?)?;
            push(&mut rows, over_w)?;
        }
        if setting.points {
            let least = self.f(1.0)?;
            let size = match size {
                Some(size) => {
                    let size = self.fminmax(least, size, true)?;
                    let most = self.f(MAX_POINT_SIZE)?;
                    self.fminmax(size, most, false)?
                }
                None => least,
            };
            push(&mut rows, size)?;
        }
        let first = u32::try_from(rows.len()).map_err(|_| Refusal::Budget)?;
        for (row, value) in (0u32..).zip(rows) {
            self.store_row(row, value)?;
        }
        for (row, (value, half)) in (first..).zip(varyings) {
            // The hardware interpolates singles.
            let value = if half {
                self.single_of(Num::F16, value)?
            } else {
                value
            };
            self.store_row(row, value)?;
        }
        self.enter_last()?;
        // Broadcom's GFXH-1684: every write lands before the thread ends.
        self.emit(MInst::alu(
            Op::Add(AddOp::VpmWt),
            Some(Loc::Magic(Magic::Nop)),
            None,
            None,
        ))
    }

    /// `value` written to row `row` of what each vertex gives.
    fn store_row(&mut self, row: u32, value: Src) -> Result<(), Refusal> {
        let at = if let Some(row) = SmallImm::of_value(row) {
            Src::Imm(row)
        } else {
            self.emit(MInst::signal(
                Sig::LdUnif(Uniform::Constant(row)),
                Some(ROW),
            ))?;
            Src::Loc(ROW)
        };
        self.emit(MInst::alu(
            Op::Add(AddOp::StVpmV),
            None,
            Some(at),
            Some(value),
        ))
    }
}

/// What a channel an attribute's format lacks reads as: nought, or one in
/// the fourth.
fn missing(attribute: &Attribute, channel: u32) -> Result<Src, Refusal> {
    let one = if attribute.format.component() == Component::Float {
        ONE
    } else {
        1
    };
    let value = if channel == 3 { one } else { 0 };
    SmallImm::of_value(value)
        .map(Src::Imm)
        .ok_or(Refusal::Malformed)
}

/// The bytes an element of `attribute` takes.
fn element_bytes(attribute: &Attribute) -> Result<u32, Refusal> {
    attribute
        .format
        .copy_bytes(tairix_gpu::Aspects::COLOR)
        .ok_or(Refusal::Malformed)
}
