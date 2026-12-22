//! The firmware a driver bundle carries beside its `Run`: each file its
//! driver's crate pins, taken from the build cache or fetched into it from
//! the pin's upstream source, and planted only once it is the pinned file
//! (`plans/WIRELESS.md` W18).

use std::path::Path;

use tairix_abi::driver::firmware::{
    firmware_name_valid, FirmwarePin, FIRMWARE_DIR, FIRMWARE_FILE_MAX,
};

use super::Context;

/// The build cache's driver firmware, each file named by its pin's SHA-256 in
/// hexadecimal: no two pins collide, and nothing but pinned bytes is taken
/// from it. An air-gapped build stages each file there under that name.
const CACHE: &str = "driver-firmware";

const LABEL: &str = "driver firmware";

/// The store path of the file `pin` names in the bundle whose `Run` is at
/// `run`: the bundle's firmware directory, beside it.
pub fn store_path(
    run: &'static [&'static [u8]],
    pin: &FirmwarePin,
) -> Result<Vec<&'static [u8]>, String> {
    let Some((&b"Run", bundle)) = run.split_last() else {
        return Err(format!(
            "{LABEL}: a bundle's firmware sits beside its Run, not {run:?}"
        ));
    };
    let mut path = bundle.to_vec();
    path.extend([FIRMWARE_DIR.as_bytes(), pin.name.as_bytes()]);
    Ok(path)
}

/// Each file `pins` name, from the cache or fetched into it, once it is the
/// pinned file.
pub fn staged(ctx: &Context, pins: &[FirmwarePin]) -> Result<Vec<Vec<u8>>, String> {
    let cache = ctx.target_dir().join(CACHE);
    pins.iter()
        .map(|pin| staged_one(ctx, &cache, pin))
        .collect()
}

fn staged_one(ctx: &Context, cache: &Path, pin: &FirmwarePin) -> Result<Vec<u8>, String> {
    check_pin(pin)?;
    if let Some(bytes) = cached(cache, pin) {
        return Ok(bytes);
    }
    std::fs::create_dir_all(cache)
        .map_err(|e| format!("{LABEL}: cannot create {}: {e}", cache.display()))?;
    let path = cache.join(cache_name(pin));
    let part = path.with_extension("part");
    super::fetch_https(
        ctx,
        &format!("{LABEL}: fetching {} from {}", pin.name, pin.source),
        pin.source,
        &part,
    )?;
    let Some(bytes) = read_pinned(&part, pin) else {
        let _ = std::fs::remove_file(&part);
        return Err(format!(
            "{LABEL}: {} fetched from {} is not the pinned file",
            pin.name, pin.source
        ));
    };
    std::fs::rename(&part, &path)
        .map_err(|e| format!("{LABEL}: cannot stage {}: {e}", path.display()))?;
    Ok(bytes)
}

/// The file `pin` names, if the cache holds it.
fn cached(cache: &Path, pin: &FirmwarePin) -> Option<Vec<u8>> {
    read_pinned(&cache.join(cache_name(pin)), pin)
}

fn cache_name(pin: &FirmwarePin) -> String {
    tairix_util::hex::encode(&pin.sha256)
}

/// The file at `path`, if it is the one `pin` names.
fn read_pinned(path: &Path, pin: &FirmwarePin) -> Option<Vec<u8>> {
    let bytes = std::fs::read(path).ok()?;
    let pinned = u64::try_from(bytes.len()) == Ok(u64::from(pin.size))
        && tairix_crypto::sha256(&bytes) == pin.sha256;
    pinned.then_some(bytes)
}

/// Refuse a pin no driver store could serve: a name that is not one plain
/// component, a size of none or past the store's bound, or a source that is
/// not HTTPS.
pub fn check_pin(pin: &FirmwarePin) -> Result<(), String> {
    if !firmware_name_valid(pin.name.as_bytes()) {
        return Err(format!(
            "{LABEL}: {:?} is not one plain file name",
            pin.name
        ));
    }
    if pin.size == 0 || pin.size > FIRMWARE_FILE_MAX {
        return Err(format!(
            "{LABEL}: {} pins {} bytes; a store serves 1 to {FIRMWARE_FILE_MAX}",
            pin.name, pin.size
        ));
    }
    if !pin.source.starts_with("https://") {
        return Err(format!(
            "{LABEL}: {} is fetched from {}, not over HTTPS",
            pin.name, pin.source
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    const RUN: &[&[u8]] = &[b"Drivers", b"network", b"radio", b"Run"];

    fn pin(name: &'static str, bytes: &[u8]) -> FirmwarePin {
        FirmwarePin {
            name,
            size: u32::try_from(bytes.len()).expect("small"),
            sha256: tairix_crypto::sha256(bytes),
            source: "https://example.invalid/radio.bin",
        }
    }

    #[test]
    fn a_firmware_file_is_planted_beside_its_bundles_run() {
        let pin = pin("radio.bin", b"x");
        assert_eq!(
            store_path(RUN, &pin),
            Ok(vec![
                b"Drivers".as_slice(),
                b"network",
                b"radio",
                b"Firmware",
                b"radio.bin"
            ])
        );
        assert!(store_path(&[b"Drivers", b"radio"], &pin).is_err());
    }

    #[test]
    fn only_the_pinned_bytes_are_taken_from_the_cache() {
        let scratch =
            tairix_fuzzseed::scratch::Scratch::under(&std::env::temp_dir(), "xtask-drvfw");
        let dir = scratch.path();
        let pin = pin("radio.bin", b"firmware");
        assert_eq!(cached(dir, &pin), None, "an empty cache holds nothing");
        std::fs::write(dir.join(cache_name(&pin)), b"firmwarE").expect("written");
        assert_eq!(cached(dir, &pin), None, "other bytes of its length");
        std::fs::write(dir.join(cache_name(&pin)), b"firmware").expect("written");
        assert_eq!(cached(dir, &pin), Some(b"firmware".to_vec()));
    }

    #[test]
    fn a_pin_no_store_could_serve_is_refused() {
        let good = pin("radio.bin", b"x");
        assert_eq!(check_pin(&good), Ok(()));
        for bad in [
            FirmwarePin {
                name: "../Run",
                ..good
            },
            FirmwarePin { size: 0, ..good },
            FirmwarePin {
                size: FIRMWARE_FILE_MAX + 1,
                ..good
            },
            FirmwarePin {
                source: "http://example.invalid/radio.bin",
                ..good
            },
        ] {
            assert!(check_pin(&bad).is_err(), "{bad:?}");
        }
    }
}
