# SOUND — the audio stack

Binding under `AGENTS.md`. What the audio subsystem is, the one path every
sample takes, where each piece lives, the seams that keep decoding out of the
mixer and the mixer out of the kernel, and the two applications that play
audio.

TAIRiX has no audio today: no driver class, no mixer, no stream ABI, no
capability. `plans/NEW-DESKTOP-SETTINGS.md` §3 states that absence and names
this plan as the prerequisite; `plans/ALIAS.md` §6.11 already reserves the
`audio:` resource scheme, and `lib/icon`'s `Volume` glyph is already a speaker.
This plan is the whole subsystem, from the device register to the pixel of a
seek slider.

## Ledger

| # | Item | Status |
|---|---|---|
| SND1 | `plans/SOUND.md`, the jump-sheet row, the corrected Settings reference, and the `plans/USB.md` scope change | done |
| SND2 | `lib/abi`: `HwDeviceClass::Audio`, the PCM vocabulary, `audio_ring`, `audiochan-v1`, `audio-v1` | done |
| SND3 | `lib/audio`: conversion, mixer, resampler, channel mapping, clock model, routing policy, volume model, the stream client — all host-tested, plus the ring's loom model | done |
| SND4 | `lib/audiochan` serve loop; `drivers/audio/virtio_snd`; `userland/system/audiod`; `CAP_AUDIO_DEVICE` and `CAP_AUDIO_CAPTURE`; the end-to-end QEMU vertical asserting a sample-exact host WAV | done |
| SND5a | The DMA seam's ABI and discovery: `HwDeviceClass::Dma`, the DMA `LinkDuty` and `LinkRequest` resources (`plans/SUPPLIERS.md` SL1), a node wide enough for the controller, the endpoint block and its wire protocol; the shared walk's `dmas` binding, per-entry `dma-ranges` and `interrupt-parent`; the Broadcom channel mask | done |
| SND5b | The three kernel prerequisites — `shm_create_dma` (quarantined with its creator), `shm_grant_peer`, `call_peer_holds` — and the duty-gated controller endpoint | done |
| SND5c | The `DmaEngine`/`DmaChannel` class trait and `drivers/dma/bcm2835`, host-tested against a register-level model that fetches control blocks | done |
| SND6 | Isochronous transfer support: the endpoint kind, service intervals, feedback and pacing arithmetic, alternate settings with bandwidth reservation, and frame-indexed stream scheduling in `lib/usb`; the stream regions, grants and notifications in `drivers/bus/usb/xhci` | done |
| SND7 | `drivers/audio/usb_uac`: UAC1 and UAC2, clock and feature units, explicit and implicit feedback | done |
| SND8a | Address zones in the frame allocator, bounded by the DMA ceilings discovery reports, with a reserve below each, on every port (D175) | done |
| SND8b | The supplier link's `Clock` and `Codec` roles (`plans/SUPPLIERS.md` SL1, SL2) over the duty-and-request shape SND5's request line introduced, the supplier's attestation generalised by role, a consumer bound only after its suppliers, and discovery of `clocks` and of `simple-audio-card` | done |
| SND8c | `clock-v1` and `drivers/clock/bcm2711_cprman`: rates from the PLLs the firmware runs, MASH dividers, a shared clock never retuned under another consumer | done |
| SND8d | The links' consumer halves (`lib/linkclient`: DMA channels and clocks) and the serve loop's posted-call wake | done |
| SND8e | `drivers/audio/bcm2711_pwm`: PWM1 under DMA with error-feedback noise shaping, the in-band noise measured | done |
| SND8f | `codec-v1` and the codec drivers: `ti,pcm5102a`, which has no control port, and `ti,pcm5122` over I2C | done |
| SND8g | `drivers/audio/bcm2711_i2s`: the PCM block under DMA, bit and frame clocks driven or followed as its link states, composed with its codec | done |
| SND8h | The image: the first-party PWM-audio overlay (`status`, `dmas`), the jack pins' function in `config.txt`, and the overlay writer in `tools/mkimage` | done |
| SND9 | `lib/sound`: the registry, AU and WAV complete, the sandboxed decode seam, the fuzz target | done |
| SND10 | `userland/apps/play`, with and without the curses interface, backgroundable | done |
| SND11 | `drivers/audio/hda`: controller, CORB/RIRB, stream descriptors, the pure-graph codec walk; the QEMU `intel-hda` vertical | done |
| SND12 | `lib/sound`: FLAC, decoder and feature-gated encoder, verified by round-trip and against each stream's own STREAMINFO digest | done |
| SND13 | Seat integration: the lease followed through the kernel's notice, pause-and-resume on the exact frame, notifications dropped, the capture count published as a notice; the seat vertical | done |
| SND13.1 | The two-session vertical: a fast user switch between two signed-in accounts, the departing session's stream held and resumed on its frame | blocked: needs the login vertical harness (`plans/NEW-DESKTOP-LOGIN.md` G7.3) |
| SND14 | `userland/apps/music`, the shared engine `lib/player`, and the picker's folder pick | done |
| SND15 | Desktop integration: device controls and their room, the machine baseline, locations, the Settings pane, the taskbar volume control and recording indicator, Switchboard, sysinfo, the `audio:` resolver, media types, `audioctl` | done |
| SND16 | `lib/sound`: MPEG audio Layers I/II/III, verified against the ISO compliance limits | done |
| SND17 | `lib/sound`: Ogg container and Vorbis I, over the shared fast transform that MPEG audio's filterbanks then use too | done |
| SND18 | `lib/sound`: Opus in Ogg, verified against RFC 8251's conformance vectors | done |
| SND19 | HDMI audio on the Pi 4, over a native display engine — §Native HDMI on the Pi 4 | in progress |
| SND19a | `lib/dmaengine`: the `dmaengine-v1` controller endpoint and the freestanding bring-up and serve loop, written once over the class traits; `drivers/dma/bcm2835` moved onto it | done |
| SND19b | The matched bind key: a driver learns its own node's match keys from `hw_self_node` and which of its bind keys matched through `lib/devmatch`'s rule, so one driver serves a binding family's variants | done |
| SND19c | DMA4 (`brcm,bcm2711-dma`) in the Broadcom DMA driver: the 40-bit engine's register model and control blocks, beside the legacy engine, both reading the one request-cell binding | done |
| SND19d | The hardware tree describes the devices SND19 binds: thirty-two resources a node, and every register window carrying its `reg-names` name, looked up by name | done |
| SND19e | Interrupt lines through a second-level controller: the `InterruptLine` role (`plans/SUPPLIERS.md` SL4) over `irqline-v1` (`plans/GPIO.md` G1), and `drivers/irq/brcmstb_l2` | done |
| SND19f | `lib/clock`, the `clock-v1` server every clock controller shares, with its exact and floored policies; `drivers/clock/bcm2711_dvp`, the HDMI blocks' audio clock gates | done |
| SND19g | The firmware's clocks served over `clock-v1` by the firmware-clocks node's driver, `drivers/clock/rpi_firmware`, beside the ARM clock's frequency mechanism: the core and HDMI clocks floored, each link reaching only the clock its selector names, admitted by the mailbox service by caller and clock | done |
| SND19h | I2C transactions (`plans/I2C.md` I1–I4): the shared-memory transfer protocol, target and bus links, the BCM2835 controller and every consumer moved onto them | done |
| SND19i | `drivers/bus/i2c/brcmstb`: the HDMI blocks' DDC controllers, repeated START and all (`plans/I2C.md` I9) | done |
| SND19j | `lib/edid`: EDID 1.4 with CTA-861 and DisplayID extensions — timings, the sink's audio descriptors and speaker allocation, the HDMI data blocks — fail-closed and fuzzed; the HD Audio driver's ELD read through it | done |
| SND19k | The display that follows its output (`plans/DISPLAY.md` D12): no output, an output arriving and leaving, a new mode published and every client reconfiguring onto it | done |
| SND19l | `encoder-v1` and the `Encoder` role: the display engine drives each encoder through its connector state, its modes and the phases of a mode set | done |
| SND19m | `drivers/display/bcm2711_hvs`: the native display engine — the HVS and the pixel valves feeding the HDMI outputs — taking the display over from the firmware | done |
| SND19n | `drivers/display/bcm2711_hdmi`: encoder, PHY, clocks, hotplug, EDID over DDC, the mode chosen, InfoFrames, SCDC | done |
| SND19o | HDMI audio in `drivers/display/bcm2711_hdmi`: MAI fed by DMA4, N/CTS from the TMDS clock, IEC 60958 framing and channel status, the audio InfoFrame; an endpoint whose facts follow the sink | done |
| SND19p | The image and discovery: the engine's nodes enabled, the aarch64 port's description of the engine's fixed wiring, the firmware-framebuffer path and `rpi_hvs` retired | done |
| SND19q | The metal run (`plans/PI.md` P17): a Pi 4B with an HDMI monitor on each port, hotplugged, playing through each sink | planned |
| SND20 | `lib/soundtheme`: the asset each `SoundEvent` plays, the shipped theme catalog, the settings document and the cue client, over the `cue-v1` protocol in `lib/abi`; the shipped masters and their build-time family contract in `tools/syshelp` | done |
| SND21 | `userland/system/soundd`: the cue authority, its two authority classes, resolution to silence, and the bounds; the sample-exact QEMU cue vertical | done |
| SND22 | The cue sites: session login/logout, machine startup/shutdown, hotplug attach/detach, the terminal's `Op::Bell`, and the notification area's own cues; the lifecycle QEMU vertical | done |
| SND23 | The user's layer: the session pushes its user's sound policy when it claims the seat, and a chosen file reaches the decoder as a one-shot read descriptor | done |
| SND24 | The user-layer QEMU vertical: a desktop session at the seat with a sound card, its user's choice of a file planted in its store, a layered cue provoked, and the host's capture held to that file's own samples | planned |
| SND25 | The volume's feedback: `SoundEvent::VolumeFeedback` and its synthesised `volume` asset, heard at the default output's own level under a switch of its own, cued by Settings and the icon bar's panel once a settled change is listed applied | done |
| SND26 | `lib/sound`: the Opus encoder — CELT-only packets of one fullband 20 ms frame at a constant bitrate, coded by the decoder's own model — and `encode` split into `encode-flac` and `encode-opus` | done |
| SND27 | `lib/audio::live::Playback`: the queue of a program making its sound as it goes kept as short as the program has shown it can, deepened when it writes late and given back when it no longer needs it | done |

The ledger is worked in dependency order: an item is complete before anything
that depends on it begins, and each carries its own tests and documentation.
Every item through SND19 depends on the one before it. SND20–SND23 depend on
SND9's sandboxed decode seam and on SND12's FLAC codec, which is the shipped
sound set's format, and on nothing later. SND24 depends on SND23, SND25 on
SND15 and SND22, SND26 on SND18, and SND27 on SND4.

**What SND4 guarantees.** The vertical passes on all three Tier-1 QEMU
targets: boot, discovery, signed-bundle autoload of the driver into its own
user process, the published channel, `audiod` adopting the device as the
default sink, and `audiotone` playing through a scripted root shell. A frame
crosses two real process boundaries and two shared PCM rings before it
reaches the card. PASS needs both witnesses — the guest's `AUDIO PASS` and
the host-side check that QEMU's `wav` capture holds every one of the 12 000
signal frames byte for byte — because a mixer that substituted, resampled or
dropped frames would still print the witness. The three ports' captures are
byte-identical over the signal region.

The capture legitimately loses the backend's last buffered tick, so the guest
plays a silence pad and the comparison trims it. The comparison itself is
exact and must stay so: relaxing it to a frame-count tolerance would excuse
genuinely dropped frames, which is the one thing this vertical exists to
catch.

**What SND5a guarantees.** Every FDT port publishes a DMA controller as a
`Dma` node carrying its DMA `LinkDuty` — its endpoint from the reserved
`DMA_CONTROLLER_ENDPOINTS` block, its channel mask in node-relative numbering,
and whether the tree stated one — and one translated `Dma` window per entry of
its bus's `dma-ranges`, flagged `DMA_TRANSLATED` so a window starting at bus
`0` is never read as a plain limit (`plans/OPEN-DEFECTS.md` D178). Each consumer `dmas` entry becomes a DMA `LinkRequest`
naming its controller's endpoint, including a consumer met before its
controller. Both records decode only from their canonical encoding and
`dmaengine-v1`'s frames only at their exact length; `fuzz_dmaengine` holds
that every accepted record and frame re-encodes to its own bytes.

**What SND5b guarantees.** An endpoint in `DMA_CONTROLLER_ENDPOINTS` binds
only for the holder of the DMA `LinkDuty` naming it. `shm_create_dma`
carves one contiguous block below a `Dma` grant's ceiling — the highest free
one, found by the frame allocator's search below the ceiling rather than by
the order of its lists (`plans/OPEN-DEFECTS.md` D173) — maps it
`DMA_COHERENT` in every process that maps it, and reports its bus address
through the grant's window. The region binds its creator's node quarantine:
the creator's own unmap is its word that the device is done, and a creator
that ends still mapping it orphans it, so its frames join the quarantine when
the last mapping goes. `shm_grant_peer` mints a region to the caller an
endpoint's server is serving, and `call_peer_holds` answers the controller
whether that caller holds one of its request lines or a register window; both
answer only about a caller being served, by process instance, and every
delegated mint refuses a recipient that has ended.

**What SND5c guarantees.** `DmaEngine` and `DmaChannel` are the class traits
a controller driver implements, and the endpoint is written once over them in
`drivers/dma/bcm2835` (it moves to a shared crate with DMA4, its second
consumer). A channel belongs to the instance that opened it; a request line and
a FIFO count only once the kernel attests them; every buffer is carved after
every check; the device is stopped before a buffer is unmapped and a chain
freed, and a channel whose reset cannot be issued is withdrawn with both kept.
The Broadcom engine applies every bit of the downstream binding and refuses any
other, holds each block to a LITE channel's limit and each chain to a page of
blocks, and resets every channel its mask leaves it, served or not, before it
declares the device quiesced — ending instead, its memory quarantined, if one
refuses. Host tests drive the driver against a register-level model
that fetches control blocks from simulated memory, asserting every memory-side
access stays inside the channel's buffer. Metal acceptance is SND8's first
transfer.

**What SND6 guarantees.** A node governs its own interface and any sibling it
claims that no node serves; an interface with settings to choose between is
published for nobody and claimed by its function's control interface, which
is published even with no endpoint. Selecting a setting reserves its
isochronous endpoints with the controller before the device is told — a
Bandwidth Error is `NoBandwidth` with nothing changed, a device refusal puts
the old setting back — and a stream schedules every queued slot onto its
endpoint's ring at the frame each interval is due in, restarting a stream that
fell behind on the first frame it can still make and reporting the intervals
it jumped. Every interval is accounted for: moved (an IN interval with its
received length), missed, or failed, with each TD interrupting on completion
and a slot raising one interrupt. A stream's region is created for it and
delegated only to the caller that started it; its notifications go to the
port that caller's attested pid names, bounded by its queued slots
(`IsoLayout::notify_capacity`), and each names the stream by a number its node
advances with every stream it starts, so a late notice of an ended stream
cannot pass for its successor's. A notice the port refuses for room, budget
or memory is held, with those after it, until its room wake or a timed retry,
so its class driver hears of every slot and of the stream's end — with its
device, a controller reset or a halt; a stream whose port is gone, or refuses
it for good, ends. The event ring grows to four page segments where the
controller takes them. All of it is host-tested against the register-level
mock's isochronous endpoint model; the end-to-end vertical is SND7's.

**What SND7 guarantees.** `drivers/audio/usb_uac` binds any USB Audio 1.0 or
2.0 function's control interface by class, claims the streaming interfaces the
function groups with it, and serves each as one endpoint, everything it
reports read from the function's own descriptors and controls. An endpoint is
named for the terminal at the outside world's end of its path; its gain is the
first feature unit on that path with a settable volume, set to the step above
the asked-for level, mute falling back to the class's silence value. A
setting the vocabulary cannot carry exactly is left out. 1.0 rates are set on
the data endpoint; 2.0 rates are read from every route to a clock source — a
programmable selector's every pin, a multiplier's ratio — as the standard
rates its ranges admit, set on the source and read back, and never retuned
under another endpoint running from it, through a shared source or a shared
selector. Streams carry whole intervals paced exactly, follow
explicit feedback, or follow implicit feedback from the function's capture
endpoint, running it for the rate alone when nothing captures. A position is
the device's timeline stamped by slot completion, with skipped and missed
intervals counted as lost; a notice is believed only from its stream's
grantor and only when it names the stream's number, and its port is admitted
to the host controller alone. Every stream start re-establishes its interface
— claim, setting, rate, gain — so a controller reset, which forgets all of it,
costs nothing but the frames in flight: a data or feedback stream it ends is
started that way again, and one that cannot be faults the endpoint and tells
the mixer. A prime holds the whole slots the ring fills for the start, which
queues them — or one slot of counted silence when none is held, so a started
endpoint always has something in flight to finish. A configuration that
fails part-way puts the previous one back. The clock-graph walk is bounded, so no topology a device describes can hang
bring-up.

The host controller runs under QEMU: the kernel publishes an xHCI PCI
function on every port it owns the host of, its register window stopping short
of the MSI-X state only the kernel programs (`PciBus::driver_window`), and the
controller driver binds it by class, below a driver naming the exact part. The
vertical `audio_qemu_{aarch64,riscv64,x86_64}` plays the audio fixture through
QEMU's `usb-audio` behind `qemu-xhci` and asserts the capture sample for
sample, recorded past QEMU's mixing engine because `usb-audio` applies its
emulated volume there; with the engine off QEMU labels the file with its
default rate, which the check expects of that card
(`SoundCard::capture_label_hz`).

**What SND9 guarantees.** `lib/sound` decodes AU and WAV completely, as
§`lib/sound` defines, and a player reaches it only through
`lib/sandbox::audiodecode`: a long-lived worker under a supervised session,
handed the file's length and never the file, that asks for the pages its
decoder reads. It holds them in a bounded least-recently-used cache keyed by a
seed the owner draws, asks for the read that missed plus the pages a
sequential decode reads next — one exchange a window — and refuses a request
that needs more of the file at once than the cache holds rather than asking
for ever. The owner believes a reply only once it holds against what was
asked. A replacement worker is brought back to the stream's position by
seeking, or by decoding up to it where the stream cannot seek; one that finds
another stream, or a stream that fails its worker twice at one position, is
given up. Every owner — the engine, the tag reader and the cue authority —
hands a request to the worker through one step, `supervise::send_waiting`.
`CACHE_PAGES`, `MAX_NEED_BYTES`, `MAX_BLOCK_FRAMES` and `LIMITS` are
the sandbox's fixed input-byte and output-frame ceilings. `fuzz_sound` is
registered with `cargo xtask fuzz`.

**What SND10 guarantees.** `play` is a command bundle that decodes each file
in SND9's sandboxed worker, handing it page reads and never the file, and
plays the list into one `audio-v1` stream while the rate, sample format and
channel layout hold — gapless across files and passes. A change of shape
drains the stream to its last frame before the next opens. Start, duration
and passes are exact to the frame, a resume starts on the frame the pause
stopped on, a seek discards what is queued, and a level step never rises
above unity. A file that cannot be opened, decoded or read is left out or cut
short once, with its reason on standard error and fd 3, and the exit status
says so. Playback runs on its own loop; the curses interface is a thread that
paints from the status at most every 50 ms and only while the process holds
its terminal, so a backgrounded `play` keeps playing and Ctrl-Z pauses, stops
and resumes on the same frame. A notification the mailbox has no room for is
held by the service until the player drains, the under-run totals are the
service's own count for each stream, and a wait or watch that
fails ends playback with its reason rather than spinning. The engine is
host-tested over the real decoder; the `play` verticals on all three QEMU
targets plant the shared signal as a file and assert the capture holds
exactly the signal.

