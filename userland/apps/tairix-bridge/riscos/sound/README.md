# tairix-riscos-sound

TAIRiX Bridge's sound system (`plans/RISCOS-EMULATOR.md` §11.1, RO29): RISC OS
5.30's SoundDMA 1.72, SoundChannels 1.43, SoundScheduler 1.34 and SharedSound
1.20, and the voices of WaveSynth 1.25, StringLib 1.20 and Percussion 1.19, as
built-in modules over guest memory.

- **SoundDMA.** The configuration, the rates, the stereo image and the gain,
  the 8-bit channels' logarithms converted to 16-bit linear exactly as RISC
  OS converts them, the linear handler, oversampling and mono, and each
  buffer carried to the session's speaker through `tairix_audio::resample`.
- **SoundChannels.** The volume-scaled tables, the control blocks, the
  amplitudes, pitches, tuning and durations `Sound_Control` reads, the voice
  slots, and the channel handler calling each voice's entries.
- **SoundScheduler.** The queue and its capacity, the tempo, the beat
  counter and the bar, and the three ways an event is dispatched.
- **SharedSound.** Handlers immediate and called back, their flags and
  volumes, the fill routines handed to them, and a handler's own rate
  carried to the driver's through the one resampler.
- **The voices.** WaveSynth's recorded table under its envelope, StringLib's
  plucked strings and Percussion's drums.

The crate's tests replay the corpus RISC OS 5.30 was recorded answering, hold
each model to the facts its probes found, and fuzz every SWI with hostile
registers; `docs/src/desktop/tairix-bridge.md` states the known differences.

`no_std`, with no `unsafe`.

## Stability

Tier: `experimental`.
