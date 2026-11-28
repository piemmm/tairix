# tairix-digits

Stability tier: **experimental**

An integer's places written as digits into a buffer the caller owns —
decimal, hexadecimal in either case, octal, or packed binary-coded decimal —
and how many places a value takes.

**Linking this crate never requires a global allocator.** It depends on
nothing, not even `alloc`, so a layer without a heap — the boot console, the
fatal report, `lib/abi`, `lib/log`, `lib/vt` — spells its numbers with the
same digits as every layer above it, and no layer keeps a digit loop of its
own.

| Module | Writes | Counts |
|---|---|---|
| `decimal` | `digit`, `fill`, `fill_wide` (`u128`) | `significant`, `significant_wide` |
| `hex` | `digit`, `upper_digit`, `digits`, `upper_digits`, `fill`, `fill_upper` | `significant` |
| `octal` | `fill` | `significant` |
| `bcd` | `pack` | — |

A `fill` writes exactly as many places as its buffer holds: the value's low
places, noughts before them, higher places dropped. With `significant` it
writes a value at its own width: `fill(&mut out[..significant(n)], n)`.
`bcd::pack` keeps a `u128`'s worth, thirty-two places.

One loop writes every radix, each at its own width's arithmetic: a `u64` is
never divided as a `u128`, which is a library call where a `u64` is a
multiply.

Long-form documentation: `docs/src/lib/digits.md`.