**What SND11 guarantees.** `drivers/audio/hda` binds any HD Audio controller
by its class code, which the kernel publishes on every PCI host it owns with
its message interrupt routed — through MSI where the function has no MSI-X,
as QEMU's `intel-hda` has not. Bring-up stops whatever an earlier instance
left running, resets the controller, starts its command and response rings
and its DMA position buffer, and reads every codec that announces itself from
its own widget capabilities, connection lists and pin defaults, with no
quirk table. Outputs are routed back to converters of their own, an
association's analogue pins carried as one output of up to eight channels; a
pin without a converter of its own plays an output's front pair, and plugged
headphones silence the speakers they share one with. Inputs sharing a
converter refuse to run together. HDMI and DisplayPort pins are named for
their monitor from its ELD, present while it is valid, and told their channel
count by an infoframe. A codec command parks on the response ring's interrupt;
a period that ends meanwhile is cleared in the controller and kept, and a
command that times out restarts both rings rather than mistake a late answer
for the next. Streams run over four periods with the one after the one
playing always written, positions read from the position buffer. The engine
is host-tested against a register-level controller model and modelled codecs;
the `intel-hda` verticals on all three QEMU targets assert the capture holds
exactly the signal, apart from whole codec buffers QEMU itself reports
discarding: its `hda-output` refills an 8 KiB buffer by the virtual clock and
drops the lot (`hda_audio_overrun`) when a stall of its main loop lets the
buffer fill before the backend drains it, so the run logs that trace and the
comparison allows exactly one buffer's frames for each, and nothing else.

**What SND12 guarantees.** `lib/sound` decodes FLAC (RFC 9639) completely,
native and in Ogg: every subframe kind and order, both Rice parameter widths,
the escape partition and wasted bits, all four stereo decorrelations, every
block size, width (4 to 32 bits, a 33-bit side channel included) and header
code, and every metadata block — the Vorbis comment's fields as tags and its
channel mask as the layout, the cuesheet's tracks as cues, the seek table for
seeking, the rest checked and stepped over. Every frame is checked against its
CRC-8 and CRC-16 and its place in the sequence; a stream decoded whole and in
order is checked against its `STREAMINFO` MD5 and ends in
`FlacDigestMismatch` where they differ. A frame is held to twice its verbatim
size — verbatim is always open to an encoder — which bounds what one decode
call reads, and the sandbox worker's page cache is sized from the figure the
crate states (`max_working_set`). Seeking bisects the stream's own frame
headers, narrowed by a checked seek table; in Ogg it bisects pages on the
frame each opens, never trusting a granule. The Ogg reader verifies every
page's CRC and sequence and reads one logical stream among interleaved
others; links chained after it are SND17's. The encoder, behind the off-by-default
`encode-flac` feature, is a core that emits exactly the constructs it is told
(refusing any frame past the decoder's bound) under a chooser that picks the
cheapest; both halves share one format model. Conformance rests on RFC 9639's
own three reference-encoded example streams, which decode to the samples the
RFC lists and their digests; the round trip is the breadth check; the fuzz
target drives every construct natively and in Ogg. The `play` verticals now
plant the signal as FLAC, so the capture assertion holds the decoder and the
sandboxed worker bit-exact on all three QEMU targets.

**What SND13 guarantees.** A seat's speakers and microphones serve the room
its display lease describes, and only that room's login session moves frames.
The kernel attests each process's innermost login session (a session a
credential-switching spawn founded) in its `Origin`, and the boot seat's
`DisplayLease` notice carries the holder's login session and the lease's phase
— held, handed over, back with the text console — readable only by the display
and audio services. `audiod` follows it: `route::Room` is the room,
`route::admit` decides each stream, and a stream outside the room is held at a
frame boundary and told `SeatInactive` (a paused one too) and resumes on that
frame; a notification outside the room is dropped, what it queued and what it
writes while outside alike; sources follow the room as sinks do. Until the
lease is read the room is nobody's, and a room change first hands each
source's captured frames to the streams the old room admitted. An endpoint
with nothing live — streams paused, held, or at a stop they scheduled — winds
down: a sink plays out what the device already holds, so a resume is exact; a
source stops and drops what it captured past its streams' positions. It is
clocked again for a stream that goes live during that drain, and its gains are
rebalanced whenever the live set changes. `audiod` publishes the number of
capture streams moving frames as the `AudioCapture` notice, which only it may
publish, for the indicator SND15 draws. A stop scheduled before a start ends
the segment on its frame. The seat vertical runs on all three QEMU targets:
`audiotone seat` takes the seat, pauses on a named frame, hands the seat over,
plays on while held, and takes it back; the guest witnesses the hold and the
resume on that frame, and the host asserts the capture is the signal exactly,
silent only there. A client that corrupts its own ring now faults its own
stream alone rather than losing the device for every user.

