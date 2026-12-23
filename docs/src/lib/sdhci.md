# `tairix-sdhci`

The SD Host Controller standard layer: what every controller following the SD
Host Controller Simplified Specification (v3.00) shares, whichever card it
drives. The SD-memory floor driver (`drivers/storage/emmc2`) and the SDIO host
(`drivers/bus/sdio/sdhci`) both drive their controller through it; the cards'
own protocols stay with them.

| Item | What it is |
|---|---|
| `regs` | The standard register block, each 16- or 8-bit field named by the 32-bit register holding it and its place there: every controller takes 32-bit accesses, and some nothing narrower. |
| `caps` | The capability registers decoded (`HostCaps`); a controller's `Quirks`, its driver's statement of what its registers misstate (`StatedCaps` in place of capability registers, a High Speed enable kept clear, register writes spaced apart); and the SD clock divider for a target rate from the base clock, in the v2.00 power-of-two and v3.00 10-bit forms (`sd_clock`). |
| `adma` | 32-bit ADMA2 descriptor tables over one contiguous staging area. |
| `command` | A command's response shape (`ResponseKind`) and the command word that encodes it (`Command`). |
| `host::SdhciHost` | The seam a controller is driven over: its register block, the park on its interrupt (`Woke`), the timed waits the specifications set, its DMA staging, and where records go (`Record`, which takes the engine's `Note`s). |
| `engine::Engine` | The controller driven over that seam. |

The engine resets the controller and reads its capabilities, or takes the
ones its quirks state, powers the bus, programs the SD clock by the
clock-change sequence (both clocks stopped, the divider set and settled, the SD
clock started — no register read back) and the bus timing, stopping the
clocks once for the two, puts its
side of the bus on four lines, selects ADMA2 and stages its table, issues a
command and collects its response, moves the data port a word at a time, and
resets the command and data lines. One 32-bit write carries the transfer mode
with the command, since a controller that takes nothing narrower would issue
the command on a write of the transfer-mode half alone.

Every register but the data port is reached through `Engine::read` and
`Engine::write`. A controller whose quirks space its writes
(`Quirks::spaced_writes`) may lose one that reaches it within two SD clock
cycles of the last, so after each write nothing else reaches it until those have
passed, at the SD clock then running or, while that changes, the slower of the
two. The wait is a bounded spin of a few microseconds on the host's clock; no
other controller pays for it.

A DMA transfer runs from `Engine::start_dma` to `Engine::finish_dma`, and
the engine counts it under way until it completes or a line reset confirms the
controller stopped. Until then it refuses the staging
(`FaultReport::StagingWithheld`), and an engine dropped with one under way has
its host withhold the staging from its pool (`SdhciHost::withhold_dma`): a
controller that may still master it never moves data into memory reused for
something else.

Every wait is bounded and fails closed. A register poll runs to the engine's
poll budget. A wait on the interrupt status parks on the controller's
interrupt between reads, each park given only what is left of the wait's time
(`SdhciHost::now_us`), so a line it shares waking it for another device
cannot stretch the wait; it fails at once on an error bit, classed by
`error_class` as a timeout, a corrupted exchange or a fault, as timed out when
a park elapses with no interrupt at all, and as a fault when the wait's time —
or, should the host's clock stand still, the poll budget's worth of wakes —
runs out. The failing step is kept (`Fault`: the
command it ran and the register or card status that reported it) for the
driver to report.

The card's interrupt is armed with its status enable as well as its signal, and
masking it turns both off: the controller latches the status, and only its
enable going off clears that, so one masked by its signal alone would fire again
as soon as it was armed.

The engine owns the controller's signal enables. A controller sharing a line
with a device the kernel drives may be silenced by the kernel's quiesce write
(`docs/src/security/irq.md`); a park that answers `Woke::Silenced` has the
engine write its enables back, note it (`Note::Restored`), and go on waiting.
A host whose binding is a kernel service's turns its enables off between
requests (`Engine::idle`, telling the host through `SdhciHost::idle`) and back
on, clearing what latched meanwhile, when a request starts (`Engine::active`):
an idle kernel service holds the line it shares for no fire.

Tests drive the engine against a register-level model: the command word written
whole, the error classes, a silent controller, a chattering one, the silence
undone, the data port's byte order, a reset that never completes, the clock
sequence, power-up arming the interrupts, the card interrupt's latch, and the
time each write is given at every clock.
