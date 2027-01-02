//! Selection of a fragment stage (`plans/GPU.md` GP9.8 decisions 6 to 11):
//! its varyings interpolated as it starts and what else the rasteriser gives
//! it, the derivatives its quads take and the lanes it discards, and at its
//! end its coverage narrowed, the blends it makes itself (`blend`), and its
//! depth and its colours written to the tile buffer.

use alloc::vec::Vec;

use tairix_inline::ArrayVec;
use tairix_shaderir::ir::{
    Atomic, Block, Carries, Derivative, Fixed, ImageOp, Inst, Num, Order, Port, Reg, Root, Shader,
    Term,
};
use tairix_spirv::{Component, EntryPoint, Interpolation, InterpolationSampling};

use super::blend::{opening, Blending, ALPHA, MAX_BLENDED};
use super::image::implicit;
use super::mach::{Loc, MInst, Op, Sig, Src};
use super::math::MAGNITUDE;
use super::select::{narrow, Kept, Sel};
use super::survey::Held;
use super::{imm, push, Refusal, Unsupported};
use crate::cl::MAX_TARGETS;
use crate::program::{
    FragmentForm, FragmentSetting, Pixel, Tests, TileAccess, Varying, CENTRE_W, CENTROID_W,
    MAX_VARYINGS, RASTER_DEPTH,
};
use crate::qpu::{AddOp, Cond, Magic, MulOp, Push, Update};

/// What `shader`, entered at `point`, runs as in a pipeline fixing
/// `setting`: its outputs cut to those the tile buffer takes first, with all
/// only they needed. Whether it reads its centre's W is known once it is
/// selected.
pub(super) fn form(
    shader: &mut Shader,
    point: &EntryPoint,
    setting: &FragmentSetting,
) -> Result<FragmentForm, Refusal> {
    if point.per_sample() {
        return Err(Refusal::Unsupported(Unsupported::PerSample));
    }
    let early = point.early_fragment_tests();
    shader.keep_outputs(|carries| match carries {
        // The depth tested before it ran is the depth kept.
        Carries::Fixed(which) => match which {
            Fixed::FragDepth => !early,
            _ => which == Fixed::SampleMask,
        },
        Carries::Located {
            location,
            component,
            index,
        } => index == 0 && setting.takes(location, component),
    })?;
    let varyings = varyings(shader, point)?;
    let writes = |which| {
        let carries = Carries::Fixed(which);
        shader.outputs.iter().any(|port| port.carries == carries)
    };
    let reads = |which| {
        let carries = Carries::Fixed(which);
        shader.inputs.iter().any(|port| port.carries == carries)
    };
    let own = writes(Fixed::FragDepth);
    let narrows = writes(Fixed::SampleMask)
        || setting.alpha_to_coverage
        || any(shader, |block| block.term == Term::Kill);
    // Whatever changes which samples its tests write, or what a failing one
    // leaves behind, tells which came first.
    let tells = (narrows && setting.tests_write)
        || any(shader, |block| {
            block.insts.iter().any(|inst| stores(shader, inst))
        });
    let tests = if early && tells {
        Tests::First
    } else if tells || own || (setting.multisample && reads(Fixed::SampleMask)) {
        Tests::Late { own }
    } else {
        Tests::Early
    };
    Ok(FragmentForm {
        varyings,
        point_place: setting.points && reads(Fixed::PointCoord),
        centre_w: false,
        quads: reads_quads(shader),
        tests,
    })
}

