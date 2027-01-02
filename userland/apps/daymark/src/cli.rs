//! The `daymark` command line (`plans/APPS.md`).

use tairix_util::mathf;

use crate::journey::LENGTH;

/// The usage banner a usage error is reported with, and what the short-help switches print
/// when the bundle's own Help tree cannot be read.
pub const USAGE: &str = "usage: daymark [-h | -? | --help | --time | --at SECONDS]";

/// The option asking how long the machine takes over the journey.
pub const TIME: &str = "--time";

/// The option naming the moment to open at.
pub const AT: &str = "--at";

/// The switches asking for the command's own short help.
pub const HELP_SWITCHES: [&str; 3] = ["-h", "-?", "--help"];

/// What a launch asks for.
#[derive(Copy, Clone, Debug, PartialEq)]
pub enum Launch {
    /// The journey, in a window.
    Journey,
    /// The journey held so many seconds in, until whoever watches lets it go on.
    Held(f64),
    /// How long frames of it take, in no window.
    Time,
    /// The command's own short help.
    Help,
}

/// A command line outside the grammar.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct Usage;

/// Parse `args`, the arguments after the program's name.
///
/// Read left to right, as every command reads its options: a short-help switch wins where
/// it is reached, a repeated option's last value stands, and `--` ends the options. The
/// demo takes no operands, and a moment is not timed.
///
/// # Errors
///
/// [`Usage`] for anything else, and for a moment the journey does not reach.
pub fn parse(args: &[&str]) -> Result<Launch, Usage> {
    let mut time = false;
    let mut at = None;
    let mut rest = args.iter();
    while let Some(&arg) = rest.next() {
        if HELP_SWITCHES.contains(&arg) {
            return Ok(Launch::Help);
        }
        match arg {
            TIME => time = true,
            AT => at = Some(moment(rest.next().ok_or(Usage)?)?),
            "--" => {
                if rest.next().is_some() {
                    return Err(Usage);
                }
            }
            _ => at = Some(moment(arg.strip_prefix("--at=").ok_or(Usage)?)?),
        }
    }
    match (time, at) {
        (false, None) => Ok(Launch::Journey),
        (false, Some(at)) => Ok(Launch::Held(at)),
        (true, None) => Ok(Launch::Time),
        (true, Some(_)) => Err(Usage),
    }
}

/// The moment `text` spells: digits, and any part of a second after a point.
fn moment(text: &str) -> Result<f64, Usage> {
    let (whole, part) = text.split_once('.').unwrap_or((text, "0"));
    let digits = |text: &str| {
        // Six are finer than any frame, and far within what a double counts.
        let held = text.len() <= 6 && !text.is_empty() && text.bytes().all(|b| b.is_ascii_digit());
        held.then(|| text.parse::<u32>().ok()).flatten()
    };
    let places = i32::try_from(part.len()).map_err(|_| Usage)?;
    let part = f64::from(digits(part).ok_or(Usage)?);
    let at = f64::from(digits(whole).ok_or(Usage)?) + part / mathf::power(10.0, places.into());
    (at < LENGTH).then_some(at).ok_or(Usage)
}

#[cfg(test)]
#[path = "cli_tests.rs"]
mod tests;