**What SND16 guarantees.** `lib/sound` decodes MPEG audio completely (the
format's bullet below): MPEG-1, MPEG-2 and MPEG-2.5, Layers I, II and III, to
`F32`. A stream is believed only where three frames agree, a free-format
frame is measured from the next agreeing one, a protected frame's CRC is
checked, and a sync with nothing agreeing after it, junk between frames, and
ID3 and APE tags are stepped over. The first frame fixes the channels; a mono
frame in a stereo stream drives both channels' filterbanks with its one
channel — at the subbands for Layers I and II, at the spectrum for Layer III
— so each output's filter state follows what it carries, and a stereo frame
in a mono stream is refused. Xing's and VBRI's frame count is held to
(`MpegTruncated`), and LAME's delay and padding, where its own CRC vouches
for them, are trimmed with the decoder's 529. Seeking is exact: frame headers
are walked from an index of every 32nd frame passed, and the preroll decodes
the frames the target's filterbank state depends on — two for Layers I and
II; for Layer III one at MPEG-1, two at the lower rates — and as many before
them as fill the reservoir. Each frame is read whole before any state moves,
so an input answering "not yet" changes nothing. Conformance rests on the
ISO/IEC 11172-4 compliance streams, which the tree does not carry: each
decodes within one 16-bit step of its reference output, inside the standard's
accuracy limits. In the tree, every stage is checked against the standard's
formula evaluated directly, streams written in the tests drive the framing,
tags, CRC, free format, mode, trim and seek behaviour end to end, and the
fuzz target writes streams in every layer and family that lean on the
reservoir and holds them to exact seeks.

**What SND17 guarantees.** The Ogg container is read in full: a link's
streams opened together, the first whose codec is decoded here read and the
others stepped over, and chained links read one after another, each with its
own codec, rate, channels and tags. Where a link ends is found by bisecting
the file on its serials, so a chain costs a few probes a link, and bytes
trailing the last link end the file. `PcmSource` reads a link at a time:
`next_link` moves on and `open_link` returns to one, the sandbox protocol
carries both (an open names its link, a replacement worker comes back to the
link it left), the engine plays a chain's links as one entry — gapless while
their shape holds, an extent measured over the whole file, a seek within the
link heard — and both players name each link as it opens; `soundd` reads a
chained cue through its links of one shape. Vorbis I decodes completely (the
format's bullet below) to `F32`, its inverse MDCT on the shared transform,
which MPEG audio's filterbanks moved onto too. The mapping's granules place
and trim the stream, and every other page's granule is held to the samples
decoded, a non-audio packet refused, so a seek — bisecting the granules —
lands exactly where decoding from the start does. A setup is bounded at many
times what any encoder writes, a packet at the most its block can consume.
Conformance rests on libvorbis's own decodes, kept beside its streams in the
tree (the one format besides FLAC to keep foreign streams, for want of an
output a stream can state): stereo with block switching, mono at 8 kHz, 5.1,
and a stream written in the tests in the constructs libvorbis's encoder never
writes, each within one 16-bit step. The specification's formulas evaluated
directly check every construct, Ogg streams written in the tests drive the
granules, chains, multiplexing and seeks, and the fuzz target corrupts
libvorbis's streams beneath resealed pages and holds every link to the
invariants, a seek's block to the decode from the start among them.

**What SND18 guarantees.** Opus decodes completely: SILK, CELT and hybrid
frames at every bandwidth and frame size, packets of up to 120 ms in all four
framing codes held to RFC 6716's framing requirements, mono and stereo, every
mode switch with and without a redundant frame, each layer's concealment for
the empty frames discontinuous transmission leaves, and channel mapping
families 0 and 1 from mono to 7.1, 6.1 included — which put a rear centre in
the PCM vocabulary for every layer, the mixer's folds, HDMI's allocation, USB
audio's clusters, virtio's maps and the FLAC, Vorbis and WAVE layouts among
them. SILK is the reference's fixed point bit for bit and CELT libopus's float
build's arithmetic. The Ogg mapping places the stream by its pre-skip and
granules and refuses a timeline at odds with its samples; a seek lands on its
frame exactly and decodes on from 160 ms before it, so its samples converge
onto the decode from the start. Every packet of RFC 8251's twelve conformance
vectors ends in the encoder's range state, the stereo decode is within one
16-bit step of each reference, and both channel counts are within 2e-7 of
libopus 1.4's float decoder. In the tree, nine streams libopus encoded with
every packet's settings forced keep libopus's decode and each packet's range
state beside them. The Ogg layer shared with Vorbis now refuses a stream
whose serial a later link carries and one whose pages are lost behind
another's damaged page, and the fuzz target drives libopus's streams through
every link invariant, chained among Vorbis ones.

**What SND26 guarantees.** `lib/sound` writes Opus, behind `encode-opus`:
CELT-only packets of one fullband 20 ms frame, mono or stereo, the size a
constant bitrate from 6 to 510 kb/s sets, with the identification header a
container carries and a pre-skip of 120 samples. The frame is coded by the
decoder's own routines, so after every frame the encoder holds the decoder's
state. In the tree, every packet decodes through SND18's decoder to the
encoder's own range state; tones, noise and stereo come back within floors
of their signal at each bitrate tested; an onset's pre-echo stays at least
15 dB under it; silence decodes to silence; an Ogg stream of the packets
plays in time with its input; every bound is refused without changing the
encoder; and a frame refused as an overrun, which only an encoder defect
makes, is undone, the packets after it a fresh encoder's. The FLAC encoder's
feature is `encode-flac`.

**What SND27 guarantees.** The three emulators' streams start at 43 ms of
latency and stay there while their programs keep up. A program held up is
heard to be once: the queue then holds as much as that lateness drained of it
and 21 ms over, up to 171 ms at 48 kHz, and gives an eighth of what ten
seconds did not need back at a time. The measure is the client's own, what
its queue was drained of before it was refilled, so the device's period stays
the service's business (invariant 3). `cushion`'s tests hold it against a
simulated device: no gap and no added latency for a prompt program at any
period, one gap for a lateness that recurs, no growth for a program that
cannot keep up, and a dry clock-paced queue filled with silence once.

**Why the two capabilities sit in SND4 rather than beside the ABI.** A
capability is added with the subsystem that enforces it, never ahead of it: it
needs a live holder and a live enforcement point in the same change, and
`CAP_AUDIO_DEVICE`'s holder (`audiod`) and enforcement point (the kernel, at
the driver's restricted-sender endpoint) both arrive with SND4, as do
`CAP_AUDIO_CAPTURE`'s. SND2's wire surface therefore names the authority in
prose and the constants land with the code that checks them.

**Why the two seams come before the decoders.** SND5 and SND6 are the plan's
priority and sit immediately after the working base, ahead of everything that
makes a file play. Both are **cross-cutting**: the DMA-engine seam is what SPI,
SD and UART will want next and the only reason any Pi audio path is currently
unreachable, and isochronous transfers are the gate on every USB device class
that streams — audio first, cameras later. Both are also independent of the
audio engine, so neither is waiting on SND3. Landing them next, with their
first consumers immediately behind them (SND7, SND8), means the stack proves
itself on the two most widely-owned pieces of audio hardware — a USB headset or
DAC, and a Pi's own outputs — before it grows a sixth file format. A file
format is worth nothing on a machine with no sink.

## What it is

**One path, one clock, one mixer, one authority.** Every sample any program
plays reaches the hardware by exactly the same route, and there is no second
route to reach for. That single sentence is the whole design, and everything
below is what it costs to mean it.

It is worth being precise about what is being avoided, because "avoid Linux's
mess" is not a design.

- **Linux** has OSS, then ALSA (a kernel PCM layer *and* a userspace library
  *and* a plugin chain — `dmix`, `dsnoop`, `plug`, `softvol`), then
  PulseAudio, then PipeWire, with JACK beside them. Four client APIs, three
  independent mixing-and-resampling implementations, two routing policies, and
  a per-application configuration file deciding which one a program gets. The
  kernel API leaks the DMA ring's geometry into every application as
  "period size" and "buffer size", so every program re-derives latency from
  numbers it should never have seen. Codec support is a per-board quirk table
  (one vendor's codec file is twelve thousand lines of "this laptop wired pin 0x1b
  to the speaker"). Device access is a group-membership check, not a
  capability.
- **Windows** is cleaner — WASAPI, one engine, endpoint objects — but exclusive
  mode is literally a second path that bypasses the mixer, and it exists
  *because* the shared path resamples everything to a "mix format" the user
  sets in a control panel. Effects processors load into the audio service.
- **macOS** is cleanest — one HAL, one clock per device, `coreaudiod` — and is
  the model worth beating. It is beaten on three points: audio is not bound to
  the seat (a fast-user-switch does not arbitrate it), capture is gated by
  consent prompts rather than by an unforgeable capability, and decoding
  untrusted media happens with far more authority than a decoder needs.

TAIRiX's answers, stated as binding invariants:

1. **One transport, no bypass.** One client surface (`lib/audio`'s stream
   client over `audio-v1`), one mixer (`audiod` running `lib/audio`'s engine),
   one device contract (`audiochan-v1`). No exclusive mode, no raw device node,
   no "pro" path. The single path is low-latency enough that nothing wants to
   bypass it: the mixer adds **exactly one device period** of latency and
   nothing else.
2. **Bit-exactness is a property, not a mode.** The reason Windows needs
   exclusive mode is that its shared path resamples and re-quantises
   unconditionally. Remove the cause and the mode is unnecessary: TAIRiX's
   device runs at a rate *chosen from the streams present*, and a single
   stream at unity gain whose rate and format the device accepts reaches the
   hardware unaltered. That is a testable claim and it is this plan's headline
   test, not a marketing line (§Verification).
3. **The device is a clock, and the clock is exported.** Every period, the
   driver reports the pair (device frame position, `Time64` it was sampled at).
   The mixer maintains the linear map per device and hands it to clients. A
   client therefore writes *at a frame position*, so gapless playback and A/V
   sync are exact arithmetic rather than a guess. There is no period/buffer
   API: a client states a latency target and is told the latency it was
   granted.
4. **The seat owns the sound exactly as it owns the screen.** A sink is leased
   to a seat. A session that does not hold the lease has its streams **paused
   at a frame boundary and told so** — never silently mixed into the active
   user's speakers, never silently discarded. Fast user switching pauses and
   resumes at exact positions.
5. **Capture is an unforgeable capability with a consequence no program can
   suppress.** `CAP_AUDIO_CAPTURE` gates opening a source — a microphone, or a
   sink's own mix; beyond it, every live capture stream is machine state
   published through the System Information API and raised as a system
   notice, so the session draws a recording indicator the recording
   application cannot touch.
6. **Untrusted bytes never decode in a process holding a stream.** Every
   file format decodes in a minimum-capability sandbox worker holding the two
   pipes its owner wired and nothing else. MP3, Vorbis and Opus decoders have a long
   CVE history and every other system runs them with far more reach than they
   need.
7. **Nothing spins and nothing ticks.** The driver parks on the device
   interrupt, the mixer parks on {device notify, client doorbells, control
   endpoint}, a client parks on its ring's space-available notify. The device's
   own period interrupt is the only timer in the stack.
8. **Glitches are accounted to the frame, never hidden.** A sink that could not
   produce its mix in time emits silence for exactly the frames it missed and
   records their positions. The position never lies, so a client resynchronises
   exactly instead of drifting.
9. **The device's capabilities come from the device.** An HDA codec is read
   from its own widget graph and pin configuration defaults. There is no quirk
   table, and there could not be one: a board name in shared code is forbidden.

## Where each piece lives, and why there

| Piece | Home |
|---|---|
| File decoders (AU, WAV, FLAC, Vorbis, Opus, MPEG audio), their containers, and two encoders (FLAC and Opus, each feature-gated) | `lib/sound` |
| Mixing, format conversion, resampling, channel mapping, the clock model, routing policy, the client half | `lib/audio` |
| The device-channel serve loop every audio driver runs | `lib/audiochan` |
| Client stream ABI (`audio-v1`) | `lib/abi/src/audio.rs` |
| Device-class facts and PCM vocabulary | `lib/abi/src/driver/audio.rs` |
| In-region PCM ring transport | `lib/abi/src/driver/audio_ring.rs` |
| Device-channel control plane (`audiochan-v1`) | `lib/abi/src/driver/audio_channel.rs` |
| DMA-controller channel class trait | `lib/abi/src/driver/dmaengine.rs` |
| Sandboxed decode | `lib/sandbox::audiodecode` |
| The mixer/router service | `userland/system/audiod` |
| Drivers | `drivers/audio/<leaf>/`, `drivers/dma/<leaf>/` |
| The command player | `userland/apps/play` |
| The desktop player | `userland/apps/music` |
| The cue protocol and its event vocabulary (`cue-v1`) | `lib/abi/src/sound_cue.rs` |
| The desktop sounds' assets, shipped themes, settings and cue client | `lib/soundtheme` |
| The cue authority | `userland/system/soundd` |
| The shipped sound masters, planted | `/System/Audio/Sounds/<Theme>/` |

The split between `lib/sound` and `lib/audio` is the tree's own precedent
applied: `lib/image` decodes picture files and `lib/raster` draws pixels, so
`lib/sound` decodes sound files and `lib/audio` moves samples. Neither knows
the other. A decoder answers PCM and has no idea a device exists; the engine
mixes PCM and has no idea a file format exists. The one place they meet is a
player, which reads a file through the sandbox and writes PCM to a stream.

`lib/audiochan` is separate from `lib/audio` for the reason `lib/netchan` is
separate from `lib/net`: a driver process must not link the mixer. The driver
serves; the mixer is the one client.

## The layers

### `lib/sound` — the decoder registry, and its two encoders

Shaped exactly like `lib/image`, because it is the same job on a different
medium: `SoundFormat` / `sniff` / `probe` / `open` dispatch, one private module
per format, `DecodeLimits` weighed **before** a buffer is allocated,
format-namespaced `DecodeError` variants, `no_std`, `forbid(unsafe_code)`,
fallible allocation through `tairix_util::fallible`, checked arithmetic on
every untrusted value, every test input synthesised in test code, and a
structure-aware generator per format in one registered fuzz target.

The synthesised-input rule has exactly one exception, and it is FLAC's, for a
reason that does not generalise: a FLAC stream carries the digest of its own
decoded samples, so a foreign-encoded fixture states its own expected output
and needs no reference PCM beside it and no hash of ours to maintain. That is
what the rule was protecting against, so a handful of such streams are
committed as the conformance oracle no other approach gives that format
(§Verification). Every other format synthesises, and a fixture that cannot
verify itself is not an exception waiting to be granted.

A decoder answers a **`PcmSource`**: declared rate, channel count and channel
map, sample format, total frame count where the container states one, and
`next_block` yielding interleaved frames. Seeking is a separate, *optional*
capability a format either has (FLAC's seek table, an Ogg page's granule
position, MPEG audio's frame headers walked from the frames already passed) or
honestly does not; a format with no seek structure reports seeking as unavailable rather than
scanning the file and calling the result a seek.

The decode is **pull, bounded, and streaming**: nothing decodes a whole file
into memory, because a player must start a four-hour recording on a machine
with a gigabyte of RAM. The block size is the caller's, and a decoder that
cannot answer a block without allocating more than its limits allow refuses
before allocating.

`plans/VIEW.md`'s doctrine binds here unchanged: **every format claimed is
claimed completely**, and a variant that would be half-read is refused by name
rather than guessed at. What "complete" means per format:

- **AU** (Sun/NeXT `.au`/`.snd`) — both the sampled encodings and the ADPCM
  ones: 8-bit G.711 μ-law and A-law; linear 8/16/24/32; IEEE float 32/64;
  fixed point 8/16/24/32; and ITU G.721 4-bit, G.722, and G.723 3-bit and
  5-bit ADPCM. Header-declared and unknown-length (streamed) forms, and the
  annotation field. Refused by name, each for its own reason: the encodings
  that are not sampled audio at all — fragmented sample data, DSP programs,
  and music-kit DSP commands — because turning them into samples would be
  fabrication rather than decoding; and the three DEC emphasis/compressed
  16-bit variants, whose emphasis curve and compression the format never
  specifies, so a decoder could only guess at them.
- **WAV** — RIFF and RF64/BW64 (so a file over four gibibytes is read, not
  truncated); PCM 8-bit unsigned and 16/24/32-bit signed; IEEE float 32/64;
  A-law and μ-law; MS-ADPCM and IMA/DVI ADPCM; `WAVE_FORMAT_EXTENSIBLE` with
  its channel mask and format GUID; the `fact`, `cue`, `smpl` and `LIST INFO`
  chunks; odd-length chunk padding; and a `data` chunk whose declared size
  disagrees with the file (the file wins, and the disagreement is reported).
  Refused by name: MPEG-in-WAV and GSM 6.10 — a container smuggling another
  codec is that codec's decoder's job and routing to it silently would make the
  WAV module a dispatcher.
- **FLAC** — native and Ogg-encapsulated; constant, verbatim, fixed and LPC
  subframes at every order; Rice partitioning at both parameter widths, the
  escape partition, and wasted bits; all four stereo decorrelations; every
  block size and bit depth the format allows including the 8/12/16/20/24 and
  32-bit cases; the `STREAMINFO`, `SEEKTABLE`, `VORBIS_COMMENT`, `CUESHEET`,
  `PICTURE` and `APPLICATION` metadata blocks; and both frame-header sync
  variants with their CRC-8 and CRC-16 checks.

  FLAC is the one format that can **prove its own decode**: `STREAMINFO`
  carries the MD5 of the unencoded samples, so a full decode is verified
  against the stream's own claim — which is independent of us exactly when the
  stream was encoded elsewhere, the case that makes it a conformance oracle
  rather than a consistency check (§Verification is careful about which). That
  needs an MD5 implementation, which `lib/crypto` deliberately does not carry
  because MD5 is broken as a cryptographic hash. This is not a cryptographic
  use — it is an integrity check on our own arithmetic — so it lands as a
  plainly-labelled interop digest inside `lib/sound`, not as a `lib/crypto`
  primitive, and nothing security-relevant may reach for it. A mismatch is a
  decoder defect, reported as a decode failure rather than passed off as audio.

  FLAC is also **encoded** here, behind an off-by-default `encode-flac`
  feature, so no shipped binary carries it (§The FLAC encoder).
- **MPEG audio** — MPEG-1, MPEG-2 and MPEG-2.5 Layers I, II and III. Layer III
  is what "MP3" means and is the reason the format is claimed; Layers I and II
  are the same framework's earlier members and fall out of the same header
  parse, filterbank and allocation tables, so claiming Layer III and refusing
  its two siblings would be half-reading the format. Complete means: every
  sample rate and bitrate including free format; mono, dual-channel, stereo and
  joint stereo with both MS and intensity coupling; the bit reservoir; the
  Huffman table set including the count1 tables; the IMDCT with block-type
  switching, aliasing reduction and the overlap-add; the polyphase synthesis
  filterbank; CRC-protected frames; the Xing/`Info` and VBRI headers; **LAME
  gapless delay and padding** (a gapless album is the whole point of reading
  the tag); and ID3v1, ID3v2 and APE tags skipped rather than misread as
  frames. A stream that begins mid-frame is resynchronised by a
  multiple-frame-header agreement, never by the first byte pair that looks like
  a sync word.
- **Ogg** — the container in full: page structure and CRC, packet assembly
  across page boundaries and across continued packets, granule positions,
  multiplexed logical streams, and **chained** physical streams (a stream
  concatenated onto another, which is how internet radio dumps arrive and which
  most decoders quietly truncate). Over it, two codecs:
  - **Vorbis I** — the three headers and their codebooks (all three VQ lookup
    types), floor 0 (LSP) and floor 1, residues 0, 1 and 2, channel coupling,
    the mode/mapping tables, window and MDCT at both block sizes, and the
    `OggVorbis` granule convention including the first and last packet's
    trimming.
  - **Opus** (RFC 6716) — SILK (narrow/medium/wideband, the range decoder, LSF
    and LTP, stereo prediction and unmixing, packet loss concealment's decoder
    side), CELT (MDCT, PVQ, band energy, spreading, folding, anti-collapse,
    the post-filter, transient handling), the hybrid mode and the mode
    switching between them; the TOC byte and all four packet codes including
    code 3's padding and CBR/VBR frame counts; and the Ogg encapsulation's
    `OpusHead`/`OpusTags`, pre-skip, output gain and granule mapping. Its
    CELT layer is encoded too, behind `encode-opus` (§The Opus encoder).

  Opus is by a wide margin the largest single item in this plan and is staged
  last for that reason. Its saving grace is that RFC 6716 ships both a
  reference decoder and a conformance vector suite, so "complete" has an
  external oracle rather than our own opinion.

A format is one module unless it is genuinely more than one codec, which is
`lib/image`'s rule: Ogg is `ogg` for the container plus `vorbis` and `opus` for
the two bitstreams, and neither codec knows the container or the other.

**The shared transform.** Vorbis's MDCT spans 64 to 8192 points and CELT's
the multiples of 2, 3 and 5 its frame sizes make, so a direct form is out of
the question for either: one mixed-radix FFT (`lib/fourier`'s, of radices 2, 3, 4
and 5) and the MDCT and DCT over it serve both, and arrive with Vorbis. MPEG
audio's filterbanks — the synthesis's 32-point matrixing and Layer III's 36- and
12-point IMDCTs — are direct forms until then, a small fraction of a core but
not the efficient form, and move onto the shared transform in the same
change: its 9-point FFT for the IMDCT and its 16-point for the matrixing,
each held to the direct form it replaces.

#### The FLAC encoder

FLAC is encoded as well as decoded, behind the off-by-default `encode-flac`
feature, and it earns its place three times over.

**The test story needs it, and this is the argument that decides it.** The
no-committed-fixtures rule means every test input is assembled in code, so a
decoder's tests must *emit* the format. `lib/image` shows where that leads:
613 lines of `png_fixture.rs`, `vp8_fixture.rs` and `vp8l_fixture.rs` — partial
encoders in all but name — and `png_fixture`'s own docs record that it is
shared rather than private precisely because a second consumer needed it. FLAC's
bitstream is not PNG's chunk-and-CRC: emitting a valid frame means LPC
subframes, Rice partitioning, wasted bits, stereo decorrelation, two CRCs and
the stream digest. A `flac_fixture.rs` that could exercise the decoder's whole
surface *is* an encoder, written somewhere it cannot be reused, documented or
fuzzed. Writing it once, properly, is less code than the three ad-hoc emitters
that would otherwise appear — the plan's own no-duplication rule reaching the
same answer §27 does.

Its three consumers:

1. **Round-trip property tests.** Encode synthesised material, decode it,
   assert identity — across every block size, bit depth, channel count,
   subframe type and partition shape. This is a *breadth* oracle and is
   honestly labelled as one: it proves the two halves agree, not that either
   matches the specification. Spec conformance stays where it already is —
   each stream's own `STREAMINFO` digest, and real files where a bug is
   suspected. A round-trip that passed while both halves shared a
   misreading is the failure mode, and is why it is the second oracle and
   not the first.
2. **The structure-aware fuzz generator** the charter requires per format.
   A generator that emits well-formed streams and then perturbs them reaches
   the decoder's interesting paths; one that emits random bytes tests the
   sync scan and nothing beyond it.
3. **The shipped sound assets** (§Default desktop sounds), converted from
   their authored masters by `cargo xtask sound-encode`, as `c-header --write`
   regenerates `include/`. No new tool crate: this is asset orchestration,
   which is xtask's job.

**Shape.** A controllable core under a chooser, because the test consumer and
the asset consumer want opposite things. The tool wants "encode this well" and
takes the chooser: predictor order search, Rice partition order search, stereo
mode selection. The tests want "emit *this* construct" — a verbatim subframe, an
escape partition, wasted bits — which a chooser would optimise away and never
produce. So the core takes explicit per-frame decisions and the chooser is a
thin layer that makes them; only the chooser is optional.

Encoding and decoding share one format model — the constants, the CRC-8 and
CRC-16, the digest, the bitstream reader and writer, the fixed predictors, the
Rice coding — rather than growing a second, divergent one.

**What it is not.** It is not a shipped library: the `encode-flac` feature is
off for every consumer that runs on the machine, so a player, the sandbox
worker and the cue authority carry decode only, and §16.4's curated set is
unchanged. It is not a general audio-encoding surface either: the one other
format written is Opus, for the screen recorder (§The Opus encoder), and no
other gains an encoder until something needs to write it.

#### The Opus encoder

The screen recorder writes WebM with Opus (`plans/CAPTURE.md`), so Opus is
the second format written, behind `encode-opus`, which only the recorder
enables. It is CELT only: every Opus decoder plays a CELT-only packet, and
SILK and hybrid serve speech at bitrates below a recording's. Its output is
raw packets and the identification header, which the WebM muxer carries as
the track's codec private data.

**One model.** A CELT frame is coded by one routine over
`opus::range::Coder`, either end of the range coder: each symbol is handed
the value an encoder writes, which a decoder ignores, and returns the value
the frame carries. The header's flags, the energies, the allocation with its
skip and stereo parameters, the bands' splits, folding and collapse masks,
and the pyramid vector quantiser's enumeration are therefore one definition.
The encoder's analysis — a split's angle, mid and side or the intensity mix,
the forward spreading rotation, the codeword search — runs only where the
coder writes.

**Its choices.** A transform that is the exact inverse of the decoder's MDCT
and overlap-add; eight short blocks where a 2.5 ms block's energy rises
tenfold over the mean of those before it; each energy to the nearest coarse
step and fine cell, a fall held to an eighth of a step a byte of the frame
and a step held to one where the bands after it would otherwise lose the
three bits each keeps (RFC 6716, section 5.3.3); each shape's codeword by
projection onto the pyramid, then a pulse at a time (section 5.3.8);
intensity stereo from a band the bitrate sets, inverted where the channels
anti-correlate, and the channels' downmix wherever a coded angle leaves the
side nothing; dual stereo where the shapes' L1 norms favour it; the spreading
from how peaked the audible bands' shapes are, averaged and held across
frames, normal for an onset (section 5.3.7); a boost of a bit a coefficient
for each 6 dB a band stands over its neighbours' envelope, in frames of 45
bytes or more and to two thirds of a frame (section 4.3.3), so a tone's band
has the bits its level asks for; the allocation's tilt from the spectrum's
slope and the low bands' inter-channel correlation; every band the bitrate
reaches; and no pitch pre-filter. Only basic float operations and
`tairix_util::mathf`, so every target writes the same packets.

**What it is not.** Not variable bitrate, not a frame other than 20 ms, and
not SILK, hybrid or a multistream mapping.

### `lib/audio` — the engine

Host-tested, `no_std`, no I/O, no window, no syscall. Everything that decides
*what samples come out* lives here so it can be tested without a machine:

- **The PCM vocabulary** — `SampleFormat` (u8, s16, s24 packed and in 32,
  s32, f32), `ChannelPosition` and `ChannelMap`, `Rate`, and `Frames`, a
  newtype over `u64` used for every position.
- **Conversion.** One saturating converter per (source, destination) pair,
  dispatched through `lib/cpuops` so a machine with SIMD uses it and one
  without is still correct. Dither is applied only where the destination is
  *narrower* than the source, is triangular-PDF by default, and is
  switchable off — because dithering a bit-exact path would destroy the
  property invariant 2 promises.
- **The mixer.** Accumulates in `f32`, applies per-stream gain once, and makes
  exactly one saturating conversion to the device format. The bit-exactness
  claim is stated precisely rather than vaguely: **a source of 24 bits or
  fewer, at unity gain, at a rate and channel map the device accepts, with no
  other stream live, reaches the device bit-exact** — because a 24-bit sample
  is exactly representable in `f32`'s mantissa and the accumulate is then the
  identity. A 32-bit *integer* source carries 24 bits of mantissa through the
  mix and the crate documents that rather than pretending otherwise; a 32-bit
  *float* source into a float device is exact trivially. An `f64` accumulator
  would make the 32-bit integer case exact too and was rejected: no consumer
  format produces meaningful 32-bit integer audio, and the honest narrower
  claim is worth more than a wider one nobody can hear.
- **One resampler.** A polyphase Kaiser-windowed-sinc with its figures
  *measured* from the built bank's own coefficients rather than asserted in
  prose: passband edge at 0.43 of the lower rate, stopband from its Nyquist,
  ≥ 100 dB rejection and < 0.1 dB ripple. Drivers never resample and clients
  never need to: this is the only resampler in the system and a second one is
  a review blocker.

  The position is an integer input frame plus an integer remainder over the
  reduced denominator — 48000/44100 is 160/147 and the step is exactly that —
  so no floating-point accumulator advances per sample and an hour ends on the
  frame the arithmetic says. The bank holds one row per denominator step where
  the denominator fits, which is every pair in the standard rate family; the
  interpolation weight between rows is then exactly zero. That is the same
  fractional-delay mechanism the linked-domain drifting ratio uses, and it also
  covers the case the plan first overlooked: a **static** pair with no common
  factor needs more rows than a bounded bank can hold, so it interpolates too.
  One code path; the exact case simply never engages the interpolation.

  Two figures fall out of the filter design rather than being chosen: a
  decimating ratio must reach the stopband by the *output's* Nyquist, so it
  needs taps in proportion to the decimation factor (capped, past which the
  transition widens rather than the per-sample work unbounding); and the
  coefficient table depends on the ratio alone, so one bank per (source rate,
  sink rate) serves every stream on a device.

  `lib/util::mathf` gained `exp` for the window and the decibel curve, since
  that module is the one home for `no_std` transcendental maths and a second
  copy in `lib/audio` would be the duplication the charter forbids.
- **Channel mapping.** An explicit matrix derived from source map to sink map,
  with the standard downmix coefficients (ITU-R BS.775) for 5.1 and 7.1 to
  stereo and a documented upmix. A pair of maps with no defined relationship
  fails closed rather than copying channel zero into everything.
- **The clock model.** Per device, a linear fit of (frame position, `Time64`)
  pairs with a rate estimate, so the *actual* rate of a device whose crystal
  says 48000 and whose reality says 47998.6 is known and reported. This is what
  makes cross-device drift a number rather than a mystery.
- **The routing policy.** Which sink a stream lands on, derived from the
  stream's declared role, the seat's lease, and the machine's configured
  default — a pure function of state, so it is host-tested exhaustively.
- **The volume model.** Per-stream, per-application, per-sink and hardware
  gain, resolved into *one* multiply applied in the mix, with hardware gain
  used where the device has it and reported as such so a user interface shows
  one number. The scale is dB with a documented taper; unity is exactly 1.0 and
  exactly bit-exact, which is what makes invariant 2 testable.
- **The stream client** — the half a program links: open, write at a position,
  query the clock, set gain, drain, close, and park on space-available.

### `audio-v1` — the client stream ABI

`lib/abi/src/audio.rs`, held to the syscall table's discipline: versioned,
hashed, and frozen from the first release. It is deliberately small, and
deliberately does **not** expose a period or buffer size.

- `Enumerate` — the sinks and sources the caller may see, each with its
  identity, its `audio:` resource reference, its channel map, its supported
  rates and formats, its jack/presence state, and whether it has hardware gain.
  Each sink names its monitor, and none is listed among the sources
  (**Monitoring**, below).
- `OpenStream { direction, format, rate, channels, map, role, latency_target }`
  — answers the granted latency in frames *and* in `Time64`, the shared ring's
  geometry, and the stream's clock domain. A request the device cannot meet is
  answered with what it *can* meet, so a client adapts rather than failing; a
  request the caller may not make (a source without `CAP_AUDIO_CAPTURE`, a
  monitor of a room not the caller's) is refused, not downgraded.
- `Start`, `Stop`, `Drain`, `Flush` — each at an exact frame position.
- `Clock` — the (frames, `Time64`) pair and the estimated rate.
- `Gain`, `Mute` — per stream.
- `State` — running, paused, `SeatInactive`, `DeviceLost`, with the frame
  position at which the state changed and the underrun/overrun tallies.

`role` is what lets policy be a policy rather than a per-application
configuration file: `Media`, `Communication`, `Notification`, `Accessibility`.
Routing, ducking, and what survives a seat switch are decided from the role by
the one policy function, not by a list of process names.

The ring itself is `lib/abi/src/driver/audio_ring.rs`, shared by the
client→mixer and mixer→driver hops because it is the same structure: a header
carrying producer and consumer positions as **monotone `u64` frame counters**,
plus the sample area. Positions never wrap — at 192 kHz a `u64` frame counter
lasts about three million years — which deletes the entire class of
wrap-around bugs that ring buffers indexed by byte offset spend their lives
fixing. Publication is a release-store of the producer position after the
samples and an acquire-load on the consumer side. **This is a lock-free
protocol, so it carries a `loom` model**; that is not optional.

### `audiochan-v1` — the device channel

`lib/abi/src/driver/audio_channel.rs`, the `net_channel.rs` shape applied to
audio, with `lib/audiochan` the serve loop every audio driver process runs.

**Built.** `lib/abi::driver::audio::Audio` is the class trait every audio
engine implements and the serve loop is written once over;
`AudioChannelServer` is its pure per-endpoint handler and `serve` the process
loop. State is per endpoint rather than per channel, because a device presents
several sinks and sources and each is driven independently.
`ConfigureGrant::validate` is the one definition both sides apply to a grant,
so a grant the mixer would refuse to decode is never recorded by the driver —
including one whose period rounds up past its own ring ceiling, which admits
no power-of-two ring at all. The interrupt path *services* rather than merely
notifying: the region is already mapped in the driver, so the period is moved
there and one notify carries the clock pair, instead of two extra process
switches per period on the path whose whole job is not to have jitter.

The surface:

- A reserved endpoint per audio device's node (`AUDIO_CHANNEL_ENDPOINTS`, a
  node-indexed block): a driver binds the id of the node it was loaded for,
  which the kernel admits for that driver alone, so no id is ever probed and
  no number of devices is capped. Binding also requires
  `CAP_IPC_BIND_PRIVILEGED`, and the endpoint is bound **restricted-sender on
  `CAP_AUDIO_DEVICE`**, so the kernel refuses at dispatch every caller but the
  mixer and the driver never re-checks.
- A `tairix,audiochan` node the driver publishes, which `devmgr` recognises and
  hands to `audiod` — the discovery half, defined beside the endpoint block so
  the key emitted and the key looked for cannot drift.
- `Facts` (the sinks and sources the device presents, their supported formats
  and rates, the bits of a sample each resolves where its format carries
  more — so the mixer dithers to the converter's own grid — period bounds,
  hardware gain), `Attach` (the mixer creates the
  ring region, grants it, and names its notify port), `Configure` (rate,
  format, channels, period — a device reconfiguration, performed at a period
  boundary), `Start`/`Stop`/`Drain`, `Service` (the doorbell), `Gain`,
  `Detach`, and `Watch`, which names a device-wide notify port the mixer
  registers at bind, so a jack change reaches it whether or not a stream is
  attached.
- Notifications: `PeriodElapsed { frames, sampled_at }` — the clock pair that
  invariant 3 is built on — plus `Xrun`, `Drained`, `JackChanged`, and
  `Faulted`, which a driver sends when it can no longer serve an endpoint, so
  the mixer learns of a fault the endpoint would otherwise never report. The
  mixer's notify port is admitted to the one driver serving the channel
  (`port_admit`), so no other process can forge a period, a drain or a fault
  into it.

**The driver copies between the shared ring and its own DMA buffer, once per
period, and that is a decision rather than an oversight.** A zero-copy
arrangement would mean the mixer writing directly into memory the device
DMA-reads, which means publishing a driver's DMA window to another process.
The driver owning its DMA window absolutely, with nothing else mapping it, is
worth more than the copy costs: at 48 kHz stereo 32-bit a five-millisecond
period is 1920 bytes, so the copy runs at 375 KiB/s. The security boundary is
bought for a rounding error.

### `audiod` — the service

**Built.** The two capabilities landed with it, because a capability needs its
live holder and its live enforcement point in the same change: the enforcement
point is the kernel, at a driver's restricted-sender endpoint, and `audiod` is
the holder. It is a host-testable engine plus a `Run` binary behind a
`program` feature, written over four injected seams — the shared-region host,
the device-channel transport, the client notifier, and the monotonic clock —
so the whole authority is exercised without a machine.

Two seams the first consumer revealed were settled in `lib/audio` rather than
worked around. `Resampler` no longer borrows its `FilterBank`: the filter
history is per stream and the coefficients are per rate pair, so the bank is
passed to `process` and a bank of the wrong ratio is refused rather than
filtered over. And `Mixer::mix` folds an *iterator* rather than a slice, so a
service whose live streams live in its own records needs no per-period
collection — the one place an otherwise allocation-free period path would
have had to allocate.

A stream's gain is always the software multiply: the device's own control
belongs to the *sink's* level, and splitting one stream's gain into hardware
would silence every other stream on the endpoint.

`userland/system/audiod`, a `kind = "service"` bundle discovered from disk like
any other (§16.5), declaring its readiness condition so dependants gate on it.
It is the **sole holder of `CAP_AUDIO_DEVICE`** and the only process that
speaks `audiochan-v1`.

One system service, not one per user. A per-user daemon is precisely the design
that cannot arbitrate between two logged-in users over one piece of hardware —
it is why PulseAudio's multi-seat story is what it is. The device is machine
state, so the arbiter is a machine service with per-seat routing and
per-principal accounting.

Its real-time discipline is structural, not hopeful:

- The mixing thread holds `CAP_SCHED_REALTIME`; its ring and working buffers
  are pinned (`CAP_MEM_PIN`), so an audio buffer is never paged and never
  reaches swap.
- **Every buffer is allocated at stream-open and reused.** The per-period path
  allocates nothing, locks nothing for longer than a position update, and its
  work is bounded by (live streams × period frames). That is what makes
  glitchless output a property of the design rather than of the machine's mood.
- It parks. The device period interrupt wakes it; client doorbells wake it;
  the control endpoint wakes it. There is no audio tick anywhere in the system.

Every security decision it takes lands on the hash-chained audit log with a
stable event id: a capture stream opened or refused and by which principal, a
monitor stream opened, refused or closed, a default-device or per-device
policy change, and a device bound or lost. A capture refusal is as
audit-worthy as a capture grant — "who tried" is the question an incident
asks — and the indicator invariant 5 draws is rendered from the same state, so
what the user sees and what the log records cannot disagree.

### What it costs, and what bounds it

- **Nothing is a hand-picked ceiling.** A ring's depth is derived from the
  device's own reported period bounds and the client's latency grant: a device
  whose minimum period is one millisecond gets one, and one that can only do
  ten gets ten. There is no `const` period size anywhere.
- **What *is* fixed stays fixed**, because it is a validation bound and not a
  capacity: the decoder's input-byte and output-frame ceilings in the sandbox,
  the maximum frame size on both wire protocols, and the maximum channel count.
  Widening one of those to be accommodating is a security regression, not
  flexibility.
- **Per-principal stream count and pinned audio memory are bounded through the
  resource-limit facility and fail closed.** An unprivileged process cannot
  open a thousand streams and pin the machine's memory, and one user's twenty
  streams cannot starve another's one: the mixer's per-period work is bounded
  per stream and admission is per principal.
- **Streams are pinned and are therefore not reclaimable, and that is
  deliberate.** Releasing a live audio buffer under memory pressure buys a few
  kibibytes and costs an audible glitch, so what bounds audio memory is the
  rlimit, not the pressure band. The *reclaimable* audio state is what a player
  caches — album art, decoded metadata, directory listings — and that lives
  under `lib/reclaim`'s budget like any other disposable UI state.
- **Resident memory does not scale with the machine's hardware.** It is (live
  streams × period × depth) — tens of kibibytes per stream — so a small board
  with four sound devices and nothing playing holds four sets of device facts
  and no buffers at all. Adding a device costs its facts; adding a stream costs
  a stream.
- **Mixing is single-threaded per device, on purpose.** Splitting a per-period
  mix across cores would add scheduling jitter to a path whose whole job is not
  to have any, for work that is already a rounding error against the memory
  bandwidth it touches.
- **A device that fails is contained.** A driver that dies or a device that
  disappears mid-stream moves its streams to `DeviceLost` with their positions
  intact and states the reason; the service stays up and other devices are
  untouched. An endpoint whose facts change — a jack change re-reads them — no
  longer admitting the configuration its streams run under loses that
  endpoint alone, the same way, and the loss is audited. `audiod` itself is restartable under the service manager's policy,
  and a restart loses the streams rather than the system.

## The clock, the latency, and the seat

**Latency.** A client names a target; the service answers the grant. The
granted latency is the device period plus the ring depth the service chose, and
it is reported in frames *and* in `Time64` so a client never has to know a
sample rate to reason about time. The mixer's own contribution is one period,
always, which is the number a reviewer will ask for.

**Clock domains.** Each device is its own domain. A stream belongs to one.
Moving a stream between domains is a re-open with the position carried across,
not a hidden asynchronous resampler quietly lying about latency. Where two
sinks genuinely must play the same material in sync — the analogue jack and
HDMI together — they are joined into a **named linked group**, and then the
adaptive resampling and its drift correction are *reported values*, not a
secret. Nobody else reports them; this is the difference between an audio stack
you can debug and one you cannot.

**The seat.** A sink is leased to a seat exactly as a display is
(`lib/seat`'s `Lease`). The rules:

- A session holding the lease has its streams mixed.
- A session that does not gets `StreamState::SeatInactive`: its streams pause
  at a frame boundary, hold their positions, and are told. On switch-back they
  resume from the exact frame. A departing user's music does not play into the
  arriving user's room, and it does not silently vanish either.
- `Notification`-role streams from a non-active session are **dropped, not
  queued** — a notification that arrives ten minutes late is noise, and the
  role is what says so.
- A sink no seat has claimed is available to any principal with a stream, which
  is the headless case (a server playing an alert has no session). On a machine
  with a graphical session the session claims its seat's sinks at login, so a
  remote login cannot make noise in the room.

**Monitoring** — capturing a sink's own mix, which is what a screen
recording's desktop sound is (`plans/CAPTURE.md`) — needs both
`CAP_AUDIO_CAPTURE` and the caller's session *holding the room the sink
serves*. A monitor records sound, so it is a capture like any other; the lease
keeps it to the caller's own output. Nothing may monitor another principal's:
an unclaimed room, which anybody may play into, is no session's to monitor,
and a live monitor is held whenever its session does not hold the room. No
third capability is needed: the two boundaries together are exactly the right
one.

- **Opening one.** A capture stream whose device id names a sink's monitor
  (`audio-v1`'s `CaptureSource::Monitor`, zero naming the default sink's),
  through the one capture path with the one stream ABI. Every sink advertises
  its own; none is listed among the sources, so no list of inputs offers a
  speaker's mix as a microphone and no source default lands on one. Every
  open, refusal and close is audited.
- **What it hears.** Each period the device is given, before the sink's own
  level and mute, so a recording does not follow the speaker's volume: the
  device's period itself where the mixer took none of that level, otherwise
  the period mixed again by a mixer of its own, so the device is given the
  same frames whether or not anything monitors it. It reaches its client as a
  source's period does, and ducks no media. A tap that cannot make that mix
  faults the monitors alone; the device plays on.
- **How its sink runs.** Never as a monitor asks: one opened on an idle sink
  has it run as no stream asked — its rate nearest 48 kHz, its widest
  encoding, its longest period — and the first stream to play where only
  monitors ride has it configured afresh as that stream alone would, the
  monitors moving onto it where they stand. A monitor's ring holds two of the
  longest period any stream could have its sink run at. An open refused there
  changes nothing: what its record would refuse is refused before the sink is
  touched, and a refusal only the device's grant or an allocation reveals has
  the sink configured again as it ran.
- **Back-pressure.** A reader that falls behind takes the over-run; the device
  never waits on it.
- **Its clock.** A live monitor keeps its sink clocking, silent when nothing
  plays, so a recording holds the output's own timeline. A sink is never
  drained beneath a live monitor: a drain beside it has its tail padded with
  silence and is over once the device's position passes its last frame, the
  sink clocking on; a monitor's own drain is over at once.
- **The indicator.** A monitor counts toward the `AudioCapture` notice as a
  microphone does, and the indicator does not tell them apart: both record
  sound, the one thing it promises no program can hide, and the screen
  recording a monitor serves raises a signal of its own beside it. A count of
  monitors apart would put a second figure on a notice the kernel retains, for
  a distinction those two signals already draw.

## The capability set

Two new capabilities, and the discipline of §5.2 applied honestly to each:

- **`CAP_AUDIO_DEVICE`** — drive an audio device's rings and registers through
  `audiochan-v1`. It guards a group of resources (every audio device), has a
  live holder (`audiod`) and a live enforcement point (the kernel, at the
  driver's restricted-sender endpoint) in the same change, and no existing
  capability expresses it. It is the `CAP_NET_RAW` of audio.
- **`CAP_AUDIO_CAPTURE`** — open a capture stream on any source, a sink's
  monitor among them. It guards a group of resources (every microphone, line
  input and sink's mix), has a live holder (a recording application's
  manifest) and a live enforcement point (`audiod` at stream open), and is a
  privacy boundary no existing capability covers.

And three things that deliberately are **not** capabilities:

- **Playback needs none.** An ordinary program plays sound the way it draws a
  window: the authorisation is that its session holds the seat lease on the
  sink, checked at open against the kernel-attested caller. That is a more
  precise check than a capability, and a capability every program would hold is
  not a boundary.
- **Device controls** — the default sink and source, an endpoint's level and
  mute — are the room's, as playback is (§Desktop integration). The machine's
  baseline beneath them is a write to `system.conf` under the settings
  authority that already exists, carried to `audiod` by the device manager on
  the authority it binds devices with. Inventing `CAP_AUDIO_ADMIN` would be a
  third name for an authority already spelled.
- **Cueing a desktop sound** is the seat lease for an application event and
  the existing owner of the transition for a lifecycle one. A capability every
  program would hold is not a boundary, and the authority that actually
  matters — whether a program may imitate the machine — is expressed by the
  event's class, not by a token.

## Drivers

A new device class: `drivers/audio/`, `HwDeviceClass::Audio`, and
`lib/abi/src/driver/audio.rs`'s class trait. The path namespace names the class
and the leaf names the part, so `drivers/audio/hda/` and
`/System/Drivers/audio/realtek_alc1220/` are right and
`/System/Drivers/realtek_audio/` would be a defect.

Every driver runs in **user space**, bound by discovery-match, holding only the
register window, DMA constraint and interrupt line its matched node requested.
None of them is in the bootstrap floor: nothing about reaching the driver store
needs sound.

Three of the four Tier-1 targets reach hardware the same way and are covered by
the drivers below. **`wasm32` has no registers to reach**, so its sink is the
host environment's own audio output, discovered by the host capability query
the port already normalises into the hardware tree and presented over the
identical `audiochan-v1` contract — the same shape its display and input take.
Nothing above the device channel learns which of the two it is talking to. It
lands with the target's own bring-up rather than beside the register drivers,
because the work is the port's host shim and not a device.

### `drivers/audio/virtio_snd` — the first one

virtio sound (device id 25), over the `lib/virtio` split-virtqueue transport,
so it is the cheapest complete driver and the one that gives an end-to-end
QEMU vertical on **every Tier-1 architecture**. It lands first for exactly
that reason.

**Built**, with its signed bundle at `/System/Drivers/audio/virtio_snd/Run`
and the `audiochan` node `devmgr` hands to `audiod`. The four queues (control,
event, tx, rx), the jack/PCM/chmap
information requests, `SET_PARAMS`/`PREPARE`/`START`/`STOP`/`RELEASE`, the
transfer header/status framing with its `latency_bytes`, and the
period-elapsed, xrun and jack-change events — which map onto `audiochan-v1`'s
notifications with no translation layer, because the device channel was shaped
from the same hardware reality. Both buses from one signed bundle: a
single-aperture virtio-MMIO aperture or the four role-tagged virtio-PCI
windows, shape-keyed from the grant set.

Three things it reports honestly rather than inventing, because the device
QEMU presents publishes none of them: no jacks means `JackState::Unknown`, no
channel maps means the conventional layout for the reported channel count (and
a refusal for a count with no conventional reading), and no negotiated control
elements means no `GainRange`, so the mixer applies the gain itself.

What keeps the position exact is that silence is substituted **only** where
the device would otherwise run dry — a short ring with nothing left in flight
— and counted as lost. Padding a period the device has not yet asked for would
manufacture a glitch out of frames that were merely going to arrive in time; a
drain's tail is a short transfer, not a padded one. A capture period the
mixer's ring could not hold is over-run and is counted too.

### `drivers/audio/hda` — the answer to "AC'97 or whatever motherboards use"

**Intel High Definition Audio**, not AC'97. AC'97 has not shipped on a new
motherboard since around 2006; HDA replaced it universally, and a Realtek ALC
part on a modern board is an HDA *codec* behind an HDA controller. Writing an
AC'97 driver would be dead on arrival, so it is refused by name rather than
written: QEMU's `-device AC97` is not a target.

One driver covers real hardware *and* QEMU, because QEMU emulates the same
controller (`intel-hda` / `ich9-intel-hda` with `hda-duplex`). That is unusual
and valuable: the x86_64 motherboard path is testable in CI.

- **Controller**: the PCI class-0x0403 register window; reset and the
  `STATESTS` codec enumeration; the CORB/RIRB command rings with their
  interrupt-driven response path; the DMA position buffer; and a stream
  descriptor per stream with its buffer descriptor list, cyclic ring, and
  interrupt-on-completion at period boundaries. HDA streams carry their own DMA
  engines, so this driver needs no external DMA controller.
- **Codec**: a **pure graph walk**, and nothing else. Enumerate the function
  groups, read each widget's capabilities, build the connection graph, read the
  pin configuration defaults the codec itself publishes (which jack, which
  colour, which sequence, which device type), and find the paths from converter
  to a pin with a jack. Amplifier ranges, mute, power states, and unsolicited
  responses for jack detection all come from the widget's own capability words.

  No quirk table. A board that wires a pin contrary to its own configuration
  default gets the answer its codec gave, and TAIRiX says what it found rather
  than shipping twelve thousand lines of per-laptop special cases in shared
  code — which the platform-neutrality rule forbids anyway. This is a real
  behavioural difference from Linux and the plan states its cost plainly: a
  handful of laptops whose firmware lies will present a wrong jack name until
  their firmware's own data is fixed. The alternative is a maintenance liability
  no charter-legal home exists for.
- **HDMI/DisplayPort audio on an HDA controller** (the desktop-PC case) is a
  pin widget with an ELD buffer, so it falls out of the same walk. The sink's
  identity follows the connector.

### Raspberry Pi 4 (BCM2711)

Three real paths over one seam the tree is missing.

**The seam: a DMA engine (SND5).** `DmaHost` mints DMA-able *memory* and
nothing models a DMA *controller channel*. Every Pi audio path is fed by one,
which is why none is reachable today, and SPI, SD and UART DMA want the same
operations, so it is a shared seam written for a periodic slave transfer in
general rather than for an audio ring — §The DMA-engine seam, below.

1. **HDMI audio — in `drivers/display/bcm2711_hdmi`.** The HDMI controller's
   MAI block: its FIFO fed by a cyclic DMA4 channel on the HDMI request line,
   the sample-rate divider, the audio InfoFrame and channel status written
   into the controller's packet RAM, and the audio clock regeneration N/CTS
   values derived from the active TMDS clock. What the sink accepts comes from
   the EDID's short audio descriptors, and the sink appears and disappears with
   the connector's hotplug — because **HDMI audio is a function of a display
   connector, not an independent device**, and TAIRiX models it that way: the
   driver that owns the connector owns its audio. Audio needs the HDMI
   controller's registers, its clock and its EDID, so it needs a native
   display engine; §Native HDMI on the Pi 4 is that engine.

2. **The 3.5 mm jack — `drivers/audio/bcm2711_pwm`.** Fully native, no
   firmware: the BCM2711 PWM block driving the two channels the A/V jack's
   audio pins are wired to, clocked from the clock manager, fed by a cyclic DMA
   channel with the PWM request line.

   Its quality claim is honest rather than flattering. The jack runs at
   375 kHz, so a PWM period holds 250 levels, about eight bits, and the driver
   applies third-order **error-feedback noise shaping** with dither inside the
   loop, which leaves the audible band of the duty stream at −90.8 dBFS,
   measured by the crate's tests. The mixer resamples to the jack's rate, so
   the driver only shapes. The figure is the digital stream's; the PWM pad and
   the board's analogue stage bound what is heard and are measured on metal.

3. **I2S — `drivers/audio/bcm2711_i2s`.** The SoC's PCM/I2S peripheral, again
   DMA-fed, which is how serious audio is done on a Pi. The *controller* is one
   driver and the DAC on the HAT is another, bound separately through
   discovery and composed over `codec-v1`: a codec needing no control
   interface binds with nothing, and one with an I2C control port binds
   through `lib/i2c` and `drivers/bus/i2c`. The endpoint offers the codec's
   widest sample whose FIFO word is a ring's own, so a frame is copied as it
   is and narrowing stays the mixer's; each sample has a slot as wide, two a
   frame, framed and inverted as the link states, in the block's `MODE_A` and
   `TXC_A` fields (BCM2711 ARM Peripherals, 7.9); and
   every stream starts from a FIFO cleared with transmit off, so the two
   channels cannot swap. The cyclic stream it shares with the jack is one
   engine, `tairix_audiochan::cyclic`.

**What SND8 needs beyond the DMA seam.** Each block also needs its clock, and
the I²S block its codec. Both are a device wired to another driver's service,
so both are `plans/SUPPLIERS.md` links rather than seams of their own: a
`Clock` link from the block to the clock manager, its selector the block's
`clocks` specifier, and a `Codec` link from the I²S block to the DAC, read from
the generic `simple-audio-card` binding, its selector the DAI format, which
side drives the bit and frame clocks, and which runs inverted.

- **The clock manager's page holds every clock on the SoC**, the cores' and the
  DRAM's among them, so it is granted to one driver,
  `drivers/clock/bcm2711_cprman`, serving `clock-v1`. It serves the PCM and
  PWM clocks and refuses the rest, which the firmware owns; it makes each rate
  from the oscillator or PLLD's peripheral channel, read from the registers,
  by the nearest MASH divisor, and never reprograms a PLL. A clock two blocks
  share — both PWM blocks run from one — runs at the rate the first set and
  is refused at another to the second, as SND7 refuses a shared USB clock; a
  holder's end releases what it held.
- **A codec driver states what it accepts and owns the gain it has.**
  `ti,pcm5102a` has no control port and binds with nothing; `ti,pcm5122`
  binds its I2C target. The I²S driver serves the audio channel with what both
  it and its codec accept, and the gain it reports is the codec's.
- **The jack's wiring is the image's.** GPIO 40 and 41 carry nothing but the
  jack on a Pi 4, so the image's `config.txt` routes them to PWM1
  (`gpio=40,41=a0`), and a first-party overlay the image builder writes enables
  PWM1 and adds the request line its node lacks. An I²S HAT is the user's own
  configuration: its overlay enables the I²S block and describes the codec,
  and its pins are routed the same way.

#### The DMA-engine seam (SND5)

**What the tree exposes.** Taken from the firmware tree `tools/mkimage`
pins (`bcm2711-rpi-4-b.dtb`, firmware 1.20260521) and the BCM2711 peripherals
document, chapter 4:

| Node | `compatible` | Registers | Channels | `brcm,dma-channel-mask` | Interrupts |
|---|---|---|---|---|---|
| `/soc/dma-controller@7e007000` | `brcm,bcm2835-dma` | `0x7e007000` + `0xb00` | 0–10: 0–6 full, 7–10 LITE | `0x7f5`: 0, 2, 4–10 | 11 (`dma0`–`dma10`); 7/8 and 9/10 share a line |
| `/scb/dma@7e007b00` | `brcm,bcm2711-dma` | `0x7e007b00` + `0x400` | 11–14, DMA4 | `0x7000`: 12–14 | 4 (`dma11`–`dma14`) |

The mask counts in the part's absolute channel numbers, and a node's first
channel is its window's offset into the 4 KiB DMA page over the `0x100`
channel stride. A LITE channel moves at most 65 532 bytes per block and has no
2D or ignore modes; its `DEBUG.LITE` bit says which it is. The legacy engines
reach RAM through `/soc`'s `dma-ranges` (bus `0xc0000000` ↔ CPU `0x0`, 1 GiB)
and peripherals at their legacy-master addresses (bus `0x7c000000` ↔ CPU
`0xfc000000`, 56 MiB); DMA4 reaches all 16 GiB untranslated and peripherals at
`0x4_7c000000`. Channel 15 and the global `INT_STATUS`/`ENABLE` registers lie
outside both nodes and are never touched: `ENABLE`'s `PAGE` fields choose which
gibibyte the uncached alias reaches, and the firmware owns them.

The default tree's consumers:

| Consumer | Controller | Specifiers | `dma-names` |
|---|---|---|---|
| `i2s@7e203000` (PCM) | `dma` | 2, 3 | `tx`, `rx` |
| `spi@7e204000` | `dma` | 6, 7 | `tx`, `rx` |
| `mmc@7e300000`, `mmcnr@7e300000` | `dma` | 11 | `rx-tx` |
| `mmc@7e202000` (SD host) | `dma` | `0x2000000d` | `rx-tx` |
| `smi@7e600000` | `dma` | 4 | `rx-tx` |
| `hdmi@7ef00700`, `hdmi@7ef05700` | `dma40` | `0x41fa000a`, `0x41fa0011` | `audio-rx` |

Neither PWM node carries `dmas`; that is SND8's prerequisite, below.

The one `#dma-cells` cell is the downstream binding, wider than upstream's
"the DREQ number": bits 4:0 are the DREQ, and above them the firmware states
how its peripheral wants serving — AXI priority (19:16), panic priority
(23:20), wide source (24), wide destination (25), no write-response wait (27),
wait for outstanding writes (28), no debug pause (29), and burst (30). They are
platform facts carried to the controller by discovery and applied by it; a set
bit outside those refuses the request rather than being ignored.

**Security.** A control block holds bus addresses and there is no IOMMU, so
whoever writes one can read and write all of RAM. The controller driver is
therefore the only process that maps the controller's registers or writes
control-block memory, and a consumer never supplies an address: it quotes
claims the kernel attests, and the driver builds every block from attested
facts alone.

- **The request line** is the consumer's own DMA `LinkRequest` grant, which
  discovery built from its node's `dmas` entry. The consumer quotes the
  record; the driver asks the kernel whether the in-service caller holds
  exactly that grant (`call_peer_holds`, below) and refuses otherwise. The DREQ
  and the serving flags come from the attested record, never from the frame.
- **The FIFO** is a CPU-physical register address the consumer quotes. The
  driver asks whether the caller holds an MMIO grant covering the whole
  peripheral-side access (4 bytes, or 16 for a wide one), then translates it
  through its own peripheral `dma-ranges` window to the legacy-master address.
  A FIFO outside the caller's windows or outside the controller's reach is
  refused, and the peripheral side never increments.
- **The buffer** is made by the controller, never by the consumer: a
  DMA-capable shared region carved under the controller's own addressing
  constraint, whose device address the kernel reports to its creator, and a
  mapping of which the kernel grants to the requesting process. Every block's
  memory side lies inside its channel's own region by construction: the
  buffer is mapped against the device that reads it, the controller, never
  its consumer, and the kernel holds that mapping rather than the client.
- **Lifetime.** The region is refcounted by the kernel. A consumer that dies
  drops only its mapping; the controller stops the channel before releasing its
  own reference, so a consumer's death never leaves the hardware on freed
  memory. The *controller's* death is covered by the node quarantine
  (`plans/OPEN-DEFECTS.md` D167): its regions and control blocks stay out of
  the allocator until the node's next driver instance declares its device
  quiesced, which the controller's bring-up does only once it has reset every
  channel in its mask.
- **Ownership.** A channel belongs to the process instance that opened it and
  every later call must come from that instance. An `Open` for the same
  request from a different instance that the kernel attests as its holder
  reclaims the channel — stopped, its region released — once the instance
  holding it has ended, because the grant, the authority, has moved with the
  node's new driver. While that instance lives the line stays its own: two
  nodes may carry the same line (`mmc` and `mmcnr` both name DREQ 11), and
  taking it from a live holder would hand one consumer's stream to another.
- **Every refusal is audited** with a stable event id naming the request and
  the reason.

**The cross-process shape.** One endpoint per controller node, from a reserved
block indexed by the node's id, bindable only by the holder of that node's
DMA `LinkDuty`: one duty per controller, as every link role's supplier
carries, because a DMA controller's consumers are scattered across the tree
and a duty per consumer would not fit a node. The
endpoint is restricted-sender on `CAP_IPC_ENDPOINT` with the grant coupled to
the call, and a DMA `LinkRequest` grant covers *calling* its controller's endpoint —
never serving it, so no consumer can squat the controller's rendezvous.

- `Open { request }` claims the lowest free channel the mask allows, at most
  one per request.
- `Prepare { fifo, direction, period_bytes, periods }` makes the region and the
  cyclic chain, one interrupting block per period (a period split into several
  blocks where a LITE channel's limit demands, the interrupt on its last), over
  at least two periods. Its reply carries the grant and the controller's own
  instance, which the consumer names to `shm_map_from`: the kernel binds a
  delegated mapping to its grantor.
- `Start`; `Stop` (abort, then channel reset); `Position` (the live
  memory-side offset, read from the channel); `Close`.
- `Wait { after }` is a posted call the driver answers at the first period
  boundary past `after`, carrying the monotone byte position and the monotonic
  time the interrupt was serviced, or the channel's error bits if it faulted.
  The reply cannot be forged or lost: it comes from the endpoint's owner, a
  boundary that passed while no `Wait` was posted is answered at once, and a
  consumer that dies has its call retired by the kernel, which the driver sees
  as a refused reply and answers by stopping the channel.

**The latency consequence.** A period crosses one more process than SND4's
virtio path: interrupt → controller → consumer → `audiod`. The extra hop costs
slack, not latency. It is asynchronous — the controller replies and returns to
its wait set — and it carries the interrupt-time stamp, so the clock pair
invariant 3 builds on is not degraded by it. Output latency is still the DMA
ring's depth plus the mixer's period; the consumer's refill deadline shrinks
by one process wake, expected to be tens of microseconds against a period of
milliseconds and measured on metal with SND8 rather than assumed. It is
structural rather than chosen: a channel's interrupt must be acknowledged in
its own `CS` register, which shares its page with fourteen other channels' and
so cannot be granted alone. The mitigation is the mixer's own discipline — a real-time serve
thread whose interrupt path allocates, locks and blocks on nothing.

No memory but the sample region is shared between the two processes, so this
hop has no lock-free protocol to model: the position travels in the reply, and
a reply is a kernel IPC.

**Discovery.** `dmas`, `dma-names` and `#dma-cells` are the generic devicetree
DMA binding, so the shared walk (`kernel/arch/api/src/fdtwalk.rs`) reads them
for every FDT port rather than `kernel/arch/aarch64` alone:

- A node with `#dma-cells` is a DMA controller. It is classed
  `HwDeviceClass::Dma`, carries the DMA `LinkDuty` naming its endpoint, and
  carries one `Dma` resource per entry of its parent bus's `dma-ranges`, each
  translated. `/soc` has two, and the existing aperture decoder folds entries
  into one span, which would misstate them as a single untranslated window of
  nearly 4 GiB.
- Each entry of a consumer's `dmas` becomes a DMA `LinkRequest` naming its
  controller's endpoint, the specifier (up to two cells — a wider one is
  dropped, never truncated), the entry's position, and its `dma-names` string
  where that fits the record's eight bytes. A phandle resolves to the id the
  walk will assign by replaying the walk's own emission rule, so a consumer met
  before its controller still names the right endpoint.
- The Broadcom mask is a vendor property, so `kernel/arch/aarch64` overrides
  the walk's `FdtPlatform::dma_channel_mask` hook to read it and convert it to
  window-relative numbering; the hook's default reads the generic
  `dma-channel-mask`. The duty records
  whether the tree stated a mask at all, and the Broadcom driver serves nothing
  without one, because its binding makes the property mandatory.

Three properties of the walk hold with it, each found wanting against the
pinned tree:

- **A node carries up to thirty-two resources** (`HW_NODE_MAX_RESOURCES`): the
  legacy controller needs fifteen, and the HDMI controller (SND19d) twenty-three.
- **An interrupt keeps its place in its node's list**
  (`HwResource::interrupt_position`). The kernel mints one grant per distinct
  resource, so channels 7 and 8 sharing a line would otherwise collapse into
  one grant and the channel each serves would be lost.
- **A specifier is mapped only under the port's root controller**, the
  effective `interrupt-parent` found by the Devicetree Specification's rule
  (§2.4.1.2: a node without one takes its devicetree parent);
  each port names its controller's phandle (`find_gic`, the PLIC node). Read
  as the GIC's, `hdmi0`'s `aon_intr` specifiers granted INTID 33, an ARM
  mailbox line.

**Kernel prerequisites.** Three general mechanisms, each with its holder and
enforcement point in this change:

- `shm_create_dma` — a shared region carved physically contiguous under a
  `Dma` grant, zeroed, mapped `DMA_COHERENT` in every mapping so no alias is
  cacheable, with its translated device address reported to its creator.
- `shm_grant_peer` — mint a mapping of a region for the in-service caller of an
  endpoint the grantor owns; `shm_grant` reaches only an endpoint's server.
- `call_peer_holds` — whether the in-service caller holds a grant covering a
  request line naming the controller's endpoint, or a register window:
  `call_peer_seat`'s shape, asked only by the duty holder and only about a
  caller it is actively serving.

**Scope.** SND5's driver is `drivers/dma/bcm2835`, the legacy engine
(`brcm,bcm2835-dma`), named for the binding it serves: every default-tree
consumer but HDMI names it, SND8's I²S among them. DMA4 (`brcm,bcm2711-dma`) is
a different register model and block format on its own node, whose only
default-tree consumers are the two HDMI audio paths; it joins the same driver
with SND19 (SND19c), because both engines read one request-cell binding and a
driver crate may not depend on another, and the driver tells the two apart by
its matched bind key (SND19b). The endpoint and its serve loop, which know no
controller, are `lib/dmaengine` (SND19a). The seam has no pause (a paused DREQ-paced transfer starves
its peripheral; a consumer wanting silence writes silence), no
memory-to-memory, and no one-shot scatter-gather, which SPI and SD bring with
them when they arrive as consumers.

**Verification.** Host tests run the driver against a register-level model of
the controller that fetches control blocks from memory: the chain walked
cyclically with one interrupt per period, LITE limits, stop and abort, and the
three error bits. Every refusal has its test — an unheld request, a FIFO
outside the caller's windows or the controller's reach, a masked or exhausted
channel, a geometry the channel cannot hold. Discovery is tested over a fixture
in the pinned tree's shape carrying `dmas`, every new wire type round-trips,
and the endpoint's decoder has a fuzz harness drawing through
`tairix_fuzzseed::splitmix64`.

No QEMU vertical is reachable. The tree boots no `raspi*` machine
(`plans/PI.md`), and QEMU 11.1's `bcm2835-dma` model runs a chain to its end
synchronously with DREQ ignored, so a cyclic chain — the seam's whole purpose
— never ends and hangs the emulator. Metal acceptance stays pending until
SND8's first transfer on a Pi 4 supplies its artefact, and is recorded so in
`plans/PI.md` when the driver lands.

### `drivers/audio/usb_uac` — USB Audio Class

How most people actually connect audio in 2026: headsets, DACs, and monitors
with speakers. UAC1 and UAC2 descriptor parsing, the clock source and clock
selector units, the feature unit for volume and mute, the terminal topology
that says which endpoint is which jack, and isochronous data endpoints with
explicit or implicit feedback.

**It rides isochronous transfer support this plan delivers (SND6) rather than
waits on.** `plans/USB.md` once listed isochronous transfers as out of scope;
that scope is amended to point here, because this is the plan whose first
consumer needs them.

What it entails, and why it is not a small addition to a bulk transfer:

- **The endpoint kind and its service interval.** An isochronous endpoint is
  periodic: it moves a fixed budget of bytes every service interval whether or
  not anyone asked, and the interval comes from the endpoint descriptor's
  `bInterval` as a power-of-two microframe count, not from a queue depth.
- **Periodic bandwidth reservation.** Unlike bulk, an isochronous endpoint is
  *admitted or refused* at configure-endpoint time against the bus's periodic
  budget, which xHCI computes from the endpoint context's maximum packet size,
  burst count and multiplier. A device that does not fit is refused with a
  stated reason — the honest answer — rather than admitted and then starved.
- **Frame-indexed scheduling.** Isochronous TRBs carry the microframe they are
  to be delivered in, so the ring is filled *ahead* of the controller against
  a horizon and each transfer is placed at a frame index rather than simply
  enqueued. Falling behind the horizon is a missed service interval, which the
  controller reports and the driver must account rather than silently retry —
  a late audio packet is not a packet to send later, it is a gap.
- **Feedback.** The device's clock is not the host's. An explicit feedback
  endpoint reports the rate the device actually wants in its own fixed-point
  format; an implicit-feedback device paces the host from its own data
  endpoint instead. Either way the host's packet sizes vary per interval to
  track a device clock that drifts, which is exactly the adaptive case
  invariant 3's clock model already describes — so the correction is a
  *reported* value here too, not a hidden one.

The controller engine already lives in `lib/usb`, so the endpoint kind, the
service-interval model, the feedback and pacing arithmetic, the reservation,
the rings and the frame index land there, host-testable against the
register-level mock; `drivers/bus/usb/xhci` holds what only a process can — the
stream regions it delegates and the notifications it sends. It is not
audio-specific and is not written as though it were: a USB camera is the next
consumer, and the seam is shaped for a periodic endpoint rather than for a
sound card.

## The applications

### `play` — the command player

`kind = "command"`, in the system command store, so `play foo.flac` works on a
text console with no desktop.

There is no GNU coreutils counterpart, so §16.7 binds by its spirit rather than
its letter: the de-facto tools are `sox`'s `play`, `mpg123` and `aplay`, and
the flag spellings follow them where they agree and are stated where they do
not.

```
play [OPTION]... FILE...
  -q, --quiet              no interface, no progress
  -v, --verbose            per-file format and timing on stderr
      --ui / --no-ui       force the full-screen interface on or off
  -d, --device=SINK        an audio: resource reference
  -g, --gain=DB            the stream's level: attenuation, 0 dB or below
  -s, --start=TIME         begin each file at an offset
  -t, --duration=TIME      play this much of each file
  -l, --loop[=N]           play the list N times in all, or for ever
      --list-devices       enumerate sinks and exit
  -h, -?, --help           the bundle's own Help document
      --version
```

A stream's level cannot be raised past full scale (`AudioGain`), so `--gain`
attenuates only; a whole sink is raised by its owner. `--loop` repeats the
whole list, which with one file is that file, and a count is attached
(`-l3`, `--loop=3`) because it is optional. A time is
`[[HH:]MM:]SS[.fraction]`.

**Backgrounding is a design property, not a flag.** `play album.flac &` keeps
playing while the shell takes the terminal back, because **playback is not in
the interface loop**: the samples go to `audiod` over the stream, and the
full-screen interface is a *view* of a playback that would happen without it.
So `play` decides its interface from whether it has a terminal and holds the
foreground process group (the shell's `console_foreground` handoff), drops the
interface and keeps playing when it is backgrounded, and takes it up again when
it is foregrounded. `--ui` where no terminal exists fails closed with a stated
reason on stderr rather than half-drawing.

The full-screen interface is `lib/curses`: the playlist, the current track's
format and position, a transport line, a peak meter, and keys for
play/pause/next/previous/seek/volume/quit. It paints from state and never
blocks on I/O, for the same reason a window must not.

On fd 3 it emits the structured advisory records the standard information
stream defines: a `schema` record naming the format, rate, channels and
duration it is playing; a `summary` record with frames played and underruns;
and an `omission` record for a file skipped and why. Nothing on fd 3 changes
stdout, the exit status, or the pipeline.

An abnormal end states its reason on stderr — a refused file, a lost device, a
sink it may not open — because a player that stops silently is a defect.

### `music.app` — the desktop player

`userland/apps/music`, named `music.app` because `play.app` is taken by the
command and the build refuses two bundles claiming one name.

Single instance, one window, resident on the icon bar, over the shared app
shell (`lib/window::app`) and composed from `lib/controls` — painting no
control of its own.

**Engine (`src/lib.rs`)**, host-tested, no window and no I/O: the playlist
model, the transport state, one `Layout::for_window(w, h, theme, scale)`
producing every rectangle that render, hit-test and the tests read, renderers
that paint only from state, an album-art cache under `lib/reclaim`'s budget and
pressure bands, one pure input entry point returning state change plus damage,
and a request/answer desk `Run` services.

The interactive-surface rules are the load-bearing part and they are what stops
this app being the usual stuttering media player:

- **The seek slider is not wired to a seek.** Dragging it changes the in-memory
  position model and repaints; the seek is issued at the slider's settle point.
  One drag is one seek.
- **The volume slider is not wired to a settings write.** It sets the stream's
  gain, which is an in-memory value the mixer reads; the durable per-user
  volume is written once, coalesced, when the drag settles.
- **A paint reads nothing.** Album art, track metadata and directory listings
  are *requested* and collected later; a paint draws what has arrived and a
  meaningful placeholder for what has not.
- **The level meter repaints its own rectangle**, not the window. A meter that
  invalidated the surface sixty times a second would be the defect §28 names,
  and it would be worst on exactly the slow machine that can least afford it.

Behaviour: open a file or a folder, a playlist with reorder and shuffle and
repeat, transport with seek, per-track and per-application volume, album art
from the file's own embedded picture (decoded through the sandbox like any
other untrusted image), track metadata from the container's own tags, gapless
playback between tracks that the decoder says are gapless, an output-device
chooser, an app-declared menu, a context menu, and keyboard equivalents
throughout.

A file handed to it by the file manager opens in the running instance through
the desktop's single-instance funnel, exactly as `view.app`'s does.

How those resolve:

- **Playback is `lib/player`**, the engine `play` runs too, on a thread of its
  own parked on the decoder, the stream and the window's orders. The window
  holds a copy of the playlist kept alike by the same closed set of edits, so
  neither thread reads the other's. The engine starts empty and plays the
  first file it is given on the jump that follows: a decoder holding no file —
  never opened, or left by a refusal — takes a request as one idle with a file
  open does (`AudioDecodeClient::takes_request`).
- **A track's tags are `lib/player`'s `TagReader`**, read on a worker thread of
  the player's own in a decoder process of its own, and shaped like the
  engine: a pump queues every request to the worker, takes every answer and
  serves every byte asked for before it returns, so it never parks holding a
  request its session was not given. A file gets `probe::BUDGET_NS` (10 s)
  from when a live worker is asked for it, so a replacement the restart pacing
  holds back costs it time and never its tags, and a worker that cannot be
  launched leaves it unread. A worker it abandons part-way through a request
  is killed rather than left to answer the next file with this one's frames.
  The cover is decoded on a
  worker of its own and the device list and the settings on a third, so a
  hostile file holds up neither the other nor the player's own business.
- **A folder is chosen in the session's trusted picker** (`PickPurpose::Folder`,
  `plans/APPWIN.md` AW5): the session delegates, one by one, the files in it
  whose content type the player's manifest associates. The player holds no
  filesystem capability and never holds the folder.
- **Per-application volume** is the volume slider: the stream's level, set as it
  moves and kept in the player's settings where it settles. **Per-track volume**
  is each track's own Replay Gain track gain, capped by its stated peak and
  applied by the engine before the ring so a gapless boundary stays exact — the
  per-track level the file itself states, with no library database to keep one.
- **The output chooser** reopens the stream on the new device at the frame the
  old one stopped on.

**What SND14 guarantees.** `music.app` plays the files the user chose — files, a
folder's files of its formats, or a document handed over from the file manager —
through `lib/player`'s engine, with no filesystem capability and no byte of a
file or its album art parsed in the player. A seek drag seeks once and a volume
drag saves once; the meters repaint their own rectangle; a change that alters
nothing owes no damage. An edit re-plans only what is still to be heard: a
removed or moved entry is never heard out of place, and a removed entry being
heard gives way at once to what followed it. A player begun with nothing plays
the first file it is given, and one whose last file was refused plays the next
it is jumped to; a track's tags are read under the readiness a wait-set
reports, whatever its length, and a hostile file holds up neither its cover
nor the player's settings and device list.

**Not in it**: a spectrum analyser (it needs an FFT nothing else in the tree
wants, and nobody asked for one), an equaliser, a library database, and any
form of editing. Peak and RMS meters are the whole of the visualisation.

## Default desktop sounds

Fourteen authored masters and one synthesised, one closed event vocabulary,
one authority that plays them, and the same single path every other sample
takes. The masters exist and are measured (below); what this section fixes is
everything around them — who may make a sound, where the bytes live, what
happens when an asset is missing, and why a cue is not a notice.

### A cue is an occurrence, not a state edge

The reflex is to reach for the system-notice mechanism, because
`PowerConnected` looks exactly like a topic. It is the wrong mechanism and
`plans/NOTICE.md` says so in its own terms: a notice keeps no history, so a
subscriber that was not looking learns only the current value. That is right
for the desktop's appearance and wrong for a sound. Two USB sticks arriving a
second apart are two sounds, and a notification published while the machine was
busy is not a notification that never happened.

A cue is therefore an **IPC request** — an occurrence a recipient witnesses
individually — which is exactly what that plan's own rule prescribes for a
thing history must be kept for. The distinction is not pedantry: it decides
whether the second stick is audible.

The pairing is the useful half. Where the underlying fact *is* a state edge,
the principal that publishes the edge is the principal that requests the cue.
Nothing observes an edge twice, nothing sounds for a state that has not moved,
and no component needs both mechanisms.

### The vocabulary

`SoundEvent`, a closed enum, never a free-form string. It is defined with the
cue protocol in `lib/abi`, because every type a program exchanges with a
system service is part of the C-callable ABI, and `lib/soundtheme` re-exports
it. It is closed for `AssetFamilyKind`'s reason: a consumer matches on the event, so adding
one forces every reader to say what it means rather than silently ignoring a
name it does not recognise.

| Event | Shipped asset | Who may cue it, on what attested fact |
|---|---|---|
| `Startup` | `startup` | the service manager, at the point the machine is ready for a user |
| `Shutdown` | `shutdown` | the shutdown authority (`CAP_SYSTEM_POWER`'s holder) |
| `Login` | `login` | the session authority (`userland/session/login`) |
| `Logout` | `logout` | the session authority |
| `DeviceAttached` | `usb_connected` | the hotplug authority that publishes the arrival (`volmgr` for a volume) |
| `DeviceDetached` | `usb_disconnected` | the same |
| `Notification` | `notification_soft` | any principal whose session holds the seat lease on the sink |
| `NotificationMessage` | `notification_message` | the same |
| `NotificationReminder` | `notification_reminder` | the same |
| `Error` | `error` | the same |
| `Warning` | `warning` | the same |
| `Info` | `info` | the same |
| `Bell` | `notification_soft` | the same |
| `VolumeFeedback` | `volume` | the same: it claims nothing the machine did |

Two authority classes, **no new capability**, each checked against a fact the
kernel already attests:

- **Lifecycle events** (the first six) are cued by the principal that already
  owns the transition or the edge. This is `plans/NOTICE.md`'s publish-
  authority rule applied unchanged — reach for an existing lease, ownership or
  binding before considering a capability. A `CAP_SOUND_CUE` would fail the
  capability-minimalism tests anyway: every program wants to beep, and a
  capability every program holds is not a boundary.
- **Application events** (the last eight) need what playback already needs — a
  session holding the seat lease on the target sink, checked at open against
  the kernel-attested caller. An unclaimed sink is the headless case and any
  principal with a stream may cue on it, because a server beeping at a failure
  has no session.

That split is what forecloses the obvious spoof. Without it any program could
play the login sound, or the shutdown sound, and a user has no way to tell a
real transition from an application's imitation of one. With it, a sound that
claims the machine did something can only have come from the principal that
did it.

Both halves hold the moment `soundd` exists. The lifecycle check is against
the caller's kernel-attested identity, so no application can imitate the
machine from SND21 onward; the application half scopes a cue to the room the
seat's lease describes (SND13), exactly as ordinary playback is scoped.

`Bell` is the terminal's `^G`, and it is in the vocabulary because the consumer
is already in the tree: `userland/apps/terminal`'s parser handles `Op::Bell`
and records in a comment that no audible bell is wired. It maps to the soft
notification asset rather than one of its own — a terminal bell should be
unobtrusive, and an event-to-asset mapping is theme *data*, so two events
sharing an asset cost one cache entry and no code.

`VolumeFeedback` is the one sound that answers what the user just did, since
no screen can show how loud a level is: a change made by hand to the default
output's volume — a drag where it comes to rest, each key step, an unmute —
plays it once the audio service lists that output at the new level (*The cue
sites*). It is no sound effect (`tairix_soundtheme::is_effect`): the effects'
switch and their gain do not reach it, so it plays at unity and the output's
own level is what is heard, and its one switch is its own,
`sound.volume_feedback.enabled`, on unless turned off — as on macOS, apart
from the switch for the interface's sound effects.

**`PowerConnected` and `PowerDisconnected` are authored and held back.** Both
assets exist and nothing in the tree can cue them: there is no power-supply or
battery interface at all, which `plans/NEW-DESKTOP-SETTINGS.md` §3 and
`plans/NEW-SWITCHBOARD.md` each state as an absent interface. An enum variant
with no cue site is speculative surface, so the two variants and their two
assets land together with the power-supply interface (`plans/DEVICES.md`'s
sensor work), not before. Thirteen sounds ship, twelve authored and `volume`
synthesised; these two wait for a publisher, which is the discipline the two
audio capabilities were already held to.

### `lib/soundtheme` — vocabulary, shipped set, settings, client

`lib/wallpaper`'s shape applied to sound, because it is the same job: a closed
vocabulary, a shipped default set discovered at build time, a bounded settings
document, and a client that asks an authority to act. `no_std`,
`forbid(unsafe_code)`, no I/O, host-tested.

- `event` — the asset each event plays (`SoundAsset::of`); the event and its
  authority class are the protocol's.
- `catalog` — the store, the shipped default theme, the asset bound and the
  theme-name rule. A theme is a directory; adding one is dropping it in. The
  listing model a chooser draws arrives with that chooser.
- `settings` — the closed registry of the sound document, read tolerantly and
  merged strictly, the two readings the pinboard document already distinguishes.
- `cue` — the client half: the request a program makes, over an injected
  transport seam, so the whole surface is host-tested without a machine.

It knows nothing about decoding (`lib/sound`) and nothing about mixing
(`lib/audio`). It is the vocabulary and the policy, and the two crates it sits
between stay ignorant of each other.

### `soundd` — the cue authority

`userland/system/soundd`, a `kind = "service"` bundle discovered from disk like
any other. It receives cue requests, resolves the event to an asset, decodes it
through the sandbox, and plays it as a `Notification`-role stream on the target
sink. It is a third player alongside `play` and `music.app`, and it is a player
rather than part of the mixer for two reasons that do not bend:

- **`audiod` holds every stream in the system**, and untrusted bytes never
  decode in a process holding a stream. A user's own chosen sound file is
  untrusted input, and orchestrating its read and decode from the mixer would
  put the one process that must never fall over downstream of a decoder.
- **`audiod`'s per-period path allocates nothing, locks nothing and blocks on
  nothing.** Cue resolution reads settings and files. Filesystem I/O on the
  thread that owes a period is the defect §28 names for an interactive loop,
  and a real-time mixer has less slack than a window does.

It is not the session either, for a simpler reason: `Startup` precedes every
session, `Shutdown` outlives them, and a headless machine has none. Only a
machine-scoped service is present for the whole set.

`soundd` holds **no new capability**: only what any player holds — its reserved
rendezvous (`CAP_IPC_BIND_PRIVILEGED`), the stream's ring (`CAP_SHM`), the
decode sandbox (`CAP_SANDBOX_SPAWN`), its log (`CAP_LOG_EMIT`) and a read of
`/System/Audio` (`CAP_FS_ACCESS`). It reads the machine settings document,
never holds `CAP_APPDATA_ADMIN` and never reaches into a user's files.

**How a cue reaches a room it is not in.** `audiod` admits playback only from a
caller in the session that holds the room, and `soundd` belongs to no session.
It runs as its own service account, and `audiod` admits a `Notification`-role
playback stream from that kernel-attested account alone — the attested-service
pattern the network stack's and discovery service's clients already
authenticate by — opened under one of two tenancies:

- **The machine's**, for a lifecycle cue. Admitted whatever the room, withheld
  included: the login screen and a session switch both withhold the room, and
  those are exactly when the machine's own sounds play. A machine sound carries
  no session's data, which is all withholding protects.
- **A session's**, for an application cue: the requester's attested login
  session. `audiod` admits it only while that session holds the room, so it is
  the one check on the stream — `soundd` reads the seat lease only to choose
  whose choices apply (below), never to admit a stream — and its
  `SeatNotOwner` is the requester's answer. A fast user switch between the cue
  and the open cannot carry one user's cue into another's room.

**The lifecycle principals, by attested identity.** No name in a request
decides: `Startup` is cued only by init, PID 1, which the kernel starts first
and which never restarts, once the boot floor is started; `Shutdown` by a holder
of `CAP_SYSTEM_POWER`; `Login` and `Logout` by the login service's account; and
`DeviceAttached` and `DeviceDetached` by the device manager's, the one
principal that sees a device both arrive and leave, once per device rather
than once per node of it. The two accounts' uids move into `lib/abi` beside
the predicates that check them, as the network stack's did.

**Shutdown waits for its sound.** A cue may ask to be answered once it has
played out rather than once it starts (`Answer::PlayedOut`). The shutdown
authority asks so before it powers the machine off, and the drain deadline —
the sound's own length and a second — bounds the wait.

**The tenancy is on the stream, so `audiod` stays the one judge of the room.**
`audio-v1`'s open carries it: `Caller` for every program, `Machine` or
`Session` only from `soundd`'s attested account and only for a notification.
The routing policy reads a stream's principal (`route::Principal`) rather than
its owner's session, which is the whole of the change the mixer needed.

### The cue sites

**What SND22 guarantees.** Every lifecycle sound comes from the principal that
owns its transition, and every site posts its cue and collects the answer from
its own wait-set, so nothing that makes a sound waits for one.

- **Startup.** Init asserts `BootComplete` once every boot-floor service has
  settled — ready, or terminal with no restart pending — and
  `FilesystemsMounted` once the writable root first answers, which the `Mounts`
  notice announces: the driver registry publishes every volume registered,
  removed or changing availability. It cues `Startup` once both hold, once per
  boot. `soundd` and `devmgr` are `ready=notify`, so the sound waits for the cue
  authority and for the hardware present at boot. A provider or an on-demand
  service is implicitly `ready=notify`, and declaring either `ready=immediate`
  is refused as conflicting.
- **Devices.** Each hardware-tree node carries its presence: removable (the
  emitter's to state), settled and hot arrival (the kernel's, taken back from
  every publish). A driver that may publish starts unsettled and says it has
  settled with `hw_node_settle`. `devmgr` announces its readiness once
  everything present at boot has settled, or lapsed after `SETTLE_BUDGET_NS`,
  and from then cues one sound per removable device that arrives hot under a
  parent already present or leaves one still present. A USB device's
  removability is its port's: `PORTSC.DR` at a root port, the hub
  descriptor's `DeviceRemovable` map below a hub.
- **Login and logout.** The login service cues `Login` once it starts a
  session — text, or a fresh desktop, never one a switch resumes — and
  `Logout` once a session ends, never when a desktop steps aside.
- **Shutdown.** Switchboard, the `CAP_SYSTEM_POWER` holder, cues `Shutdown`
  with `Answer::PlayedOut` and performs the transition when the answer comes,
  bounded by the sound's length and a second; one it cannot post performs the
  transition at once.
- **The bell and the notification area.** `terminal.app` cues `Bell` once per
  batch of output that rang it. The desktop session cues a newly shown
  notification's severity sound — `Notification`, `Warning`, `Error` — and
  nothing for a replacement.
- **The volume's feedback.** Settings' *Output & Input* pane and the icon
  bar's volume panel ask for each settled change — where a drag rests, a key
  step, a mute or an unmute — with `ControlQueue::ask_confirmed`, and post
  `VolumeFeedback` from their own `PostedCues` once the listing returned by
  the trip that carried it shows that output, the default, sounding at the
  level asked for. A drag on its way, a refused change, a mute, an input, the
  controls a session puts back as it claims the room, and a change made
  anywhere else — `audioctl`, another session — sound nothing, and a change
  nothing can hear holds no confirmation, so it takes none from a level asked
  before it. The queue's
  latest-wins, the authority's coalescing and its cue rate bound a burst of
  steps.

`soundd` records a machine sound that played out whole
(`MACHINE_CUE_PLAYED`). The lifecycle verticals, on all three QEMU targets,
step their script on those records and hold the host's capture to the startup,
login and logout masters in order. Every other audio vertical plants a machine
document turning those three off, since each holds its capture to one signal.

### Resolution, and what silence means

Total, in one order: the active theme's asset for the event, then the shipped
default theme's, then **silence**.

Silence is a real answer, and this is the one place the desktop's asset rules
diverge from artwork. An icon may never resolve to nothing, because a blank
surface is a broken window, which is why §10 mandates a built-in vector glyph
beneath every icon. A sound has no such floor: a system that stays quiet is a
system that stays quiet, which is exactly what a user who disabled an event
asked for. So there is no synthesised fallback beep — fabricating a tone
because a file failed to decode would be inventing output, and a decode refusal
is reported rather than covered up.

A cue that resolves to silence still succeeds, and the caller is told the
machine made no sound and why, so a component can record its own failure
without the audio path having to guess whether the quiet was intended.

### The settings, and how a user's choice reaches a machine service

Two documents, layered, with no gap and no third place:

- **The machine document**, `/System/Settings/Sound/sound.conf`: administrator
  policy beside the default sink and per-device gain, read through the same
  registry as a user's and written as `/System/Settings` is. It is the whole
  policy before login, on a headless machine, and after the last session ends;
  `soundd` reads it again only when the file changes. A file it names for an
  event is the administrator's replacement, which `soundd` reads itself.
- **The user's own choices**, layered over it while their session holds the
  seat: a master enable, the theme and one gain, which are the sound effects'
  and so do not reach the volume's feedback, and each event's enable and file.
  The gain is the document's, not an event's: an event that is too loud plays
  another file or none. They
  reach every sound but `Startup`, `Login` and `Logout`, which sound when no
  session holds the seat and so are the machine document's alone.
  They are the desktop session's private app-data document, and the session
  is its only reader and writer, as it is of the pinboard document: the
  Settings application's *Sound Effects* pane reads and edits it through the
  session's apply rendezvous (`pinboard-v1`'s sound requests) and keeps no
  store of its own.

**The session pushes; `soundd` follows the seat.** `soundd` never fetches a
user's settings or files. While the session holds the seat — from bring-up,
and again on every return to it — it pushes its user's document (`cue-v1`'s
`Policy`), and pushes again whenever the document changes or `soundd`
restarts. `soundd` admits a push only from the anchor of the login session the
seat's display lease names at that moment, read from the kernel's
`DisplayLease` notice, the one fact that says who is at the machine, and drops
the layer, closing its files, the moment the lease moves on. So the layer is
always the seat holder's: a backgrounded or crashed session's choices never
outlive its hold, and nothing but the session at the seat can decide what the
machine's own sounds say. While it holds the seat its user's layer governs
every cue heard there but the machine's start and a session's start and end:
those sound between sessions, when no one's choices are in force, and a layer
that claimed them could only ever be the wrong user's or nobody's.

**`soundd`'s instance is a notice.** On each bind of its rendezvous `soundd`
publishes its own process instance (`NoticeTopic::CueAuthority`, kernel-attested
by that bind): the recipient a session grants its files to and, as a new value,
the news that a restarted authority holds no session's choices.

**A chosen file is a one-shot read descriptor.** The pushed document names no
path — `soundd` refuses one that does — and each event's own file arrives beside
it as an `fd_grant` delegation to `soundd`'s instance, read-only, redeemed at
once. `soundd` reads it under the session's captured identity, the delegation
being its whole authority over the user's files, supplies the bytes to the
sandbox worker and interprets none of them; the worker identifies the format,
so a user's file may be any `lib/sound` reads, within the cue bounds. The user
chooses it in the session's own trusted picker, which records its path in the
user's document: the path never reaches the Settings application or `soundd`.

**What SND23 guarantees.** Only the session at the seat decides what the seat's
sounds say, only while it is there, and nothing it hands over is a path.

- **The authority.** `soundd` admits a push only when the caller's instance is
  the login session the `DisplayLease` notice names and that session's own
  anchor, re-reading the holder before every request and dropping the layer —
  its descriptors closed, its decodes invalidated and its refused-decode memory
  forgotten — when the lease moves; a same session's push again keeps what is
  known of each file it hands over unchanged. The layer decides only cues heard
  at the seat — the machine's and the seat session's own — so no other
  session's cue learns or reaches it. A session's own file sounds under that
  session's tenancy, so the audio service stops it when the room moves, and a
  machine's moment still waiting on one when the seat moves sounds as the seat
  now decides. Binding `SOUND_CUE_ENDPOINT` is what admits
  `soundd` to the lease, beside the display and audio services, and the
  `CueAuthority` notice admits only the binder, naming only the instance the
  kernel attests it is.
- **The document.** A push is read strictly (`merge_pushed`): a file key, or any
  setting of `Startup`, `Login` or `Logout`, refuses it whole, as does a handle
  in one of those slots. The layer is the pushed document over the machine's,
  laid again whenever the machine document changes. The session stores only
  what its user set (`UserChoices`), so the machine document decides the rest,
  in its *private* app-data scope, touching no other key there.
- **The files.** Each chosen file is opened as the user, checked to be a
  regular file within `MAX_SOUND_BYTES`, and delegated read-only; `soundd`
  redeems every distinct handle once, bound to the session's instance, even
  for a refused push, so none stays pending, shares one file chosen for several
  events, and reads it under the session's identity. A
  delegation names its path, so a push made again re-grants the pending
  handle rather than leaking another. The worker identifies the format, so a
  user's file may be any `lib/sound` reads; one that cannot be read is
  `Undecodable`, never covered by the theme's; only a sound refused for itself
  is remembered as undecodable, a failure of the machine's own being tried
  again. The decoded-cue cache is
  private: an entry is zeroed as it is given up, and samples a sounding cue
  still holds are zeroed when it lets them go.
- **The machine's replacement.** A file the machine document names is read by
  `soundd` under its own identity and keyed by its event, so it plays for
  everyone and no user can name one.
- **The session.** It pushes at bring-up, on taking the seat back, on every
  stored change and on every new authority instance: the files are delegated
  on its sound-choices worker and the push is posted from the serve loop with
  a deadline, collected with its cues, so nothing waits on the authority. A
  push the authority had no room for or did not answer is retried on a growing
  one-shot deadline (a quarter of a second, doubling to eight), any other
  refusal waits for the next change, and an answer to a push made before the
  authority last forgot the session's choices is not taken for one made since.
  A store that cannot be read is read again on the same deadline, and nothing
  is stored over choices it was not read for.
- **The pane.** Settings' *Sound Effects* pane reads the choices in effect and
  every theme through `pinboard-v1`: one plate of the switch, the theme, the
  volume and the volume feedback's own switch, and one chooser per sound effect
  of what it plays — its theme's sound, the
  file chosen for it, none, or a pick. It renders each change through the sound
  registry, asks once the volume settles — one round trip at a time, every
  setting changed meanwhile carried in the next with its newest value — and
  reads again after every answered change; a file is chosen in the session's
  picker, which concludes the pick for the session itself (`Requester::Sound`).
  Choosing a file or the theme's sound turns the event on.

The cross-process path is held by the kernel's own tests of the notice
authority and the lease's readers, and by host tests of every layer over its
real codecs; the end-to-end run is SND24.

The gain defaults to unity and **the shipped theme is unity
throughout**, which is what keeps the shipped cue path bit-exact and therefore
testable against the asset itself.

### The shipped set

Fourteen masters authored as one family and one synthesised beside them, all
48 kHz stereo 16-bit signed PCM. The twelve authored ones that ship are FLAC:
554 KiB, from 3.1 MiB of raw samples.

| Event | Asset | Seconds | Peak |
|---|---|---|---|
| `Startup` | `startup` | 3.12 | −9.2 dBFS |
| `Shutdown` | `shutdown` | 2.55 | −12.4 dBFS |
| `Login` | `login` | 1.38 | −12.9 dBFS |
| `Logout` | `logout` | 1.32 | −14.9 dBFS |
| `DeviceAttached` | `usb_connected` | 0.76 | −14.4 dBFS |
| `DeviceDetached` | `usb_disconnected` | 0.76 | −13.5 dBFS |
| `Notification`, `Bell` | `notification_soft` | 0.98 | −18.7 dBFS |
| `NotificationMessage` | `notification_message` | 1.22 | −15.7 dBFS |
| `NotificationReminder` | `notification_reminder` | 1.60 | −15.7 dBFS |
| `Error` | `error` | 1.08 | −10.5 dBFS |
| `Warning` | `warning` | 1.18 | −14.7 dBFS |
| `Info` | `info` | 0.95 | −17.6 dBFS |
| `VolumeFeedback` | `volume` | 0.11 | −12.0 dBFS |
| held for its publisher | `power_connected` | 1.02 | −14.9 dBFS |
| held for its publisher | `power_disconnected` | 1.02 | −15.5 dBFS |

The rate is not incidental. 48 kHz is the rate `virtio_snd` reports and
defaults to, and the native rate of an HDA or USB sink, so a shipped cue at
unity gain engages **no resampler and no conversion** and reaches the device
bit-exact. The authoring constraint and the engine's headline property are the
same property, which is what lets the vertical below assert the captured bytes
against the master's own samples. A sink that genuinely cannot take 48 kHz
resamples like any other stream and simply forfeits that assertion, not the
sound.

The authoring contract, checked at build time, failing the build when broken:

- 48 kHz, stereo, 16-bit — **decoded in full through `lib/sound` during
  discovery**, so "the system can play this" is verified rather than inferred
  from the extension.
- The decoded samples match the stream's own `STREAMINFO` digest, so a
  corrupted asset fails the build against its own claim.
- First and last frame exactly zero, so a cue neither clicks in nor out. All
  fourteen masters already satisfy this, with 7–20 ms of lead-in and a uniform
  12 ms tail; `volume` opens on 5 ms and ends on the same tail.
- Within `MAX_SOUND_BYTES`, as a wallpaper is within its own bound.
- A name resolving to an asset a live `SoundEvent` plays. An orphan asset
  fails the build; a stray `.DS_Store` or `Thumbs.db` never reaches the check,
  because the walk skips such files before any family sees them.
- The shipped default theme carries every asset, since every other theme
  falls back to it.

Decoding at build time is deliberately stronger than the graphics families'
check, which validates a name, a byte bound and uniqueness. The asymmetry is
the same one that makes silence a legal answer: a bad icon degrades to a
visible fallback glyph, and a bad sound degrades to silence, which is
indistinguishable from working. Where failure is invisible at runtime, the
build must look harder.

**They ship as FLAC, and the size was measured rather than assumed.** The
encoder's own output is 17.5% of the bytes: 3.1 MiB becomes 554 KiB. That
saving is in the repository as well as in every image, it compounds with each
further theme the catalog is built to hold, and it is 2.5 MiB that a Pi's SD
card and the `images/tairix-web/` bundle both pay for on every build. FLAC is lossless, so the content in the table above is
exactly what is shipped and exactly what is played.

Two properties decided it over WAV beyond the size:

- **The asset verifies itself.** `STREAMINFO`'s digest covers the unencoded
  samples, so the build-time contract check catches an asset corrupted in the
  repository, in transit, or by a bad merge — against the file's own claim
  rather than a hash we would otherwise have to maintain beside it. A WAV has
  no such check and a flipped bit in one is simply a different sound.
- **We encode it ourselves.** With the encoder above, the shipped artefact is
  produced by first-party code from an authored master, deterministically and
  auditably, rather than by a foreign binary whose output we would be
  committing unexamined into a reproducible image.

That second point is a preference rather than a prohibition, and it is worth
saying why, because `lib/wallpaper` ships 35 MiB of externally-authored JPEG
and is not a defect. A wallpaper is authored *content*: there is no in-tree
master it derives from, nothing here could produce it, and `lib/image` has no
encoder because nothing needs one. A sound asset differs on both counts — the
format is lossless, so the shipped file and the master carry identical
information, and the encoder exists anyway for the test story. The rule is the
same in both places (prefer first-party where it is feasible); feasibility is
what differs.

The cost at runtime is nothing worth counting. A cue decodes once per boot per
event into the reclaimable cache, and a second of 48 kHz stereo FLAC is a few
milliseconds of LPC and Rice work against a sandbox round trip that both
formats pay identically.

The twelve shipped masters were converted by `cargo xtask sound-encode` into
`lib/soundtheme/assets/TAIRiX/<asset>.flac` and their WAVs deleted: the FLAC is
the master now, because keeping a WAV beside a lossless encoding of it would be
two copies of one thing. The two held for their publisher stay in
`plans/tairix-desktop-audio/` until it lands, when they are encoded the same
way and the directory goes with them.

`volume` alone is synthesised rather than authored: a short pop that falls
onto C6 as it dies away, made by `cargo xtask sound-encode --synthesised` from
its kept generator (`tools/xtask/src/commands/sound_encode/synth.rs`) with
`tairix_util::mathf`, which computes alike on every host. A host test holds
the shipped FLAC to the generator's samples, so the file is remade from the
tree and never edited.

**Loudness normalisation is not claimed.** The measured peaks span −18.7 to
−9.2 dBFS, and peak is not loudness. A real loudness match needs an ITU-R
BS.1770 meter, which nothing else in the tree wants, so the set is authored as
a family, the build enforces a peak ceiling rather than a loudness target, and
a user who finds one event too loud chooses another sound for it, or none.
That is stated rather than left implied by a table of peaks.

### What bounds it

- **A cue is bounded in length as well as in bytes.** A FLAC holds a minute of
  silence in a few hundred bytes, so a theme's file inside `MAX_SOUND_BYTES`
  could still decode to more PCM than a cue may keep; the decode stops at
  `MAX_CUE_SECONDS` (ten seconds) or `MAX_CUE_SAMPLES` (2^20 samples across
  its channels, so at most four mebibytes), whichever comes first, and the cue
  is answered as undecodable. The build holds every shipped asset to the same
  bounds, and a decode that overruns five seconds is refused, so a hostile
  file bounds what the cues queued behind it wait.
- **Concurrent cues are capped** at four, decoding or playing, and the cap is
  a containment bound rather than a capacity: it is what stops a cue storm
  opening unbounded streams in the mixer. Past the cap a cue is **dropped and
  counted**, never queued — the `Notification` role's own rule, for its own
  reason, since a sound arriving after the thing it announces is noise.
- **A repeat of one event by one principal inside 200 ms is coalesced** and
  counted, and costs the principal nothing. Two identical notification sounds
  20 ms apart are one notification and one bug.
- **A repeat of a sound already sounding or decoding for the same room joins
  it**, from any principal: a burst of one event — nine disks attaching at
  once — is one stream, heard once, and holds one slot. A joiner waiting for
  the sound to play out is answered when it does (sixteen at most, past which
  a joiner is answered at once, coalesced); one waiting only for the start is
  answered at once, coalesced.
- **A cue's mailbox is read before its deadline is kept**, so a cue that
  played out while the authority was busy is retired as played, never cut, and
  a notification naming a closed stream whose mailbox a cue inherited ends
  nothing.
- **An endpoint's period is at most 20 ms**, whatever its first stream's
  latency target: the period is every stream's on the endpoint, so a
  notification queueing its whole sound never makes every later stream that
  late.
- **Per-principal cue rate is limited and fails closed** — eight at once, four
  a second sustained, keyed on the attested uid — so a misbehaving application
  cannot hold the speakers. Sixty-four principals are tracked; an idle record
  is reclaimed, and a newcomer finding none is refused rather than one still
  being limited forgotten.
- **The decoded-PCM cache is reclaimable**, under `lib/reclaim`'s
  `DisposableUi` budget beside the album-art cache. Nothing about a cue is
  pinned: unlike a live stream's buffers, a cached cue re-decodes in
  milliseconds and losing it under pressure costs nothing audible.
- **A cue whose sink has no audio device is dropped and counted.** `Startup` in
  particular is cued where the device may legitimately not have bound yet, and
  a startup sound eight seconds late is worse than none.
- **`Shutdown` drains on a bounded deadline** and then proceeds regardless. A
  machine that will not power off because a sound is playing is a worse defect
  than a truncated sound.

### Verification

- **Host.** The resolver over the cross-product of (event × theme × settings ×
  asset present), including every path to silence; the settings document's
  tolerant and strict readings against malformed input; the authority split,
  asserting a lifecycle event is refused to an application principal; and the
  rate limit, the retrigger coalescing and the concurrent cap, each asserting
  the drop is *counted* rather than silently lost. The volume's feedback plays
  at unity under effects turned down or off and is silent under its own
  switch, and the control queue confirms only the newest settled change, by
  the listing of the trip that carried it, never a refusal, a mute, an input
  or a restore.
- **Build.** The family contract above over the real shipped assets, through
  the same `tools/syshelp` table and loop that already validates icons,
  wallpapers and cursors.
- **QEMU.** The strong one, and nearly free because `audio_qemu_*`
  already exists: cue one event through `soundd` on a booted machine and assert
  the host-side WAV capture is **sample-exact against the shipped master's own
  decoded samples**. That single assertion covers the cue authority, the
  resolver, the sandboxed decode, the client, the mixer, the device channel and
  the driver — and it holds only because the asset is 48 kHz at unity gain,
  which is the authoring contract earning itself. Because the comparison
  decodes the master on the host and the guest decodes it independently, a
  divergence between the two is caught here as well, on top of each side's own
  digest check.
- **Fuzz.** The cue request decoder, as every IPC endpoint's must be.

## Desktop integration

**A device's controls belong to the room it serves, as its sound does.**
`audio-v1` carries three control operations — `SetDefault` (which sink or
source "the default" names), `SetLevel` (an endpoint's own level, attenuation
only) and `SetMute` — and `audiod` admits each against the room playback is
admitted against: a caller whose login session holds the room, any caller
while the room is unclaimed (it is anybody's, and anybody may already play
into it), and nobody while it is withheld. No capability is needed: the lease
is already the right boundary, and a remote login can no more turn down
somebody's room than play into it.

**A control is its tenant's.** What a room's tenant sets is kept against that
tenant. When the room moves to another session those controls stand aside for
that session's own, and when it comes back they are in force again before any
of its held streams resumes, so a returning user's music never resumes at
another user's level. What is set while the room is unclaimed stays the
unclaimed room's. A session's controls are forgotten once it neither holds the
room nor owns a stream, because nothing could then be heard at them.

**Remembering a user's controls is the session's job.** The desktop session,
the one writer of its user's document, keeps its user's controls keyed by
location in its own published app-data scope and applies them when it claims
the room. It learns of every change, whoever made it — the Settings pane, the
icon bar's slider, `audioctl` in a terminal — from the `AudioDevices` notice:
a count `audiod` bumps whenever a device, a level, a mute, a default or the
room moves. It then re-reads the devices and keeps only what its own tenancy
set: a descriptor states whether the room is the caller's own session's
(`ControlAccess::Own`), whether its level is the tenant's own rather than the
baseline (`own_level`), and whether it is the default because the tenant
prefers it (`DefaultChoice::Preferred`), so a machine default is never written
down as a user's choice. The listing that first shows the room as the
session's own puts the remembered controls back rather than learning from it.
An application's apply may not name these keys: they are the session's own
reading of the service.

**The machine baseline is the administrator's.** `system.conf` carries
`audio.output` and `audio.input` — the preferred default sink and source, by
location, or `auto` — and `audio.level`, the level every endpoint starts at.
`audiod` holds no filesystem capability. The device manager, which already
tells it which devices exist, reads the baseline once the root volume is
mounted and delivers it on the same authority (`CAP_DRV_LOAD`). `configure`
saves a change for the next boot; `audioctl` changes the running machine.

**A device is named by where it is.** A device id is a handle for one boot.
Persistent configuration names an endpoint by its *location*: the device's
place in the hardware tree, hashed, and the endpoint's index on it. The device
manager computes the location when it hands the channel over, so the same
hardware in the same place answers the same location across boots and across
a replug into the same port.

**A default follows a preference, not the order devices appeared in.** Each
direction's default is the live endpoint the room's tenant prefers, else the
one the machine prefers, else the first bound of those likeliest to reach a
listener: a connector with something plugged in, then one that cannot tell,
then one known empty — so a monitor's HDMI port is chosen over an empty one.
It is chosen again whenever a device is bound, lost or reaped, a connector
changes, the room moves, or a preference changes. A
lost device is never a default and is never enumerated, and it is reaped once
no stream rides it. A replugged device that reuses its channel endpoint
replaces the lost one.

**A level is the hardware's where the device has a control.** It is split once:
the device's own control takes the attenuation it can, rounded to the step
above, and the mixer multiplies by the remainder. At unity both are untouched,
so the bit-exact path stays bit-exact. A level never raises a signal past its
device's 0 dB point.

The consumers, each owned by its own plan:

- **Settings** — the Sound pane: an Output and an Input plate, each choosing
  the device its direction uses and setting that device's volume and mute, and
  a Recording plate (the user's own live captures, and how many others there
  are). The controls act on `audio-v1` directly, under the room the user's
  session holds; the app holds no capability, and a device another session's
  room holds is drawn disabled. A settled change to the output is heard at its
  new level (`VolumeFeedback`).
- **The taskbar** — a volume signal in the notification area, whose popup holds
  the default sink's level and mute: the level moves live as it is dragged,
  coalesced, and is remembered and heard where the drag settles. Mute is a
  checkbox here and in Settings alike: muted, the level stands at the bottom of its travel,
  disabled, until unmuting restores it (`tairix_audio::volume::control_permille`,
  the one rule both draw by). Beside it the recording
  indicator, drawn from the `AudioCapture` notice. Both are the session's own
  pixels, so no application can suppress them.
- **The Switchboard** — an Audio device in the Resources rail: each sink and
  source with its level, mute and measured rate, and the live streams with
  their owners, positions and underrun tallies.
- **The System Information API** — `AUDIO_DEVICES`, `SELF_AUDIO_STREAMS` and
  `GLOBAL_AUDIO_STREAMS`, answered by `audiod` through `sysinfod` and printed by
  `sysinfo audio`. Every principal sees the devices and its own streams;
  another principal's streams need `CAP_SYSINFO_GLOBAL`.
- **`audio:` references** — `audio:sink/default`, `audio:sink/<id>`,
  `audio:sink/<location>` and their `source` counterparts are listed by
  `lib/resref`, completed by the shell from the live devices, and resolved
  against them by `lib/audio::target`; a setting keeps the location form.
- **The file manager** — `lib/browse::media` gains `AudioAu` (`audio/basic`,
  `.au`, `.snd`) and `AudioOpus` (`audio/opus`, `.opus`). A player's manifest
  associates only formats it decodes.
- **`audioctl`** — the same controls for a terminal or a headless machine: list
  the devices and streams, and set the default, a level or a mute.

## Refused by name

- **AC'97.** Superseded by HDA on every motherboard for two decades. Writing
  one would be dead code the day it landed.
- **An exclusive or bypass path.** Invariant 2 removes its reason for existing.
- **A second mixer, resampler, or client API.** Whatever the motivation, this
  is the mess the plan exists to avoid.
- **Compressed passthrough** (AC-3/DTS/E-AC-3 bitstreams over HDMI or S/PDIF).
  It is not PCM, so it is not a mixing problem: it is an exclusive,
  non-mixable stream kind carrying bytes we can neither decode nor verify, and
  nothing in the tree produces or consumes those bitstreams. Adding the stream
  kind before there is a consumer would be speculative surface.
- **In-kernel audio.** Nothing about sound belongs below the driver-host
  boundary; the mixer is a user-space service and the drivers are user-space
  processes.
- **Per-board codec quirk tables.** See the HDA section: the cost is stated,
  and the alternative has no charter-legal home.
- **VCHIQ.** A second device-interconnect stack, used by nothing else in the
  tree, that would put the Pi's audio path behind closed firmware.
- **MIDI, an equaliser, effects processors, and a sound-server protocol for
  foreign clients.** None has a consumer. Recording sound to a file is the
  screen recorder's (`plans/CAPTURE.md`), over a capture stream and a monitor
  like any other client's.
- **A sound for every interaction.** Clicks, keystrokes, window opens and
  focus changes get none. A cue marks something the user did not ask for and
  must notice; feedback for an action they just took is what the screen is
  for, and a desktop that chirps at every click is one whose sound gets
  switched off entirely. The volume's feedback is the one exception, since no
  screen can show how loud a level is, and it has a switch of its own.
- **An installable third-party sound pack.** A theme is a directory of assets
  the build discovers and validates. An install format for untrusted sound
  bundles is a packaging surface with no consumer, and a user who wants their
  own sound sets it per event.
- **A synthesised fallback tone.** Where an asset is missing or refuses to
  decode, the answer is silence and a reported reason, never a fabricated
  beep. The `volume` asset is synthesised when it is made, not when it is
  missing: it resolves, and falls silent, like any other.

## Native HDMI on the Pi 4

TAIRiX drives the BCM2711 display engine itself, not through the firmware.
The firmware lights the screen at boot; the engine driver has the
kernel host its framebuffer console on memory the kernel owns, at the size
the firmware lit (`console_adopt`), then tells the firmware to stop (`NOTIFY_DISPLAY_DONE`,
tag `0x0003_0066`, its answer recorded and the display taken over whatever it
is), stops whatever pipe it left running in the order the hardware requires —
encoder output, timing generator, HVS channel — and sets every mode itself.
After that the firmware owns no part of the display, and nothing of the ARM's
lives in the firmware's memory.

**Two drivers, split where the hot path ends.**

- `drivers/display/bcm2711_hvs` binds the HVS node and is the seat's display
  service: the display lists, the context-output buffer, the three channels and
  their output muxes, and the pixel valves feeding the HDMI outputs (PV2 on HVS
  output 4 feeds HDMI0, PV4 on output 5 feeds HDMI1). Every present is its
  own: it copies into a frame no channel composites or latches next, and each
  channel latches it at its next frame start, so a present never tears, never
  waits, and needs no interrupt — three frames serve one output, four serve
  two. While the seat shows text it scans out the boot console's surface, and
  black while another presenter takes over; a departed presenter's frames are
  never shown again.
- `drivers/display/bcm2711_hdmi` binds each HDMI node, its variant (maximum
  TMDS clock, PHY lane order) chosen by its matched bind key: encoder, PHY, the
  state machine and pixel-path clocks it holds links to — the first held only
  while an output is up or the connector is read, since a register reached
  without it stalls the bus — hotplug through the L2 interrupt controller,
  EDID over E-DDC on its DDC controller, InfoFrames, SCDC, and the port's
  audio. It serves `encoder-v1` to the engine. The block's reset is not
  driven: every register a mode set relies on is written by the mode set.
- A mode set and a hotplug are rare and cross that line by IPC; a frame never
  does. Audio stays with the connector it belongs to.
- **The pixel valves belong to the HVS node.** On the BCM2711 a pixel valve
  reads one HVS output and drives one encoder, and a mode set interleaves its
  steps with the HVS channel's, so the aarch64 port describes each HDMI-feeding
  pixel valve as a named window of the HVS node (`valve2`, `valve4`, beside the
  HVS's own `hvs`) and an interrupt of it, read from the valve's own node, which
  stays disabled, rather
  than as a node of its own; links the HVS node to each encoder it feeds
  (`hdmi0`, `hdmi1`), which carries the matching duty; gives it its bus's DMA
  windows; and marks it `ConsoleHost` in place of a boot display node, so the
  generic framebuffer service never binds the firmware's surface and the
  engine alone may have the kernel host the console
  (`console_adopt`). That wiring is fixed silicon the
  firmware's tree leaves implicit, and the architecture port is the one place a
  platform's wiring is stated; the names are `tairix_vcmailbox::ENGINE_OUTPUTS`,
  defined once for the port and the engine's driver. The HDMI binding lists its
  interrupt controller's registers among its own (`intr2`); the port refuses an
  encoder that window, which is the controller's grant.
- **The image enables what the engine binds.** The pinned tree leaves the HVS,
  both HDMI blocks, their DDC buses, the DVP gates and the L2 controller
  disabled; the image's display overlay (`tairix-display`) enables them,
  disables the firmware's own display devices (`fb`, `firmwarekms`) so the
  firmware hands the display over, names
  the HVS window, and gives the DDC buses the cell counts the I²C controller
  binding states. The firmware-framebuffer service and the unwired `rpi_hvs`
  layer compositor are gone: on a Pi 4 the native engine serves the seat's
  display, powering its outputs down itself, and a board without it is served
  by the generic framebuffer service.
- Below them: DMA4 (SND19c), the L2 interrupt controller (SND19e), the DVP
  gates (SND19f), the firmware's clocks (SND19g) and the DDC
  controllers (SND19i), each its own driver behind its own link role.

**`encoder-v1` (SND19l).** The engine drives each encoder over the `Encoder`
link its node holds, through the phases a mode set interleaves with the pixel
valve and the HVS channel:

- **The connector.** `Describe` answers whether a sink is connected and the
  mode the encoder will run for it — its own choice, since it alone knows the
  sink and its variant's limits, within the pipe's that the engine states with
  `Limit` (the pixel clock and the active pixel rate the HVS carries at the
  core clock's ceiling) — with a count of the connector's moves. A
  posted `Wait` naming the count the engine has seen is answered when the
  count moves, so the engine parks on it as one of its event sources.
- **The phases.** `Configure` (clocks, PHY and timing for the mode) → the
  engine configures the pixel valve → `Prepare` (colour conversion, FIFO) →
  the engine starts the valve's video → `Enable` (video and HDMI mode on,
  InfoFrames, scrambling). Going down: the engine stops the valve's video →
  `Disable` → the engine resets the valve and stops the HVS channel →
  `PowerDown`. The server holds the encoder to that order and refuses any step
  out of it; a `Configure` for a mode that is not the connector's is refused
  `Stale`.
- **The phase is the hardware's.** The server starts from the phase the
  encoder finds its hardware in — the firmware leaves its pipe running — and
  `Describe` reports it, so an engine taking over, or one restarted, brings
  the output down in order before it sets a mode. A holder that ends leaves
  the phase as it was: the encoder alone cannot order itself against the
  valve.
- **A lost link.** The connector counts the times its sink lost what the
  running link set it up with — an HDMI 2.0 sink replugged under a scrambled
  link reads its SCDC scrambling back off — and the engine brings an output
  up under an older count down and up again, keeping its surface.
- **Checks with no interrupt.** A check the hardware raises none for — whether
  a sink sees its link scrambled, re-asked once a second until it
  does — is the encoder's deadline, which `lib/drvrt`'s serve loop waits on
  as a one-shot timeout, so the core sleeps between checks.
- **One holder.** Only a caller whose grants cover the link, and only one at a
  time; the device trait is `tairix_abi::driver::encoder::Encoder`, the server
  `lib/encoder`, the client `tairix_linkclient::EncoderClient`.

**Modes.** Each connected output runs the sink's preferred mode when the pipe
carries it — a TMDS clock within the variant's limit and the sink's, with
scrambling enabled over SCDC above 340 MHz when the sink declares it — and
otherwise the largest mode both support. A DVI sink is held to a single
link's 165 MHz, a timing with an odd part of a line or repeated pixels is
passed over, a sink whose EDID cannot be read is given 1024x768 at 60 Hz as
DVI, and where the board shares the 2.4 GHz band (the tree's
`wifi-2.4ghz-coexistence`, the `RadioCoexistence` fact) a link inside its
first channel is pulled down to 238.56 MHz. An HDMI sink is sent the AVI
`InfoFrame` stating the timing's default RGB range, and one of the four 4K
timings by its HDMI code in the vendor frame. The seat's display takes the first
connected output's mode. A second connected output shows the same surface,
scaled by the HVS to its own mode with the aspect kept. A disconnected output
keeps nothing on screen and the display keeps its surface. With no output
connected the display reports none (SND19k).

**The EDID is untrusted device input.** It is parsed by the encoder driver,
the least-authority process that acts on it (`plans/HID.md`'s rule for report
descriptors), against fixed bounds, fail-closed, and fuzzed. One parser,
`lib/edid`, serves every display driver and HD Audio's ELD descriptors.

**Audio (SND19o).** Each HDMI port is also an audio endpoint, served by the
same process on an `audiochan-v1` channel beside its encoder link
(`tairix_encoder::serve_with_audio`). Its jack is present while a connected
HDMI sink declares audio; a sink leaving keeps the facts its predecessor
offered, so a stream its successor still plays need not be set up again. Sound
is the video's companion, never its precondition: a port whose audio clock or
DMA line is absent, or whose line opens no channel, says so and serves its
encoder alone (`tairix_encoder::serve`).

- **The facts are the sink's, per channel count.** A descriptor covers every
  count up to its own and basic audio covers stereo, as CTA-861 has it: the
  endpoint offers the widest layout the
  sink's speaker allocation places without a gap (stereo, 5.1, 7.1) at the
  rates its descriptors name for that count. `Configure` refuses a layout
  whose speakers the sink lacks and grants the nearest rate it names for the
  layout's count.
- **The MAI is set up for the stream**, fed
  by a DMA4 channel from the cyclic engine's buffer and clocked from the DVP's
  audio clock, which it holds with the state machine clock while a stream is
  configured — so a stream outlives an output brought down, and when the link
  sends again its N, CTS and audio `InfoFrame` follow the new TMDS clock.
- **Samples leave as IEC 60958 subframes** with the consumer channel status:
  the rate, and the word length of the widest sample the sink takes at the
  stream's count, the bits below it sent as zero. That width is also the
  endpoint's stated resolution, so the mixer dithers to it rather than the
  sink truncating. A parked buffer's frames are marked invalid.
- **N is the HDMI specification's recommended value**, and CTS the nearest
  whole count: exact for every clock of whole kilohertz in the 32 and 48 kHz
  families, and for every clock of whole multiples of 900 Hz in the 44.1 kHz
  family. Both CTS registers carry the one value: the period registers that
  would alternate two are undocumented on the BCM2711 and are not driven.

**Verification.** Register-level models of the HVS, the pixel valve, the HDMI
controller and its PHY, the DDC controller, the L2 controller, the DVP block
and DMA4 carry the host tests; an EDID corpus and a fuzz target cover the
parser. The metal run (SND19q, `plans/PI.md` P17) is the acceptance.

## Prerequisites and open decisions

Two pieces of work sit below this plan's own items and neither is left as
someone else's problem:

- **A DMA-engine seam (SND5) and isochronous xHCI support (SND6)** are
  prerequisites this plan **owns and delivers**. Both are cross-cutting rather
  than audio-specific and both are specified above, shaped for their general
  case rather than for a sound card. `plans/USB.md` points here for the
  isochronous half; nothing is silently diverged from.
- **A native display engine on the Pi (SND19)** is owned here, with every
  prerequisite it depends on, because HDMI audio cannot land without it and the
  only other route — the firmware's own audio service, VCHIQ, a second
  device-interconnect stack putting the audio path behind closed firmware — is
  refused. §Native HDMI on the Pi 4 is the design.

SND5's design surfaced two decisions, both taken:

- **DMA memory outlives its use by the device, across its driver's death**, for
  every DMA-mastering driver through `plans/OPEN-DEFECTS.md` D167's node
  quarantine (Fuchsia's BTI rule): a dead driver's carves are held against its
  hardware-tree node until the node's next driver declares its device
  quiesced (`DmaHost::device_quiesced`), so a cyclic chain a dead controller
  left running can never fetch its next block from reused memory. SND5's code
  needs no special case beyond resetting every masked channel before it
  declares.
- **SND5's leaf is `drivers/dma/bcm2835`**, named for the binding family it
  serves; DMA4 joins it with SND19 (§Scope above).

SND8 inherits four facts, each needing a home before its drivers can bind or
its metal acceptance can pass:

- **Neither PWM node carries `dmas`**, so the jack's request line (DREQ 1 for
  PWM1, whose two channels GPIO 40/41 carry to the jack, per the peripherals
  document) has no discovered source. The image builder already applies a
  firmware overlay (`disable-bt`); a first-party one adding the property is
  the likely shape.
- **PWM and I²S are `status = "disabled"`** in the pinned tree, and the walk
  splices a disabled node out, so neither binds until an overlay enables it.
- **Their pins need their alternate function**, and nothing in the tree sets
  one: no pinctrl or GPIO driver exists. The firmware's `config.txt` `gpio=`
  directive can set it at boot.
- **Memory below the legacy engines' 1 GiB ceiling is a zone of its own**,
  which ordinary allocations reach only after the RAM above it and never take
  the last of (SND8a), so a buffer carved late on a busy Pi still finds it.

One decision inside this plan is worth surfacing because it is visible to
users: **HDA codecs get no quirk table.** A small number of laptops whose
firmware misdeclares its own pin configuration will show a wrong jack name. The
alternative has no home in this tree.

## Verification

The claim "better than the others" is only worth making if it is checkable, so
the tests are chosen to check it rather than to check that nothing crashed.

**Host tests.**

- Every decoder against valid, malformed, truncated and adversarial input:
  every bit depth, every compression, degenerate geometry, overflow edges, and
  limits refused *before* allocation. Every input synthesised in test code.
- **Numeric accuracy against external oracles**, not against our own opinion:
  MPEG audio against the ISO 11172-4 / 13818-4 compliance limits, Opus against
  RFC 8251's conformance vectors, Vorbis against the reference decoder's own
  output.
- **Vorbis's oracle, and why it is kept in the tree.** A lossy codec states no
  output of its own, so no stream verifies itself as FLAC's does, and a stream
  written in the tests and read back proves only that the two halves agree.
  The reference decoder is the oracle: `lib/sound/tests/vectors/` keeps a few
  streams libvorbis encoded, each beside libvorbis's decode of it quantised to
  16 bits and stored losslessly as FLAC, which the decoder must meet within
  one step. libvorbis's encoder never writes floor 0, residue 0, a listing
  lookup or a single-entry book, so a stream written in the tests in those
  constructs carries libvorbis's decode of it the same way. Together they are
  tens of kibibytes.
- **Opus's oracles.** RFC 8251's vectors are the conformance oracle, run
  outside the tree: they are 120 MB and carry no licence to ship. In the tree,
  libopus 1.4 is the oracle as libvorbis is Vorbis's: a few streams it encoded
  from signals synthesised for them, each packet's mode, bandwidth, frame size
  and channels forced so that between them they reach every construct, beside
  libopus's float decode quantised to 16 bits and stored as FLAC, and the range
  coder's final state the encoder recorded for every packet. A decode within
  one step of the reference shows the arithmetic; a matching range state shows
  every symbol was read as it was written, which no output tolerance can.
- **FLAC's oracles, and what each actually proves.** Encoder/decoder
  round-trip over synthesised material is the **breadth** check — every block
  size, bit depth, channel count, subframe type and partition shape — and it
  proves the two halves agree, which a shared misreading of the specification
  would satisfy just as well. Checking a *synthesised* stream against its own
  `STREAMINFO` digest proves no more than that, because our own encoder
  computed the digest; treating it as conformance would be the weaker oracle
  wearing the stronger one's clothes.

  The digest is a genuine external oracle only over a stream some *other*
  encoder produced — and there it is an unusually good one, because the file
  states its own expected output, so the fixture needs no companion PCM and no
  hash of ours to keep in step. That is exactly the case the
  synthesise-every-input rule exists to avoid and does not cover, so FLAC
  keeps a small set of committed foreign-encoded streams: self-verifying, a
  few kibibytes, and worth more than any fixture we could write ourselves.
- The mixer's **bit-exactness property**: a 24-bit-or-narrower source at unity
  gain through the whole engine is byte-identical to its input. Property-tested
  across formats, rates, channel counts and block boundaries.
- The resampler's stopband attenuation, passband ripple and transition width
  **measured** in the test, so the documented figures cannot drift from the
  kernel.
- Channel-map matrices against the standard downmix coefficients.
- The clock model's rate estimate against a synthesised drifting device.
- The routing policy exhaustively over (role × seat state × device set).
- A sink's monitor: refused without the capture capability or outside its own
  session's room, counted, audited, and given the device's own period bit for
  bit — before the sink's level and mute, the stream as it is — while the
  device is given the same frames whether or not it is monitored.
- The three damage-correctness properties every app owes, for `music.app`, and
  the layout at several scales.

**Oracles.** The PCM ring is a lock-free producer/consumer protocol with an
`Acquire`/`Release` pairing, so it carries a `loom` model — not optional and
not satisfiable by the test matrix, which runs whichever interleaving the host
happened to pick, and on a total-store-ordered host would pass even with the
orderings downgraded to `Relaxed`. **Landed with SND3**: `tairix-abi` is
enrolled in `cargo xtask loom` and `lib/abi/tests/loom.rs` holds the models.

The enrolment is `tairix-abi` rather than `lib/audio` because the ring lives in
`lib/abi/src/driver/audio_ring.rs`. Two constraints shaped the model and are
recorded here because they also bind any later ring (`net_ring` next):

* `loom` substitutes its own atomic type, which is not eight bytes of shared
  memory, so `PcmRing::bind` cannot exist in a `--cfg loom` build — the file
  cfg-selects the atomics import, `bind` and the two header cell indices are
  `cfg(not(loom))`, and a `cfg(loom)` `over_counters` constructor takes the two
  positions directly. A `build.rs` registers the cfg, as `lib/sync` does.
* The sample area is a plain byte region two processes map, so it cannot be a
  `loom::cell::UnsafeCell` and the model checker cannot see accesses to it.
  Each side therefore brings its own area and the model hangs a
  `loom::cell::UnsafeCell` **payload** off the real edge instead: the producer
  writes the cell then calls `write`, the consumer calls `read` and reads the
  cell **only** where that returned frames, and nothing else — no join, no
  lock, no second atomic — connects the two threads.

  That last point is what makes the model sharp rather than ceremonial, and it
  is why a counter-pair-only model was rejected: per-location coherence already
  gives monotonicity, so a model with no data could not distinguish `Release`
  from `Relaxed` at all. This one can, and was **verified to fail** by
  downgrading the producer's store before it was accepted — loom reports
  "Causality violation: Concurrent read and write accesses".

The "no torn frame" half stays with `lib/abi/tests/audio_ring_spsc.rs`, which
drives both sides concurrently over one region, each through its own handle, and with
`fuzz_audio`, which drives every operation over positions a hostile peer could
have written.

`lib/audio` carries `forbid(unsafe_code)` and performs no shared-memory access
of its own — it works on slices its caller owns — so `cargo xtask miri` has
nothing there to interpret and the crate is not enrolled. `lib/audiochan` is
not enrolled either, for a different reason: its one `unsafe`, turning the
kernel's `shm_map` result into the region slice, sits in the freestanding-only
`serve` module, which has no host build for the interpreter to run, and its
soundness rests on the kernel's mapping contract, which the QEMU vertical
exercises on all three targets. The host-built half, `AudioChannelServer`,
carries no `unsafe` at all.

**`tairix-abi` is enrolled in `cargo xtask miri`.** Both shared rings reach
their region through a `SharedBytes` handle (`tairix_abi::driver::shared`):
its copies are raw-pointer accesses that claim no exclusive borrow of bytes the
peer writes, and the header's atomic counters are carved from it with the write
provenance their publications need. The `*_ring_spsc` integration tests are
enrolled beside the library, so the interpreter checks every copy the two
threads make against the rings' release and acquire.

**Fuzzing.** A structure-aware generator per format in one registered
`fuzz_sound` target; harnesses for the `audio-v1` and `audiochan-v1` decoders,
as every IPC endpoint and public ABI decoder must have. Crashing inputs enter
the regression corpus with a unit test.

**QEMU verticals — the centrepiece.** QEMU's `-audiodev wav` backend writes the
guest's audio output to a file on the host, which turns an audio test from "did
it crash" into an exact numeric assertion:

- `audio_qemu_{aarch64,x86_64,riscv64}` — **landed**: boot, discover
  the device, autoload the driver into its own process, hand its channel to
  `audiod`, run the `audiotone` fixture from the scripted root shell, and
  assert the host-side WAV is **sample-exact**. This is invariant 2 proved on
  a running machine. A PASS needs both halves — the guest's own witness (the
  stack reported `Idle` with no lost frames) and the host's capture check —
  because a mixer that silently substituted, resampled or dropped frames
  would still print the witness.

  The run is deterministic rather than a race: the client ring is sized to
  hold the whole signal, so every frame is queued before the device is
  clocked, and the harness clocks every capturing machine by its
  instructions at a fixed rate (`-icount shift=0`), so the device's clock
  stops whenever the guest's does and it cannot run dry however slowly the
  host runs the guest. A host-paced clock is not enough: the mixer and the
  driver hold only a few periods ahead, and a starved guest let the USB
  card's isochronous schedule outrun them. The backend's own lead-in and tail are trimmed before the comparison
  (they are the *host*'s silence, not the guest's) and the signal is built so
  no frame it contains is silent on every channel, which is what makes that
  trim safe.
- `audio_hda_qemu_x86_64` — the same over `intel-hda`, so the motherboard path
  is covered by CI and not only by hope.
- **Underrun accounting** — deliberately starve a stream and assert the
  reported missing frame positions are exactly the frames the host WAV shows as
  silence. A glitch the system reports wrongly is worse than one it reports.
- **The seat vertical** — **landed** on all three targets: `audiotone seat`
  takes the boot seat, pauses on a named frame, hands the seat over, plays on
  while held and takes it back; the guest witnesses the service holding the
  stream on that frame and resuming it there, and the host asserts the capture
  is the signal exactly, silent only at the hold. The two-session form — a
  fast user switch between two signed-in accounts, the departing session's
  samples absent from the arriving session's turn — needs the login vertical
  harness and is SND13.1.
- **Decode end to end** — `play` a fixture through the sandbox, and assert the
  host WAV matches the PCM the decoder produces in a host test. That single
  assertion covers the decoder, the sandbox protocol, the client, the mixer,
  the device channel, the driver and the hardware model in one line.
- **Capture** asserts the protocol — frames arrive, positions advance, the
  timing is right, the indicator is raised — and not the content, because
  QEMU's input backends inject silence. That limit is stated rather than
  papered over.
