//! The rig: a skeleton, the parts it carries, the sockets gear hangs on, and
//! the pass that turns a posture into painted strips.

use core::f64::consts::TAU;
use core::num::NonZeroU8;

use tairix_inline::ArrayVec;
use tairix_raster::mesh::{Depth, DepthPlane};
use tairix_raster::surface::SUBPIXEL;
use tairix_raster::Color;
use tairix_util::mathf;
use tairix_wintersun_net::value::Facing;

use crate::error::FigureError;
use crate::frame::{Basis, Body, Heading, Lens, Rotation};
use crate::joint::{Joint, JointId, MAX_JOINTS};
use crate::mesh::{self, Above, Ends, Far, Hoop, Ring, Stretch, BANDS, EDGES, MAX_RINGS, STRIP};
use crate::shadow::Light;
use crate::socket::{Mount, Socket};
use crate::tint::{Tint, Tints};

/// How many parts one rig is built from.
///
/// A bound on authored content, like the joint bound: the shipped rigs are
/// held to it at build time, and a figure that wants more parts is a
/// different figure rather than a bigger one. It is exactly the richest
/// figure the shipped humanoid builds, which that module asserts.
pub const MAX_PARTS: usize = 33;

/// How many equipment surfaces one figure carries at once.
pub const MAX_FITTED: usize = 8;

/// How many surfaces one placed figure amounts to.
pub const MAX_PLACED: usize = MAX_PARTS + MAX_FITTED;

const _: () = assert!(MAX_PLACED < u8::MAX as usize);

/// One surface of the figure's own body, carried by the joint it rides.
///
/// Its fields are private and every builder checks what it is given, so a
/// part that exists is one that can be drawn; whether it fits a skeleton is
/// [`Rig::new`]'s question.
#[derive(Copy, Clone, Debug, PartialEq)]
pub struct Part {
    joint: JointId,
    end: Option<JointId>,
    at: Body,
    rings: &'static [Ring],
    stretch: Stretch,
    tint: Tint,
    sort: Option<Body>,
    /// The part of its rig that ends where its first ring is, by its place there,
    /// counted from one; and whether another begins where its last is.
    above: Option<NonZeroU8>,
    below: bool,
}

impl Part {
    /// A part on `joint` at `at`, built from `rings` as authored and drawn in
    /// `tint`.
    ///
    /// The rings are borrowed rather than owned, because geometry is
    /// first-party code rather than input and a figure's whole buffer set has
    /// to fit the boot stack the cross-target verticals run on: rings held by
    /// value would more than double a `Rig`. A figure's build reaches them
    /// through a [`Stretch`] instead.
    ///
    /// # Errors
    ///
    /// As [`mesh::check`].
    pub fn new(
        joint: JointId,
        at: Body,
        rings: &'static [Ring],
        tint: Tint,
    ) -> Result<Self, FigureError> {
        mesh::check(rings)?;
        if !at.is_real() {
            return Err(FigureError::GeometryUnreal);
        }
        Ok(Self {
            joint,
            end: None,
            at,
            rings,
            stretch: Stretch::NONE,
            tint,
            sort: None,
            above: None,
            below: false,
        })
    }

    /// The same part with its far end carried by `end`.
    ///
    /// A thigh's lower rings ride the knee, so the surface bends through the
    /// joint instead of two rigid tubes meeting at an angle. `end` must be a
    /// direct child of the part's own joint, which is what lets a ring's
    /// position in the far joint's frame be derived rather than authored
    /// twice; [`Rig::new`] refuses anything else.
    #[must_use]
    pub fn spanning(mut self, end: JointId) -> Self {
        self.end = Some(end);
        self
    }

    /// The same part with its rings scaled by `stretch`.
    ///
    /// # Errors
    ///
    /// [`FigureError::GeometryUnreal`] for a stretch that is not real.
    pub fn stretched(mut self, stretch: Stretch) -> Result<Self, FigureError> {
        if !stretch.is_real() {
            return Err(FigureError::GeometryUnreal);
        }
        self.stretch = stretch;
        Ok(self)
    }

    /// The same part depth-sorted by `point`, stated where its ring centres
    /// are, rather than by the mean of its rings.
    ///
    /// For a surface layered over another at every heading — hair over a
    /// skull — the two share one point, so their depths are the same number
    /// and the authored order decides. Two means would tie only until the
    /// head tilted, and then break whichever way the tilt went. The point is
    /// carried by the part's own joint alone.
    ///
    /// # Errors
    ///
    /// [`FigureError::GeometryUnreal`] for a point that is not finite.
    pub fn sorted_at(mut self, point: Body) -> Result<Self, FigureError> {
        if !point.is_real() {
            return Err(FigureError::GeometryUnreal);
        }
        self.sort = Some(point);
        Ok(self)
    }

    /// The joint it rides.
    ///
    /// Naming the joint rather than a position is the whole of the
    /// joint-carries-mass rule: a shoulder cap and the arm that swings from
    /// it are the same joint's, so they cannot drift apart.
    #[must_use]
    pub const fn joint(&self) -> JointId {
        self.joint
    }

    /// The joint its far end is carried by, for a part that spans a bend.
    #[must_use]
    pub const fn end(&self) -> Option<JointId> {
        self.end
    }

    /// Where its own frame sits in its joint's.
    #[must_use]
    pub const fn at(&self) -> Body {
        self.at
    }

    /// The rings it is built from, as authored.
    #[must_use]
    pub const fn rings(&self) -> &'static [Ring] {
        self.rings
    }

    /// How the figure's build scales those rings.
    #[must_use]
    pub const fn stretch(&self) -> Stretch {
        self.stretch
    }

    /// The role its colour plays.
    #[must_use]
    pub const fn tint(&self) -> Tint {
        self.tint
    }

    /// How far it reaches from the joint it rides.
    #[must_use]
    pub fn reach(&self) -> f64 {
        let mut furthest = 0.0;
        for ring in self.rings {
            let ring = self.stretch.apply(*ring);
            furthest = mathf::fmax(furthest, self.at.plus(ring.at).length() + girth(ring));
        }
        furthest
    }
}

