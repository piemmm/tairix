//! Case as Windows compares names: Unicode's simple uppercase mapping over
//! UTF-16 units, the mapping NTOWFv2 upper-cases a user name with and an SMB
//! server matches share names under.

use crate::tables::SIMPLE_UPPERCASE;

/// `c` upper-cased one UTF-16 unit for one: Unicode's simple mapping, so a
/// character outside the Basic Multilingual Plane, or one whose capital is not
/// one unit, stays as it is.
#[must_use]
pub fn simple_upper_bmp(c: char) -> char {
    if c.is_ascii() {
        return c.to_ascii_uppercase();
    }
    let Ok(unit) = u16::try_from(u32::from(c)) else {
        return c;
    };
    let after = SIMPLE_UPPERCASE.partition_point(|&(first, ..)| first <= unit);
    let Some(&(first, last, stride, delta)) =
        after.checked_sub(1).and_then(|at| SIMPLE_UPPERCASE.get(at))
    else {
        return c;
    };
    if unit > last || (unit - first).checked_rem(u16::from(stride)) != Some(0) {
        return c;
    }
    char::from_u32(u32::from(unit.wrapping_add(delta))).unwrap_or(c)
}

/// Whether `a` and `b` are one name ignoring case as [`simple_upper_bmp`]
/// maps it.
#[must_use]
pub fn eq_ignoring_case_bmp(a: &str, b: &str) -> bool {
    a.chars()
        .map(simple_upper_bmp)
        .eq(b.chars().map(simple_upper_bmp))
}

#[cfg(test)]
mod tests {
    use super::{eq_ignoring_case_bmp, simple_upper_bmp};

    #[test]
    fn every_unit_maps_as_the_character_database_says() {
        let mut mapped = 0;
        for line in include_str!("../assets/UnicodeData.txt").lines() {
            let mut fields = line.split(';');
            let code = fields.next().map(|hex| u32::from_str_radix(hex, 16));
            let (Some(Ok(code)), Some(upper)) = (code, fields.nth(11)) else {
                continue;
            };
            let Some(c) = char::from_u32(code) else {
                continue;
            };
            let one_unit = u32::from_str_radix(upper, 16)
                .ok()
                .filter(|&upper| code <= 0xffff && upper <= 0xffff);
            let expected = one_unit.map_or(c, |upper| {
                mapped += 1;
                char::from_u32(upper).expect("a mapping is a character")
            });
            assert_eq!(simple_upper_bmp(c), expected, "U+{code:04X}");
        }
        assert!(mapped > 1000, "the database maps {mapped}");
        for c in [
            '\u{3400}',
            '\u{e000}',
            '\u{fffd}',
            '\u{1_0428}',
            '\u{10_ffff}',
        ] {
            assert_eq!(simple_upper_bmp(c), c, "{c:?} maps to nothing");
        }
    }

    #[test]
    fn a_unit_is_upper_cased_one_for_one_as_windows_does() {
        for (lower, upper) in [
            ('a', 'A'),
            ('é', 'É'),
            ('ı', 'I'),
            ('ǆ', 'Ǆ'),
            ('ß', 'ß'),
            ('ﬀ', 'ﬀ'),
            ('ŉ', 'ŉ'),
            ('\u{1f80}', '\u{1f88}'),
            ('\u{1fa7}', '\u{1faf}'),
            ('\u{1fb3}', '\u{1fbc}'),
            ('\u{1fc3}', '\u{1fcc}'),
            ('\u{1ff3}', '\u{1ffc}'),
            ('\u{1fb2}', '\u{1fb2}'),
            ('\u{10428}', '\u{10428}'),
            ('A', 'A'),
            ('7', '7'),
        ] {
            assert_eq!(simple_upper_bmp(lower), upper, "{lower:?}");
        }
    }

    #[test]
    fn names_differing_in_case_alone_are_one_name() {
        assert!(eq_ignoring_case_bmp("Family Photos", "FAMILY photos"));
        assert!(eq_ignoring_case_bmp("Ünïcode", "üNÏCODE"));
        assert!(!eq_ignoring_case_bmp("Photos", "Photo"));
        assert!(
            !eq_ignoring_case_bmp("straße", "STRASSE"),
            "one unit for one"
        );
    }
}
