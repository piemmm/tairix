#!/usr/bin/env bash
# shellcheck shell=bash
# install-qemu.sh — provision the pinned QEMU the QEMU integration tests and
# `cargo xtask run` need.
#
# The runner (`tools/qemu`) spawns `qemu-system-<arch>` by bare name, so it
# resolves through PATH. A distro QEMU older than 9.1 lacks the RISC-V `svade`
# CPU property the riscv64 vertical pins (`tools/qemu/src/riscv64.rs`: `-cpu
# rv64,svade=true,svadu=false`, which exercises the kernel's *software* A/D
# page-fault path). On such a host every riscv64 QEMU test fails with
# "Property 'rv64-riscv-cpu.svade' not found". Weakening the pin would delete
# that coverage, so the environment is fixed instead of the test.
#
# The Venus GPU vertical needs QEMU's `virtio-gpu-gl-pci`, so QEMU is built with
# OpenGL against a pinned virglrenderer with Venus. Venus runs each context in
# virglrenderer's render server, which distro packages do not all ship, so the
# pinned virglrenderer is built into the same prefix and QEMU linked to it.
#
# QEMU ships no official prebuilt binary (unlike the llvm.org clang/lld
# release), so — like every other external dependency (the charter's "roll
# your own; do not trust external code") — it is built from the GPG-signed
# official source and pinned. The build lands ONCE in the runner's persistent
# cache; every later run finds the pinned version already present and only puts
# it on PATH. This needs no root at run time: the build-time toolchain (meson,
# ninja, a C compiler, and the glib/pixman/GTK/slirp development libraries) is a
# documented one-time host prerequisite the admin installs, exactly like
# `rustup` (see tools/ci/github-runner/README.md).
#
# Idempotent and safe to call on every CI run. Fails closed with a clear
# diagnostic if the source cannot be verified or a build prerequisite is
# missing — it never silently falls back to an unverified or stale QEMU.

set -euo pipefail

# --- Pin (single source of truth) -------------------------------------------
# Exact QEMU release. >= 9.1 is required for the RISC-V `svade` CPU property;
# 11.0.2 is the current stable series. Bumping QEMU is editing this one line
# (and re-checking the fingerprint below is still QEMU's release key).
QEMU_VERSION="11.0.2"

# QEMU release signing key (Michael Roth <mdroth@…>), the key
# download.qemu.org signs every release tarball with. Pinned by full
# fingerprint so a substituted key cannot pass: the signature is the
# authoritative supply-chain check on the downloaded source.
QEMU_SIGNING_FPR="CEACC9E15534EBABB82D3FA03353C9CEF108B584"

# Exact virglrenderer release. It publishes no signed artefact, so the pin is
# the release's commit: git checks every object it fetches against its hash,
# and the checkout must be exactly this commit.
VIRGL_VERSION="1.3.0"
VIRGL_COMMIT="ca50e008863837e094747a69974dde3ae148aeaa"
VIRGL_REPO="https://gitlab.freedesktop.org/virgl/virglrenderer.git"

# The system-emulation targets the runner drives (the three Tier-1 QEMU
# arches). Kept in step with `tools/qemu::Arch`; adding a QEMU-tested arch
# adds its `<arch>-softmmu` target here.
QEMU_TARGETS="riscv64-softmmu,x86_64-softmmu,aarch64-softmmu"

# Configure options beyond `--prefix`/`--target-list`. Every facility a vertical
# depends on is named explicitly rather than left to meson's `auto` detection,
# which resolves silently to "absent" when the host lacks the dev package and
# yields a QEMU that builds and boots but fails mid-test. `nettle` is the cipher
# library `crypto/cipher.c` compiles against for the AES-CBC sessions the
# virtio-crypto accelerator vertical drives; meson permits only one of
# nettle/gcrypt, and nettle is the pkg-config-discoverable one, so the
# prerequisite probe below can report it by name. `cargo xtask run` needs two
# more: `gtk`, the window it opens (without it the build offers only headless
# displays), and `slirp`, the user-mode network its NIC sits on. `opengl` and
# `virglrenderer` make the Venus vertical's GPU device, and `vnc` is what a
# screen it draws is read through.
QEMU_CONFIGURE_OPTS=(
    --enable-fdt
    --enable-nettle
    --enable-gtk
    --enable-slirp
    --enable-opengl
    --enable-virglrenderer
    --enable-vnc
    --disable-docs
    --disable-werror
)

# virglrenderer's configuration: Venus with its render server running each
# context in a process of its own, over EGL (which is what QEMU's headless
# display drives).
VIRGL_MESON_OPTS=(
    --buildtype=release
    -Dvenus=true
    -Drender-server-worker=process
    -Dplatforms=egl
    -Dvideo=false
    -Dtests=false
)

# Where the pinned build is cached. Defaults to the same persistent cache dir
# the workflows use for the pinned C toolchain and `CARGO_TARGET_DIR`, so it
# survives `actions/checkout` (which only wipes the workspace). Overridable so
# a differently-laid-out host or a local developer can relocate it.
CACHE_DIR="${TAIRIX_CACHE_DIR:-/var/lib/actions-runner/tairix-cache}"
PREFIX="${CACHE_DIR}/qemu-${QEMU_VERSION}"
BINDIR="${PREFIX}/bin"