/// How near in units one part's first ring is to another's last where they meet: what
/// scaling the two apart by rounds to, and nothing anyone would author.
const MET: f64 = 1e-6;

/// Whether `part` begins at rest where `other` ends, on a skeleton of `joints`.
fn begins_at_end(joints: &[Joint], part: &Part, other: &Part) -> bool {
    let (Some(first), Some(last)) = (part.rings.first(), other.rings.last()) else {
        return false;
    };
    let begins = part.at.plus(part.stretch.point(first.at));
    let ends = other.at.plus(other.stretch.point(last.at));
    let ends = match other.end {
        Some(end) if end == part.joint && last.bind >= 1.0 => {
            let Some(held) = joints.get(end.index()) else {
                return false;
            };
            let from_it = ends.plus(held.at.scaled(-1.0));
            Basis::of(held.orientation).unapply(from_it)
        }
        None if other.joint == part.joint => ends,
        _ => return false,
    };
    ends.plus(begins.scaled(-1.0)).length() <= MET
}

/// How far a ring bulges from its own centre.
fn girth(ring: Ring) -> f64 {
    mathf::fmax(ring.wide, ring.deep)
}

/// One surface of a piece of equipment, hung on a socket.
///
/// Stated against a socket rather than a joint, so one helm fits every rig
/// that offers a head and no gear knows a skeleton.
#[derive(Copy, Clone, Debug, PartialEq)]
pub struct Fitted {
    /// The socket it hangs on.
    pub socket: Socket,
    /// Where it sits in that socket's frame.
    pub at: Body,
    /// The cross-sections it is built from.
    pub rings: &'static [Ring],
    /// Its tone before the light reaches it.
    pub color: Color,
    /// How far it leans from its socket's rest.
    pub turn: Rotation,
}

impl Fitted {
    /// A fitted surface on `socket` at `at`, resting as the socket does.
    ///
    /// # Errors
    ///
    /// As [`mesh::check`].
    pub fn new(
        socket: Socket,
        at: Body,
        rings: &'static [Ring],
        color: Color,
    ) -> Result<Self, FigureError> {
        mesh::check(rings)?;
        Ok(Self {
            socket,
            at,
            rings,
            color,
            turn: Rotation::REST,
        })
    }

    /// The same shape turned `turn` from its socket's own rest.
    ///
    /// What a sway layer writes: a cloak trails the turn by leaning against
    /// the socket rather than by the socket moving, so the rig's statement of
    /// where gear rests stays the rig's.
    #[must_use]
    pub const fn turned(mut self, turn: Rotation) -> Self {
        self.turn = turn;
        self
    }
}

/// A rigid frame: where something ended up and how it is turned.
///
/// One type for a resolved joint and for the figure's own root, because they
/// are the same thing at different depths — the root is the frame the
/// parentless joints hang in, so a whole-figure lift or tilt costs the resolve
/// nothing beyond the value it already inherits.
#[derive(Copy, Clone, Debug, PartialEq)]
pub struct Resolved {
    /// Where it sits in the frame it is held in.
    pub at: Body,
    /// How it is turned there.
    pub basis: Basis,
}

impl Resolved {
    /// The origin, unturned.
    pub const REST: Self = Self {
        at: Body::ORIGIN,
        basis: Basis::IDENTITY,
    };

    /// A root displaced by `offset` and tilted by `tilt`.
    ///
    /// The tilt pivots about the frame's origin, which for a figure's root is
    /// the ground point its feet rest on — so a figure leaning into a slope
    /// turns about its contact with it rather than swinging its feet through
    /// it. No limit binds it: a slope is the world's angle, not a joint's.
    ///
    /// # Errors
    ///
    /// [`FigureError::GeometryUnreal`] for an offset or an angle that is not
    /// finite.
    pub fn rooted(offset: Body, tilt: Rotation) -> Result<Self, FigureError> {
        if !offset.is_real() || !tilt.is_real() {
            return Err(FigureError::GeometryUnreal);
        }
        Ok(Self {
            at: offset,
            basis: Basis::of(tilt),
        })
    }
}

/// Every joint's resolved frame, for one posture in one root.
///
/// Held by the caller across frames like [`Placement`], so asking where a
/// figure's feet ended up costs no allocation.
#[derive(Clone, Debug)]
pub struct Frames {
    frames: [Resolved; MAX_JOINTS],
    len: usize,
}

impl Frames {
    /// Nothing resolved yet.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            frames: [Resolved::REST; MAX_JOINTS],
            len: 0,
        }
    }

    /// Where `joint` ended up, or `None` if the resolve did not cover it.
    #[must_use]
    pub fn get(&self, joint: JointId) -> Option<Resolved> {
        if joint.index() < self.len {
            Some(self.frames[joint.index()])
        } else {
            None
        }
    }
}

impl Default for Frames {
    fn default() -> Self {
        Self::new()
    }
}

/// A skeleton, its parts, the sockets it offers, and the colours it is
/// drawn in.
#[derive(Clone, Debug)]
pub struct Rig {
    joints: ArrayVec<Joint, MAX_JOINTS>,
    parts: ArrayVec<Part, MAX_PARTS>,
    mounts: [Option<Mount>; Socket::COUNT],
    tints: Tints,
    reach: f64,
}

