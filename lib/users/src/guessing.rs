//! How long a password guess must wait after the last were wrong: the one
//! cooldown every authority that checks a password against an account meters
//! guesses by, whether it is typed at the login screen or proved over the
//! network.

/// Refusals an account may collect before any cooldown applies.
///
/// Three: a mistyped password, or two, is ordinary human behaviour and must
/// not put a delay in front of the person typing it.
pub const FREE_ATTEMPTS: u32 = 3;

/// Cooldown, in seconds, applied to the first refusal past
/// [`FREE_ATTEMPTS`]. It doubles with each further refusal.
///
/// Five seconds is imperceptible to someone who mistyped once more, and
/// already cuts a scripted guesser's rate by orders of magnitude.
pub const COOLDOWN_BASE_SECS: u64 = 5;

/// Longest cooldown the doubling reaches, in seconds (five minutes).
///
/// Capped rather than unbounded so an account cannot be delayed out of use:
/// whoever holds its password always reaches a retry within a knowable time.
pub const COOLDOWN_MAX_SECS: u64 = 300;

/// Doublings applied before [`COOLDOWN_MAX_SECS`] is reached, so the shift can
/// never overflow.
const MAX_DOUBLINGS: u32 = 6;

/// The cooldown `failures` refusals earn, in seconds: nothing for the free
/// attempts, then [`COOLDOWN_BASE_SECS`] doubling to [`COOLDOWN_MAX_SECS`].
#[must_use]
pub fn cooldown_secs(failures: u32) -> u64 {
    let over = failures.saturating_sub(FREE_ATTEMPTS);
    if over == 0 {
        return 0;
    }
    let doublings = (over - 1).min(MAX_DOUBLINGS);
    (COOLDOWN_BASE_SECS << doublings).min(COOLDOWN_MAX_SECS)
}

#[cfg(test)]
mod tests {
    use super::{cooldown_secs, COOLDOWN_BASE_SECS, COOLDOWN_MAX_SECS, FREE_ATTEMPTS};

    #[test]
    fn the_free_attempts_cost_nothing_then_the_wait_doubles_to_its_cap() {
        for failures in 0..=FREE_ATTEMPTS {
            assert_eq!(cooldown_secs(failures), 0, "{failures}");
        }
        let mut expected = COOLDOWN_BASE_SECS;
        for failures in FREE_ATTEMPTS + 1..FREE_ATTEMPTS + 12 {
            assert_eq!(cooldown_secs(failures), expected, "{failures}");
            expected = (expected * 2).min(COOLDOWN_MAX_SECS);
        }
        assert_eq!(
            cooldown_secs(u32::MAX),
            COOLDOWN_MAX_SECS,
            "never overflows"
        );
    }
}
