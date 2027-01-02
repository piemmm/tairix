//! gpucheck's work run on the V3D over its GPU model and held to the software
//! device: the comparison a Pi 4's run makes (`plans/GPU.md` GP9.6.4), with
//! the model in the silicon's place, so a run on the board can differ only
//! where the silicon and the model's reading of it do.
//!
//! Test scaffolding only: it lives under `tests/` and is never part of a
//! TAIRiX build.

#[cfg(test)]
mod canvas;
#[cfg(test)]
mod daymark;
#[cfg(test)]
mod tests;
#[cfg(test)]
mod wintersun;
