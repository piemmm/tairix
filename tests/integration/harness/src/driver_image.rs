//! Build-time signed `.rxe` driver-bundle composer shared by the QEMU
//! integration fixtures that lay a kernel-trusted driver into the system.
//!
//! A signed driver bundle is a [`tairix_abi::DriverManifest`] header, the manifest's
//! capability body, its bind table, and the program payload, with the
//! manifest's Ed25519 signature taken over
//! `header[..WIRE_LEN-64] || cap_body || bind_table || payload` — exactly
//! what `tairix_drvhost::Host::verify_signature` reconstructs (the payload program is authenticated, not just the
//! header). Several build scripts need to emit such a bundle (the
//! driver-spawn vertical, the autoload-root image fixture), so the one
//! definition of how a bundle is assembled and signed lives here rather
//! than re-rolled in each. It is feature-gated
//! (`driver-image`) so the crypto dependency is pulled in only by the
//! build scripts that actually sign a bundle, not by every harness
//! consumer.

use tairix_crypto::Ed25519SecretKey;

use tairix_abi::{
    CapabilityId, DriverBindKey, DriverKind, DriverManifest, ABI_VERSION_CURRENT,
    DRIVER_MANIFEST_MAGIC,
};

/// A signed driver bundle plus the public key it was signed with.
pub struct SignedDriverImage {
    /// The wire bytes: `manifest || cap_body || bind_table || payload`.
    pub image: Vec<u8>,
    /// The Ed25519 public key the bundle was signed with — the trust
    /// anchor a verifier must hold for the bundle to be admitted.
    pub signer_pubkey: [u8; 32],
}

/// Assemble and Ed25519-sign a `.rxe` driver bundle from `seed`.
///
/// The bundle declares `kind`, requests `caps`, carries `bind_keys` as its
/// bind table, stamps `syscall_table_hash` (the gate refuses a
/// mismatch), and wraps `payload` as the loadable program image. The
/// signature covers `header[..WIRE_LEN-64] || cap_body || bind_table ||
/// payload` so the *payload* is authenticated and cannot be substituted
/// after signing.
///
/// # Panics
///
/// Panics if `caps`/`bind_keys` exceed the manifest's count fields — a
/// programming error in the fixture, never reachable for the small,
/// fixed sets the verticals pass.
#[must_use]
pub fn build_signed_driver_image(
    seed: &[u8; 32],
    kind: DriverKind,
    caps: &[CapabilityId],
    bind_keys: &[DriverBindKey],
    syscall_table_hash: [u8; 32],
    payload: &[u8],
) -> SignedDriverImage {
    let signing_key = Ed25519SecretKey::from_seed(seed);
    let signer_pubkey: [u8; 32] = *signing_key.public_key().as_bytes();

    let mut manifest = DriverManifest {
        magic: DRIVER_MANIFEST_MAGIC,
        abi_version: ABI_VERSION_CURRENT,
        kind,
        bind_key_count: u8::try_from(bind_keys.len()).expect("bind keys fit u8"),
        capability_count: u16::try_from(caps.len()).expect("caps fit u16"),
        syscall_table_hash,
        signer_pubkey,
        signature: [0u8; 64],
    };

    let mut cap_body = Vec::with_capacity(caps.len() * 2);
    for c in caps {
        cap_body.extend_from_slice(&c.as_u16().to_le_bytes());
    }
    let mut bind_body = Vec::new();
    for k in bind_keys {
        bind_body.extend_from_slice(&k.to_le_bytes());
    }

    let header = manifest.to_le_bytes();
    let signed_end = DriverManifest::WIRE_LEN - 64;
    let mut signed_message = Vec::new();
    signed_message.extend_from_slice(&header[..signed_end]);
    signed_message.extend_from_slice(&cap_body);
    signed_message.extend_from_slice(&bind_body);
    signed_message.extend_from_slice(payload);
    manifest.signature = *signing_key.sign(&signed_message).as_bytes();

    let mut image = Vec::new();
    image.extend_from_slice(&manifest.to_le_bytes());
    image.extend_from_slice(&cap_body);
    image.extend_from_slice(&bind_body);
    image.extend_from_slice(payload);

    SignedDriverImage {
        image,
        signer_pubkey,
    }
}

/// One signed driver bundle a fixture embeds: the guest package its payload
/// is built from, and what the bundle declares and is signed with.
pub struct Driver<'a> {
    /// The guest package the payload program is built from.
    pub package: &'a str,
    /// The signing seed, from which the trust anchor follows.
    pub seed: &'a [u8; 32],
    /// The bundle's declared kind.
    pub kind: DriverKind,
    /// The capabilities the manifest requests.
    pub caps: &'a [CapabilityId],
    /// The bind table.
    pub bind_keys: &'a [DriverBindKey],
}

