# tairix-digits

`lib/digits` writes an integer's places as digits into a buffer the caller
owns, and counts how many places a value takes. It depends on nothing, not
even `alloc`, so linking it never requires a global allocator: the layers that
run without a heap spell their numbers with it as every layer above them does.

- **`decimal`** — `fill` writes a `u64`'s low decimal places at the buffer's
  width, noughts before them and higher places dropped, and `significant`
  counts its places with its leading noughts dropped, so
  `fill(&mut out[..significant(n)], n)` writes it at its own width. `digit`
  spells a value's units place. `fill_wide` and `significant_wide` are the
  same for a `u128`, at its own arithmetic.
- **`hex`** — `digit` and `upper_digit` spell a nibble, `digits` and
  `upper_digits` a byte, `fill` and `fill_upper` a number's low nibbles at a
  fixed width, and `significant` counts a value's hex digits.
- **`octal`** — `fill` and `significant`, as for decimal.
- **`bcd`** — `pack` puts a value's low thirty-two decimal places a digit to a
  nibble, its last digit lowest.

One loop writes every radix. A `u64` is written with `u64` arithmetic and a
`u128` with its own, because dividing a `u128` by ten is a library call where
a `u64` is a multiply.

Every layer's digits come from here:

- the boot console's terminal emitter (`lib/vt`), the log's record writer
  (`lib/log`) and the kernel's fatal report, which link no allocator;
- `lib/abi`'s identifiers, filetypes, `stdinfo` records and RTC fields
  (`driver::rtc::bin_to_bcd` packs through `bcd::pack`);
- `lib/util`'s formatters (`fmt`, `size`, `hex`, `uuid`), which add signs,
  units and allocation above it;
- the kernel's audit records and build fingerprint, the archive, ISO 9660
  and UDF drivers, the network engine's reverse-lookup names and renamed
  labels, the path parser's staging names, the Supervisor's reports,
  `lib/softfloat`'s packed decimal format, the FAT alias, DER time, BASIC
  line-number, key map, MAC address, network-address, password-record and
  Acorn metadata writers, and `tools/cc`, `mkimage` and `signkeys`' key and
  checksum text;
- the applications and services that print numbers: `printf`, `wc`, `vim`,
  `play`, Paint, Sapper, TextEdit, the PC emulator, OpenMicro, `confd`'s
  scratch names, `devmgr`'s interface names, and TAIRiX Bridge's ARM, BASIC,
  C library, filing and kernel.
