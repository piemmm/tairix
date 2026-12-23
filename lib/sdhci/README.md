# tairix-sdhci

The SD Host Controller standard layer every SDHCI host driver shares
(`plans/WIRELESS.md` W16).

- `regs` — the standard register block, each 16- or 8-bit field named by the
  32-bit register holding it and its place there, since every controller
  takes 32-bit accesses and some take nothing narrower.
- `caps` — the capability registers decoded (`HostCaps`), and the SD clock
  divider for a target frequency from the base clock, in the v2.00
  power-of-two and v3.00 10-bit forms (`sd_clock`).
- `adma` — 32-bit ADMA2 descriptor tables over one contiguous staging area.
- `command` — a command's response shape and the command word encoding it.
- `host` — the seam a controller is driven over (`SdhciHost`): its register
  block, the interrupt it parks on, its DMA staging and its records.
- `engine` — the controller driven over that seam (`Engine`): reset, power,
  the SD clock and bus timing, commands and their completion, the data port,
  register writes spaced apart for a controller that loses them otherwise,
  ADMA2 staging, the step a failed exchange ended on, and the signal enables:
  written back when the kernel silences a controller sharing its line, and off
  between requests on a host whose binding is a kernel service's
  (`Engine::idle`, `Engine::active`).

The cards' own protocols stay with their drivers. `no_std`, allocation-free,
no `unsafe`.

## Stability

Tier: `experimental`.
