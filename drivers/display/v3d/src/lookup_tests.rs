use super::Coordinate::{Dref, Offsets, B, I, R, T};
use super::{Coordinate, Issue, Lookup, Registers, Shape, Third};
use crate::qpu::Magic;
use crate::texture::{LOOKUP_OP, P2_AUTOLOD_OFF, P2_COMPONENT, P2_GATHER, P2_LEVEL_QUERY, P2_OP};

fn given(registers: &[Coordinate]) -> Registers {
    let none = Registers::default();
    registers.iter().fold(none, |given, &register| {
        given.with(register).expect("given once")
    })
}

/// A sample issued as `issue` of what it is `given`, its four words singles.
fn sample(issue: Issue, registers: &[Coordinate]) -> Lookup {
    Lookup {
        issue,
        given: given(registers),
        writes: false,
        returned: 0b1111,
        halves: false,
        quads: true,
        sampler: true,
        third: Third::default(),
    }
}

fn fetch(registers: &[Coordinate]) -> Lookup {
    Lookup {
        quads: false,
        sampler: false,
        ..sample(Issue::Fetch, registers)
    }
}

fn write(registers: &[Coordinate]) -> Lookup {
    Lookup {
        writes: true,
        returned: 0,
        ..fetch(registers)
    }
}

fn asking(of: Lookup, third: Third) -> Lookup {
    Lookup { third, ..of }
}

const LEVEL: Third = Third {
    level_off: false,
    gathers: None,
    query: true,
    offsets: [0; 3],
};
const GATHERS: Third = Third {
    level_off: true,
    gathers: Some(0),
    query: false,
    offsets: [0; 3],
};
const MOVED: Third = Third {
    level_off: false,
    gathers: None,
    query: false,
    offsets: [1, 0, 0],
};

/// Every lookup the compiler makes is known by the shape of what it reads.
#[test]
fn a_lookup_the_compiler_makes_is_known_by_its_shape() {
    let halves = |of| Lookup {
        returned: 0b11,
        halves: true,
        ..of
    };
    let apart = |of| Lookup { quads: false, ..of };
    let two = |of| Lookup {
        returned: 0b11,
        ..of
    };
    for (lookup, shape) in [
        (sample(Issue::Regular, &[]), Shape::Row),
        (sample(Issue::Regular, &[T]), Shape::Plane),
        (sample(Issue::Regular, &[T, I, B]), Shape::Plane),
        (sample(Issue::Regular, &[T, R]), Shape::Volume),
        (sample(Issue::Cube, &[T, R, I]), Shape::Cube),
        (halves(sample(Issue::Regular, &[T, Dref])), Shape::Plane),
        (apart(sample(Issue::Level, &[T, B])), Shape::Plane),
        (sample(Issue::Level, &[T, B, Offsets]), Shape::Plane),
        (apart(sample(Issue::Cube, &[T, R, B])), Shape::Cube),
        (
            two(asking(sample(Issue::Regular, &[T]), LEVEL)),
            Shape::Plane,
        ),
        (
            asking(sample(Issue::Regular, &[T, I]), GATHERS),
            Shape::Plane,
        ),
        (asking(sample(Issue::Cube, &[T, R]), GATHERS), Shape::Cube),
        (asking(sample(Issue::Regular, &[T]), MOVED), Shape::Plane),
        (fetch(&[]), Shape::Row),
        (halves(fetch(&[T, I, B])), Shape::Plane),
        (fetch(&[T, R]), Shape::Volume),
        (write(&[T, I]), Shape::Plane),
    ] {
        let lookup = if lookup.issue == Issue::Cube && lookup.given.has(B) {
            // A level given is one not found.
            asking(
                lookup,
                Third {
                    level_off: true,
                    ..Third::default()
                },
            )
        } else {
            lookup
        };
        assert_eq!(lookup.shape(), Some(shape), "{lookup:?}");
    }
}