impl Rig {
    /// Assemble and check a rig drawn in `tints`.
    ///
    /// Every refusal below is a rig that could only draw something nobody
    /// authored, so it is caught here rather than on a frame.
    ///
    /// # Errors
    ///
    /// [`FigureError::TooManyJoints`] / [`FigureError::TooManyParts`] beyond
    /// what a rig holds; [`FigureError::NoSuchParent`] and
    /// [`FigureError::ParentNotEarlier`] for a hierarchy that is not a
    /// parents-first forest; [`FigureError::NoSuchJoint`] for a part or mount
    /// naming a joint that does not exist; [`FigureError::DuplicateSocket`]
    /// for a second mount on one socket; [`FigureError::GeometryUnreal`] for
    /// a dimension that is not finite or a mount scale that is not positive;
    /// and the two that carry the visual rule —
    /// [`FigureError::BearingJointWithoutMass`] for a joint that bears a
    /// child but draws nothing itself, and
    /// [`FigureError::JointBeyondParentReach`] for a child whose origin lies
    /// outside everything its parent draws.
    pub fn new(
        joints: &[Joint],
        parts: &[Part],
        mounts: &[(Socket, Mount)],
        tints: Tints,
    ) -> Result<Self, FigureError> {
        let mut rig = Self {
            joints: ArrayVec::new(),
            parts: ArrayVec::new(),
            mounts: [None; Socket::COUNT],
            tints,
            reach: 0.0,
        };

        for (index, joint) in joints.iter().enumerate() {
            if !joint.at.is_real() || !joint.orientation.is_real() {
                return Err(FigureError::GeometryUnreal);
            }
            if let Some(parent) = joint.parent {
                if parent.index() >= joints.len() {
                    return Err(FigureError::NoSuchParent);
                }
                if parent.index() >= index {
                    return Err(FigureError::ParentNotEarlier);
                }
            }
            rig.joints
                .try_push(*joint)
                .map_err(|_| FigureError::TooManyJoints)?;
        }

        for part in parts {
            if part.joint.index() >= rig.joints.len() {
                return Err(FigureError::NoSuchJoint);
            }
            // A ring's position in the far joint's frame is derived from the
            // rest transform between the two, which only exists where the
            // far joint hangs directly from the near one.
            if let Some(end) = part.end {
                let child = rig
                    .joints
                    .get(end.index())
                    .ok_or(FigureError::NoSuchJoint)?;
                if child.parent != Some(part.joint) {
                    return Err(FigureError::LegNotAChain);
                }
            }
            // Of several that begin where one ends, the first is what it is cut and
            // cornered for, and the rest lie over it.
            let above = parts
                .iter()
                .position(|other| !core::ptr::eq(other, part) && begins_at_end(joints, part, other))
                .and_then(|at| NonZeroU8::new(u8::try_from(at + 1).ok()?))
                .filter(|above| rig.parts.iter().all(|held| held.above != Some(*above)));
            let below = parts
                .iter()
                .any(|other| !core::ptr::eq(other, part) && begins_at_end(joints, other, part));
            rig.parts
                .try_push(Part {
                    above,
                    below,
                    ..*part
                })
                .map_err(|_| FigureError::TooManyParts)?;
        }

        for (socket, mount) in mounts {
            if mount.joint.index() >= rig.joints.len() {
                return Err(FigureError::NoSuchJoint);
            }
            if !mount.at.is_real()
                || !mount.orientation.is_real()
                || !mount.scale.is_finite()
                || mount.scale <= 0.0
            {
                return Err(FigureError::GeometryUnreal);
            }
            let slot = &mut rig.mounts[socket.index()];
            if slot.is_some() {
                return Err(FigureError::DuplicateSocket);
            }
            *slot = Some(*mount);
        }

        rig.check_bearing_joints()?;
        rig.reach = rig.rest_reach();
        Ok(rig)
    }

    /// Its joints, parents first.
    #[must_use]
    pub fn joints(&self) -> &[Joint] {
        &self.joints
    }

    /// Its own parts, in the order a depth tie paints them.
    #[must_use]
    pub fn parts(&self) -> &[Part] {
        &self.parts
    }

    /// Where the rings of `part`, one of its own, end up in the frames `frames`
    /// holds: one part's at a time, a whole figure's being over ten kibibytes.
    ///
    /// # Errors
    ///
    /// [`FigureError::NoSuchJoint`] if the resolve did not cover the part's
    /// joints, and whatever the carry refuses.
    pub fn hoops(
        &self,
        part: &Part,
        frames: &Frames,
    ) -> Result<ArrayVec<Hoop, MAX_RINGS>, FigureError> {
        let frame = |joint| frames.get(joint).ok_or(FigureError::NoSuchJoint);
        let joint = |joint: JointId| {
            self.joints
                .get(joint.index())
                .ok_or(FigureError::NoSuchJoint)
        };
        let own = frame(part.joint)?;
        let met = part
            .above
            .and_then(|at| self.parts.get(usize::from(at.get()) - 1));
        let above = match met.and_then(|other| Some((other, other.rings.last()?))) {
            Some((other, ring)) => {
                let ring = other.stretch.apply(*ring);
                Some(Above {
                    basis: frame(other.joint)?.basis,
                    girth: (ring.wide, ring.deep),
                })
            }
            None => None,
        };
        let far = match part.end {
            Some(end) => {
                let (frame, held) = (frame(end)?, joint(end)?);
                Some(Far {
                    frame: (frame.at, frame.basis),
                    rest: (held.at, Basis::of(held.orientation)),
                })
            }
            None => None,
        };
        mesh::carry(
            part.rings,
            part.stretch,
            part.at,
            (own.at, own.basis),
            Ends {
                above,
                below: part.below,
                far,
            },
        )
    }

    /// Where it mounts `socket`, or `None` if it does not offer one.
    #[must_use]
    pub fn mount(&self, socket: Socket) -> Option<Mount> {
        self.mounts[socket.index()]
    }

