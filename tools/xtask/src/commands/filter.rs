//! Which entries of a registry a command runs: every one, or those the names
//! given to its filter flag pick, the flag given once for each.

use std::ffi::OsString;
use std::slice;

/// The names one invocation's filter flag was given.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct Filter(Vec<String>);

impl Filter {
    /// Take one more name, `flag`'s value, from `rest`.
    ///
    /// # Errors
    /// A missing, unreadable or empty value.
    pub(crate) fn take(
        &mut self,
        cmd: &str,
        flag: &str,
        rest: &mut slice::Iter<'_, OsString>,
    ) -> Result<(), String> {
        let name = rest
            .next()
            .ok_or_else(|| format!("{cmd}: `{flag}` requires a name"))?
            .to_str()
            .ok_or_else(|| format!("{cmd}: `{flag}` value is not valid UTF-8"))?;
        if name.is_empty() {
            return Err(format!("{cmd}: `{flag}` requires a non-empty name"));
        }
        self.0.push(name.to_string());
        Ok(())
    }

    /// Whether any name was given.
    #[must_use]
    pub(crate) const fn given(&self) -> bool {
        !self.0.is_empty()
    }

    /// The entries of `all`, in its order, that a name given `picks`, or every
    /// one where none was.
    ///
    /// # Errors
    /// The first name that picks nothing: a mistyped one is never a run of
    /// less than was asked for.
    pub(crate) fn select<'t, T>(
        &self,
        all: &'t [T],
        picks: impl Fn(&T, &str) -> bool,
    ) -> Result<Vec<&'t T>, &str> {
        let idle = |name: &&String| !all.iter().any(|entry| picks(entry, name));
        if let Some(name) = self.0.iter().find(idle) {
            return Err(name);
        }
        let picked = |entry: &&T| !self.given() || self.0.iter().any(|name| picks(entry, name));
        Ok(all.iter().filter(picked).collect())
    }

    /// The entries of `all`, in its order, whose own name was given to
    /// `cmd`'s `flag`, or every one where none was.
    ///
    /// # Errors
    /// A name that is no entry's, beside those that are.
    pub(crate) fn named<'t, T>(
        &self,
        cmd: &str,
        flag: &str,
        all: &'t [T],
        name_of: impl Fn(&T) -> &str,
    ) -> Result<Vec<&'t T>, String> {
        self.select(all, |entry, name| name_of(entry) == name)
            .map_err(|unknown| {
                let mut known: Vec<&str> = all.iter().map(&name_of).collect();
                known.dedup();
                let known = known.join(", ");
                format!("{cmd}: unknown `{flag} {unknown}`; known: {known}")
            })
    }

    /// The filter `names` make.
    #[cfg(test)]
    pub(crate) fn of(names: &[&str]) -> Self {
        Self(names.iter().map(ToString::to_string).collect())
    }
}

#[cfg(test)]
mod tests {
    use super::Filter;
    use std::ffi::OsString;

    const ALL: [&str; 4] = ["boot", "spawn", "sched", "spawn-smp"];

    /// Regression: a second name replaced the first, so a run of both ran one
    /// and passed.
    #[test]
    fn every_name_given_picks_in_the_registrys_order_and_none_picks_everything() {
        let whole = |entry: &&str, name: &str| *entry == name;
        let part = |entry: &&str, name: &str| entry.contains(name);
        let two = Filter::of(&["sched", "spawn"]);
        assert_eq!(two.select(&ALL, whole), Ok(vec![&"spawn", &"sched"]));
        assert_eq!(
            two.select(&ALL, part),
            Ok(vec![&"spawn", &"sched", &"spawn-smp"])
        );
        assert_eq!(
            two.named("cmd", "--name", &ALL, |entry| entry),
            Ok(vec![&"spawn", &"sched"])
        );
        assert_eq!(
            Filter::default().select(&ALL, whole),
            Ok(ALL.iter().collect())
        );
    }

    #[test]
    fn a_name_that_picks_nothing_is_refused_beside_one_that_picks() {
        let mistyped = Filter::of(&["boot", "shed"]);
        assert_eq!(
            mistyped.select(&ALL, |entry, name| entry.contains(name)),
            Err("shed")
        );
        let refusal = mistyped.named("fuzz", "--target", &ALL, |entry| entry);
        assert_eq!(
            refusal,
            Err("fuzz: unknown `--target shed`; known: boot, spawn, sched, spawn-smp".to_string())
        );
    }

    #[test]
    fn a_flag_with_no_readable_name_is_refused() {
        use std::os::unix::ffi::OsStringExt;

        let mut filter = Filter::default();
        for args in [
            vec![],
            vec![OsString::new()],
            vec![OsString::from_vec(vec![0xFF])],
        ] {
            assert!(filter.take("fuzz", "--target", &mut args.iter()).is_err());
        }
        assert!(!filter.given());
        let args = [OsString::from("boot"), OsString::from("next")];
        let mut rest = args.iter();
        assert_eq!(filter.take("fuzz", "--target", &mut rest), Ok(()));
        assert_eq!(filter, Filter::of(&["boot"]));
        assert_eq!(rest.next(), Some(&args[1]));
    }
}
