# `tairix-drv-display-bcm2711-hvs` — Raspberry Pi 4 display engine

The seat's display on a Raspberry Pi 4, driven natively rather than through
the firmware: the HVS composites the display's surface into the pixel
valves feeding the HDMI outputs, and the encoder behind each valve is driven
over `encoder-v1` by its own driver (`plans/SOUND.md` SND19m). Stability
tier: `experimental`.

The crate has two targets:

- `src/lib.rs` — `Engine`, the display over the HVS's and the valves' register
  windows and its links' clients, host-tested against a register-level model
  whose encoders are answered by the real `encoder-v1` server.
- `src/main.rs` — the `Run` binary `devmgr` autoloads against the HVS node.

## Supported hardware

The BCM2711's fifth-generation HVS (`brcm,bcm2711-hvs`) and its two
HDMI-feeding pixel valves: pixel valve 2 on HVS output 4 feeding HDMI0, and
pixel valve 4 on output 5 feeding HDMI1. The node carries the HVS window as
`hvs`, the valves' windows as `valve2` and `valve4` with `Encoder` links
`hdmi0` and `hdmi1` to the blocks they feed and the valves' interrupts after its
own (`tairix_vcmailbox::ENGINE_OUTPUTS`, the wiring the aarch64 port states), the
core clock's link, the DMA windows its scan-out reads memory through, and the
`ConsoleHost` fact.

## What it does

- **Takes the display over.** It first asks the firmware the size of the
  screen it lit and has the kernel host the console at that size on memory
  the kernel owns and the HVS reaches (`console_adopt`); a console that
  cannot be hosted ends the driver with the firmware still told nothing, so
  the screen stays as it was. Then it tells
  the firmware the display is the ARM's (`NOTIFY_DISPLAY_DONE`), records the
  firmware's answer, and takes the display over whatever it is, since a
  refusal would otherwise leave the screen with no driver: it brings down any
  pipe the firmware left running in the order
  the hardware needs — the valve's video, the encoder, the valve, the HVS
  channel, the encoder's power — and sets every mode itself.
- **One surface, every output.** The display's surface takes the mode of the
  first output with a sink it can drive; another connected output shows the
  same surface scaled to its own mode, its aspect kept. An output whose sink
  lost its link is set up again, the surface kept.
- **A present writes no pixel.** The engine carves its presenter's buffers
  in memory the HVS reaches, under the node's DMA window, and grants them,
  cached by whoever maps them and settled before a present names them, since the
  HVS snoops no cache (`plans/GPU.md` GD12);
  a present hands each running channel a list naming them, one plane per
  layer, bottom first, the pointer on a plane of its own above, in a stack
  slot neither the list the channel composites nor the one it latches next
  names — `Busy` until a frame start frees one. Every running output's list
  is built before any is written, so a stack one output cannot take is
  refused whole. The present is queued until every channel latches the list
  between two frames, and is latched
  at once for an output brought down or switched off meanwhile; the
  presenter draws into its other frame meanwhile. A present the display
  service gives up on at its deadline is withdrawn, and the outputs go on
  showing the stack they latched before it.
- **A present is answered as its frame begins.** Each output's pixel valve
  raises an interrupt as it has sent a frame's last line, about which its
  channel takes up the list it composites next, and another at the next frame's
  first line, by which it has; the engine looks at the list the channel
  composites on each. The HVS's own end-of-frame interrupt comes while a channel
  still composites the old list: a present answered by it would wait out a whole
  frame more, and a presenter waiting on it show half the frames its screen does.
- **Layers are cut and scaled in the HVS.** A layer partly off the surface
  is read from its first visible pixel, and one shown at another size is
  scaled by the HVS's filters, within each channel's share of the line
  buffer; a stack outrunning it is refused `OutOfRange`. Each layer blends
  by its own premultiplied alpha, scaled by a constant opacity. An output
  coming up that cannot show the stack shows black until the presenter's
  next stack, which is built for it with the others.