    /// The colours it is drawn in.
    #[must_use]
    pub const fn tints(&self) -> Tints {
        self.tints
    }

    /// Draw it in `tints` from now on.
    ///
    /// Nothing else about the rig depends on its colours, so a palette edit
    /// costs this and not a rebuild.
    pub fn retint(&mut self, tints: Tints) {
        self.tints = tints;
    }

    /// The furthest any part reaches from the figure's ground point at rest,
    /// in the figure-local pixels the rig is authored in.
    ///
    /// Read off the rig rather than asserted about it, so a caller sizes the
    /// surface a figure must fit inside from the figure itself.
    #[must_use]
    pub fn reach(&self) -> f64 {
        self.reach
    }

    /// Every joint that bears a child carries a part of its own, and no
    /// child's origin lies outside everything its parent draws.
    ///
    /// The second test is one-sided on purpose: a part's reach is an outer
    /// bound, so exceeding it proves a gap while clearing it does not prove a
    /// seam. Proving the seam is a measurement over rendered pixels, which
    /// the art harness makes; this catches the limb that is nowhere near its
    /// socket, which is the defect that actually gets authored.
    fn check_bearing_joints(&self) -> Result<(), FigureError> {
        for joint in &self.joints {
            let Some(parent) = joint.parent else { continue };
            let mut covered: Option<f64> = None;
            for part in &self.parts {
                if part.joint == parent {
                    let bound = part.reach();
                    covered = Some(covered.map_or(bound, |best| mathf::fmax(best, bound)));
                }
            }
            let Some(covered) = covered else {
                return Err(FigureError::BearingJointWithoutMass);
            };
            if joint.at.length() > covered {
                return Err(FigureError::JointBeyondParentReach);
            }
        }
        Ok(())
    }

    /// The furthest a part's own extent reaches from the ground point, with
    /// every joint at rest.
    fn rest_reach(&self) -> f64 {
        let mut frames = Frames::new();
        let rest = [Rotation::REST; MAX_JOINTS];
        self.resolve(&rest[..self.joints.len()], Resolved::REST, &mut frames);
        let mut furthest = 0.0;
        for part in &self.parts {
            let frame = frames.frames[part.joint.index()];
            for ring in part.rings {
                let ring = part.stretch.apply(*ring);
                let at = frame.at.plus(frame.basis.apply(part.at.plus(ring.at)));
                furthest = mathf::fmax(furthest, at.length() + girth(ring));
            }
        }
        furthest
    }

    /// Resolve every joint's frame in one forward pass.
    ///
    /// A parent always precedes its child, so a parent's frame is already
    /// written when its child reads it. `rotations` comes only from a
    /// [`Posture`] built for this rig, so it is exactly as long as the joint
    /// table and the walk visits every joint.
    fn resolve(&self, rotations: &[Rotation], root: Resolved, out: &mut Frames) {
        for (index, (joint, rotation)) in self.joints.iter().zip(rotations).enumerate() {
            let carried = joint
                .parent
                .map_or(root, |parent| out.frames[parent.index()]);
            let local = Basis::of(joint.orientation).compose(Basis::of(*rotation));
            out.frames[index] = Resolved {
                at: carried.at.plus(carried.basis.apply(joint.at)),
                basis: carried.basis.compose(local),
            };
        }
        out.len = self.joints.len();
    }
}

/// A rig with every joint turned somewhere it is allowed to be.
///
/// Borrows its rig, so a posture can only ever be placed on the rig whose
/// limits admitted it — there is no pairing to get wrong and [`place`] has
/// no out-of-limit case to handle.
///
/// [`place`]: Self::place
#[derive(Copy, Clone, Debug)]
pub struct Posture<'a> {
    rig: &'a Rig,
    /// One slot per joint the rig *could* hold, so building a posture has no
    /// failure to report and the slots beyond the rig's own joints are simply
    /// never read.
    rotations: [Rotation; MAX_JOINTS],
}

impl<'a> Posture<'a> {
    /// `rig` with every joint at rest.
    #[must_use]
    pub const fn rest(rig: &'a Rig) -> Self {
        Self {
            rig,
            rotations: [Rotation::REST; MAX_JOINTS],
        }
    }

