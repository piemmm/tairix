//! What is built rather than grown: the tower, as triangles.

use alloc::vec::Vec;
use core::f64::consts::TAU;

use tairix_util::mathf::{byte, cos, fmax, real, signed_byte, sin, single, sqrt};
use tairix_util::space::{Frame, Pose, Vec3};

use crate::Refused;

/// A corner: where it is and how much of its colour is its own light; which way it faces,
/// and how rough its paint lies; and its colour.
#[derive(Copy, Clone, Debug)]
pub(crate) struct Corner {
    pub(crate) at: [f32; 4],
    pub(crate) facing: [i8; 4],
    pub(crate) colour: [u8; 4],
}

impl Corner {
    /// The bytes one takes.
    pub(crate) const BYTES: u32 = 24;

    pub(crate) fn bytes(&self) -> [u8; Self::BYTES as usize] {
        let mut bytes = [0; Self::BYTES as usize];
        let words = self.at.map(f32::to_le_bytes);
        let facing = self.facing.map(i8::to_le_bytes);
        let parts = words
            .as_flattened()
            .iter()
            .chain(facing.as_flattened())
            .chain(&self.colour);
        for (byte, &part) in bytes.iter_mut().zip(parts) {
            *byte = part;
        }
        bytes
    }
}

/// What a surface is painted: its colour, how much of it shines of itself, and how much of
/// the grain beneath shows.
#[derive(Copy, Clone, Debug)]
pub(crate) struct Paint {
    colour: Vec3,
    lit: f64,
    rough: f64,
}

impl Paint {
    /// `colour` and nothing else.
    pub(crate) const fn plain(colour: Vec3) -> Self {
        Self {
            colour,
            lit: 0.0,
            rough: 1.0,
        }
    }
}

const fn paint(red: f64, green: f64, blue: f64, rough: f64) -> Paint {
    Paint {
        colour: Vec3::new(red, green, blue),
        lit: 0.0,
        rough,
    }
}

const LIMEWASH: Paint = paint(0.70, 0.685, 0.645, 1.0);
const STONE: Paint = paint(0.46, 0.43, 0.38, 1.0);
const RED: Paint = paint(0.62, 0.105, 0.035, 0.25);
const RAIL: Paint = paint(0.42, 0.105, 0.055, 0.1);
const DECK: Paint = paint(0.40, 0.17, 0.10, 0.5);
const DOOR: Paint = paint(0.05, 0.13, 0.12, 0.4);
const IRON: Paint = paint(0.05, 0.05, 0.055, 0.1);
/// Panes by day are dark; by night the lamp behind them is what is seen.
const PANE: Paint = Paint {
    lit: 0.35,
    ..paint(0.10, 0.13, 0.15, 0.0)
};
/// A window someone sits behind.
const WINDOW: Paint = Paint {
    lit: 0.10,
    ..paint(0.05, 0.06, 0.07, 0.0)
};
const LENS: Paint = Paint {
    lit: 1.0,
    ..paint(0.55, 0.60, 0.52, 0.0)
};

/// Triangles being built.
#[derive(Debug, Default)]
pub(crate) struct Mesh {
    pub(crate) corners: Vec<Corner>,
    pub(crate) order: Vec<u32>,
}

impl Mesh {
    /// The number the next corner has.
    pub(crate) fn next(&self) -> Result<u32, Refused> {
        u32::try_from(self.corners.len()).map_err(|_| Refused::Shape)
    }

    /// Add a corner at `at` facing `facing`.
    pub(crate) fn corner(&mut self, at: Vec3, facing: Vec3, paint: &Paint) -> Result<u32, Refused> {
        let index = self.next()?;
        self.corners.try_reserve(1)?;
        let step = |of: f64| signed_byte(single(of));
        self.corners.push(Corner {
            at: [single(at.x), single(at.y), single(at.z), single(paint.lit)],
            facing: [
                step(facing.x),
                step(facing.y),
                step(facing.z),
                step(paint.rough),
            ],
            colour: [paint.colour.x, paint.colour.y, paint.colour.z, 1.0].map(byte),
        });
        Ok(index)
    }

