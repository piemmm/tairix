# tairix-fourier

Stability tier: **experimental**

The discrete Fourier transform: a sequence a power of two long transformed in
place, or one of any length twos, threes and fives make out of it, one at a time or
several side by side, and a grid transformed by its rows and then its columns.
`no_std` and
`#![forbid(unsafe_code)]`; every value is worked out in one fixed order of
basic operations, so a transform comes out bit for bit the same on every
target and however many cores do it.

## What it provides

- `Fourier`: the twiddles of one length, and `forward`, `inverse` and the
  unscaled `backward` over a sequence of it.
- `Mixed`: the same for any length twos, threes and fives make, and `forward` from
  one sequence into another.
- `Number`: what a transform is of — an `f64`, an `f32`, or `Lanes` of singles side
  by side, each in a transform of its own, which vectorise.
- `Complex`: a pair of them, its products, quotients and conjugate.
- `rows`, `transposed`: a grid's rows transformed, and its transpose written,
  in bands over a `JobRunner`.
- `frequency`: the signed frequency of a bin.

## Tests

`cargo test -p tairix-fourier`: a transform is the sum written out, at every length
each takes; the two agree where both take one; it undoes itself and keeps its energy; a pure tone lands in its own bin; a length not
its own is refused and leaves the values as they were; a grid transforms the
same under every runner; a transpose written in parts is the one written
whole; and several side by side are each transformed as one alone.

The design is in `docs/src/lib/fourier.md`.