    /// The rig it poses.
    #[must_use]
    pub fn rig(&self) -> &'a Rig {
        self.rig
    }

    /// How far `joint` is turned, or `None` if the rig has no such joint.
    #[must_use]
    pub fn get(&self, joint: JointId) -> Option<Rotation> {
        if joint.index() < self.rig.joints.len() {
            Some(self.rotations[joint.index()])
        } else {
            None
        }
    }

    /// Turn `joint` to `rotation`.
    ///
    /// # Errors
    ///
    /// [`FigureError::NoSuchJoint`] if the rig has no such joint, and
    /// [`FigureError::RotationOutsideLimit`] if the rotation is outside what
    /// that joint documents — which is where an animation that would bend an
    /// elbow backwards fails, rather than on the frame that drew it.
    pub fn set(&mut self, joint: JointId, rotation: Rotation) -> Result<(), FigureError> {
        let held = self
            .rig
            .joints
            .get(joint.index())
            .ok_or(FigureError::NoSuchJoint)?;
        if !held.limits.holds(rotation) {
            return Err(FigureError::RotationOutsideLimit);
        }
        // A `JointId` cannot exceed `MAX_JOINTS`, which is this array's own
        // length, so the slot exists.
        self.rotations[joint.index()] = rotation;
        Ok(())
    }

    /// Resolve every joint's frame for this posture, hanging in `root`.
    ///
    /// What a layer that needs to know *where* the figure is reads — which
    /// foot is forward, how far a hand has reached — before deciding
    /// anything. Placing does the same resolve, so a caller that only paints
    /// never pays for this one.
    pub fn resolve(&self, root: Resolved, out: &mut Frames) {
        self.rig.resolve(&self.rotations, root, out);
    }

    /// Place the figure for a stance.
    ///
    /// `stance` carries the heading, the lens the figure is seen through, and
    /// the root transform a lift, a crouch or a slope tilt is expressed as.
    /// `fitted` is the equipment hung on its sockets.
    ///
    /// The result is sorted far-first, so painting it in order composites the
    /// figure correctly: a depth tie breaks on the rig's own part order, and
    /// equipment follows the body, so a piece of piping stays behind the flap
    /// it edges and a pauldron stays in front of the shoulder it covers.
    ///
    /// A figure reaching nearer than the camera can see is left with nothing
    /// placed: the eye is inside it, and a body cut open by the near plane is
    /// no view of it.
    ///
    /// # Errors
    ///
    /// [`FigureError::GeometryUnreal`] for a fitted dimension that is not
    /// finite, [`FigureError::NoSuchSocket`] for equipment naming a socket
    /// this rig does not offer, and [`FigureError::TooMuchEquipment`] for
    /// more gear than a figure carries. The stance's own values were checked
    /// where it was built.
    pub fn place(
        &self,
        stance: &Stance<'_>,
        fitted: &[Fitted],
        out: &mut Placement,
    ) -> Result<(), FigureError> {
        out.len = 0;
        // The rig's own parts are bounded by `MAX_PARTS` and the buffer is
        // their sum with `MAX_FITTED`, so this one check is what makes every
        // slot below exist.
        if fitted.len() > MAX_FITTED {
            return Err(FigureError::TooMuchEquipment);
        }

        self.rig
            .resolve(&self.rotations, stance.root, &mut out.frames);
        let light = stance.light.toward(stance.heading);

        let mut begins = [[0.0; 2]; MAX_PARTS];
        for (part, begins) in self.rig.parts.iter().zip(&mut begins) {
            let own = out.frames.frames[part.joint.index()];
            let hoops = self.rig.hoops(part, &out.frames)?;
            let sort = part.sort.map(|point| {
                let local = part.at.plus(part.stretch.point(point));
                own.at.plus(own.basis.apply(local))
            });
            let color = self.rig.tints.get(part.tint);
            let Some(shown) = out.push(stance, light, &hoops, color, sort)? else {
                out.len = 0;
                return Ok(());
            };
            *begins = shown;
        }
        for (below, part) in self.rig.parts.iter().enumerate() {
            if let Some(above) = part.above.map(|above| usize::from(above.get()) - 1) {
                out.join([above, below], [begins[above][1], begins[below][0]]);
            }
        }
        for piece in fitted {
            let mount = self
                .rig
                .mount(piece.socket)
                .ok_or(FigureError::NoSuchSocket)?;
            if !piece.at.is_real()
                || !piece.turn.is_real()
                || piece.rings.iter().any(|ring| !ring.is_real())
            {
                return Err(FigureError::GeometryUnreal);
            }
            let carried = out.frames.frames[mount.joint.index()];
            let frame = Resolved {
                at: carried.at.plus(carried.basis.apply(mount.at)),
                basis: carried
                    .basis
                    .compose(Basis::of(mount.orientation).compose(Basis::of(piece.turn))),
            };
            // Gear is authored for the reference figure, so the body it sits
            // on scales it — where it sits in the socket as well as its size.
            let hoops = mesh::carry(
                piece.rings,
                Stretch::uniform(mount.scale),
                piece.at.scaled(mount.scale),
                (frame.at, frame.basis),
                Ends::FREE,
            )?;
            if out
                .push(stance, light, &hoops, piece.color, None)?
                .is_none()
            {
                out.len = 0;
                return Ok(());
            }
        }

        out.sort();
        Ok(())
    }
}

/// Where a figure stands, and how its whole body is displaced there.
///
/// Gathers what turning a rig into surface pixels needs: the heading, the
/// lens, and the root transform. Validated once here, so placing has nothing
/// left to check about it.
#[derive(Copy, Clone, Debug, PartialEq)]
pub struct Stance<'a> {
    heading: Heading,
    lens: Lens<'a>,
    root: Resolved,
    light: Light,
}

impl<'a> Stance<'a> {
    /// A figure facing `facing`, seen through `lens`, under `light`.
    ///
    /// The light is the scene's, and is here because a surface cannot be
    /// shaded without it and a figure turning under a fixed light is what
    /// makes it read as solid. The root starts at rest; [`Self::rooted`]
    /// displaces it.
    ///
    /// # Errors
    ///
    /// As [`Lens::check`].
    pub fn new(facing: Facing, lens: Lens<'a>, light: Light) -> Result<Self, FigureError> {
        lens.check()?;
        Ok(Self {
            heading: Heading::of(facing),
            lens,
            root: Resolved::REST,
            light,
        })
    }

    /// The same stance with the whole figure displaced and tilted by `root`.
    #[must_use]
    pub const fn rooted(mut self, root: Resolved) -> Self {
        self.root = root;
        self
    }
}

/// A surface coordinate in the scan converter's own sub-pixel units.
///
/// Saturating rather than wrapping: a figure placed far off the surface
/// must stay off it, and a wrapped coordinate would fold it back across the
/// canvas.
fn subpixel(point: (f64, f64)) -> (i32, i32) {
    let snap = |value: f64| {
        let scaled = value * f64::from(SUBPIXEL);
        if scaled <= f64::from(i32::MIN) {
            i32::MIN
        } else if scaled >= f64::from(i32::MAX) {
            i32::MAX
        } else {
            mathf::round_i32(scaled)
        }
    };
    (snap(point.0), snap(point.1))
}