    /// Add the triangle between three of them.
    pub(crate) fn triangle(&mut self, of: [u32; 3]) -> Result<(), Refused> {
        self.order.try_reserve(3)?;
        self.order.extend(of);
        Ok(())
    }

    /// The shape `outline`, radii and heights from its foot up, makes turned about the
    /// upright through `about`, cut into `sides`; each run of it a face of its own.
    fn turned(
        &mut self,
        about: Vec3,
        outline: &[(f64, f64)],
        (sides, paint): (u32, &Paint),
    ) -> Result<(), Refused> {
        for run in outline.windows(2) {
            let ((from, low), (to, high)) = (run[0], run[1]);
            // Square to the run, outward.
            let (out, up) = (high - low, from - to);
            let long = fmax(sqrt(out * out + up * up), 1e-9);
            let first = self.next()?;
            for side in 0..=sides {
                let angle = TAU * f64::from(side) / f64::from(sides);
                let (x, z) = (cos(angle), sin(angle));
                let facing = Vec3::new(x * out / long, up / long, z * out / long);
                let at = |far: f64, high: f64| about + Vec3::new(x * far, high, z * far);
                self.corner(at(from, low), facing, paint)?;
                self.corner(at(to, high), facing, paint)?;
            }
            for side in 0..sides {
                let at = first + 2 * side;
                self.triangle([at, at + 1, at + 2])?;
                self.triangle([at + 2, at + 1, at + 3])?;
            }
        }
        Ok(())
    }

    /// A box `half` as wide each way as it is, stood in `pose`.
    fn block(&mut self, pose: &Pose, half: Vec3, paint: &Paint) -> Result<(), Refused> {
        const FACES: [[f64; 3]; 6] = [
            [1.0, 0.0, 0.0],
            [-1.0, 0.0, 0.0],
            [0.0, 1.0, 0.0],
            [0.0, -1.0, 0.0],
            [0.0, 0.0, 1.0],
            [0.0, 0.0, -1.0],
        ];
        for [x, y, z] in FACES {
            let facing = Vec3::new(x, y, z);
            let (one, other) = (Vec3::new(y, z, x), Vec3::new(z, x, y));
            let place = |a: f64, b: f64| {
                let local = facing + one * a + other * b;
                pose.point_to_world(local * half)
            };
            let world = pose.frame.to_world(facing);
            let mut of = [0; 4];
            for (corner, (a, b)) in
                of.iter_mut()
                    .zip([(-1.0, -1.0), (1.0, -1.0), (1.0, 1.0), (-1.0, 1.0)])
            {
                *corner = self.corner(place(a, b), world, paint)?;
            }
            self.triangle([of[0], of[1], of[2]])?;
            self.triangle([of[0], of[2], of[3]])?;
        }
        Ok(())
    }

    /// A bar `thick` through from `from` to `to`.
    fn bar(&mut self, (from, to): (Vec3, Vec3), thick: f64, paint: &Paint) -> Result<(), Refused> {
        let way = to - from;
        let pose = Pose::new((from + to) * 0.5, Frame::around(way.normalized()));
        let half = Vec3::new(0.5 * thick, 0.5 * thick, 0.5 * way.length());
        self.block(&pose, half, paint)
    }

    /// A ring of bars about the upright through `about`.
    fn hoop(
        &mut self,
        about: Vec3,
        (far, thick): (f64, f64),
        (sides, paint): (u32, &Paint),
    ) -> Result<(), Refused> {
        let at = |side: u32| {
            let angle = TAU * f64::from(side) / f64::from(sides);
            about + Vec3::new(far * cos(angle), 0.0, far * sin(angle))
        };
        (0..sides).try_for_each(|side| self.bar((at(side), at(side + 1)), thick, paint))
    }
}

