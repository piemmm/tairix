//! aarch64-specific QEMU defaults and argv assembly (Stage 3b).
//!
//! The generic [`crate::Spec`] is architecture-neutral; everything that
//! is *only* meaningful when targeting `qemu-system-aarch64` on the
//! generic `virt` board lives here:
//!
//! * the default guest RAM size and CPU model,
//! * the ARM semihosting result protocol the kernel reports through,
//! * the exact QEMU argv the runner emits,
//! * decoding the QEMU process exit status under that protocol.
//!
//! Splitting this surface out mirrors [`crate::riscv64`] and
//! [`crate::x86_64`] and keeps [`crate::Spec`] honest as a per-arch
//! tagged union without duplicating any glue (no duplication, no interface creep).
//!
//! # Boot model
//!
//! `qemu-system-aarch64 -M virt -kernel <elf>` loads the ELF at its link
//! address and enters its entry point with the Linux aarch64 boot
//! protocol hand-off (`x0 = DTB`). Like every other port,
//! [`crate::Runner::run`] hands `spec.kernel` straight to this module's
//! argv builder — no boot media is built.
//!
//! # Result protocol
//!
//! The kernel reports its result through ARM semihosting (`SYS_EXIT`), whose
//! subcode is QEMU's exit status: see [`crate::Outcome::from_qemu_status`].
//!
//! # The Raspberry Pi 4
//!
//! A run may boot the Raspberry Pi 4's own model instead ([`RaspberryPi4`]),
//! with the kernel and the card an image build wrote for it: those report
//! nothing, so such a run ends on what the guest prints
//! ([`Spec::success_witness`]).

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::Command;

use tairix_fdt::Fdt;

use crate::{
    net_device_arg, netdev_arg, rtc_base_args, Board, DmaTranslation, InterruptControllers, Spec,
};

/// Default guest RAM size in mebibytes for an aarch64 QEMU integration
/// test. Matches the x86_64 and riscv64 defaults so all three ports
/// share one mental model.
pub const DEFAULT_RAM_MIB: u32 = 256;

/// Name of the `qemu-system-*` binary for aarch64.
pub const QEMU_BINARY: &str = "qemu-system-aarch64";

/// QEMU machine model the runner targets — the generic `virt` board,
/// the only aarch64 platform TAIRiX' QEMU tests run on. It carries a
/// PL011 UART, a GICv2 by default, the ARM generic timer, and a virtio-mmio
/// bus.
pub const MACHINE: &str = "virt";

/// The `-M` value a run on `board` boots with: what a vertical dumping the
/// board's device tree gives QEMU too, so the tree it embeds describes the
/// board the run starts.
#[must_use]
pub fn machine(board: Board) -> String {
    let mut machine = match board.translation {
        // From `virt-9.2` the board builds its unit nested whatever
        // `arm-smmuv3.stage` says; `virt-9.1` is the newest whose unit
        // offers stage 1 alone.
        DmaTranslation::Smmuv3Stage1 => "virt-9.1,iommu=smmuv3",
        DmaTranslation::Smmuv3Stage2 => "virt,iommu=smmuv3",
        DmaTranslation::Absent
        | DmaTranslation::VirtioIommu
        | DmaTranslation::Vtd
        | DmaTranslation::AmdVi
        | DmaTranslation::RiscvStage1
        | DmaTranslation::RiscvStage2 => MACHINE,
    }
    .to_owned();
    if board.interrupts == InterruptControllers::Gicv3 {
        machine.push_str(",gic-version=3");
    }
    if board.virtualization {
        machine.push_str(",virtualization=on");
    }
    machine
}

/// Default CPU model, unless the spec names another ([`Spec::with_cpu`]): the
/// Raspberry Pi 5's core, ARMv8.2, which offers PAN, so every vertical runs
/// under the protection the kernel holds every CPU to.
pub const CPU: &str = "cortex-a76";

/// The Raspberry Pi 4's ARMv8.0 core, which lacks PAN and HAFDBS, for a run
/// whose subject is a CPU without them.
pub const BASELINE_CPU: &str = "cortex-a72";

/// The `-cpu` a run on `board` boots with, which a vertical dumping its
/// tree gives QEMU too.
#[must_use]
pub const fn cpu(board: Board) -> &'static str {
    match board.cpu {
        Some(cpu) => cpu,
        None => CPU,
    }
}

/// What a Raspberry Pi 4 boots from beside its kernel.
///
/// QEMU's model has the board's processors, interrupt controller, serial line,
/// firmware mailbox and framebuffer, and the SD host it boots from; it lacks
/// the PCIe bridge, and the USB behind it, the network interface, the display
/// engine, the GPU and the radio.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RaspberryPi4 {
    /// The device tree its firmware hands the kernel, as [`with_seed`] leaves
    /// the pinned one.
    pub tree: PathBuf,
    /// The SD card, which the guest writes to: a power of two of bytes, and
    /// [`SMALLEST_BLOCK_CARD`] at least for one addressed by the block, as every
    /// card in use is.
    pub card: PathBuf,
    /// The ELF the kernel was flattened from, which a failed run's report names
    /// its addresses from.
    pub elf: PathBuf,
}

/// The model's CPU count, which it does not vary.
pub const RASPBERRY_PI_4_CPUS: u32 = 4;