/// One placed surface and the keys it sorts on.
#[derive(Copy, Clone, Debug)]
struct Entry {
    depth: f64,
    order: u16,
    rings: u8,
    /// Where each shaded strip's boundaries cross each ring, strip-major —
    /// so one strip's two sides are two contiguous runs and a caller needs
    /// no gather to fill it.
    ///
    /// In the scan converter's own sub-pixel units, which is both what the
    /// painter hands it and half the memory a pair of reals would take. A
    /// figure's buffer has to sit on a boot stack, and the finer placement
    /// a real would carry is below what any fill can distinguish.
    edge: [[(i32, i32); MAX_RINGS]; EDGES],
    /// What each strip is filled with, light already applied.
    tone: [Color; BANDS],
    /// Each strip's reciprocal depth across the screen.
    plane: [DepthPlane; BANDS],
    /// What it meets at its first ring, and at its last.
    meets: [Option<Meet>; 2],
}

/// The surface that shares a ring with another, as that has it.
#[derive(Copy, Clone, Debug)]
struct Meet {
    /// Its place among the placed ones, counted from one.
    other: NonZeroU8,
    /// How many strips further round the ring the one beginning there shows its own half
    /// from than the one ending there, a part of one left out.
    past: i8,
}

impl Entry {
    /// The value an unused slot holds.
    const BLANK: Self = Self {
        depth: 0.0,
        order: 0,
        rings: 0,
        edge: [[(0, 0); MAX_RINGS]; EDGES],
        tone: [Color::rgb(0, 0, 0); BANDS],
        plane: [DepthPlane::flat(Depth::NEAREST); BANDS],
        meets: [None; 2],
    };
}

/// One shaded strip down a placed surface, ready to fill.
#[derive(Copy, Clone, Debug, PartialEq)]
pub struct Strip<'a> {
    /// Which surface it belongs to, by the order the rig authored them.
    ///
    /// The identity a caller sorts, names or folds a surface by, which the
    /// depth order deliberately does not preserve.
    pub surface: u16,
    /// Its tone, with the light already in it.
    pub color: Color,
    /// The points down one boundary, in the scan converter's sub-pixel
    /// units.
    pub near: &'a [(i32, i32)],
    /// The points down the other, which the fill walks back along.
    pub far: &'a [(i32, i32)],
    /// The corner across its first ring, and across its last, where a surface that meets
    /// it there has one between its own: the two run along the ring they share by the same
    /// points, so nothing shows between them.
    pub corners: [Option<(i32, i32)>; 2],
    /// Its reciprocal depth across the screen, fitted to its own points: what
    /// a scene's depth buffer hides it behind.
    pub plane: DepthPlane,
}

/// The visible side of one placed surface: its strips lie beside one another from one
/// edge of its outline to the other, each sharing a boundary with the next.
#[derive(Copy, Clone, Debug)]
pub struct Side<'a> {
    /// Every placed surface, and its own place among them.
    placed: &'a [Entry],
    at: usize,
}

impl<'a> Side<'a> {
    fn entry(self) -> &'a Entry {
        &self.placed[self.at]
    }

    /// The side `meet` is with.
    fn met(self, meet: Meet) -> Side<'a> {
        Side {
            at: usize::from(meet.other.get()) - 1,
            ..self
        }
    }

    /// The points down boundary `edge` of its [`EDGES`], in the scan converter's
    /// sub-pixel units.
    #[must_use]
    pub fn boundary(self, edge: usize) -> &'a [(i32, i32)] {
        let entry = self.entry();
        &entry.edge[edge][..usize::from(entry.rings)]
    }

    /// Strip `band` of its [`BANDS`], between boundary `band` and the next.
    #[must_use]
    pub fn strip(self, band: usize) -> Strip<'a> {
        let entry = self.entry();
        Strip {
            surface: entry.order,
            color: entry.tone[band],
            near: self.boundary(band),
            far: self.boundary(band + 1),
            corners: [0, 1].map(|end| self.corner(end, band)),
            plane: entry.plane[band],
        }
    }

    /// The corner strip `band` has across its first ring, or across its last for an `end`
    /// of one: that of the surface it meets there which lies between its own two.
    fn corner(self, end: usize, band: usize) -> Option<(i32, i32)> {
        let meet = self.entry().meets[end]?;
        let past = i32::from(meet.past);
        let edge = i32::try_from(band).ok()? + if end == 0 { past + 1 } else { -past };
        let edge = usize::try_from(edge).ok().filter(|&edge| edge < EDGES)?;
        let corner = self.met(meet).end(1 - end, edge);
        let own = [band, band + 1].map(|edge| self.end(end, edge));
        (!own.contains(&corner)).then_some(corner)
    }

    /// The points across its first ring, or across its last for an `end` of one, from one
    /// edge of its outline to the other.
    pub(crate) fn across(self, end: usize) -> impl DoubleEndedIterator<Item = (i32, i32)> + 'a {
        (0..EDGES).flat_map(move |edge| {
            let corner = (edge < BANDS).then(|| self.corner(end, edge)).flatten();
            [Some(self.end(end, edge)), corner].into_iter().flatten()
        })
    }

    /// Where boundary `edge` crosses its first ring, or its last for an `end` of one.
    fn end(self, end: usize, edge: usize) -> (i32, i32) {
        let entry = self.entry();
        entry.edge[edge][end * usize::from(entry.rings).saturating_sub(1)]
    }

    /// Its every strip, as they lie.
    pub fn strips(self) -> impl Iterator<Item = Strip<'a>> {
        (0..BANDS).map(move |band| self.strip(band))
    }

    /// Its depth as a whole, at none of its corners nearer than a strip there: what is laid
    /// beneath them all is hidden wherever one of them is.
    #[must_use]
    pub fn beneath(self) -> DepthPlane {
        let mean = DepthPlane::mean(self.entry().plane);
        let mut nearer = 0.0;
        for strip in self.strips() {
            for &(x, y) in strip.near.iter().chain(strip.far) {
                let [x, y] = [x, y].map(|at| f64::from(at) / f64::from(SUBPIXEL));
                nearer = mathf::fmax(nearer, mean.over(x, y) - strip.plane.over(x, y));
            }
        }
        mean.behind(nearer)
    }

    /// The surfaces painted after it that meet it, each with which of its ends they do at:
    /// nought for its first ring and one for its last.
    pub fn meets(self) -> impl Iterator<Item = (Side<'a>, usize)> {
        let meets = (0..).zip(self.entry().meets);
        meets.filter_map(move |(end, meet)| {
            let other = self.met(meet?);
            (other.at > self.at).then_some((other, end))
        })
    }
}