- **Its blend is band-free.** The HVS blends wider than the 8 bits a channel
  its outputs carry, and each channel it starts dithers that to them: the
  rounding error carried along the line, with a ±½ LSB noise restarted every
  frame (its `DISPDITHER` register). The dither is set while the channel is stopped,
  since one changed under a running channel has lost the picture, so its caps
  state `band_free_blend`; `blendcheck` shows its blend matching the desktop's
  dithered one on a Pi 4 panel (`plans/GPU.md` GD3).
- **The pointer moves without a present.** A pointer image is copied into
  one of the engine's own, and the pointer's position, size and pointer
  words are rewritten in the lists the channels read, a changed size
  narrowed first so no word in between
  reads past an image; an image a list stopped naming is drawn into again
  only once two frames have ended on every running channel.
- **Memory a list names is never given back.** A buffer its presenter frees
  while a list a channel composites or latches next still names it is kept
  until none does: giving it back tells the kernel the HVS has stopped
  reading it. The valves raise their interrupts only while a present, a
  pointer image or such a buffer waits on them.
- **It lends frames of its own.** The HVS reads only memory this driver carved,
  so a window that has the whole screen is shown where it lies by lending its
  client three such frames to draw in (`lend_frames`, `plans/GPU.md` GP9.18):
  zeroed, within a budget of their own, and shown with their alpha taken as full,
  since no CPU looked at what was drawn. One set is out at a time: while anyone
  holds memory of the last, the client's GPU included, another is refused
  `Busy`.
- **The screen goes where the seat does.** While the seat shows text the
  outputs show the boot console's surface, scaled to fit; while a presenter
  takes over they show black; a departed presenter's frames are never shown
  again.
- **Every pipe within the core clock.** Each encoder is told what its pipe
  carries at the core clock's ceiling, so 4K at 60 Hz is chosen only where the
  firmware lets the core run fast enough, and the core clock is floored at
  what the running outputs need: raised before a channel can latch a larger
  stack, lowered only once none still composites one. A floor the clock
  refused is not asked again until another is needed.
- **Its busy time is its compositing load.** The HVS composites at scan-out,
  so no present call times its work. The engine accounts it instead: every
  layer's pixels at each output's refresh, as the core clock composites them,
  against the clock's ceiling, held for as long as the stack is shown. That is
  the busy time `DISPLAY_DEVICE_STATS` reports and the Switchboard graphs.

## Limitations

- QEMU models no HVS, so the engine is proven on the host against the model;
  the metal run is `plans/SOUND.md` SND19q.

## Required capabilities

- `CAP_MMIO_MAP` — the HVS's and the valves' windows.
- `CAP_MEM_DMA` — the presenter's buffers and the pointer's images, and the
  console's memory the HVS reads.
- `CAP_SHM` — granting the buffers to the presenter.
- `CAP_IRQ_BIND` — the pixel valves' interrupts, by which the engine answers a
  present as its frame begins; without one a present completes at the display
  service's deadline.
- `CAP_IPC_ENDPOINT` — the calls to its encoders and its core clock.
- `CAP_IPC_BIND_PRIVILEGED` — the seat's display endpoint.
- `CAP_MAILBOX` — the lit screen's size and the takeover notice, which the
  mailbox service admits only for the HVS node's driver.
- `CAP_LOG_EMIT` — the decisions it records.

It runs in user space and never requests `CAP_DRV_KERNEL`.

## Events

| Event | Id |
|---|---|
| The firmware's pipe brought down | 24900 |
| An output up | 24901 |
| An output down | 24902 |
| An output left dark until its connector moves | 24903 |
| An encoder's driver ended | 24904 |
| A valve outran its budget stopping | 24905 |
| The core clock refused a floor | 24906 |
| A pixel valve's interrupt could not be bound | 24907 |
| The firmware accepted the hand-over | 24908 |
| The firmware refused the hand-over | 24909 |

A driver's ending is the driver runtime's record (`tairix_drvrt::exit`).
