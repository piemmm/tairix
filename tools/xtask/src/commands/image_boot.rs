//! Boots a card image as the board it is for would, on QEMU's model of a
//! Raspberry Pi 4: the one run of what a user writes to a card.
//!
//! An image built to ship has nothing to report to an emulator, and shows its
//! log on the screen, so an error is all that reaches the serial line. The
//! model gives it one: it has no Wi-Fi radio, and the driver of the host the
//! radio sits on, which the device manager loads off the mounted card beside
//! the services, ends saying so. A run is over, and passed, once that is
//! printed, and any error before it fails the run.

use std::fs::File;
use std::path::{Path, PathBuf};

use tairix_drv_bus_sdio_sdhci::sdio::Stage;
use tairix_log::{level_tag, Level};
use tairix_mkimage::{boot_files, EntropySource, HostEntropy};
use tairix_qemu::aarch64::{with_seed, RaspberryPi4, SMALLEST_BLOCK_CARD};
use tairix_qemu::{Runner, Spec};

use super::guest_run::GuestRun;
use crate::Context;

/// The error the model's missing radio ends a sound boot with.
const NO_RADIO: &str = Stage::OpCond.step();

/// Bytes of the seed a Raspberry Pi's firmware hands its kernel.
const SEED_LEN: usize = 64;

/// Boot the card image at `image`, whose kernel `elf` was flattened into, from
/// its boot partition to its last driver, `name` beginning every message about
/// it.
///
/// # Errors
/// What of the image could not be read or laid out for the emulator, how the
/// run ended otherwise, or the error it recorded on the way.
pub(super) fn boot(ctx: &Context, image: &Path, elf: PathBuf, name: &str) -> Result<(), String> {
    let told = |what: &str, why: &dyn std::fmt::Display| format!("{name}: {what}: {why}");

    let files = File::open(image)
        .map_err(|e| told("open", &e))
        .and_then(|mut image| boot_files(&mut image).map_err(|e| told("read", &e)))?;
    let mut seed = [0; SEED_LEN];
    HostEntropy
        .fill(&mut seed)
        .map_err(|e| told("a seed", &format_args!("{e:?}")))?;
    let tree = with_seed(&files.tree, &seed).map_err(|e| told("its tree", &e))?;

    let dir = ctx.target_dir().join("image-boot");
    std::fs::create_dir_all(&dir).map_err(|e| told("a directory to run in", &e))?;
    let stem = image.file_stem().unwrap_or_default().to_string_lossy();
    let at = |kind: &str| dir.join(format!("{stem}.{kind}"));
    let kernel = at("kernel8.img");
    let board = RaspberryPi4 {
        tree: at("tree.dtb"),
        card: at("card.img"),
        elf,
    };
    let card = board.card.clone();
    std::fs::write(&kernel, &files.kernel)
        .and_then(|()| std::fs::write(&board.tree, tree))
        .and_then(|()| place_card(image, &card))
        .map_err(|e| told("lay out the board", &e))?;

    let run = GuestRun::begin(name.to_owned(), at("serial.log"), at("cpu.txt"))?;
    let spec = Spec::for_raspberry_pi_4(kernel, board).with_success_witness(NO_RADIO);
    let outcome = Runner::run(&spec, &*ctx.children).map_err(|e| told("start QEMU", &e))?;
    run.keep(outcome.serial())?;
    if let Some(error) = unexpected_error(run.passed(&outcome)?) {
        return Err(format!(
            "{name}: an error on the way: {error} (full serial: {})",
            run.serial_log().display()
        ));
    }
    // Kept only where there is something to look into.
    std::fs::remove_file(&card).map_err(|e| told("remove the card", &e))
}

/// Copy the image at `image` to `card`, a card larger than it, as a user's is.
fn place_card(image: &Path, card: &Path) -> std::io::Result<()> {
    std::fs::copy(image, card)?;
    File::options()
        .write(true)
        .open(card)?
        .set_len(SMALLEST_BLOCK_CARD)
}

/// The first error `transcript` records before the missing radio's.
fn unexpected_error(transcript: &str) -> Option<&str> {
    transcript
        .lines()
        .take_while(|line| !line.contains(NO_RADIO))
        .find(|line| {
            line.split_once("] id=").is_some_and(|(tag, _)| {
                [Level::Error, Level::Critical]
                    .iter()
                    .any(|&level| tag.contains(level_tag(level)))
            })
        })
}

#[cfg(test)]
mod tests {
    use super::{place_card, unexpected_error, NO_RADIO, SMALLEST_BLOCK_CARD};
    use tairix_fuzzseed::scratch::Scratch;

    /// Only what a record says of itself counts, coloured or not, and only
    /// before the radio's.
    #[test]
    fn an_error_before_the_radios_is_found_and_nothing_else_is_one() {
        let radio = format!("[  7.751] [ERROR] id=24000 driver: x step={NO_RADIO} error=26\n");
        let sound = format!(
            "[  0.025] [INFO] id=4096 an ERROR in words\nno record of an ERROR\n{radio}\
             [  7.800] [ERROR] id=1 after it\n"
        );
        assert_eq!(unexpected_error(&sound), None);
        for tag in ["ERROR", "\x1b[31mERROR\x1b[0m", "\x1b[1;31mCRIT\x1b[0m"] {
            let early = format!("[  1.812] [{tag}] id=24941 emmc2: bring-up failed");
            let transcript = format!("{early}\n{radio}");
            assert_eq!(unexpected_error(&transcript), Some(early.as_str()));
        }
    }

    #[test]
    fn a_card_holds_the_image_and_the_room_past_it_a_users_would() {
        let dir = Scratch::under(&std::env::temp_dir(), "xtask-image-boot");
        let (image, card) = (dir.path().join("image"), dir.path().join("card"));
        std::fs::write(&image, b"the image").expect("written");
        std::fs::write(&card, [7; 64]).expect("an earlier run's");
        place_card(&image, &card).expect("placed");
        let placed = std::fs::File::open(&card).expect("the card");
        assert_eq!(
            placed.metadata().expect("its size").len(),
            SMALLEST_BLOCK_CARD
        );
        let mut start = [0; 16];
        std::io::Read::read_exact(&mut &placed, &mut start).expect("its start");
        assert_eq!(&start, b"the image\0\0\0\0\0\0\0");
    }
}