/// The box `points` lie inside, as `(left, top, right, bottom)` inclusive, or `None` for
/// none.
pub(crate) fn bounds(points: impl IntoIterator<Item = (i32, i32)>) -> Option<(i32, i32, i32, i32)> {
    let boxes = points.into_iter().map(|(x, y)| (x, y, x, y));
    boxes.reduce(|held, at| {
        (
            held.0.min(at.0),
            held.1.min(at.1),
            held.2.max(at.2),
            held.3.max(at.3),
        )
    })
}

/// The buffers a figure is placed and sorted through.
///
/// Held by the caller across frames: a figure amounts to at most
/// [`MAX_PLACED`] surfaces over [`MAX_JOINTS`] frames, both bounded, so
/// drawing one costs no allocation however many figures a scene holds — and
/// the slots are written rather than grown, so there is no capacity to run
/// out of once the figure is known to fit.
#[derive(Clone, Debug)]
pub struct Placement {
    entries: [Entry; MAX_PLACED],
    len: usize,
    frames: Frames,
}

impl Placement {
    /// Empty buffers.
    #[must_use]
    #[allow(
        clippy::large_stack_arrays,
        reason = "the buffer is the caller's, held across frames, and this \
                  crate links no allocator to put it anywhere else. At about \
                  eighteen kibibytes it sits inside the boot stack of every \
                  target this runs on, and the alternative the lint suggests \
                  is the heap the figure path exists to avoid"
    )]
    pub const fn new() -> Self {
        Self {
            entries: [Entry::BLANK; MAX_PLACED],
            len: 0,
            frames: Frames::new(),
        }
    }

    /// How many surfaces the figure amounts to.
    #[must_use]
    pub const fn len(&self) -> usize {
        self.len
    }

    /// Whether nothing has been placed.
    #[must_use]
    pub const fn is_empty(&self) -> bool {
        self.len == 0
    }

    /// Every placed surface's visible side, far-first: the order is the contract,
    /// composing the figure as it is drawn.
    pub fn sides(&self) -> impl Iterator<Item = Side<'_>> + '_ {
        let placed = &self.entries[..self.len];
        (0..placed.len()).map(move |at| Side { placed, at })
    }

    /// Every shaded strip of every surface, far-first.
    ///
    /// A strip's own two boundaries never cross, so nothing inside one surface
    /// needs sorting.
    pub fn strips(&self) -> impl Iterator<Item = Strip<'_>> + '_ {
        self.sides().flat_map(Side::strips)
    }

    /// The box every strip lies inside, in the scan converter's sub-pixel
    /// units, as `(left, top, right, bottom)` inclusive — or `None` when
    /// nothing is placed.
    ///
    /// What a scene sorts a figure into the pieces of a frame by, so a piece
    /// draws only the figures that can reach it.
    #[must_use]
    pub fn extent(&self) -> Option<(i32, i32, i32, i32)> {
        bounds(self.sides().flat_map(|side| {
            let boundaries = (0..EDGES).flat_map(move |edge| side.boundary(edge));
            boundaries.copied()
        }))
    }

    /// Take one surface's carried rings, `hoops`, through to the screen and
    /// store its strips in shades of `color`, sorted by the point `sort` or by
    /// its rings' mean: answering how far round its first ring and its last the
    /// half it shows begins. `None` is a surface reaching nearer than the
    /// camera sees, and stores nothing.
    ///
    /// The caller has already checked the whole figure fits, so the slot
    /// exists.
    fn push(
        &mut self,
        stance: &Stance<'_>,
        light: Body,
        hoops: &[Hoop],
        color: Color,
        sort: Option<Body>,
    ) -> Result<Option<[f64; 2]>, FigureError> {
        let Some(middle) = hoops.get(hoops.len() / 2) else {
            return Ok(Some([0.0; 2]));
        };
        let (lens, heading) = (stance.lens, stance.heading);

        let slot = &mut self.entries[self.len];
        slot.rings = u8::try_from(hoops.len()).map_err(|_| FigureError::TooManyParts)?;
        let mut key = 0.0;
        let mut landed: Landed = [[(0.0, 0.0, 0.0); MAX_RINGS]; EDGES];
        let mut begins = [0.0; 2];
        for (index, hoop) in hoops.iter().enumerate() {
            let start = mesh::near(*hoop, lens.toward(heading, hoop.at));
            if index == 0 {
                begins[0] = start;
            }
            begins[1] = start;
            let Some(centre) = lens.land(heading, hoop.at) else {
                return Ok(None);
            };
            key += centre.key;
            for (edge, row) in slot.edge.iter_mut().enumerate() {
                // Bounded by `EDGES`, far below the mantissa's own range.
                #[allow(clippy::cast_precision_loss, reason = "bounded by EDGES")]
                let step = edge as f64;
                let (point, _) = hoop.surface(start + STRIP * step);
                let Some(at) = lens.land(heading, point) else {
                    return Ok(None);
                };
                row[index] = subpixel((at.x, at.y));
                landed[edge][index] = (at.x, at.y, at.depth);
            }
        }

        // The tone is taken once per strip, at the middle ring, because a
        // strip is filled flat: reading it per ring would cost more and
        // change nothing that reaches the surface.
        let start = mesh::near(*middle, lens.toward(heading, middle.at));
        for (band, tone) in slot.tone.iter_mut().enumerate() {
            // Bounded by `BANDS`, far below the mantissa's own range.
            #[allow(clippy::cast_precision_loss, reason = "bounded by BANDS")]
            let step = band as f64 + 0.5;
            let (_, normal) = middle.surface(start + STRIP * step);
            *tone = mesh::shaded(color, mesh::level(normal, light));
        }

        let rings = hoops.len();
        for (band, plane) in slot.plane.iter_mut().enumerate() {
            *plane = match lens {
                Lens::Oblique { .. } => DepthPlane::flat(Depth::NEAREST),
                Lens::Perspective { .. } => fit(landed[band][..rings]
                    .iter()
                    .chain(&landed[band + 1][..rings])),
            };
        }

        slot.depth = if let Some(point) = sort {
            let Some(at) = lens.land(heading, point) else {
                return Ok(None);
            };
            at.key
        } else {
            // Bounded by `MAX_RINGS`, and a part with no rings returned above.
            #[allow(clippy::cast_precision_loss, reason = "bounded by MAX_RINGS")]
            let count = rings as f64;
            key / count
        };
        slot.meets = [None; 2];
        // The order is the tie-break that keeps a caller's paint order
        // identical from frame to frame.
        #[allow(
            clippy::cast_possible_truncation,
            reason = "MAX_PLACED is asserted to fit u16 and bounds this index"
        )]
        let order = self.len as u16;
        slot.order = order;
        self.len += 1;
        Ok(Some(begins))
    }

    /// Have the `above`th surface pushed end where the `below`th begins, each showing its
    /// own half of the ring they share, from `turned` round it on: what has either take the
    /// other's corners there, and the two leave no sliver between them.
    fn join(&mut self, [above, below]: [usize; 2], turned: [f64; 2]) {
        let apart = turned[1] - turned[0];
        let apart = apart - TAU * mathf::floor(apart / TAU + 0.5);
        let past = i8::try_from(mathf::round_i32(mathf::floor(apart / STRIP)));
        for (at, end, other) in [(above, 1, below), (below, 0, above)] {
            let other = u8::try_from(other + 1).ok().and_then(NonZeroU8::new);
            if let (Some(entry), Some(other), Ok(past)) = (self.entries.get_mut(at), other, past) {
                entry.meets[end] = Some(Meet { other, past });
            }
        }
    }

    /// Order the entries far-first.
    fn sort(&mut self) {
        // `total_cmp` orders every float, so no comparison is indeterminate,
        // and the order breaks a tie so two surfaces at one depth paint as
        // they were authored. The order is unique, so this total comparator
        // leaves an unstable sort with nothing to be unstable about.
        self.entries[..self.len].sort_unstable_by(|a, b| {
            a.depth
                .total_cmp(&b.depth)
                .then_with(|| a.order.cmp(&b.order))
        });
        // What a surface meets has moved with the rest.
        let mut moved = [NonZeroU8::MIN; MAX_PLACED];
        let entries = &mut self.entries[..self.len];
        for (to, entry) in (1..).filter_map(NonZeroU8::new).zip(&*entries) {
            moved[usize::from(entry.order)] = to;
        }
        for meet in entries
            .iter_mut()
            .flat_map(|entry| &mut entry.meets)
            .flatten()
        {
            meet.other = moved[usize::from(meet.other.get()) - 1];
        }
    }
}