/// What no lookup is known by makes it unknown: a coordinate without the one before it, a
/// level wanted twice or by nothing, a word returned that is not there.
#[test]
fn a_lookup_no_reading_describes_has_no_shape() {
    let plane = sample(Issue::Regular, &[T]);
    let off = Third {
        level_off: true,
        ..Third::default()
    };
    for lookup in [
        sample(Issue::Regular, &[R]),
        sample(Issue::Cube, &[T]),
        sample(Issue::Regular, &[T, R, I]),
        Lookup {
            quads: false,
            ..plane
        },
        Lookup {
            sampler: false,
            ..plane
        },
        Lookup {
            returned: 0,
            ..plane
        },
        Lookup {
            halves: true,
            ..plane
        },
        asking(plane, off),
        asking(plane, LEVEL),
        asking(sample(Issue::Regular, &[T, B]), Third { ..LEVEL }),
        asking(sample(Issue::Regular, &[T, B]), GATHERS),
        asking(sample(Issue::Regular, &[T, R]), GATHERS),
        asking(sample(Issue::Regular, &[T, Offsets]), MOVED),
        asking(sample(Issue::Cube, &[T, R]), MOVED),
        sample(Issue::Cube, &[T, R, Offsets]),
        sample(Issue::Level, &[T]),
        asking(sample(Issue::Level, &[T, B]), GATHERS),
        asking(fetch(&[T]), LEVEL),
        asking(fetch(&[T]), off),
        fetch(&[T, Dref]),
        Lookup {
            sampler: true,
            ..fetch(&[T])
        },
        write(&[T, B]),
        write(&[T, Offsets]),
        Lookup {
            returned: 1,
            ..write(&[T])
        },
        Lookup {
            writes: true,
            returned: 0,
            ..plane
        },
    ] {
        assert_eq!(lookup.shape(), None, "{lookup:?}");
    }
}

/// A lookup's third word is read as what it asks, or refused for a bit no lookup is known by.
#[test]
fn a_third_word_is_what_it_asks_or_nothing() {
    let lookup = P2_OP.put(LOOKUP_OP);
    assert_eq!(Third::of(lookup), Some(Third::default()));
    let second = lookup | P2_GATHER.put(1) | P2_COMPONENT.put(2) | P2_AUTOLOD_OFF.put(1);
    let gathers = Third {
        gathers: Some(2),
        ..GATHERS
    };
    assert_eq!(Third::of(second), Some(gathers));
    assert_eq!(Third::of(lookup | P2_LEVEL_QUERY.put(1)), Some(LEVEL));
    for word in [
        0,
        P2_OP.put(LOOKUP_OP - 1),
        lookup | 1,
        lookup | P2_COMPONENT.put(2),
        lookup | 1 << 31,
    ] {
        assert_eq!(Third::of(word), None, "{word:#x}");
    }
}

/// Each of the TMU's addresses a lookup is written to is a coordinate's or issues it, and a
/// register is given once.
#[test]
fn a_lookup_s_registers_are_each_given_once() {
    let coordinates = [
        Magic::Tmut,
        Magic::Tmur,
        Magic::Tmui,
        Magic::Tmub,
        Magic::Tmudref,
        Magic::Tmuoff,
    ];
    let issues = [Magic::Tmus, Magic::Tmuslod, Magic::Tmuscm, Magic::Tmusf];
    let mut all = Registers::default();
    for (k, magic) in (1..).zip(coordinates) {
        let register = Coordinate::of(magic).expect("a coordinate's");
        assert!(Issue::of(magic).is_none() && !all.has(register));
        all = all.with(register).expect("given once");
        assert!(all.has(register) && all.with(register).is_none());
        assert_eq!(all.count(), k);
    }
    for magic in issues {
        assert!(Issue::of(magic).is_some() && Coordinate::of(magic).is_none());
    }
    for magic in [Magic::Tmud, Magic::Tmua, Magic::Tmuau, Magic::Nop] {
        assert!(Issue::of(magic).is_none() && Coordinate::of(magic).is_none());
    }
}