/// The components of the varyings `shader`, entered at `point`, reads, in
/// the order its inputs hold them.
fn varyings(shader: &Shader, point: &EntryPoint) -> Result<Vec<Varying>, Refusal> {
    let mut varyings = Vec::new();
    for port in &shader.inputs {
        let Carries::Located {
            location,
            component,
            ..
        } = port.carries
        else {
            continue;
        };
        for component in component..component.saturating_add(port.words) {
            let input = point
                .inputs()
                .iter()
                .find(|input| input.holds(location, component))
                .ok_or(Refusal::Malformed)?;
            if input.width > 32 {
                return Err(Refusal::Unsupported(Unsupported::Wide));
            }
            let centroid = match input.sampling {
                InterpolationSampling::Centre => false,
                InterpolationSampling::Centroid => input.interpolation != Interpolation::Flat,
                InterpolationSampling::Sample => {
                    return Err(Refusal::Unsupported(Unsupported::PerSample))
                }
            };
            push(
                &mut varyings,
                Varying {
                    location,
                    component: u8::try_from(component).map_err(|_| Refusal::Malformed)?,
                    interpolation: input.interpolation,
                    centroid,
                },
            )?;
        }
    }
    if varyings.len() > MAX_VARYINGS as usize {
        return Err(Refusal::Budget);
    }
    Ok(varyings)
}

/// Whether `of` holds of any block of `shader`'s.
fn any(shader: &Shader, of: impl Fn(&Block) -> bool) -> bool {
    shader.blocks.iter().any(of)
}

/// Whether `inst`, one of `shader`'s, writes memory others see.
fn stores(shader: &Shader, inst: &Inst) -> bool {
    match *inst {
        Inst::Store { root, .. } => !matches!(root, Root::Private { .. }),
        Inst::Atomic { op, order, .. } => op != Atomic::Load || order != Order::Relaxed,
        Inst::Image(at) => shader
            .images
            .get(at as usize)
            .is_some_and(|image| matches!(image.op, ImageOp::Write { .. })),
        _ => false,
    }
}

/// Whether `shader`'s lanes read their quads' others: a derivative
/// subtracts them, as does the level of a sample or query given none.
fn reads_quads(shader: &Shader) -> bool {
    let reads = |inst: &Inst| match *inst {
        Inst::Derivative { .. } => true,
        Inst::Image(at) => shader.images.get(at as usize).is_some_and(implicit),
        _ => false,
    };
    any(shader, |block| block.insts.iter().any(reads))
}

/// What a fragment stage's varyings and payload gave, until each input is
/// fed: the W at each pixel's centre and its depth, where they were taken, how
/// far across its point's square it lies and how far up, where it is on one,
/// and each varying whose word is held in scratch or is a half, and whether it
/// is.
pub(super) struct Entered {
    centre: Option<Src>,
    depth: Option<Src>,
    place: Option<[Src; 2]>,
    stored: Vec<(Held, Src, bool)>,
}