impl Default for Placement {
    fn default() -> Self {
        Self::new()
    }
}

/// Boundaries' points on the screen, each `(x, y, depth)`.
type Landed = [[(f64, f64, f64); MAX_RINGS]; EDGES];

/// How lopsided a strip's points may spread before they are taken to lie on
/// a line: below this share of an even spread, the across-the-line slope is
/// rounding, not geometry.
const FLAT_SPREAD: f64 = 1e-6;

/// The reciprocal-depth plane best fitting `points`, each `(x, y, depth)` in
/// surface pixels: least squares about their mean, so a strip bent through a
/// joint is held to its own points as closely as one plane can hold it.
fn fit<'p>(points: impl Iterator<Item = &'p (f64, f64, f64)> + Clone) -> DepthPlane {
    let (mut count, mut sx, mut sy, mut sq) = (0.0, 0.0, 0.0, 0.0);
    for &(x, y, q) in points.clone() {
        count += 1.0;
        sx += x;
        sy += y;
        sq += q;
    }
    if count == 0.0 {
        return DepthPlane::flat(Depth::NEAREST);
    }
    let (mx, my, mq) = (sx / count, sy / count, sq / count);
    let (mut xx, mut xy, mut yy, mut xq, mut yq) = (0.0, 0.0, 0.0, 0.0, 0.0);
    for &(x, y, q) in points {
        let (dx, dy, dq) = (x - mx, y - my, q - mq);
        xx += dx * dx;
        xy += dx * dy;
        yy += dy * dy;
        xq += dx * dq;
        yq += dy * dq;
    }
    let (det, spread) = (xx * yy - xy * xy, xx + yy);
    let (across, down) = if det > spread * spread * FLAT_SPREAD {
        ((xq * yy - yq * xy) / det, (yq * xx - xq * xy) / det)
    } else if spread > 0.0 {
        // Points on a line: the slope along it, and none across.
        (xq / spread, yq / spread)
    } else {
        (0.0, 0.0)
    };
    DepthPlane::through([
        (mx, my, mq),
        (mx + 1.0, my, mq + across),
        (mx, my + 1.0, mq + down),
    ])
    .unwrap_or(DepthPlane::flat(Depth::NEAREST))
}

#[cfg(test)]
#[path = "rig/tests.rs"]
mod tests;