/// How high above the tower's foot its lamp burns.
pub const LAMP: f64 = 17.1;

/// The tower, its foot at `foot`: a stout white cone, a gallery round its lantern and a red
/// roof over it.
pub(crate) fn tower(foot: Vec3) -> Result<Mesh, Refused> {
    let mut mesh = Mesh::default();
    raise_wall(&mut mesh, foot)?;
    raise_lantern(&mut mesh, foot)?;
    raise_gallery(&mut mesh, foot)?;
    cut_openings(&mut mesh, foot)?;
    Ok(mesh)
}

/// The sides its wall and its roof are turned with.
const ROUND: u32 = 44;

/// How high the white wall stands.
const WALL: f64 = 13.2;

/// How far out the wall is `y` up it: drawn in a little more slowly as it rises.
fn wall(y: f64) -> f64 {
    let t = y / WALL;
    5.15 - 1.62 * t + 0.36 * t * t
}

/// Its foot, its wall, and the deck of the gallery.
fn raise_wall(mesh: &mut Mesh, foot: Vec3) -> Result<(), Refused> {
    let plinth = [(5.75, -1.5), (5.75, 0.35), (5.5, 0.5), (5.1, 0.5)];
    mesh.turned(foot, &plinth, (ROUND, &STONE))?;
    let mut outline = [(0.0, 0.0); 9];
    for (at, point) in outline.iter_mut().enumerate() {
        let y = 0.5 + (WALL - 0.5) * real(at) / 8.0;
        *point = (wall(y), y);
    }
    mesh.turned(foot, &outline, (ROUND, &LIMEWASH))?;
    let corbel = [(3.89, 13.2), (4.12, 13.3), (4.12, 13.5), (4.85, 13.85)];
    mesh.turned(foot, &corbel, (ROUND, &LIMEWASH))?;
    let deck = [(4.85, 13.85), (5.2, 13.85), (5.2, 14.12), (2.9, 14.14)];
    mesh.turned(foot, &deck, (ROUND, &DECK))
}

/// The lantern: a low wall, panes between bars about the lens, and a roof.
fn raise_lantern(mesh: &mut Mesh, foot: Vec3) -> Result<(), Refused> {
    const BARS: u32 = 12;
    let kerb = [
        (3.0, 14.12),
        (3.0, 15.1),
        (3.12, 15.1),
        (3.12, 15.28),
        (2.8, 15.28),
    ];
    mesh.turned(foot, &kerb, (ROUND, &LIMEWASH))?;
    mesh.turned(foot, &[(2.76, 15.28), (2.76, 19.1)], (24, &PANE))?;
    let lens = [
        (0.0, 15.5),
        (0.75, 15.75),
        (1.15, 16.6),
        (1.15, 17.6),
        (0.75, 18.45),
        (0.0, 18.7),
    ];
    mesh.turned(foot, &lens, (18, &LENS))?;
    for bar in 0..BARS {
        let angle = TAU * f64::from(bar) / f64::from(BARS);
        let (x, z) = (2.82 * cos(angle), 2.82 * sin(angle));
        let at = |high: f64| foot + Vec3::new(x, high, z);
        mesh.bar((at(15.28), at(19.1)), 0.11, &RAIL)?;
    }
    let middle = foot + Vec3::new(0.0, 17.2, 0.0);
    mesh.hoop(middle, (2.82, 0.08), (24, &RAIL))?;
    let roof = [
        (2.7, 19.1),
        (3.68, 19.0),
        (3.68, 19.24),
        (3.35, 19.45),
        (0.75, 21.85),
        (0.55, 22.05),
        (0.55, 22.4),
        (0.0, 22.45),
    ];
    mesh.turned(foot, &roof, (ROUND, &RED))?;
    let mut ball = [(0.0, 0.0); 7];
    for (at, point) in ball.iter_mut().enumerate() {
        let angle = core::f64::consts::PI * real(at) / 6.0;
        *point = (0.36 * sin(angle), 22.75 - 0.36 * cos(angle));
    }
    mesh.turned(foot, &ball, (14, &RED))?;
    mesh.turned(foot, &[(0.09, 23.0), (0.05, 24.2), (0.0, 24.9)], (6, &IRON))
}