/// The smallest card QEMU presents as addressed by the block.
pub const SMALLEST_BLOCK_CARD: u64 = 4 << 30;

/// The bus of the SD host the Pi 4 boots from. QEMU puts the board's own card
/// on the bus its two older hosts share, and a device named by its type is the
/// one made last: this host, of the two generic ones.
const BOOT_SD_BUS: &str = "/generic-sdhci/sd-bus";

/// `tree` as the Raspberry Pi firmware hands it over: with `seed` for the
/// kernel's random reserve, without which a guest's boot rests on whether its
/// timing happens to vary.
///
/// # Errors
///
/// Why the tree could not be read or written.
pub fn with_seed(tree: &[u8], seed: &[u8]) -> Result<Vec<u8>, String> {
    let tree = Fdt::new(tree).map_err(|e| format!("the device tree: {e:?}"))?;
    let chosen = tree
        .nodes()
        .filter_map(Result::ok)
        .find(|node| node.depth() == 1 && node.name() == b"chosen")
        .ok_or("the device tree has no /chosen")?;
    tree.with_property(&chosen, "rng-seed", seed)
        .map_err(|e| format!("the device tree's seed: {e:?}"))
}

/// The argv that boots `kernel`, a flat image with the arm64 header, on the
/// Raspberry Pi 4 `board`: QEMU enters it at EL2 with the tree in `x0`, and
/// holds the other CPUs at the release addresses the tree names, as the
/// firmware does.
fn raspberry_pi_4_argv(kernel: &Path, board: &RaspberryPi4) -> Vec<OsString> {
    let mut card = OsString::from("if=none,format=raw,id=card,file=");
    card.push(&board.card);
    let mut argv: Vec<OsString> = ["-M", "raspi4b", "-no-reboot", "-display", "none"]
        .map(OsString::from)
        .to_vec();
    argv.extend(["-serial".into(), "stdio".into()]);
    argv.extend(["-kernel".into(), kernel.into()]);
    argv.extend(["-dtb".into(), board.tree.as_os_str().to_owned()]);
    argv.extend(["-drive".into(), card]);
    argv.extend([
        "-device".into(),
        format!("sd-card,drive=card,bus={BOOT_SD_BUS}").into(),
    ]);
    argv
}

/// Push the aarch64 QEMU argv onto `cmd`.
///
/// Emits the canonical `virt`-board invocation: `-M virt`,
/// `-cpu` [`cpu`]'s model, headless display, serial over stdio,
/// `-m {DEFAULT_RAM_MIB}M`, `-smp {spec.cpus}`, `-no-reboot`,
/// `-semihosting-config enable=on,target=native` (the test-result
/// channel), the kernel ELF via `-kernel`, and each backing image as a
/// `virtio-blk-device` / network interface as a `virtio-net-device` on
/// the board's virtio-mmio bus.
pub(crate) fn push_argv(cmd: &mut Command, spec: &Spec, kernel: &Path) {
    for arg in build_argv(spec, kernel) {
        cmd.arg(arg);
    }
}