impl Sel<'_> {
    /// Each lane's coverage: the samples of its pixel it writes, none for one
    /// no primitive covers.
    pub(super) fn coverage(&mut self) -> Result<Src, Refusal> {
        self.add0(AddOp::Msf)
    }

    /// Flag A pushed, or updated, by whether each lane covers nothing: one no
    /// primitive covers, or the hardware never started.
    pub(super) fn covers_nothing(&mut self, push: Push, update: Update) -> Result<(), Refusal> {
        let nowhere = Some(Loc::Magic(Magic::Nop));
        let mut test = MInst::alu(Op::Add(AddOp::Msf), nowhere, None, None);
        (test.push, test.update) = (push, update);
        self.emit(test)
    }

    /// The payload taken, a point's place and every varying `form` loads
    /// interpolated, before anything else is computed: the hardware gives them
    /// in that order, a varying into the word it feeds.
    pub(super) fn varyings(&mut self, form: &FragmentForm) -> Result<Entered, Refusal> {
        let shader = self.shader;
        let frag_coord = shader
            .inputs
            .iter()
            .any(|port| port.carries == Carries::Fixed(Fixed::FragCoord));
        let smooth = |centroid: bool| {
            form.varyings.iter().any(|varying| {
                varying.interpolation == Interpolation::Smooth && varying.centroid == centroid
            })
        };
        let mut taken = |wanted: bool, rf: u8| wanted.then(|| self.entered(rf)).transpose();
        let centre = taken(frag_coord || form.point_place || smooth(false), CENTRE_W)?;
        let centroid = taken(smooth(true), CENTROID_W)?;
        let depth = taken(frag_coord, RASTER_DEPTH)?;
        let place = if form.point_place {
            let mut axis = || {
                let into = self.temp()?;
                self.interpolated(into, Interpolation::Smooth, centre)
            };
            Some([axis()?, axis()?])
        } else {
            None
        };
        let mut stored = Vec::new();
        let words = |port: &Port| port.first..port.first.saturating_add(port.words);
        let located = |port: &&Port| matches!(port.carries, Carries::Located { .. });
        let mut loads = form.varyings.iter();
        for word in shader.inputs.iter().filter(located).flat_map(words) {
            let varying = loads.next().ok_or(Refusal::Malformed)?;
            let w = if varying.centroid { centroid } else { centre };
            self.vary(word, *varying, w, &mut stored)?;
        }
        Ok(Entered {
            centre,
            depth,
            place,
            stored,
        })
    }

    /// The next component, `varying`, into the private word `word`, or listed in
    /// `stored` where that is held in scratch or a half, which it is rounded to
    /// once every one is loaded.
    fn vary(
        &mut self,
        word: u32,
        varying: Varying,
        w: Option<Src>,
        stored: &mut Vec<(Held, Src, bool)>,
    ) -> Result<(), Refusal> {
        let how = varying.interpolation;
        let inputs = self.point.inputs();
        let held = narrow(inputs, varying.location, varying.component.into());
        let half = held == Some(Component::Float);
        match *self
            .survey
            .private
            .get(word as usize)
            .ok_or(Refusal::Malformed)?
        {
            Held::Temp(into) if !half => self.interpolated(into, how, w).map(drop),
            held => {
                let into = self.temp()?;
                let value = self.interpolated(into, how, w)?;
                push(stored, (held, value, half))
            }
        }
    }

    /// The next component of a varying interpolated as `how` says, by `w`
    /// where it varies with perspective, in the temporary `into`.
    fn interpolated(
        &mut self,
        into: u32,
        how: Interpolation,
        w: Option<Src>,
    ) -> Result<Src, Refusal> {
        self.temps
            .get_mut(into as usize)
            .ok_or(Refusal::Malformed)?
            .kept = Kept::File;
        let mut load = MInst::signal(Sig::Vary(how), Some(Loc::Temp(into)));
        if how == Interpolation::Smooth {
            load.a = Some(w.ok_or(Refusal::Malformed)?);
        }
        self.emit(load)?;
        Ok(Src::Loc(Loc::Temp(into)))
    }

    /// Each input a varying did not feed as it was loaded.
    pub(super) fn feed(
        &mut self,
        setting: &FragmentSetting,
        entered: Entered,
    ) -> Result<(), Refusal> {
        for (held, value, half) in entered.stored {
            let value = if half {
                self.rounded(Num::F16, value)?
            } else {
                value
            };
            self.give(held, value)?;
        }
        let zero = Src::Imm(imm(0)?);
        let one = Src::Imm(imm(1)?);
        let shader = self.shader;
        for port in &shader.inputs {
            let Carries::Fixed(which) = port.carries else {
                continue;
            };
            let mut values = ArrayVec::<Src, 4>::new();
            let mut value = |value| values.try_push(value).map_err(|_| Refusal::Malformed);
            match which {
                Fixed::FragCoord => {
                    value(self.add0(AddOp::FxCd)?)?;
                    value(self.add0(AddOp::FyCd)?)?;
                    value(entered.depth.ok_or(Refusal::Malformed)?)?;
                    value(self.recip(entered.centre.ok_or(Refusal::Malformed)?)?)?;
                }
                Fixed::FrontFacing => {
                    let back = self.add0(AddOp::Revf)?;
                    value(self.add(AddOp::Xor, back, one)?)?;
                }
                Fixed::SampleMask => {
                    let covered = self.coverage()?;
                    value(if setting.multisample {
                        covered
                    } else {
                        self.zero_test(covered)?;
                        self.pick(zero, one)?
                    })?;
                }
                Fixed::PointCoord => {
                    // No other primitive has a place, and the hardware counts
                    // a point's rows from its lower edge.
                    if let Some([across, up]) = entered.place {
                        value(across)?;
                        let height = self.f(1.0)?;
                        value(self.add(AddOp::FSub, height, up)?)?;
                    }
                }
                Fixed::SampleId | Fixed::SamplePosition => {
                    return Err(Refusal::Unsupported(Unsupported::PerSample))
                }
                Fixed::VertexIndex
                | Fixed::InstanceIndex
                | Fixed::Position
                | Fixed::PointSize
                | Fixed::FragDepth => return Err(Refusal::Malformed),
            }
            for (word, at) in (0..port.words as usize).zip(port.first..) {
                let held = *self
                    .survey
                    .private
                    .get(at as usize)
                    .ok_or(Refusal::Malformed)?;
                self.give(held, values.get(word).copied().unwrap_or(zero))?;
                if let (Fixed::FragCoord, Held::Temp(t), Some(placed)) =
                    (which, held, self.placed.get_mut(word))
                {
                    *placed = Some(t);
                }
            }
        }
        Ok(())
    }

    /// The running lanes discarded: covering nothing, so that neither the
    /// tile buffer nor a write to memory takes anything of them.
    pub(super) fn discard(&mut self) -> Result<(), Refusal> {
        let cond = if self.divergent {
            self.activity()?;
            Cond::IfA
        } else {
            Cond::Always
        };
        self.uncover(cond)
    }

    /// The same of the lanes `cond` holds in.
    pub(super) fn uncover(&mut self, cond: Cond) -> Result<(), Refusal> {
        let nothing = Some(Src::Imm(imm(0)?));
        let narrowed = MInst::alu(
            Op::Add(AddOp::SetMsf),
            Some(Loc::Magic(Magic::Nop)),
            nothing,
            None,
        );
        self.emit(MInst { cond, ..narrowed })
    }

    /// Each component's derivative across its lane's quad.
    pub(super) fn derivative(
        &mut self,
        op: Derivative,
        num: Num,
        count: u32,
        dst: Reg,
        a: Reg,
    ) -> Result<(), Refusal> {
        // The validator admits them of singles alone.
        if num != Num::F32 {
            return Err(Refusal::Malformed);
        }
        for c in 0..count {
            let x = self.src(a, c)?;
            let r = match op {
                Derivative::X => self.add1(AddOp::FDx, x)?,
                Derivative::Y => self.add1(AddOp::FDy, x)?,
                Derivative::Width => {
                    let magnitude = self.konst(MAGNITUDE)?;
                    let across = self.add1(AddOp::FDx, x)?;
                    let across = self.add(AddOp::And, across, magnitude)?;
                    let down = self.add1(AddOp::FDy, x)?;
                    let down = self.add(AddOp::And, down, magnitude)?;
                    self.add(AddOp::FAdd, across, down)?
                }
            };
            let d = Self::dst(dst, c)?;
            self.mov(d, r, false)?;
        }
        Ok(())
    }

    /// Each lane's coverage narrowed to the samples its own mask and its
    /// colour's alpha leave it, before anything tests them.
    fn narrow(&mut self, setting: &FragmentSetting) -> Result<(), Refusal> {
        let mask = self.left_fixed(Fixed::SampleMask)?.first().copied();
        let zero = Src::Imm(imm(0)?);
        let channel = u32::try_from(ALPHA).map_err(|_| Refusal::Malformed)?;
        let alpha = if setting.alpha_to_coverage {
            Some(self.left_at(0, channel)?.unwrap_or(zero))
        } else {
            None
        };
        if mask.is_none() && alpha.is_none() {
            return Ok(());
        }
        self.flush()?;
        // So many of the lowest samples as the alpha's share of them.
        let share = match alpha {
            Some(alpha) => {
                let alpha = self.widened(alpha, 0, channel)?;
                let samples = if setting.multisample { 4.0 } else { 1.0 };
                let count = self.norm_component(alpha, false, samples)?;
                let above = self.add(AddOp::Shl, Src::Imm(imm(-1)?), count)?;
                Some(self.add1(AddOp::Not, above)?)
            }
            None => None,
        };
        let kept = match (mask, share) {
            (Some(mask), Some(share)) => self.add(AddOp::And, mask, share)?,
            (kept, other) => kept.or(other).ok_or(Refusal::Malformed)?,
        };
        let covered = self.coverage()?;
        let narrowed = if setting.multisample {
            self.add(AddOp::And, covered, kept)?
        } else {
            // A pixel of one sample is covered as all four of the tile's.
            let first = Src::Imm(imm(1)?);
            self.flags(Op::Add(AddOp::And), kept, Some(first), Push::Z)?;
            self.pick(zero, covered)?
        };
        // Admission follows the coverage through registers alone.
        for value in [covered, narrowed] {
            if let Src::Loc(Loc::Temp(t)) = value {
                self.temps
                    .get_mut(t as usize)
                    .ok_or(Refusal::Malformed)?
                    .no_spill = true;
            }
        }
        self.emit(MInst::alu(
            Op::Add(AddOp::SetMsf),
            Some(Loc::Magic(Magic::Nop)),
            Some(narrowed),
            None,
        ))
    }

    /// The fragments' coverage narrowed, then, once the thread's last switch
    /// has let the tile buffer be reached, what they blend themselves read back
    /// and blended, and their depth and each colour target `setting` names
    /// written.
    pub(super) fn give_fragments(
        &mut self,
        setting: &FragmentSetting,
        form: &FragmentForm,
    ) -> Result<(), Refusal> {
        self.narrow(setting)?;
        let zero = Src::Imm(imm(0)?);
        let mut writes = ArrayVec::<(TileAccess, ArrayVec<Src, MAX_WRITTEN>), MAX_WRITES>::new();
        for access in setting.tile_accesses(form.tests) {
            let mut values = ArrayVec::new();
            match access {
                TileAccess::Read { .. } => continue,
                TileAccess::Depth { own: false } | TileAccess::Masked { .. } => {}
                TileAccess::Depth { own: true } => {
                    let depth = self.left_fixed(Fixed::FragDepth)?;
                    let depth = *depth.first().ok_or(Refusal::Malformed)?;
                    self.flush()?;
                    let depth = self.fminmax(zero, depth, true)?;
                    let one = self.f(1.0)?;
                    let depth = self.fminmax(depth, one, false)?;
                    values.try_push(depth).map_err(|_| Refusal::Malformed)?;
                }
                TileAccess::Colour { target, pixel, .. } => {
                    for channel in 0..u32::from(pixel.channels()) {
                        let value = self.left_at(target.into(), channel)?.unwrap_or(zero);
                        values.try_push(value).map_err(|_| Refusal::Malformed)?;
                    }
                }
            }
            writes
                .try_push((access, values))
                .map_err(|_| Refusal::Malformed)?;
        }
        self.flush()?;
        let mut blends = ArrayVec::<Blending, MAX_TARGETS>::new();
        for (write, values) in &mut writes {
            if let TileAccess::Colour { target, .. } = *write {
                for (channel, value) in (0u32..).zip(values.iter_mut()) {
                    *value = self.widened(*value, target.into(), channel)?;
                }
            }
            if let TileAccess::Colour {
                pixel: Pixel::Blended(own),
                ..
            } = write
            {
                let blending = self.blending(*own, values)?;
                blends.try_push(blending).map_err(|_| Refusal::Malformed)?;
            } else {
                self.keep_parts_late(*write, values)?;
            }
        }
        self.enter_last()?;
        let mut blends = blends.iter();
        for (write, values) in &mut writes {
            if let TileAccess::Colour {
                target,
                pixel: Pixel::Blended(_),
                by_sample,
            } = *write
            {
                let blending = blends.next().ok_or(Refusal::Malformed)?;
                *values = self.blended(blending, TileAccess::Read { target, by_sample })?;
                self.keep_parts_late(*write, values)?;
            }
        }
        for (write, values) in &writes {
            self.tile_write(*write, values)?;
        }
        Ok(())
    }

    /// `value`, component `component` of the output at `location`, as the tile
    /// buffer takes it: a half's single, and a 16-bit integer's word.
    fn widened(&mut self, value: Src, location: u32, component: u32) -> Result<Src, Refusal> {
        match narrow(self.point.outputs(), location, component) {
            Some(Component::Float) => self.single_of(Num::F16, value),
            Some(Component::Sint) => self.extend(value),
            Some(Component::Uint) | None => Ok(value),
        }
    }

    /// Each part of `values`, what `write` writes, held where the instruction
    /// writing it reads it.
    fn keep_parts_late(&mut self, write: TileAccess, values: &mut [Src]) -> Result<(), Refusal> {
        values
            .chunks_mut(write.part_words().into())
            .try_for_each(|part| self.keep_late(part))
    }

    /// `part`, what one instruction of the program's last segment writes of
    /// the tile, held where that instruction reads it: two different small
    /// immediates are more than it holds.
    fn keep_late(&mut self, part: &mut [Src]) -> Result<(), Refusal> {
        if let [Src::Imm(first), second] = part {
            if matches!(*second, Src::Imm(second) if second != *first) {
                let t = self.temp()?;
                self.mov(Loc::Temp(t), *second, false)?;
                *second = Src::Loc(Loc::Temp(t));
            }
        }
        for value in part {
            if let Src::Loc(Loc::Temp(t)) = *value {
                self.temps
                    .get_mut(t as usize)
                    .ok_or(Refusal::Malformed)?
                    .late = true;
            }
        }
        Ok(())
    }

    /// `values` written to the tile buffer as `write` says, its configuration
    /// given with the first where it is not the tile's own default.
    fn tile_write(&mut self, write: TileAccess, values: &[Src]) -> Result<(), Refusal> {
        let mut opening = opening(write);
        if values.is_empty() {
            // Whatever is written, the tile takes the primitive's own depth or
            // masks it: what takes no operand leaves the thread's end free to
            // come with it.
            let tile = Some(Loc::Magic(Magic::Tlbu));
            return self.emit(MInst {
                uniform: opening,
                ..MInst::alu(Op::Add(AddOp::Tidx), tile, None, None)
            });
        }
        for part in values.chunks(write.part_words().into()) {
            let tile = Some(Loc::Magic(if opening.is_some() {
                Magic::Tlbu
            } else {
                Magic::Tlb
            }));
            let mut inst = match *part {
                [low, high] => MInst::alu(Op::Add(AddOp::VfPack), tile, Some(low), Some(high)),
                [word] => MInst::alu(Op::Mul(MulOp::Mov), tile, Some(word), None),
                _ => return Err(Refusal::Malformed),
            };
            inst.uniform = opening.take();
            self.emit(inst)?;
        }
        Ok(())
    }
}

/// The most writes of the tile buffer a program makes: its depth's and each
/// colour target's.
const MAX_WRITES: usize = 1 + MAX_TARGETS;

/// The most values one of them writes: a colour's channels, or the words of
/// one it blended.
const MAX_WRITTEN: usize = MAX_BLENDED;

impl FragmentSetting {
    /// Whether a pipeline fixing it takes component `component` of the
    /// stage's output at `location`.
    fn takes(&self, location: u32, component: u32) -> bool {
        let written = self
            .targets
            .get(location as usize)
            .copied()
            .flatten()
            .is_some_and(|pixel: Pixel| component < u32::from(pixel.channels()));
        written || (self.alpha_to_coverage && location == 0 && component as usize == ALPHA)
    }
}