/// The driver-fixture step of a build script: `driver`'s payload built for
/// the freestanding target cargo is building, with `cfi_tag` stamped in and
/// required of its loader, signed, and written to `OUT_DIR/{file}` as
/// `DRIVER_IMAGE` and `DRIVER_SIGNER_PUBKEY`, the key a verifier must hold to
/// admit it. On any other target both are empty, so a host build compiles
/// against the same names.
///
/// # Panics
///
/// As [`crate::program_fixture::GuestBuild::program_rxe`] and
/// [`build_signed_driver_image`], or when cargo set no manifest or output
/// directory.
pub fn emit_driver(file: &str, cfi_tag: &[u8; 32], driver: &Driver<'_>) {
    let crate::program_fixture::BuildEnv {
        manifest_dir,
        out_dir,
        arch,
    } = crate::program_fixture::BuildEnv::read();
    let signed = arch.map(|arch| {
        let payload = crate::program_fixture::GuestBuild {
            manifest_dir: manifest_dir.trim_end_matches('/'),
            out_dir: &out_dir,
            arch,
            package: driver.package,
        }
        .program_rxe(cfi_tag);
        build_signed_driver_image(
            driver.seed,
            driver.kind,
            driver.caps,
            driver.bind_keys,
            *cfi_tag,
            &payload,
        )
    });
    let (image, anchor) = signed.map_or((Vec::new(), Vec::new()), |signed| {
        (signed.image, signed.signer_pubkey.to_vec())
    });
    let mut out = String::from(crate::program_fixture::BANNER);
    crate::program_fixture::push_rxe_blob(
        &mut out,
        "DRIVER_IMAGE",
        "the signed driver bundle",
        &image,
    );
    crate::program_fixture::push_bytes(
        &mut out,
        "DRIVER_SIGNER_PUBKEY",
        "The key `DRIVER_IMAGE` was signed with: its loader's trust anchor.",
        &anchor,
    );
    crate::program_fixture::write_fixture(&std::path::Path::new(&out_dir).join(file), &out);
}

/// A manifest-only driver image a fixture hands its load gate: no payload,
/// signed with `seed`, requesting `caps`, against `syscall_table_hash`.
pub struct Manifest<'a> {
    /// The constant naming the image.
    pub image: &'a str,
    /// The signing seed, from which the trust anchor follows.
    pub seed: &'a [u8; 32],
    /// The capabilities the manifest requests.
    pub caps: &'a [CapabilityId],
    /// The syscall-table hash the gate is configured with and the manifest
    /// bound to.
    pub syscall_table_hash: [u8; 32],
}

/// Write `manifest`'s image to `OUT_DIR/{file}` as `manifest.image`, beside
/// `TRUSTED_SIGNER_PUBKEY`, the key a verifier must hold to admit it, and the
/// `SYSCALL_TABLE_HASH` it was signed against.
///
/// # Panics
///
/// As [`build_signed_driver_image`], or when cargo set no output directory.
pub fn emit_manifest(file: &str, manifest: &Manifest<'_>) {
    use std::fmt::Write as _;

    let out_dir = std::env::var("OUT_DIR").expect("OUT_DIR");
    let signed = build_signed_driver_image(
        manifest.seed,
        DriverKind::UserSpace,
        manifest.caps,
        &[],
        manifest.syscall_table_hash,
        &[],
    );
    let mut out = String::from(crate::program_fixture::BANNER);
    crate::program_fixture::push_bytes(
        &mut out,
        manifest.image,
        "The signed manifest-only driver image.",
        &signed.image,
    );
    for (name, doc, bytes) in [
        (
            "TRUSTED_SIGNER_PUBKEY",
            "The key the image was signed with: the gate's trust anchor.",
            &signed.signer_pubkey,
        ),
        (
            "SYSCALL_TABLE_HASH",
            "The syscall-table hash the gate is configured with.",
            &manifest.syscall_table_hash,
        ),
    ] {
        let _ = writeln!(out, "/// {doc}");
        let _ = write!(out, "pub const {name}: [u8; 32] = [");
        for byte in bytes {
            let _ = write!(out, "0x{byte:02x}, ");
        }
        out.push_str("];\n");
    }
    crate::program_fixture::write_fixture(&std::path::Path::new(&out_dir).join(file), &out);
}
