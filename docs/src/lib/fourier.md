# tairix-fourier

`lib/fourier` is the discrete Fourier transform. The ray tracer
(`docs/src/lib/raytrace.md`) solves how a stream's surface answers what stands in
it with it, Daymark (`docs/src/userland/daymark.md`) works out the sea of every
frame it draws, and the sound codecs (`docs/src/lib/sound.md`) reach their cosine
transforms through it. It is `no_std`, and forbids `unsafe`.

- **One length, its twiddles worked out once.** `Fourier::new` answers `None`
  for a length that is not a power of two, and for one the heap will not hold
  the twiddles of. A transform then allocates nothing.
- **In place, radix two.** Cooley and Tukey's iterative form: the values set in
  bit-reversed order, then combined in butterflies of doubling span.
  `forward` is unscaled, `inverse` divides by the length, and `backward` does
  not, for a spectrum laid out to be summed.
- **Any length of twos, threes and fives.** `Mixed` is the forward transform out of
  place, each stage of a radix of its own, four where it may be: a codec's block is
  as often 480 long as 512. `None` for a length another prime divides.
- **Several at once.** A transform is of any `Number`, an `f64` or an `f32`. `Lanes<N>` is `N`
  singles side by side, each in a transform of its own, every butterfly done
  to them all together: a sea's columns are taken eight at a time.
- **Grids.** A plane is transformed by its rows, transposed, and transformed
  by its rows again, so each core works along memory and not across it.
  `rows` and `transposed` take a `JobRunner` and a band size; what they write
  does not depend on how many cores did it.
- **The same everywhere.** Each operation is done in one order, and the
  twiddles come from `tairix_util::mathf`, so a sea is bit for bit the same on
  every Tier-1 target.