# The cache is keyed on the whole build configuration, not the version alone: a
# changed target list or configure option yields a different QEMU under the same
# version number, and a cache holding the old one must rebuild rather than serve
# it. Written only once the install is verified, and inside `$PREFIX` so a wiped
# or half-installed tree has no stamp and rebuilds.
BUILD_ID="${QEMU_VERSION} ${QEMU_TARGETS} ${QEMU_CONFIGURE_OPTS[*]} virglrenderer ${VIRGL_COMMIT} ${VIRGL_MESON_OPTS[*]}"
STAMP="${PREFIX}/.build-id"

QEMU_BASE_URL="https://download.qemu.org"
TARBALL="qemu-${QEMU_VERSION}.tar.xz"

log() { printf 'install-qemu: %s\n' "$*" >&2; }
die() {
    printf 'install-qemu: error: %s\n' "$*" >&2
    exit 1
}

# Put the pinned bin on PATH for the rest of the job. Under GitHub Actions
# that means appending to $GITHUB_PATH (affects later steps); otherwise print
# a line the caller can `eval` or read. Idempotent: never double-adds.
publish_path() {
    if [ -n "${GITHUB_PATH:-}" ]; then
        printf '%s\n' "$BINDIR" >>"$GITHUB_PATH"
        log "added $BINDIR to \$GITHUB_PATH"
    else
        log "not under GitHub Actions; add it yourself:"
        printf 'export PATH="%s:$PATH"\n' "$BINDIR"
    fi
}

reports_pinned_version() {
    "${BINDIR}/qemu-system-riscv64" --version | grep -qF "version ${QEMU_VERSION}"
}
# What it prints is the answer, whatever it exits with: `-vnc help` exits 1, and
# a `grep` that has found its line stops reading.
says() {
    local arch=$1
    shift
    "${BINDIR}/qemu-system-${arch}" "$@" || true
}
offers_backend() {
    local backend=$1
    shift
    says riscv64 "$@" | grep -qx -- "$backend"
}

# Already provisioned? The pinned binary reporting the pinned version, built
# from the current configuration, is the whole success condition — skip the
# (minutes-long) rebuild.
if [ "$(cat "$STAMP" 2>/dev/null)" = "$BUILD_ID" ] && reports_pinned_version 2>/dev/null; then
    log "qemu ${QEMU_VERSION} already installed at ${PREFIX}"
    publish_path
    exit 0
fi

log "provisioning qemu ${QEMU_VERSION} into ${PREFIX}"

# --- Build prerequisites (fail closed, no silent fallback) ------------------
# These are a one-time host prerequisite (see the README): the runner user
# cannot install them (no root), so a missing one is a host-setup error we
# report clearly rather than limp past.
missing=""
for tool in wget tar git gpg gpgv python3 ninja meson pkg-config cc; do
    command -v "$tool" >/dev/null 2>&1 || missing="${missing} ${tool}"
done
for pc in glib-2.0 pixman-1 nettle gtk+-3.0 slirp epoxy gbm libdrm; do
    pkg-config --exists "$pc" 2>/dev/null || missing="${missing} ${pc}(dev)"
done
if [ -n "$missing" ]; then
    die "missing build prerequisite(s):${missing}
  QEMU is built from source on this runner and these are a one-time host
  setup step (the runner user has no root). Install them once as admin, e.g.
  on Debian/Ubuntu:
    apt-get install -y build-essential ninja-build meson python3-venv git \\
      pkg-config libglib2.0-dev libpixman-1-dev nettle-dev zlib1g-dev \\
      libfdt-dev libgtk-3-dev libslirp-dev flex bison \\
      libepoxy-dev libgbm-dev libdrm-dev
  See tools/ci/github-runner/README.md (Host prerequisites)."
fi

# --- Fetch, verify, build in a throwaway workdir ----------------------------
workdir="$(mktemp -d)"
# shellcheck disable=SC2064  # expand $workdir now: it must survive `set -u`.
trap "rm -rf '$workdir'" EXIT

log "downloading ${TARBALL} + signature"
wget -q -O "${workdir}/${TARBALL}" "${QEMU_BASE_URL}/${TARBALL}"
wget -q -O "${workdir}/${TARBALL}.sig" "${QEMU_BASE_URL}/${TARBALL}.sig"

# Verify the detached signature against the pinned release key in a private,
# throwaway keyring — never the caller's trust store. Fetching the key by its
# pinned full fingerprint means a hostile keyserver cannot substitute another.
log "verifying signature against pinned key ${QEMU_SIGNING_FPR}"
export GNUPGHOME="${workdir}/gnupg"
mkdir -p "$GNUPGHOME"
chmod 700 "$GNUPGHOME"
key_fetched=0
for ks in keyserver.ubuntu.com hkps://keys.openpgp.org; do
    if gpg --quiet --batch --keyserver "$ks" --recv-keys "$QEMU_SIGNING_FPR" 2>/dev/null; then
        key_fetched=1
        break
    fi
    log "keyserver ${ks} did not return the key; trying the next"