/// Pure argv builder used by [`push_argv`] and the host unit tests.
///
/// Splitting the pure builder out keeps the argv-assembly contract
/// unit-testable without spawning QEMU.
fn build_argv(spec: &Spec, kernel: &Path) -> Vec<OsString> {
    if let Some(board) = &spec.raspberry_pi_4 {
        return raspberry_pi_4_argv(kernel, board);
    }
    let mut argv: Vec<OsString> = Vec::with_capacity(18 + spec.extra_args.len() * 2);
    argv.push("-M".into());
    argv.push(machine(spec.board()).into());
    if let Some(unit) = spec.dma_translation.unit_device() {
        argv.push("-device".into());
        argv.push(unit.into());
    }
    argv.push("-cpu".into());
    argv.push(cpu(spec.board()).into());
    argv.push("-no-reboot".into());
    // Pin the board's emulated real-time clock when the vertical asked for
    // a deterministic one, so a clock-chip driver's reading is a value the
    // run can assert rather than whatever the host clock says.
    if let Some(args) = rtc_base_args(spec) {
        argv.extend(args);
    }
    argv.extend(crate::display_backend_args(spec));
    argv.push("-serial".into());
    argv.push("stdio".into());
    // ARM semihosting is how the freestanding kernel reports PASS/FAIL.
    // `target=native` routes the call to QEMU itself (not a debugger).
    argv.push("-semihosting-config".into());
    argv.push("enable=on,target=native".into());
    argv.push("-m".into());
    argv.push(format!("{}M", spec.ram_mib()).into());
    argv.push("-smp".into());
    argv.push(spec.cpus.to_string().into());
    argv.extend(crate::display_device_args(spec, crate::VirtioBus::Mmio));
    // Present every virtio-mmio transport as a *modern* (virtio 1.x,
    // version 2) device, matching the riscv64 `virt` board policy.
    argv.push("-global".into());
    argv.push("virtio-mmio.force-legacy=false".into());
    argv.push("-kernel".into());
    argv.push(kernel.into());

    // Attach each backing image as a virtio-mmio block device.
    for (i, dev) in spec.block_devices.iter().enumerate() {
        argv.push("-drive".into());
        let mut drive = OsString::from(format!("if=none,format=raw,id=blk{i},file="));
        drive.push(dev.image.as_os_str());
        argv.push(drive);
        argv.push("-device".into());
        argv.push(format!("virtio-blk-device,drive=blk{i}").into());
    }

    // Suppress QEMU's implicit default NIC for a vertical that attaches no
    // network device of its own. Without this the `virt` board auto-creates
    // a default virtio-net device whenever no networking option is given,
    // which the guest's bootstrap-floor discovery then enumerates and
    // autoloads a driver for — a phantom interface no vertical asked for,
    // whose driver/stack churn starves an otherwise network-free guest. A
    // vertical that *does* attach an explicit `-netdev` below already
    // overrides the default, so `-net none` is added only when there is none.
    if spec.net_devices.is_empty() {
        argv.push("-net".into());
        argv.push("none".into());
    }

    // Attach each network interface as a virtio-mmio net device behind the
    // backend the spec chose (`netdev_arg`), with an optional pcap mirror.
    for (i, dev) in spec.net_devices.iter().enumerate() {
        argv.push("-netdev".into());
        argv.push(netdev_arg(i, dev));
        argv.push("-device".into());
        argv.push(net_device_arg("virtio-net-device", i, dev, ""));
        if let Some(pcap) = &dev.pcap {
            argv.push("-object".into());
            let mut filter = OsString::from(format!("filter-dump,id=dump{i},netdev=net{i},file="));
            filter.push(pcap.as_os_str());
            argv.push(filter);
        }
    }

    // Attach a virtio sound device behind QEMU's `wav` backend, which writes
    // what the emulated card received to a host file the vertical then checks
    // sample for sample.
    argv.extend(crate::audio_wav_args(spec, "virtio-sound-device"));
    argv.extend(crate::optical_disc_args(spec));
    argv.extend(crate::usb_stick_args(spec));

    // Attach a virtio-mmio crypto accelerator behind QEMU's builtin
    // cryptodev backend, for a vertical that drives a real offload engine.
    // The backend offers AES-CBC, so the guest's output can be checked
    // against a published known-answer vector rather than merely against
    // itself.
    if spec.devices.crypto_accelerator {
        argv.push("-object".into());
        argv.push("cryptodev-backend-builtin,id=cryptodev0".into());
        argv.push("-device".into());
        argv.push("virtio-crypto-device,id=crypto0,cryptodev=cryptodev0".into());
    }

    argv.extend(crate::message_source_args(spec));

    if spec.devices.input == crate::InputPlacement::SharedLine {
        argv.extend(crate::shared_line_input_args(spec));
    } else {
        argv.extend(crate::input_device_args(spec, "-device"));
    }
    argv
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{SessionKind, SoundCard};

    /// A run and the tree it dumps resolve the model through one rule: the
    /// default offers PAN, and a board naming the baseline boots on it.
    #[test]
    fn a_spec_naming_a_cpu_boots_a_board_on_it() {
        assert_eq!(fixture_spec(1).board().cpu, None);
        assert_eq!(cpu(fixture_spec(1).board()), CPU);
        let baseline = fixture_spec(1).with_cpu(BASELINE_CPU);
        assert_eq!(baseline.board().cpu, Some(BASELINE_CPU));
        assert_eq!(cpu(Board::default().with_cpu(BASELINE_CPU)), BASELINE_CPU);
        let argv: Vec<String> = build_argv(&baseline, Path::new("/tmp/k.elf"))
            .iter()
            .map(|arg| arg.to_string_lossy().into_owned())
            .collect();
        let at = argv
            .iter()
            .position(|arg| arg == "-cpu")
            .expect("a CPU model");
        assert_eq!(argv[at + 1], BASELINE_CPU);
        assert_ne!(CPU, BASELINE_CPU);
    }

    fn fixture_spec(cpus: u32) -> Spec {
        Spec::for_aarch64_kernel("/tmp/k.elf").with_cpus(cpus)
    }

    /// The Pi 4 boots the kernel and the tree it is given, the card in the
    /// slot it boots from, on the model's own processors and with nothing of
    /// the `virt` board's.
    #[test]
    fn a_raspberry_pi_4_boots_its_kernel_with_its_tree_and_card() {
        let board = RaspberryPi4 {
            tree: "/tmp/pi.dtb".into(),
            card: "/tmp/card.img".into(),
            elf: "/tmp/kernel.elf".into(),
        };
        let spec = Spec::for_raspberry_pi_4("/tmp/kernel8.img", board);
        assert_eq!(spec.cpus, 4);
        assert_eq!(spec.symbols(), Path::new("/tmp/kernel.elf"));
        assert_eq!(
            render(&build_argv(&spec, &spec.kernel)),
            [
                "-M",
                "raspi4b",
                "-no-reboot",
                "-display",
                "none",
                "-serial",
                "stdio",
                "-kernel",
                "/tmp/kernel8.img",
                "-dtb",
                "/tmp/pi.dtb",
                "-drive",
                "if=none,format=raw,id=card,file=/tmp/card.img",
                "-device",
                "sd-card,drive=card,bus=/generic-sdhci/sd-bus",
            ]
        );
    }

    /// The seed is where the kernel looks for one, in a tree that is otherwise
    /// the board's, and a tree with nowhere to put it is refused.
    #[test]
    fn the_firmwares_seed_is_added_to_the_tree_it_hands_over() {
        let mut tree = tairix_fdt::write::FdtWriter::new();
        tree.begin_node("");
        tree.prop_str("model", "a board");
        tree.begin_node("chosen");
        tree.prop_str("bootargs", "");
        tree.end_node();
        tree.end_node();
        let given = tree.finish().expect("well formed");
        let handed = with_seed(&given, &[7; 32]).expect("a place for it");
        let handed = Fdt::new(&handed).expect("a tree");
        assert_eq!(handed.chosen_rng_seed(), Some(&[7u8; 32][..]));
        assert_eq!(handed.property(&[], b"model"), Some(&b"a board\0"[..]));
        assert_eq!(handed.property(&[b"chosen"], b"bootargs"), Some(&b"\0"[..]));

        let mut bare = tairix_fdt::write::FdtWriter::new();
        bare.begin_node("");
        bare.end_node();
        assert!(with_seed(&bare.finish().expect("well formed"), &[7; 32]).is_err());
        assert!(with_seed(b"no tree", &[7; 32]).is_err());
    }

    fn render(argv: &[OsString]) -> Vec<String> {
        argv.iter()
            .map(|s| s.to_string_lossy().into_owned())
            .collect()
    }

    #[test]
    fn a_usb_optical_drive_holds_its_disc_read_only_behind_its_own_controller() {
        let spec = fixture_spec(1).with_optical_disc("/tmp/riscos.iso");
        let argv = render(&build_argv(&spec, Path::new("/tmp/k.elf")));
        let controller = argv
            .iter()
            .position(|a| a == "qemu-xhci,id=opticalhc")
            .expect("a controller of its own");
        assert_eq!(argv[controller - 1], "-device");
        assert_eq!(argv[controller + 1], "-drive");
        assert_eq!(
            argv[controller + 2],
            "if=none,id=optical0,format=raw,media=cdrom,readonly=on,file=/tmp/riscos.iso"
        );
        assert_eq!(
            argv[controller + 4],
            "usb-bot,bus=opticalhc.0,id=opticalbot"
        );
        assert_eq!(
            argv[controller + 6],
            "scsi-cd,bus=opticalbot.0,drive=optical0"
        );
        let bare = render(&build_argv(&fixture_spec(1), Path::new("/tmp/k.elf")));
        assert!(
            !bare.iter().any(|a| a.contains("optical")),
            "no disc, no drive"
        );
    }

    #[test]
    fn usb_sticks_hold_their_images_writable_on_a_controller_of_their_own() {
        let sticks = [("/tmp/first.img", "FIRST1"), ("/tmp/second.img", "SECOND2")];
        let mut spec = fixture_spec(1);
        for (image, serial) in sticks {
            spec = spec.with_usb_stick(image, serial);
        }
        let argv = render(&build_argv(&spec, Path::new("/tmp/k.elf")));
        let controller = argv
            .iter()
            .position(|a| a == "qemu-xhci,id=stickhc")
            .expect("a controller of their own");
        assert_eq!(argv[controller - 1], "-device");
        for (index, (image, serial)) in sticks.into_iter().enumerate() {
            let at = controller + 1 + index * 4;
            assert_eq!(argv[at], "-drive");
            assert_eq!(
                argv[at + 1],
                format!("if=none,id=stick{index},format=raw,file={image}")
            );
            assert_eq!(argv[at + 2], "-device");
            assert_eq!(
                argv[at + 3],
                format!(
                    "usb-storage,bus=stickhc.0,drive=stick{index},removable=off,serial={serial}"
                )
            );
        }
        let bare = render(&build_argv(&fixture_spec(1), Path::new("/tmp/k.elf")));
        assert!(
            !bare.iter().any(|a| a.contains("stick")),
            "no sticks, no controller"
        );
    }

    #[test]
    fn qemu_binary_name_is_arch_specific() {
        assert_eq!(QEMU_BINARY, "qemu-system-aarch64");
    }

    #[test]
    fn default_ram_matches_the_other_ports_for_one_mental_model() {
        assert_eq!(DEFAULT_RAM_MIB, crate::riscv64::DEFAULT_RAM_MIB);
    }

    #[test]
    fn windowed_interactive_argv_shows_a_display_and_attaches_input_devices() {
        let mut spec = fixture_spec(1);
        spec.session = SessionKind::WindowedInteractive;
        let argv = render(&build_argv(&spec, Path::new("/tmp/k.elf")));
        assert!(
            !argv.iter().any(|a| a == "-display"),
            "windowed run leaves QEMU's default display backend in place"
        );
        assert!(argv.iter().any(|a| a == "virtio-keyboard-device"));
        assert!(argv.iter().any(|a| a == "virtio-mouse-device"));
        assert!(argv.iter().any(|a| a == "virtio-multitouch-device"));
    }

    #[test]
    fn a_sound_device_is_attached_with_its_wav_backend_and_only_on_request() {
        let bare = render(&build_argv(&fixture_spec(1), Path::new("/tmp/k.elf")));
        assert!(
            !bare.iter().any(|a| a.contains("virtio-sound")),
            "a capture-free spec must attach no sound device"
        );
        let spec = fixture_spec(1).with_audio_capture("/tmp/k.wav", SoundCard::Virtio);
        let argv = render(&build_argv(&spec, Path::new("/tmp/k.elf")));
        let backend = argv
            .iter()
            .position(|a| a.starts_with("wav,id=snd0,path=/tmp/k.wav"))
            .expect("the wav backend names the capture file");
        assert_eq!(argv[backend - 1], "-audiodev");
        // The backend's geometry is the vertical's own, so the capture needs
        // no conversion to be compared sample for sample.
        let text = &argv[backend];
        assert!(text.contains("out.frequency=48000"), "{text}");
        assert!(text.contains("out.channels=2"), "{text}");
        assert!(text.contains("out.format=s16"), "{text}");
        // The device is useless without its backend, so both or neither.
        assert!(argv
            .iter()
            .any(|a| a.starts_with("virtio-sound-device,audiodev=snd0")));
        // One stream: the `wav` backend records playback and cannot supply
        // capture, so a second stream would advertise what the host has not.
        assert!(argv.iter().any(|a| a.contains("streams=1")), "{argv:?}");
    }

    #[test]
    fn every_capture_clocks_the_machine_by_its_instructions() {
        let bare = render(&build_argv(&fixture_spec(1), Path::new("/tmp/k.elf")));
        assert!(!bare.iter().any(|a| a == "-icount"), "{bare:?}");
        for card in [SoundCard::Virtio, SoundCard::Hda, SoundCard::Usb] {
            let spec = fixture_spec(1).with_audio_capture("/tmp/k.wav", card);
            let argv = render(&build_argv(&spec, Path::new("/tmp/k.elf")));
            let clock = argv
                .iter()
                .position(|a| a == "-icount")
                .expect("a capture is clocked by instructions");
            assert_eq!(argv[clock + 1], "shift=0");
        }
    }

    #[test]
    fn a_usb_speaker_rides_its_own_controller_and_records_past_the_mixing_engine() {
        let spec = fixture_spec(1).with_audio_capture("/tmp/k.wav", SoundCard::Usb);
        let argv = render(&build_argv(&spec, Path::new("/tmp/k.elf")));
        assert!(!argv.iter().any(|a| a.contains("virtio-sound")), "{argv:?}");
        let backend = argv
            .iter()
            .find(|a| a.starts_with("wav,id=snd0,path=/tmp/k.wav"))
            .expect("the wav backend names the capture file");
        assert!(backend.contains("out.mixing-engine=off"), "{backend}");
        assert!(
            !backend.contains("out.frequency"),
            "QEMU refuses a stated format with the mixing engine off"
        );
        let controller = argv
            .iter()
            .position(|a| a == "qemu-xhci,id=usbaudio")
            .expect("a controller of its own");
        assert_eq!(argv[controller - 1], "-device");
        assert_eq!(
            argv[controller + 2],
            "usb-audio,bus=usbaudio.0,audiodev=snd0"
        );
    }

    #[test]
    fn an_hd_audio_controller_carries_an_output_codec_behind_the_stated_backend() {
        let spec = fixture_spec(1).with_audio_capture("/tmp/k.wav", SoundCard::Hda);
        let argv = render(&build_argv(&spec, Path::new("/tmp/k.elf")));
        assert!(!argv.iter().any(|a| a.contains("virtio-sound")), "{argv:?}");
        let backend = argv
            .iter()
            .find(|a| a.starts_with("wav,id=snd0,path=/tmp/k.wav"))
            .expect("the wav backend names the capture file");
        assert!(backend.contains("out.frequency=48000"), "{backend}");
        let controller = argv
            .iter()
            .position(|a| a == "intel-hda,id=hda0")
            .expect("the controller");
        assert_eq!(argv[controller - 1], "-device");
        // Output only: the `wav` backend records playback and cannot supply
        // a codec's input.
        assert_eq!(argv[controller + 2], "hda-output,audiodev=snd0,bus=hda0.0");
        assert_eq!(SoundCard::Hda.capture_label_hz(), 48_000);
        // The codec's own losses are logged where the harness reads them.
        let trace = argv
            .iter()
            .position(|a| a == "-trace")
            .expect("the codec's overrun trace");
        assert_eq!(
            argv[trace + 1],
            "enable=hda_audio_overrun,file=/tmp/k.wav.overruns"
        );
        assert_eq!(
            crate::hda_overrun_log(Path::new("/tmp/k.wav")),
            Path::new("/tmp/k.wav.overruns")
        );
    }

    #[test]
    fn message_sources_take_a_slot_each_from_the_first_only_on_request() {
        let argv = render(&build_argv(&fixture_spec(1), Path::new("/tmp/k.elf")));
        assert!(!argv.iter().any(|a| a.starts_with("edu")));
        let spec = fixture_spec(1).with_message_sources(2);
        let argv = render(&build_argv(&spec, Path::new("/tmp/k.elf")));
        let sources: std::vec::Vec<&String> =
            argv.iter().filter(|a| a.starts_with("edu")).collect();
        assert_eq!(sources, ["edu,addr=0x2", "edu,addr=0x3"]);
    }

    #[test]
    fn a_crypto_accelerator_is_attached_with_its_backend_and_only_on_request() {
        let spec = fixture_spec(1);
        let argv = render(&build_argv(&spec, Path::new("/tmp/k.elf")));
        assert!(!argv.iter().any(|a| a.contains("virtio-crypto")));
        assert!(!argv.iter().any(|a| a.contains("cryptodev")));

        let spec = fixture_spec(1).with_crypto_accelerator();
        let argv = render(&build_argv(&spec, Path::new("/tmp/k.elf")));
        // The device is useless without its backend, so both or neither.
        assert!(argv
            .iter()
            .any(|a| a == "cryptodev-backend-builtin,id=cryptodev0"));
        assert!(argv
            .iter()
            .any(|a| a == "virtio-crypto-device,id=crypto0,cryptodev=cryptodev0"));
    }

    #[test]
    fn headless_default_argv_attaches_no_human_input_devices() {
        let spec = fixture_spec(1);
        let argv = render(&build_argv(&spec, Path::new("/tmp/k.elf")));
        assert!(!argv.iter().any(|a| a == "virtio-keyboard-device"));
        assert!(!argv.iter().any(|a| a == "virtio-mouse-device"));
    }

    #[test]
    fn argv_pins_the_rtc_only_when_the_spec_asked_for_it() {
        let plain = fixture_spec(1);
        let argv = render(&build_argv(&plain, Path::new("/tmp/k.elf")));
        assert!(
            !argv.iter().any(|a| a == "-rtc"),
            "a spec that pinned no instant leaves the host clock"
        );

        // 2027-03-05T12:00:00Z, spelled through the workspace calendar.
        let pinned = fixture_spec(1).with_rtc_base(1_804_248_000);
        let argv = render(&build_argv(&pinned, Path::new("/tmp/k.elf")));
        let pos = argv
            .iter()
            .position(|a| a == "-rtc")
            .expect("argv pins the clock chip");
        assert_eq!(argv[pos + 1], "base=2027-03-05T12:00:00");
    }

    #[test]
    fn argv_selects_the_virt_machine_and_cpu() {
        let spec = fixture_spec(1);
        let argv = render(&build_argv(&spec, Path::new("/tmp/k.elf")));
        let m = argv
            .iter()
            .position(|a| a == "-M")
            .expect("argv contains -M");
        assert_eq!(argv[m + 1], MACHINE);
        let c = argv
            .iter()
            .position(|a| a == "-cpu")
            .expect("argv contains -cpu");
        assert_eq!(argv[c + 1], CPU);
    }

    /// A vertical whose subject is a capability the default model lacks runs
    /// on the model it names, given as is.
    #[test]
    fn a_named_cpu_model_replaces_the_default() {
        let spec = fixture_spec(1).with_cpu("max");
        let argv = render(&build_argv(&spec, Path::new("/tmp/k.elf")));
        let c = argv
            .iter()
            .position(|a| a == "-cpu")
            .expect("argv contains -cpu");
        assert_eq!(argv[c + 1], "max");
        assert_eq!(argv.iter().filter(|a| *a == "-cpu").count(), 1);
    }

    #[test]
    fn argv_enables_semihosting_for_the_result_channel() {
        let spec = fixture_spec(1);
        let argv = render(&build_argv(&spec, Path::new("/tmp/k.elf")));
        let pos = argv
            .iter()
            .position(|a| a == "-semihosting-config")
            .expect("argv enables semihosting");
        assert_eq!(argv[pos + 1], "enable=on,target=native");
    }

    #[test]
    fn argv_boots_the_kernel_elf_without_a_bios() {
        let spec = fixture_spec(1);
        let kernel = Path::new("/tmp/mykernel.elf");
        let argv = render(&build_argv(&spec, kernel));
        assert!(
            !argv.iter().any(|a| a == "-bios"),
            "virt -kernel needs no -bios"
        );
        let kpos = argv
            .iter()
            .position(|a| a == "-kernel")
            .expect("argv contains -kernel");
        assert_eq!(argv[kpos + 1], kernel.to_string_lossy().into_owned());
    }

    #[test]
    fn argv_contains_documented_invariant_flags() {
        let spec = fixture_spec(1);
        let argv = render(&build_argv(&spec, Path::new("/tmp/k.elf")));
        assert!(argv.iter().any(|a| a == "-no-reboot"));
        assert!(argv.iter().any(|a| a == "-display"));
        assert!(argv.iter().any(|a| a == "none"));
        assert!(argv.iter().any(|a| a == "-serial"));
        assert!(argv.iter().any(|a| a == "stdio"));
    }

    #[test]
    fn argv_encodes_ram_and_cpu_count() {
        let spec = fixture_spec(4);
        let argv = render(&build_argv(&spec, Path::new("/tmp/k.elf")));
        let m = argv
            .iter()
            .position(|a| a == "-m")
            .expect("argv contains -m");
        assert_eq!(argv[m + 1], format!("{DEFAULT_RAM_MIB}M"));
        let smp = argv
            .iter()
            .position(|a| a == "-smp")
            .expect("argv contains -smp");
        assert_eq!(argv[smp + 1], "4");
    }

    fn globals(argv: &[String]) -> Vec<&str> {
        argv.windows(2)
            .filter(|pair| pair[0] == "-global")
            .map(|pair| pair[1].as_str())
            .collect()
    }

    #[test]
    fn argv_forces_modern_virtio_mmio() {
        let spec = fixture_spec(1);
        let argv = render(&build_argv(&spec, Path::new("/tmp/k.elf")));
        assert_eq!(globals(&argv), ["virtio-mmio.force-legacy=false"]);
    }

    #[test]
    fn argv_attaches_block_and_net_devices_as_virtio_mmio() {
        let mut spec = fixture_spec(1);
        spec.block_devices = vec![crate::BlockDevice {
            image: PathBuf::from("/tmp/disk0.img"),
        }];
        spec.net_devices = vec![crate::NetDevice {
            backend: crate::NetBackend::Dgram {
                qemu_sock: PathBuf::from("/tmp/net0.qemu.sock"),
                peer_sock: PathBuf::from("/tmp/net0.peer.sock"),
            },
            pcap: Some(PathBuf::from("/tmp/cap0.pcap")),
            mac: None,
        }];
        let argv = render(&build_argv(&spec, Path::new("/tmp/k.elf")));
        assert!(argv.iter().any(|a| a == "virtio-blk-device,drive=blk0"));
        assert!(argv.iter().any(|a| a
            == "dgram,id=net0,local.type=unix,local.path=/tmp/net0.qemu.sock,\
                remote.type=unix,remote.path=/tmp/net0.peer.sock"));
        assert!(argv.iter().any(|a| a == "virtio-net-device,netdev=net0"));
        assert!(argv
            .iter()
            .any(|a| a.contains("filter-dump") && a.contains("/tmp/cap0.pcap")));
    }

    #[test]
    fn argv_without_devices_attaches_none() {
        let spec = fixture_spec(1);
        let argv = render(&build_argv(&spec, Path::new("/tmp/k.elf")));
        assert!(!argv.iter().any(|a| a.starts_with("virtio-blk-device")));
        assert!(!argv.iter().any(|a| a.starts_with("virtio-net-device")));
        assert!(!argv.iter().any(|a| a.starts_with("ramfb")));
        assert!(!argv.iter().any(|a| a.starts_with("virtio-gpu")));
        assert!(!argv.iter().any(|a| a == "virtio-keyboard-device"));
    }

    #[test]
    fn argv_attaches_a_virtio_gpu_at_its_mode_on_virtio_mmio() {
        let mut spec = fixture_spec(1);
        spec.devices.display = crate::Display::VirtioGpu {
            width: 1024,
            height: 768,
            venus: false,
        };
        let argv = render(&build_argv(&spec, Path::new("/tmp/k.elf")));
        let pos = argv
            .iter()
            .position(|a| a == "virtio-gpu-device,id=display0,xres=1024,yres=768")
            .expect("argv contains the virtio GPU");
        assert_eq!(argv[pos - 1], "-device");
    }

    /// The headless OpenGL display and the PCI function a Venus GPU needs, its
    /// host-visible region a BAR no virtio-mmio transport carries.
    #[test]
    fn a_venus_gpu_is_a_function_of_the_board_s_pci_host() {
        let mut spec = fixture_spec(1);
        spec.devices.display = crate::Display::VirtioGpu {
            width: 1024,
            height: 768,
            venus: true,
        };
        let argv = render(&build_argv(&spec, Path::new("/tmp/k.elf")));
        let after = |flag: &str| {
            let at = argv.iter().position(|a| a == flag).expect("the flag");
            argv[at + 1].as_str()
        };
        assert_eq!(after("-display"), "egl-headless");
        assert!(after("-device").starts_with("virtio-gpu-gl-pci,id=display0,xres=1024,yres=768,"));
        assert!(!argv.iter().any(|a| a.starts_with("virtio-gpu-device")));
    }

    #[test]
    fn argv_attaches_keyboard_when_input_requested() {
        let mut spec = fixture_spec(1);
        spec.input_keyboard = Some(crate::KeyInjection {
            ready_marker: "ready".into(),
            key: "a".into(),
            ready_occurrences: 1,
        });
        let argv = render(&build_argv(&spec, Path::new("/tmp/k.elf")));
        assert!(argv.iter().any(|a| a == "virtio-keyboard-device"));
    }

    #[test]
    fn argv_attaches_keyboard_when_typing_requested() {
        // A typed-text script needs the same virtio keyboard the single-key
        // injection attaches, even with no `input_keyboard` request.
        let mut spec = fixture_spec(1);
        spec.input_typing = vec![crate::KeyTyping {
            ready_marker: "armed".into(),
            ready_occurrences: 2,
            keys: crate::TypedKeys::Text("hunter2\n".into()),
        }];
        let argv = render(&build_argv(&spec, Path::new("/tmp/k.elf")));
        assert!(argv.iter().any(|a| a == "virtio-keyboard-device"));
    }

    #[test]
    fn argv_attaches_mouse_after_keyboard_when_pointer_requested() {
        // The two-identical-virtio-input-nodes topology an interactive
        // session presents: the pointer sibling rides after the keyboard
        // on the command line, so a headless vertical reproduces the
        // exact enumeration order a human-facing run gets.
        let mut spec = fixture_spec(1);
        spec.input_keyboard = Some(crate::KeyInjection {
            ready_marker: "ready".into(),
            key: "a".into(),
            ready_occurrences: 1,
        });
        spec.devices.pointing.mouse = true;
        let argv = render(&build_argv(&spec, Path::new("/tmp/k.elf")));
        let kbd = argv
            .iter()
            .position(|a| a == "virtio-keyboard-device")
            .expect("keyboard attached");
        let mouse = argv
            .iter()
            .position(|a| a == "virtio-mouse-device")
            .expect("mouse attached");
        assert!(kbd < mouse, "mouse rides after the keyboard");
    }

    #[test]
    fn argv_attaches_a_touchscreen_only_when_one_is_asked_for() {
        let mut spec = fixture_spec(1);
        let argv = render(&build_argv(&spec, Path::new("/tmp/k.elf")));
        assert!(!argv.iter().any(|a| a == "virtio-multitouch-device"));
        spec.devices.pointing.touchscreen = true;
        let argv = render(&build_argv(&spec, Path::new("/tmp/k.elf")));
        assert!(argv.iter().any(|a| a == "virtio-multitouch-device"));
        assert!(!argv.iter().any(|a| a == "virtio-mouse-device"));
    }
    #[test]
    fn argv_attaches_the_smmu_at_the_stage_the_spec_asks_for() {
        for (translation, board) in [
            (DmaTranslation::Smmuv3Stage1, "virt-9.1,iommu=smmuv3"),
            (DmaTranslation::Smmuv3Stage2, "virt,iommu=smmuv3"),
        ] {
            let spec = fixture_spec(1).with_dma_translation(translation);
            let argv = render(&build_argv(&spec, Path::new("/k")));
            let m = argv.iter().position(|a| a == "-M").expect("argv names -M");
            assert_eq!(argv[m + 1], board, "{translation:?}");
            assert_eq!(
                globals(&argv),
                ["virtio-mmio.force-legacy=false"],
                "{translation:?}"
            );
        }
        assert_eq!(machine(Board::default()), MACHINE);
    }

    /// A board with EL2 says so behind whatever else its machine carries, so a
    /// tree dumped from it describes the board the run enters at EL2.
    #[test]
    fn a_board_with_el2_enters_the_kernel_there() {
        let board = Board {
            virtualization: true,
            ..Board::translated(DmaTranslation::Smmuv3Stage2)
                .with_interrupts(InterruptControllers::Gicv3)
        };
        assert_eq!(
            machine(board),
            "virt,iommu=smmuv3,gic-version=3,virtualization=on"
        );
        let argv = render(&build_argv(
            &fixture_spec(1).with_virtualization(),
            Path::new("/k"),
        ));
        let m = argv.iter().position(|a| a == "-M").expect("argv names -M");
        assert_eq!(argv[m + 1], "virt,virtualization=on");
        let plain = render(&build_argv(&fixture_spec(1), Path::new("/k")));
        assert!(!plain.iter().any(|a| a.contains("virtualization")));
    }

    #[test]
    fn a_gicv3_board_says_so_behind_every_unit_its_machine_carries() {
        let gicv3 = |translation| {
            machine(Board::translated(translation).with_interrupts(InterruptControllers::Gicv3))
        };
        assert_eq!(gicv3(DmaTranslation::Absent), "virt,gic-version=3");
        assert_eq!(gicv3(DmaTranslation::VirtioIommu), "virt,gic-version=3");
        assert_eq!(
            gicv3(DmaTranslation::Smmuv3Stage2),
            "virt,iommu=smmuv3,gic-version=3"
        );
        assert_eq!(
            gicv3(DmaTranslation::Smmuv3Stage1),
            "virt-9.1,iommu=smmuv3,gic-version=3"
        );
        let spec = fixture_spec(2).with_interrupts(InterruptControllers::Gicv3);
        let argv = render(&build_argv(&spec, Path::new("/k")));
        let m = argv.iter().position(|a| a == "-M").expect("argv names -M");
        assert_eq!(argv[m + 1], "virt,gic-version=3");
    }

    #[test]
    fn argv_creates_a_virtio_iommu_ahead_of_every_device() {
        let mut spec = fixture_spec(1).with_dma_translation(DmaTranslation::VirtioIommu);
        spec.devices.input = crate::InputPlacement::SharedLine;
        spec.devices.pointing.mouse = true;
        let argv = render(&build_argv(&spec, Path::new("/k")));
        let m = argv.iter().position(|a| a == "-M").expect("argv names -M");
        assert_eq!(argv[m + 1], MACHINE);
        let first = argv
            .iter()
            .position(|a| a == "-device")
            .expect("a device is attached");
        assert_eq!(argv[first + 1], "virtio-iommu-pci,addr=0x2,granule=4k");
        assert!(argv
            .iter()
            .any(|a| a.starts_with("virtio-mouse-pci") && a.contains("iommu_platform=on")));
    }

    #[test]
    fn argv_puts_shared_line_input_on_the_host() {
        let mut spec = fixture_spec(1);
        spec.input_keyboard = Some(crate::KeyInjection {
            ready_marker: "ready".into(),
            key: "a".into(),
            ready_occurrences: 2,
        });
        spec.devices.pointing.mouse = true;
        spec.devices.input = crate::InputPlacement::SharedLine;
        let argv = render(&build_argv(&spec, Path::new("/tmp/k.elf")));
        assert!(argv
            .iter()
            .any(|a| a == "virtio-keyboard-pci,disable-legacy=on,addr=0x1"));
        assert!(argv
            .iter()
            .any(|a| a == "virtio-mouse-pci,disable-legacy=on,addr=0x5"));
        assert!(!argv.iter().any(|a| a.starts_with("virtio-keyboard-device")));
    }
}