/// The gallery's railing.
fn raise_gallery(mesh: &mut Mesh, foot: Vec3) -> Result<(), Refused> {
    const POSTS: u32 = 28;
    const OUT: f64 = 5.03;
    for post in 0..POSTS {
        let angle = TAU * f64::from(post) / f64::from(POSTS);
        let at = |high: f64| foot + Vec3::new(OUT * cos(angle), high, OUT * sin(angle));
        mesh.bar((at(14.1), at(15.3)), 0.075, &RAIL)?;
    }
    for (high, thick) in [(15.3, 0.10), (14.9, 0.05), (14.5, 0.05)] {
        let middle = foot + Vec3::new(0.0, high, 0.0);
        mesh.hoop(middle, (OUT, thick), (POSTS, &RAIL))?;
    }
    Ok(())
}

/// Windows up the stair, and the door where the road comes to it, two steps before it.
fn cut_openings(mesh: &mut Mesh, foot: Vec3) -> Result<(), Refused> {
    const DOORWAY: f64 = 0.42;
    for (angle, high) in [
        (1.30, 3.4),
        (1.86, 7.0),
        (1.22, 10.6),
        (4.4, 4.5),
        (3.3, 8.2),
        (5.3, 9.6),
        (0.1, 6.2),
    ] {
        let at = (high, wall(high));
        opening(mesh, (foot, angle), at, (0.36, 0.58), &WINDOW)?;
    }
    let at = (1.75, wall(1.75));
    opening(mesh, (foot, DOORWAY), at, (0.68, 1.25), &DOOR)?;
    let frame = Frame::about(Vec3::new(0.0, 1.0, 0.0), -DOORWAY);
    let out = Vec3::new(cos(DOORWAY), 0.0, sin(DOORWAY));
    for (far, high, wide) in [(6.1, 0.1, 1.6), (5.7, 0.32, 1.25)] {
        let at = foot + out * far + Vec3::new(0.0, high, 0.0);
        mesh.block(&Pose::new(at, frame), Vec3::new(0.45, 0.16, wide), &STONE)?;
    }
    Ok(())
}

/// An opening in the wall about `foot`, the way `angle` looks, `high` up where the wall is
/// `wall` out, `half` as wide and tall as it is, closed by `with`, a frame round it.
fn opening(
    mesh: &mut Mesh,
    (foot, angle): (Vec3, f64),
    (high, wall): (f64, f64),
    (half_wide, half_tall): (f64, f64),
    with: &Paint,
) -> Result<(), Refused> {
    let frame = Frame::about(Vec3::new(0.0, 1.0, 0.0), -angle);
    let out = Vec3::new(cos(angle), 0.0, sin(angle));
    let along = Vec3::new(-sin(angle), 0.0, cos(angle));
    // Out past the wall where it is widest behind the opening.
    let middle = foot + out * (wall + 0.085) + Vec3::new(0.0, high, 0.0);
    mesh.block(
        &Pose::new(middle, frame),
        Vec3::new(0.05, half_tall, half_wide),
        with,
    )?;
    let edge = 0.09;
    for side in [-1.0, 1.0] {
        let beside = middle + along * (side * (half_wide + edge)) + out * 0.03;
        mesh.block(
            &Pose::new(beside, frame),
            Vec3::new(0.09, half_tall + 2.0 * edge, edge),
            &STONE,
        )?;
        let over = middle + Vec3::new(0.0, side * (half_tall + edge), 0.0) + out * 0.03;
        mesh.block(
            &Pose::new(over, frame),
            Vec3::new(0.10, edge, half_wide + 2.0 * edge),
            &STONE,
        )?;
    }
    Ok(())
}

#[cfg(test)]
#[path = "solid_tests.rs"]
mod tests;
