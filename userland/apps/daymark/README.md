# `daymark` — the wallpaper, live

The desktop's default wallpaper brought to life: a lighthouse over a cove from
one evening to the next, drawn by a GPU while every core works out its sea, and
`daymark --time` to measure a machine by it.

## What is here

The crate's `[lib]` is the scene and all that draws it, host-tested:

| Module | What it is |
|---|---|
| `journey` | The two minutes: where the eye, the sun, the moon and the lamp are at a moment, and how bright all is shown. |
| `scene` | What is made once as the program starts, and what is worked out of it for a frame. |
| `sea`, `sky` | The waves summed for a frame, and the light through the Earth's air. |
| `land`, `mesh`, `crag`, `turf`, `solid`, `far`, `stars` | The land and its patches, the rocks, the blades, the tower, the far coast and the night. |
| `grain`, `halved`, `lit`, `grade` | The grain of everything, its halvings, the shadows through the day, and the tables a picture is graded by. |
| `cast`, `frame` | The squares the light sees, and the camera. |
| `shaders` | The programs, in Rust over `tairix_spirv::write`, committed as SPIR-V under `spv/`. |
| `gpu` | The engine, on `tairix_gpu::kit`: a frame's passes, and the images it is drawn in. |
| `watch`, `pace`, `fitting`, `asked`, `readout` | The journey held and sought, how often and how large frames come, which images they are drawn in, what keys and the menu ask, and what is said over the picture. |
| `cli`, `timing`, `record` | The command line, `--time`, and what is recorded. |

`src/run.rs` is the bundle's `Run`: the window's loop and its worker, and the
rounds `--time` draws.

`surfaces/` holds the rock, turf and cloud the scene is made with, squares of one
measure that tile, learnt from the wallpaper: `cargo xtask surfaces --write` makes
them, and `cargo xtask shaders --write` what is under `spv/`. Neither is edited by
hand.

## Stability

`experimental`.

## Capabilities

`CAP_GPU`, without which nothing draws it and it says so and ends; `CAP_SHM` for its
window's frames and the region its bytes cross to the GPU's driver in;
`CAP_CONSOLE_WRITE` and `CAP_LOG_EMIT` for what it states and records; and
`CAP_FS_ACCESS` for its own Help. It keeps nothing.

## Where the design lives

`plans/GPU.md` §5.3, and `docs/src/userland/daymark.md`.