done
[ "$key_fetched" -eq 1 ] || die "could not fetch QEMU signing key ${QEMU_SIGNING_FPR} from any keyserver"

# Export the pinned key and verify with gpgv against exactly that key, so the
# check cannot be satisfied by any other key that happened into the keyring.
gpg --batch --yes --export "$QEMU_SIGNING_FPR" >"${workdir}/qemu-release.gpg"
gpgv --keyring "${workdir}/qemu-release.gpg" \
    "${workdir}/${TARBALL}.sig" "${workdir}/${TARBALL}" \
    || die "GPG signature verification of ${TARBALL} FAILED — refusing to build unverified source"
log "signature OK"

log "extracting"
tar -xf "${workdir}/${TARBALL}" -C "$workdir"
srcdir="${workdir}/qemu-${QEMU_VERSION}"
[ -d "$srcdir" ] || die "expected source directory ${srcdir} not found after extract"

log "fetching virglrenderer ${VIRGL_VERSION}"
virgldir="${workdir}/virglrenderer"
git clone --quiet --depth 1 --branch "virglrenderer-${VIRGL_VERSION}" "$VIRGL_REPO" "$virgldir" \
    || die "could not fetch virglrenderer ${VIRGL_VERSION} from ${VIRGL_REPO}"
fetched="$(git -C "$virgldir" rev-parse HEAD)"
[ "$fetched" = "$VIRGL_COMMIT" ] \
    || die "virglrenderer ${VIRGL_VERSION} is commit ${fetched}, not the pinned ${VIRGL_COMMIT} — refusing to build it"

# Build into a fresh prefix. Remove any partial/older install first so a failed
# earlier attempt can never leave a half-installed tree that masks the rebuild.
rm -rf "$PREFIX"

log "building virglrenderer into ${PREFIX}"
meson setup "${workdir}/virgl-build" "$virgldir" \
    --prefix="$PREFIX" \
    --libdir=lib \
    "${VIRGL_MESON_OPTS[@]}"
ninja -C "${workdir}/virgl-build" install

mkdir -p "${srcdir}/build"
(
    cd "${srcdir}/build"
    log "configuring (targets: ${QEMU_TARGETS})"
    # QEMU finds and runs the virglrenderer just built, never a system one.
    PKG_CONFIG_PATH="${PREFIX}/lib/pkgconfig" ../configure \
        --prefix="$PREFIX" \
        --target-list="$QEMU_TARGETS" \
        --extra-ldflags="-Wl,-rpath,${PREFIX}/lib" \
        "${QEMU_CONFIGURE_OPTS[@]}"

    # Prove a cipher library really was compiled in, keyed on the defines
    # `crypto/cipher.c` itself selects on, so a pin bump that reshuffles crypto
    # detection cannot quietly produce a QEMU that refuses every AES session.
    # Checked here, before the minutes-long build.
    grep -qE '^#define CONFIG_(NETTLE|GCRYPT)\b' config-host.h \
        || die "configured qemu has no cipher library: neither CONFIG_NETTLE nor
  CONFIG_GCRYPT is defined, so every AES session request would be refused with
  \"no crypto library enabled in build\" and the virtio-crypto vertical fails."

    # The headless display the GPU vertical runs under opens a render node
    # through GBM; without it QEMU builds its OpenGL and still cannot run.
    grep -qE '^#define CONFIG_GBM\b' config-host.h \
        || die "configured qemu has no GBM, so its egl-headless display cannot drive
  the Venus vertical's virtio-gpu-gl-pci."

    log "building (this takes a few minutes)"
    ninja
    log "installing into ${PREFIX}"
    ninja install
)

# Prove the binary is the build we meant to install before we publish it — fail
# closed rather than put a wrong build on PATH.
reports_pinned_version || die "built qemu does not report version ${QEMU_VERSION}"
offers_backend gtk -display help \
    || die "built qemu offers no gtk display backend, so \`cargo xtask run\` cannot open a window"
offers_backend user -M none -netdev help \
    || die "built qemu offers no user network backend, so \`cargo xtask run\` has no network"
offers_backend egl-headless -display help \
    || die "built qemu offers no egl-headless display, which the Venus verticals run under"
offers_backend '  display=<str>' -vnc help \
    || die "built qemu has no VNC server, which a screen OpenGL draws is read through"
says x86_64 -device help | grep -qF '"virtio-gpu-gl-pci"' \
    || die "built qemu has no virtio-gpu-gl-pci, the Venus vertical's GPU"
ldd "${BINDIR}/qemu-system-x86_64" | grep -qF "${PREFIX}/lib/libvirglrenderer.so" \
    || die "built qemu is not linked to the pinned virglrenderer in ${PREFIX}/lib"
[ -x "${PREFIX}/libexec/virgl_render_server" ] \
    || die "the pinned virglrenderer installed no render server, which every Venus context runs in"

printf '%s\n' "$BUILD_ID" >"$STAMP"

log "qemu ${QEMU_VERSION} installed"
publish_path
