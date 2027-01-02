# GPU.md — `lib/gpu`: the device seam, its backends, and real shader support

Binding under `AGENTS.md`. This plan owns how TAIRiX reaches a graphics
processor for **render and compute** work: the device-neutral seam its
consumers write against, the memory/submission/synchronisation model beneath
it, the per-device backends, presentation, and where the desktop's own 2D work
runs — the CPU, the display engine's planes or a GPU (§7). The shader toolchain — the IR,
its validator, the build-time builder, and the untrusted-input compiler — is
large enough and different enough in character to be its own plan
(`plans/SHADER.md`); this plan consumes it and does not restate it.

Scanout is `plans/DISPLAY.md`'s. Layer composition is
`plans/FIX-DISPLAY-ACCELERATION.md`'s, and **this plan is layered on it, not
beside it**.

Read first (§15.18): `plans/SHADER.md` (the IR and the compiler), `plans/FIX-DISPLAY-ACCELERATION.md`
(the `AcceleratedDisplay`/`AccelLayer` seam and the 2D `gpu_virtio` driver
it delivered), `plans/DISPLAY.md`, `plans/FIX-DESKTOP-SPEEDUP.md` (the software
path that stays mandatory), `plans/PI.md` (VideoCore VI), `plans/WINTERSUN.md`
(the first demanding consumer), `AGENTS.md` §1 (Rust only), §4 (no ambient
authority, OOM as a value), §5.2 (capability minimalism), §16.4 (the curated
shared-library set), §17.3 (the software path is mandatory), §19.5 (parser
sandboxing), §24 and §26 (scalability and the operating-conditions floor), §27
(complete primitives).

## Ledger

| # | Item | Status |
|---|---|---|
| GP0 | This plan, `plans/SHADER.md`, the jump-sheet rows, the §3 map entries, the `PLAN.md` section | done |
| GP1 | `drivers/display/gpu_virtio`: the 2D driver — `register`, `BIND_KEYS`, resources, scanout, and the flip-completion interrupt | done: delivered by `plans/FIX-DISPLAY-ACCELERATION.md` C |
| GP2 | The memory and submission model in `lib/gpu`: contexts as the unit of isolation, typed allocations charged to a context and a heap, buffers made for stated uses, submissions checked whole, in-order queues, timelines and fences, deadlines and loss — software-complete | done |
| GP3 | `lib/gpu`: the device-neutral **render and compute** vocabulary, and the software backend — including the tile-wide SPIR-V interpreter that makes it complete rather than render-only (§1) | done |
| GP3.1 | Device-stated capabilities, features and format features, the render ones left to GP3.4; formats, images, views, buffer views and samplers; the buffer-image, image-image and clear commands; word memory, the device's own worker and the process's `JobRunner` | done |
| GP3.2 | Bind set layouts, bind sets, pipeline layouts with stage visibility, and shader modules | done |
| GP3.3 | The interpreter over `plans/SHADER.md`'s lowering view, compute pipelines and dispatch | done |
| GP3.4 | `lib/raster` evolved into the one software 3D pipeline; render pipelines, passes and draws, with the render features, format features, limits and queue capability they read | done |
| GP3.4.1 | `lib/raster`'s 3D stages, evolved in place: the converter's coverage as an integer half-plane predicate per edge its row walker and a block evaluator share, homogeneous clip-space clipping, perspective-correct, linear and flat interpolation, depth for every depth format and compare operation (its reciprocal depth the reversed-Z configuration), stencil, the four-sample lattice and the general blend; WinterSun's pictures unchanged | done |
| GP3.4.2 | The interpreter's vertex and fragment stages: the stage interface and its built-ins, quads, derivatives and helper invocations, implicit-level samples and queries, and discards; the coverage test's fragment exception gone | done |
| GP3.4.3 | Render pipelines, passes and draws on the software device: their fixed-function state and creation checks, the render features, format features, limits and the `GRAPHICS` queue; a pass's draws shaded, clipped and set up in bounded batches in parallel, its bins rasterised in parallel in place, cleared and resolved | done |
| GP3.4.4 | Indirect draws, and `tests/fuzz_gpu.rs` generating images, bind sets, passes, draws and dispatches | done |
| GP4 | The pinned first-party chrome past the desktop's passes (GD6): the compositor's per-frame chrome and the furniture painter's draws as build-time SPIR-V, each with its conformance case | done |
| GP4.1 | The compositor's per-frame chrome as pinned passes: a window's body cut to its shape and laid with the dithered over, its drop shadow at either level and easing between them, and the scaled desktop's resample — the body's rule and the shadow defined once in `lib/raster` for the compositor and the passes | done |
| GP4.2 | The furniture painter's draws as pinned passes: plates and rounded rectangles, gradients, rings, polygons and strokes, glyph runs and icons, each `lib/raster`'s own primitive | done |
| GP4.3 | The desktop's passes and the texel moves written in `tairix_spirv::write`, over which `lib/shaders`' kit keeps its pixels' arithmetic alone: one shader language in the tree, as the game's and Daymark's are | planned |
| GP11 | The device channel: `gpu-v1`, a driver hosting GP2's model for every client process, the context-creation capability, per-context bounds on queued work, the watchdog's one-shot timer, and the IOMMU requirement — landing with the first hardware backend | done |
| GP11.1 | The backend seam: `lib/gpu`'s model over a backend, the software device the first; overlap decided by the model, independent of any backend's texel layout | done |
| GP5 | The Venus backend: a guest Vulkan ICD over virtio-gpu's Venus capset — arbitrary shaders on real host hardware | done |
| GP5.1 | virtio shared memory: the capability decoded, its region granted to the node's driver, and mapped and unmapped there a part at a time | done |
| GP5.2 | virtio-gpu 3D in `gpu_virtio`: a control queue of many requests in flight, capsets, Venus contexts and their fence rings, blob resources, `SUBMIT_3D`; QEMU built with virglrenderer, its Venus over lavapipe | done |
| GP11.2 | The served device, with GP5.3: `gpu-v1`, the runtime hosting the model for every client, `Device::connect`, `GPU_DEVICES`, `CAP_GPU` and `gpucheck`, per-client bounds, and the watchdog | done |
| GP5.3 | The Venus backend's core, with GP11.2: the protocol and its replies, bring-up, the device it states, memory, buffers, transfers and job submission | done |
| GP11.3 | The IOMMU requirement: the kernel binds a GPU's device channel only for a node a unit translates, or on a platform with none | done |
| GP5.4 | Compute through Venus: modules, layouts, bind sets, compute pipelines, dispatches; the pinned set held to the software device, in `gpucheck` | done |
| GP5.5 | Images, views, samplers, image copies, clears and bindings through Venus; typed sampling in the seam (`plans/SHADER.md` SH9); the image work held to the software device, in `gpucheck` | done |
| GP5.6 | Render pipelines, passes and draws through Venus; the render work held to the software device, in `gpucheck` | done |
| GP5.8 | Work that never ends: a lost context ended though its work is out, what that leaves with the device counted, and no new context past half the room (D2425) | planned |
| GP6 | Presentation: the swapchain, the accelerated layer path, fullscreen promotion, and the vsync flip | done |
| GP6.1 | The flip's moment and each frame's fate: the display service's latch time on its replies and events, a serial on every window present, and the session finishing each with `FramePresented` | done |
| GP6.2 | Transfers into a client's own memory: `Device::attach`, `read_into` and `write_from` with one copy, and the served `Read`/`Write` lending the client's region | done |
| GP6.3 | The swapchain: `tairix_window::swapchain::Swapchain`, a window a device draws, its frames filled off the loop and paced `Fifo` or `Mailbox` | done |
| GP6.4 | Promotion in one copy, on every engine: a promoted window laid straight from its client's frame into the buffer the display scans | done |
| GP6.5 | Shown end to end: `gpucheck --present` through the swapchain, promoted on virtio-gpu in a desktop vertical | done |
| GP7 | `plans/WINTERSUN.md` WS19: the game's 3D view (WS32) drawn by a GPU — its ground, light, sky and figures as pinned SPIR-V, in one pass — beside the software engine that draws the same frame | done |
| GP7.1 | Attachments a pass holds and nothing keeps: an image of no use but a pass's, cleared by each and never stored where the pass can hold it in tiles | done |
| GP7.2 | The game's passes, pinned: its ground splatted and lit as it is drawn, its sky, its figures and a frame stretched over its window, each held to the software engine's arithmetic | done |
| GP7.3 | The game's GPU engine: a frame drawn from the one description, its meshes and materials kept in the device's memory, held to the software engine's picture | done |
| GP7.4 | Many small draws: a V3D draw's records after the first written for a few words each, not as draws of their own | done |
| GP7.5 | The client on a GPU: its device found and its engine made off the loop, its window a swapchain, a loss answered by the software engine, its detail governed by what the device takes | done |
| GP7.6 | Shown and measured: the client vertical on Venus, its full-screen frame promoted (WS24), and the game's own timing of both engines on a PC | done |
| GP8 | Untrusted-shader admission: `plans/SHADER.md`'s runtime path wired into pipeline creation | done |
| GP9 | `drivers/display/v3d`: the Pi 4's V3D 4.2 backend, its instruction set, compiler and memory model TAIRiX's own | done |
| GP9.1 | The QPU instruction set: every V3D 4.2 instruction modelled, encoded and decoded totally — each 64-bit word one instruction or refused — and shown in Mesa's notation, held to Mesa's disassembler vectors | done |
| GP9.2 | The shared lowering front end: what the software device's lowering does before it allocates registers, hoisted into `lib/shaderir` so the interpreter and the QPU compiler lower from one definition; the edge-copy sequencer made one, `lib/codegen`'s | done |
| GP9.3 | The QPU compiler: selection, scheduling for the two ALUs and their latencies, register allocation over the accumulators and a register file divided among threads, the uniform stream; in the driver's compile sandbox, its output validated by the driver; a QPU model holding compiled programs to the software device | done |
| GP9.4 | The V3D's MMU in the kernel: the unit inside the V3D's own window, `kernel/iommu/v3d`, a domain per context made current at the driver's request, and the V3D's power and reset held by the kernel | done |
| GP9.4.1 | The Arch HAL's optional `DeviceReset` slice and its conformance vertical; the aarch64 port holding the BCM2711 PM block for the V3D's reset and AXI bridges, the block kernel-driven | done |
| GP9.4.2 | `kernel/iommu/v3d`: flat tables under the address cap, superpage runs, a fault page per domain, the domain made current on an idle GPU and confirmed by a clean and a second idle wait, the memory bridge stopped only to contain, the MMU cache's clean before the TLB's, faults from the sticky state; a register-level model, and the unit contract's conformance for a unit with one stream | done |
| GP9.4.3 | Discovery and take-over: `resets` and `power-domains` read by the shared walk; a master its integrated family claims, the unit's page guarded and its one stream and group stated; the unit taken over with its master held in reset, and a master whose unit is not refused a driver; the aarch64 tables' coherence | done |
| GP9.4.4 | Contexts and the reset at the driver's request: `dma_context_create`, carves into a context, `dma_context_select`, `dma_context_end`, `device_reset` with the driver's windows held; the ABI, its C view and the unit's System Information record | done |
| GP9.5 | The V3D bound: the node enabled and given its DMA window and clock, the driver's `Run` on its windows and interrupt, binning and render jobs, copies, fills and updates through the tile buffer, cache maintenance and the reset on a hang, its `Run` serving `gpu-v1` | done |
| GP9.5.1 | The node bound: the `tairix-gpu` overlay, the port's `Dma` grant for a master its own MMU translates, the firmware's V3D clock served; a select of the context current confirmed with the unit | done |
| GP9.5.2 | A context's device memory charged to it: `lib/gpu`'s context limit and the bytes a device keeps for it, `dma_context_create` answering its charge; `gpucheck` holding a device that only transfers to its transfers | done |
| GP9.5.3 | The driver: contexts as DMA contexts, one engine running binning and rendering jobs on the interrupt, copies, fills and updates through the tile buffer, the caches kept, the binner's overflow pool, the reset on a hang or fault, the clock paced to work, the GPU model; its `Run` bundle serving `gpu-v1` | done |
| GP9.6 | Compute on the CSD: the compile sandbox's worker role served by the driver's `Run`, with the driver's spawn of its own binary and the autoload ceiling's `CAP_SANDBOX_SPAWN` it needs; storage buffers through the TMU held to their ranges, push constants as uniforms, dispatches direct and indirect; `gpucheck`'s transfers and pinned set on a Pi 4 (MG4) | done |
| GP9.6.1 | Read-only device memory: `shm_create_dma`'s `DmaAccess`, a translated node's region mapped without write permission and every unit family's conformance holding it, an untranslated node refusing it | done |
| GP9.6.2 | A driver's own worker: the verified image kept on a driver's record where it may spawn, `@self` running it under the verified request, `CAP_SANDBOX_SPAWN` in the autoload ceiling | done |
| GP9.6.3 | The V3D's compute: pipelines compiled by a worker each and carved read-only and read-write, dispatches direct and indirect cut into CSD jobs, the TMU's atomics, the GPU model's CSD | done |
| GP9.6.4 | The Pi 4 run: `gpucheck`'s transfers, dispatches and pinned set from TAIRiX's ISA, and the model's reading of the 4.2 the run confirms (MG4) | done |
| GP9.7 | Images: the TMU's layouts, its texture and sampler state, typed sampling and storage, image copies and clears as dispatches | done |
| GP9.7.1 | Image memory: the layouts the TMU derives from an image's first level — each level's tiling, padding and place, a layer's mip chain, a 3D level's slices, an image's size and alignment, and a texel's place in each — held to vectors Mesa's own code computed | done |
| GP9.7.2 | Texture state: each format's texture type, swizzle and texel size; the texture state of a view and of a texel buffer and the state of a sampler, packed as the 4.2 holds them and held to Mesa's packer; `image`, `place`, `view`, `buffer_view` and `sampler` behind no statement | done |
| GP9.7.3 | The QPU model's TMU: the lookups its configuration words and coordinate writes describe — fetches, samples at a level, comparisons, gathers, offsets, cubes, texel writes, 32-bit returns — reading their states from memory and their texels where GP9.7.1 lays them, strict where Mesa's reading is silent, and the TMU's queues bounding a thread's writes and returns | done |
| GP9.7.4 | The compiler's image operations: the IR carrying an image's declared shape; each operation a TMU sequence configured from the uniform stream, its state written beside the stream at dispatch; sizes from the stream; a texel pointer's atomic in general memory; reads, writes and atomics past a view answered as the software device answers them; admission of texture accesses; compiled programs on the QPU model held to the software device | done |
| GP9.7.5 | Copies and clears: buffer–image and image–image copies and clears as dispatches of pinned programs through the TMU, any region of any layout, compiled as the driver starts and carved into each context with its arena; images, views, texel buffers and samplers stated; `gpucheck`'s image work held to the software device on the GPU model | done |
| GP9.7.6 | The Pi 4 run: `gpucheck`'s image work on a Pi 4 — images through every tiling, every format sampled, every depth compared, samples filtered within the precision the V3D states, and the corpus's lookups — and the model's reading of the layouts and the TMU the run confirms | done |
| GP9.8 | Drawing: binning and render control lists, coordinate, vertex and fragment shaders, the tile buffer's depth, stencil and four samples, blending, indirect draws; four-sample images stated, and moved by copies and clears over their doubled levels | done |
| GP9.8.1 | The drawing packets and records: primitive lists, the fixed-function state, the shader state and attribute records, tiles sized by targets, samples and pixel, and the tile buffer's loads and stores of every format, placed as Mesa's packet table places them | done |
| GP9.8.2 | The vertex, coordinate and fragment stages compiled and admitted: attributes fetched through the TMU, varyings loaded in the fragment stage's order, levels from a quad's derivatives, discards, coverage, depth and colour written to the tile buffer; the QPU model running vertex batches over the VPM and fragment quads over the tile buffer | done |
| GP9.8.3 | The GPU model's binner and renderer: the drawing packets and records read back from memory, primitives covered, tested and blended by `lib/raster`, every format loaded and stored where its layout places it | done |
| GP9.8.4 | Render pipelines and passes: a pipeline's memory charged as it is made, a pass's memory kept by its context and charged at submission, the binner's memory grown as it asks, draws direct and indirect, the V3D's drawing stated | done |
| GP9.8.5 | Four-sample images: stated, moved by copies and clears over their doubled levels, drawn into and resolved | done |
| GP9.8.6 | The Pi 4 run: `gpucheck`'s render work, small and wide, and fragment corpus on a Pi 4, and the model's reading of the drawing hardware the run confirms | done |
| GP9.12 | Depth passes left to the hardware's tests: a draw writing no colour, where nothing it leaves tells when it was tested, gives the tile a pixel the hardware masks in place of its depth, so the early depth buffer takes its depths and hides from the draws after it what they would drop | done |
| GP9.9 | 16-bit arithmetic and storage on the QPU: modules declaring `Int16`, `Float16` and the 16-bit storage capabilities compiled, the halves' rounding through the ALUs' packs, and a half a word or the tile holds read by the operation wanting it, not unpacked first by one of its own | done |
| GP9.10 | Subgroup operations on the QPU: the non-uniform group's elect, votes, broadcasts, ballots and folds over a batch's sixteen lanes, folds in lane order | done |
| GP9.11 | Jobs side by side: frames written and binned while those before them render, within a submission and into its context's next, wherever nothing their vertices read is still being written; a context's pass memory in blocks each frame has its own of, which writing ahead only ever takes where it can be spared, each queue answered by its own interrupt as a frame is written, and the GPU model finding a wrong overlap whatever order it runs in | done |
| GP9.13 | Vectors in one access: the words of a load or store that lie together in one 16-byte block, and the halves of a word, moved by one TMU access of up to four words rather than one each, a lane whose vector runs past its buffer's end still reading and writing what lies within | done |
| GP9.14 | The clocks a working GPU needs: the core clock, which the display's driver keeps at what the screen takes, held at its most with the GPU's own while the GPU has work and let go as it rests | done |
| GP9.15 | Whole pictures copied out by the tile buffer: a frame of no draws, each tile loaded from the image in its tiling and stored to the buffer in rows, lying beside what comes after it; the dispatch that moves a texel a lane keeps every other region and format | done |
| GP9.16 | Whole pictures copied in, copied across and cleared by the tile buffer, as GP9.15 copies them out: frames of no draws; the dispatch that moves a texel a lane keeps every other region and format | done |
| GP9.17 | A presented picture written where the desktop reads it: a window's own frames mapped by the kernel into its client's GPU context, so the frame's copy out lands in them and no CPU reads the GPU's memory | done |
| GP9.18 | A promoted window's frame scanned as it lies: frames the display's driver allocated lent to the window's client while it covers the screen, written by the GPU and read by the display engine with no CPU between | done |
| GP9.19 | `gpucheck --time`: how long each served GPU takes over stated work, printed and recorded, so a board's GPU is timed by the image it runs | done |
| GP9.20 | Shorter programs: what a pipeline's constants decide settled before anything is selected, work done once, comparisons and choices made where they are wanted, each run ordered before registers are given, lookups waited for together and asked for no more words, or wider, than are read, and an `if` no lane takes skipped | done |
| GP12 | Daymark: the desktop's own wallpaper brought to life, a scene a GPU and every core are kept at together, and `--time` to measure a board by it | in progress: a Pi 4's times on GP9.20's compiler are still to be taken |
| GP10 | The application-facing GPU library and its generated C surface — what a ported game links | blocked: no program can load a system library at run time yet (`plans/RUST.md` R2), and §9's first amendment is unsigned |
| GD1 | The base presents only what it shows: nothing a composite layer covers is copied into the display's frame | done |
| GD3 | Band-free blending as an engine capability: `AccelCaps` states it, every translucent window that reads no backdrop rides a free layer, the metal comparison, and the HVS's output dither | done |
| GD4 | A frosted window as two planes, its frost and its own pixels | done |
| GD8 | The frost is a function of what lies beneath it: sampled past the window's edges, retained as a field with a margin, so a drag inside it blurs nothing | done |
| GD9 | A frost layer is its window's field, cropped by the engine: a drag writes display memory only at the corners | done |
| GD2 | The composite writes where the engine reads: a flattened layer baked by the pass that composes it, and the base composed into the display's own frame | done |
| GD5 | The screen fade as a lone layer's opacity | done |
| GD10 | Black as no layer: a solid black window over the screen is the engine's own background, nothing written, baked or held | done |
| GD12 | Display memory the CPUs cache: what the desktop draws for an engine that snoops no cache is drawn through the caches and settled to memory before it is shown | done |
| GD6 | The desktop's frost, dithered blend, copy, fill and encode as pinned compute passes (`lib/shaders`), `lib/raster`'s arithmetic to the bit | done |
| GD7 | Copy engines as `lib/gpu`'s transfer queue: each family's transfers held to Vulkan's rules for it, a copy engine's granularity, Venus stating the host's copy engine, `gpucheck` holding every family that transfers | done |
| GD11 | Where the desktop's own pixels are computed, decided from what a Pi 4's GPU was timed at: the CPUs and the display engine's planes, no compositing engine on a GPU | done |

Items are built in ledger order. An item is complete — tests, docs, and a green
whole-project gate — before the next begins. Several items additionally wait on
`plans/SHADER.md`, whose ledger names in its own `Blocks` column which of these
each of its items holds back; a row here blocked by one says so. The GD items
(§7) are a track of their own beside GP2–GP11, joining it only where a row says
it is blocked.

### Milestones

Each exit criterion is a measurable artefact, not a checklist. Work does not
proceed past a milestone whose criterion is unmet.

| Milestone | Items | Exit criterion |
|---|---|---|
| **MG0 — pixels through hardware** | GP1 | `devmgr` autoloads `gpu_virtio` by discovery-match on all three bare-metal QEMU targets; a scanout resource is created, transferred and flipped; flip completion arrives as an interrupt and its waiter parks. |
| **MG1 — one API, software-complete** | GP2, GP3, GP4 | Every seam method has a software implementation; every pass of the compositor's chrome is pinned SPIR-V whose conformance case, run on the software backend, equals what the compositor draws; a consumer compiled against the seam runs unchanged with no device present. |
| **MG2 — real shaders on real hardware** | GP11, GP5, GP6, GP7 | The same pinned pipelines execute on the host GPU through Venus and produce the software backend's picture within tolerance; WinterSun's frame is drawn by the GPU and the gain is measured. |
| **MG3 — untrusted shaders** | GP8 | A shader module supplied at run time by an unprivileged process is compiled in a sandbox, admitted, executed, and cannot read another context's memory; a malicious module is refused or contained, and the fuzz corpus is clean. |
| **MG4 — native silicon** | GP9 | The Pi's V3D executes the pinned set from TAIRiX-generated ISA, conformant against the software reference. |
| **MG5 — a ported game runs** | GP10 | A third-party application, built against the published surface and linking no TAIRiX source, renders and presents. |
| **MD — the display engine carries the desktop** | GD1–GD5, GD8–GD10, GD12 | A frosted window's drag blurs nothing inside its field and writes into display memory only its corners and the strip it uncovered; every translucent window that reads no backdrop moves as a layer; what the HVS states of its blend is what its metal comparison showed. |

MG2 is the milestone that proves or kills the strategy: it is the first point at
which arbitrary shader code runs on a real GPU, and it is reachable **without
writing a single instruction-set back end**, because Venus forwards SPIR-V to
the host driver. That is why it precedes MG4 rather than following it.

## 0. Binding decisions

These are settled. A change that contradicts one stops and asks (§15.7).

1. **Shaders are a first-class, supported feature, not a refused one.** The
   goal is a GPU stack good enough to carry a modern game: programmable render
   and compute pipelines, arbitrary shader modules, and the performance that
   makes them worth having. A design that can only run a fixed set of effects
   is not that, and is refused.
2. **One API and one IR; the only variable is *when* a shader was compiled.**
   `lib/gpu` is the single device-neutral seam and **SPIR-V** is the single
   shader IR every backend ingests. A pipeline whose module was built at TAIRiX
   build time and one whose module arrived from an application at run time are
   the same object taking the same path; they differ only in who compiled the
   module and therefore in how much it must be distrusted. There is no second
   API for first-party code and no privileged path.
3. **The object model is Vulkan's, deliberately, and conformance is not
   claimed.** Devices, queues, typed allocations, descriptor/bind sets,
   pipelines, render passes, command buffers, timeline semaphores and fences:
   this is where explicit GPU APIs converged, it is what maps cleanly onto every
   real driver, and it is what makes the Venus backend a serialisation rather
   than a translation. Borrowing the model is not implementing the
   specification — TAIRiX does not ship `libvulkan` conformance until GP10 says
   what it does ship, and never claims partial conformance (§2.19).
4. **A shader compiler for a hardware backend is not a CPU JIT, and is not
   treated as one.** Its output is device code fetched by the GPU's shader cores
   from GPU-visible memory; nothing is mapped executable in a CPU address space,
   so §19.2's W^X transition and `CAP_JIT_MAP_EXEC` do not apply and are not
   required. The real attack surface is the **compiler itself** and the
   **submitted command stream**, and both are structurally contained (§0a).
   - **The software backend is the one place this could stop being true**, since
     its "device" is the CPU. It therefore **interprets** SPIR-V rather than
     generating machine code: an interpreter keeps the property that no
     untrusted module ever becomes CPU-executable, on every target including
     `wasm32`. Its speed comes from the width it interprets at — whole tiles of
     invocations at once, in loops over lanes the compiler vectorises, with a
     `lib/cpuops` family added where a measurement shows one pays — not from
     code generation. Should a measurement ever show interpretation is
     insufficient, generating CPU code is a *new* decision requiring §19.2's
     full discipline and a capability gate, and is taken explicitly or not at
     all (§2.19).
5. **The software backend is mandatory, complete, and the reference.** Every
   seam method has a software implementation on every Tier-1 target including
   `wasm32`. A consumer writes one path; the absence of hardware is a
   performance property, never a capability gap to branch on (§17.3). The
   software backend is also the **conformance oracle**: a hardware backend is
   correct when it agrees with it within a stated tolerance, which is a test
   result rather than a hope.
6. **The OS's own pixels never depend on a runtime compiler.** The compositor's
   chrome, the desktop's effects and the game's passes are pinned, build-time
   SPIR-V (GD6, GP4, GP7). A broken, absent or refused shader compiler degrades
   third-party content; it can never fail to draw the desktop.
7. **No ambient access to the device.** A GPU context is created through a
   capability-gated request, holds a context-local address space, and can reach
   no memory it was not given (§2). A compromised client reaches its own
   resources and nothing else. Every submission is validated before it touches
   the ring (§5.4). The gate guards a device a driver serves to every process
   (GP11); the software device is the process's own CPU, reaches nothing
   another process holds, and is created with no capability, as decision 5
   requires.
8. **Where an IOMMU exists, the GPU is behind it.** A device with unrestricted
   DMA to physical memory defeats every isolation property above, and a
   user-space driver holding such a device is a full-memory compromise waiting
   for one bug. TAIRiX requires IOMMU/SMMU containment where the platform
   provides it, and where it genuinely does not (some SoCs), that is recorded as
   a stated, per-platform security limitation in the driver's `README.md` — not
   discovered later.
9. **Nothing here is a second display path.** Rendering produces a surface;
   presenting it goes through the one existing display path and the compositor
   (§17.3, §2.2). A game does not seize the framebuffer, and neither does the
   compositor get a private channel to the device.
10. **An engine's blend is accepted where it bands.** A window whose content is
    translucent rides a free layer on every layer engine, whether or not its
    blend dithers: an undithered 8-bit blend steps a smooth gradient the
    software path would dither, and a drag that costs nothing is worth the
    plateaus. Where the engine can dither, its driver turns that on, as the
    Pi 4's HVS does; what it states of its blend is what the metal comparison
    showed (GD3).
11. **The frost is defined for speed, not held to its first arithmetic.** The
    desktop's frost may change where a cheaper definition looks the same: it
    may differ a little from what `lib/raster` drew before, and `lib/raster`
    changes with it rather than a GPU being held bit-identical to it (GD6).
    What stays fixed is that the software path and every backend draw the one
    definition, agreeing within a stated tolerance.

## 0a. The security position, stated honestly

Graphics stacks are a CVE farm for three reasons, and TAIRiX can structurally
remove all three. This is the strongest argument for doing this work here rather
than adopting someone else's stack, and it is the claim the plan is judged on.

| Why it goes wrong elsewhere | What TAIRiX does |
|---|---|
| The shader compiler runs in the application's (or the kernel's) address space with its full authority | It runs in a §19.5 minimum-capability sandbox: one shared-memory endpoint, no filesystem, no network, no spawn. A compiler bug yields control of a process that can do nothing. (`plans/SHADER.md`) |
| Compiler output is trusted because the compiler produced it | Output is **data**, validated on the way in — module structure, resource references, and bounds — and re-validated at submission. A backend never executes a module it did not itself validate. |
| A shader can address memory outside its context | Contexts have their own GPU address spaces; a submission naming a resource the context does not own is refused, not clamped (§5.4). |
| A hung or runaway shader wedges the display | A per-submission deadline, a reset path that recovers the device, and a contained client — the compositor survives a client's hang and reports it (§2.24, §26.5). |
| The device DMAs anywhere | Behind the IOMMU where one exists (decision 8). |

The residual risks are named rather than hidden: a bug in the **validator** (it
is the trust boundary, so it is fuzzed and property-tested as the first-class
security surface it is), a hardware erratum a driver must work around, and a
platform with no IOMMU.

## 0b. Why not simply adopt OpenGL

Because it costs more and buys less, for reasons that survived the challenge
that "Android and Java manage with a GL interface, so the C argument is weak".

**That challenge is correct and the C argument is withdrawn.** `GLES31` is a
Java class over JNI, WebGL is a JavaScript binding, `wgpu` is Rust: the language
a specification is written in says nothing about the language of a binding or an
implementation, and §1/§15.11 forbid *authoring* C, not implementing a spec that
was specified in C. That reason is deleted rather than softened.

What remains, and is sufficient:

1. **No GPU is tied to OpenGL.** None has been since roughly the GeForce 3 era.
   Hardware is tied to its command stream, its register layout, its shader ISA
   and its memory model; GL is itself a thick translation layer over those, and
   every implementation translates. Adopting GL therefore means writing the
   per-chip translation that is needed **anyway**, plus a thirty-year
   compatibility state machine on top of it. It is strictly more work, not less.
2. **The state machine is the part that aged worst**, and is exactly what the
   explicit model in decision 3 exists to avoid: implicit synchronisation,
   driver-guessed hazard tracking, and hundreds of setters whose interactions
   are the bug surface.
3. **Its value is compatibility with software TAIRiX does not yet run**, and
   when TAIRiX does want to run it (GP10, MG5), the API that software targets is
   Vulkan or a translation onto Vulkan — which is the model already chosen.
4. **Partial conformance is a misleading claim** (§2.19). "OpenGL" means the
   conformance suite, and a subset shipped under the name misleads every
   consumer.

**The cost of not adopting a standard is real and is accepted with its eyes
open**: no external conformance suite to run, no corpus of open implementations
written in TAIRiX's vocabulary, and no vendor documentation phrased in its
terms. Three things mitigate it and are why the trade is taken. The object model
*is* the industry's (decision 3), so vendor documentation and open drivers
remain readable. The IR *is* Khronos SPIR-V (`plans/SHADER.md`), so the largest
single piece of specification work is adopted rather than invented. And the
software backend is a differential oracle (decision 5) whose every
implementation-defined result — derivatives, level of detail, filter weights,
transcendental precision, coverage patterns — is a stated choice compared at a
stated tolerance (§1.3), and everything else exact, which for TAIRiX's purposes
is a stronger check than a per-test-tolerance conformance suite.

## 1. GP3 — what `lib/gpu` is

An explicit render **and compute** vocabulary at the altitude modern APIs
settled on: resources created up front, state gathered into immutable objects,
work recorded into command buffers and submitted with explicit synchronisation.
GP2 built what every kind of work shares (§2); GP3 adds what drawing and
computing need, each checked on the same submission path and each with its
software implementation. Presentation is GP6's.

**The portable core is what Vulkan 1.1 requires of every device.** Every
device provides it; anything past it is a feature a device states. The
software device states everything in this section, so a consumer that picks a
device stating what its modules and pipelines need — the software device always
does — never branches on a gap (§0 decision 5), and creation refuses what a
device has not stated.

### 1.1 The vocabulary

- **`DeviceInfo`** states, beyond GP2's heaps, types, families and limits: the
  shader capabilities of `plans/SHADER.md`'s allow-list it runs; its optional
  features — anisotropic filtering and mirror-clamp-to-edge, and with GP3.4's
  draws dual-source blending, logic operations, depth clamping, wide lines,
  large points, storage writes and atomics from a vertex or a fragment stage,
  indirect records naming a first instance, and with `plans/SHADER.md` SH10
  shading each sample, which Vulkan 1.1 does not require; each format's
  features; its subgroup size; and the most records an
  indirect draw reads, one where the device draws no more. A statement is
  added with the creation-time check that reads it, never ahead of it. Each limit is either a fixed bound (§24.4)
  or, for the software device, a capacity derived from discovered memory.
- **`Format`** — the 8-, 16- and 32-bit-per-channel unorm, snorm, uint, sint
  and float colour formats, their sRGB and BGRA orders, the packed 10:10:10:2,
  11:11:10 and 9:9:9:5 formats, and the depth and stencil formats: `Depth16Unorm`,
  `Depth32Float`, `Stencil8`, `Depth32FloatStencil8`, and `Depth24PlusStencil8`,
  the depth-stencil format every device has, its depth at least 24 bits of the
  device's choosing. A format's features — sampled, filtered, storage, colour
  attachment, depth-stencil, multisampled, uniform and storage texel buffer,
  with storage atomics once the binding model names an atomic access, and with
  GP3.4's passes blended, resolved and vertex input —
  are the device's statement; the ones Vulkan 1.1 mandates every device
  states.
- **`Image`, `ImageView`** — an image is typed, sized and usage-declared: 1D,
  2D or 3D, mip levels, array layers, 1 or 4 samples, and its `ImageUsage`.
  Like a buffer it is placed in an allocation at an offset the device aligns
  and a size the device states (`Context::image_requirements`, asked of the
  context's device); its texel layout is the device's own, texels enter and
  leave only by copies with a stated buffer layout, and it reads zero once
  placed, whatever its memory held. A view selects mip levels, layers and an
  aspect, gives the image a view dimension (1D, 1D array, 2D, 2D array, cube,
  cube array, 3D), and may read an sRGB image as its unorm twin or the
  reverse, and nothing else; its format offers one of the uses its image was
  made for that a view serves.
- **`BufferView`** — a texel buffer: a buffer, an aligned offset, a range of
  whole texels of a format with the texel-buffer feature, at most
  `max_texel_buffer_elements`.
- **`Sampler`** — nearest or linear magnification, minification and mip
  filtering; repeat, mirrored-repeat, clamp-to-edge, clamp-to-border and (a
  feature) mirror-clamp-to-edge addressing; LOD bias and clamps; anisotropy (a
  feature) to the device's limit; an optional comparison; three border colours;
  and unnormalised coordinates under Vulkan's restrictions.
- **`BindSetLayout`, `BindSet`, `PipelineLayout`** — a layout entry is a
  binding, the `DescriptorType` it holds, a count, the `Access` it allows and
  the stages that see it. A descriptor type is the `tairix_spirv::BindingKind`
  a module declares (an image binding's dimension, component and storage
  format) and how a sampler reads it, which no module states: an image sampled
  through a sampler states its texels as float or depth, filterable or not, or
  signed or unsigned integer, and a sampler its type — filtering, nearest,
  integer, comparing, nearest comparing, or unnormalised — each consistent with
  the other in a combined binding. A layout holds at most the
  device's `max_bind_set_descriptors`, its bindings' together, since a set of
  it looks each one up under the device's lock, and is checked and built
  before that lock is taken. A bind set is made whole: every binding written,
  every range within its buffer, aligned and made for the use, every view of
  the shape and usage its entry states and of a format its sample type reads,
  every sampler of its entry's type, so a draw or dispatch naming it checks
  nothing per binding; one whose descriptors alone pass its context's limit is
  refused before any is looked up, and it keeps each descriptor's memory by
  its place among the set's own. A pipeline layout is up to
  `max_bind_sets` set layouts and a push-constant size, each with the stages
  that see it: the `tairix_spirv::Layout` an entry point is agreed against,
  stage visibility included (`plans/SHADER.md` SH8).
- **`ShaderModule`** — an `Admitted` module (`plans/SHADER.md`).
- **`ComputePipeline`, `RenderPipeline`** — an entry point of a module, its
  layout and its specialization values, and for drawing the fixed-function
  state: vertex buffers and attributes, topology (points, lines, line strips,
  triangles, triangle strips, triangle fans, strip restart), culling and front
  face, depth bias and (a feature) depth clamping, depth and stencil, sample
  count, sample mask and alpha-to-coverage, per-target blending — dual-source
  factors (a feature) included — write masks, and (a feature) a logic
  operation. Creation refuses an entry point of another stage, a layout it
  disagrees with, a sampling its layout's types do not take — a sampler whose
  type does not sample the image's texels, a comparing sampler read through or
  a reading one compared with, an unnormalised one at a derived level, offset,
  biased, projected or gathered (`Error::Sampling`, `plans/SHADER.md` SH9) —
  a vertex input no attribute provides or provides as another
  component type, a fragment input no vertex output provides, a fragment
  output with no target or of another component type, a second colour a
  blend reads that its fragment stage does not write or for a target past the
  first, blending on a format that does not blend, a capability, feature or
  format feature the device has
  not stated, a workgroup or workgroup memory past the device's after
  specialization, and a program past the lowering budget. Immutable once made.
- **Commands** — buffer-to-image, image-to-buffer and image-to-image copies and
  image clears; `dispatch` and `dispatch_indirect`; and `render_pass`, a `Pass`
  of colour attachments with optional resolves, an optional depth-stencil
  attachment, each loaded — kept or cleared — and an area. Its draws — `draw`,
  `draw_indexed` and their indirect forms — are each a self-describing call
  naming its pipeline, bind sets, push constants, vertex and index buffers,
  viewport (of either height's sign), scissor, stencil reference and blend
  constant; an indirect one names its records too — a count of them, a stride
  apart in a buffer, each Vulkan's four words for a draw of vertices and five
  for an indexed draw. A pass is recorded by a closure, so none is left open. Each draw
  counts as one command and its pass as one more, in recording order, which is
  how a refusal names it; every list a command carries has its fixed bound.
- **Queues** state `TRANSFER` and `COMPUTE`, and `GRAPHICS` with GP3.4's
  passes and draws; a command on a queue whose family does not run it is
  refused, a family's transfers held to Vulkan's rules for it (GD7).

### 1.2 What GP2's model now means

- **Between commands, every command sees everything the commands before it
  did**, and there are no barriers to record or forget. A dispatch's workgroups
  are unordered. **Within a pass** a draw sees an earlier draw's attachment
  writes only through depth, stencil and blending, and the storage writes of a
  pass's draws are unordered within it and seen by every command after it; a
  draw whose stages see a view or buffer meeting an attachment the pass
  writes, or that reads a byte of one as vertices, indices or records, is
  refused (a depth-stencil attachment the pass only tests may be read, not
  written). Two views of one image meet where they share a plane, level and
  layer; an image meets anything else where its placement does, as no backend
  says where in it its texels lie. That
  is what lets a backend batch a pass's draws and keep its attachments on chip.
  A hardware backend derives the dependencies it needs from each command's
  resources and each entry point's static `Access`, which the validator states.
- **A submission is checked whole.** Every object a command names is live, the
  context's and made for the use; every copy region within its subresource and
  its buffer, in whole words for buffers; a pass's area within every
  attachment, its attachments of one extent and sample count and of the formats
  its pipelines' targets name, each resolve from four samples to one of the
  same format; viewports and scissors finite and within the device's bounds;
  push constants exactly the layout's size; every bound set the one its
  pipeline's layout names. A refusal names the command and changes nothing but
  the room its queues made ahead of it.
- **Indirect arguments are read once, when the command runs**, into the job,
  and computed with wrapping or checked arithmetic. A dispatch past the
  device's workgroup counts loses its context (`Loss::Fault`), as work the
  device found malformed; a draw runs in bounded batches whatever it counts,
  each record read as its pass reaches it, its vertex and instance numbers
  wrapping and an index's place not, and a record naming a first instance a
  device does not state is malformed too.
  A hardware backend (GP5, GP9) sanitises indirect records on the device before
  the command reads them.
- **A bind set holds the objects it binds** — each buffer, view and sampler,
  and through them their memory — until its last holder, handle, bind set or
  queued work, lets it go. Dropping a handle removes its name: naming it is then
  `Stale`, while a bind set still reaches it. A submission captures everything
  it reaches when it is checked.
- **A module is validated in the process that admits it.** `Admitted::new` is
  the only way to one; a module that crosses a channel (GP11) or leaves a cache
  is decoded and validated again on the receiving side, and a lowering that
  finds a validator invariant broken refuses the module rather than trusting it.
- **Robustness is one semantics on every backend**: a buffer access past the
  bound range reads zero and writes nothing; an access through an index past
  its level of any memory — a buffer's own arrays, matrices and vectors, push
  constants, private, function and workgroup variables, the stage interface —
  and a dynamic component past its vector read zero and write nothing; an image
  access past the view's extent, levels or layers reads zero in every channel the
  format holds and one for an alpha it lacks, and writes nothing, and its size at
  a level past those is zero; a vertex attribute past its buffer reads
  zero with a missing alpha one, and an index a draw's record takes from past
  its buffer reads zero. A direct draw past its indices is refused at
  submission, as every range a command itself names is: hosts that keep the
  rule for a record break it there (lavapipe draws the primitives before the
  end and drops the rest). Venus requires the host's second robustness level
  and guards the rest with `lib/spirv`'s guard pass; V3D's lowering injects
  both (`plans/SHADER.md` SH6).

### 1.3 The software backend

- **A worker of its own.** Jobs run on a thread the device owns; submitting and
  signalling queue work and wake it, so they return at once as on hardware, and
  an interactive thread never runs a frame (§28). Where the machine grants no
  thread, the calling thread runs the work instead. Each phase of a command is
  one run of the process's `JobRunner` (`lib/parallel`), of as many pieces as
  the runner is wide, each claiming batches of tiles, primitives or bins from a
  shared cursor.
- **Memory.** An allocation's words have a lock of their own, and a command
  holds the locks of every memory it names, in one order every holder shares.
  Transfers move whole words through plain views at copy speed; a dispatch or a
  draw shares what its shaders write between cores as atomic views of the same
  words (`AtomicU32::from_mut_slice`), so no `unsafe` is needed and a shader
  atomic is the word's own. CPU access waits for the command holding a memory,
  and lockers have a memory in turn, in the order they asked, so neither the
  CPU nor the work keeps the other out. An allocation is made outside the
  device's lock, under charges taken first, and let go outside it by whichever
  holder goes last.
- **Working memory is had before work starts.** A pipeline's per-participant
  working set — registers at its tile width, private and workgroup storage, and
  its blocks' lane masks — is reserved from the device when the pipeline is
  created and refused there. The device keeps one set of workspaces, one for
  each participant its runner can run at once, each part fitted to the largest
  of that part a live pipeline needs, rounded up to a class keeping its four
  leading bits, at most an eighth more; each pipeline is charged to its context
  for a workspace of its own rounded need for every participant, as if it had
  the set alone, so the set, once fitted, holds no more than its pipelines'
  contexts pay for. The live needs are counted in a fixed number of classes,
  so a pipeline comes and goes in constant time and the pool keeps nothing
  that grows with the pipelines it has held. Nothing of the set is made or zeroed under the
  device's lock: a pipeline's creation plans what the set lacks of its need
  against the set's own parts — and, while a job holds it, what is kept for
  it — and charges the heap, makes it with the lock let go — the parts that
  grow, or the set whole where there is none — and installs it, swapping each
  part in where it is longer, so pipelines planned together are each covered
  whichever installs first. A set no pipeline holds is let go first where the
  heap would refuse a growth otherwise; a growth the heap still has no room
  for is refused. What no pipeline needs shrinks in place, which takes no
  room, at the next look — a pipeline planned, refused or not, or destroyed, a
  job's start or end, a context's release, or a charge the heap would otherwise
  refuse — and what is let go is dropped with the lock let go, but where the
  heap was about to refuse, which lets it go at once. The set is lent to one
  job at a time, fitted as it is: what a pipeline
  made meanwhile is kept until the set comes back, and the last pipeline whose
  need covers a part of the lent set stays charged, if dropped meanwhile,
  until then. A pipeline's table room and host memory are charged as it is
  planned, with its working memory, so nothing is made only to be refused
  after. A job of no dispatch is lent nothing, and a deadline is counted from
  once the workspaces are had. The device's model and every memory are had by
  their lockers in turn, in the order they asked, so no thread that locks
  again at once keeps another out, and a turn's end wakes the next locker's
  place of eight alone. The device's own room for its contexts — a slot apiece
  and a place on each engine's list for each queue, the list doubling as it
  grows — is charged to the heap, as is a context's budget for as long as
  anything charged to it is held. A draw's vertex, primitive and bin buffers
  are fixed-size, reserved once per device and flushed in primitive order when
  full. What a job allocates as it runs — a dispatch's lock, view and
  descriptor tables, which borrow the memories they lock and so cannot be made
  ahead without `unsafe`, and the placements of the tiles its dispatches
  share — is reserved against its context when it is submitted. A pipeline
  places each of its bindings among its set's descriptors, and their total,
  when it is made, so neither a submission nor a run searches a layout; a run
  resolves its descriptors into one table, each by index — a set holding every
  memory the dispatch locks reads its own places, another's are mapped onto
  the dispatch's once — and lays its tiles' lanes out once a piece, a batch
  writing only its workgroups' ids. A program with no barrier runs a
  workgroup's tiles in turn in one tile's memory, so its workspace holds one
  tile's however many a workgroup takes.
- **Lowering.** A pipeline's entry point is lowered once, at creation, from
  `plans/SHADER.md`'s lowering view and its specialization step, in time that
  grows with what it walks — every inlined instance's operands and tables —
  under a fixed lowering budget that is a security bound like the validator's
  and bounds each — no step scans what a hostile module can make long: calls
  inlined — each call site a construct whose merge is
  the code after the call, so lanes that return early wait there — the blocks
  no branch from the entry reaches left out, and the variables only another
  entry point reaches, every pointer's root resolved
  statically, values the same on every lane found and
  computed once per tile, and registers allocated over live ranges taken from
  definitions and uses and widened over the loops other lanes may run again
  while one holds a value: to a loop's end for a value carried into it, and to
  its start for a tile-shared value carried out of it, since a shared register
  is written whichever lanes run. Each block is laid out after every block
  that branches to it other than round a loop, so a live range is a span of
  the layout. A vector's component, a part of a constant, a shuffle's run of
  one source, and a composite of one register's own words in order are read
  where they lie, an edge's moves ordered by the register a source lies
  within; a whole copy into a fresh register of its source's size and class
  gives it the source's slot where the source's range began before the copy
  and ends there, and goes. The budget bounds instructions, edge copies and switch cases
  each to what a program holds as they are built, and blocks, instances, the
  operands every inlined instance walks, constant words and parts, structure
  member reads, explicit-layout plans' scalars and type levels, value and
  virtual words, and the steps widening live ranges over loops.
- **Execution.** A program runs a *tile* of up to 64 lanes, each instruction
  over its active span of lanes, its values planes of 32-bit words (a 64-bit
  value's two planes hold each lane's word pair together). The tile keeps a
  thread frontier — its blocks in an order where every construct precedes its
  merge and each loop lays out its loop construct, then its continue construct,
  then its merge, each block with the mask of lanes waiting there — and runs
  the earliest, so lanes reconverge at every merge and none laps an iteration.
  A workgroup larger than a tile runs as several, each suspended at a barrier
  until all arrive; small workgroups share one. A fragment tile is sixteen 2×2
  quads, so a derivative reads its neighbours.
- **Subgroups** are the device's stated size, a power of two up to 64: a
  tile's lanes in order, chunked; a small workgroup's own lanes; a vertex
  batch's consecutive vertices. Which of a draw's vertices or fragments share
  one is each device's own. Helper invocations take part in derivatives and in
  no subgroup operation; absent lanes are inactive.
- **Every value is defined.** Arithmetic wraps; division by zero gives zero and
  `MIN / -1` gives `MIN`; a shift by the width or more gives zero; a dynamic
  component index past its vector reads zero and writes nothing; float to
  integer saturates and a `NaN` is zero, a normalised pack's as a stored texel's
  channel's; `OpUndef`, an undefined shuffle
  component, an uninitialised variable, workgroup memory and an unwritten
  output read as zero; subgroup operations fold in active lanes only, and an
  index naming an inactive or absent lane reads zero; a sampling reaches the
  interpreter only through a sampler of a type its layout states takes it
  (§1.1); `OpUnreachable` returns nought from its function. A participant clears
  the registers it runs in before each piece of a job, so nothing of another
  context is ever read. Stores, atomics and image writes are made for active
  lanes only, never for a helper. Lowering, interpretation and the
  fixed-function stages are total over every bit pattern: no input panics them.
- **Memory is robust** (§1.2): a pointer is a memory object — a binding's
  range, a variable — and an offset; an index past the level it steps through
  makes it invalid, every access is checked whole, scalar by scalar, against the
  object's extent, and an invalid pointer stays invalid. `OpArrayLength`
  saturates at zero.
- **Bounded and contained.** A job counts the work it does — the words each
  instruction, edge copy, tile start and frontier scan touches over its lanes,
  what locking and resolving a dispatch costs, samples, primitives, bytes — on
  one meter its dispatches' participants count on from, and reads the clock at
  each fixed amount of it; a shared flag stops every participant at its next
  count once the deadline passes, and the context is lost (`Loss::Overran`). A
  participant stops within that amount and one step's charges of the deadline
  — an instruction, a tile's or a batch's start, or the empty blocks that end a
  tile's lanes — however the module's work is shaped and however many
  dispatches a job holds; each command looks before its own work, and none
  once the job is stopped.
- **Rasterisation is `lib/raster`'s** (user ruling, 2026-10-29). `lib/raster`'s
  mesh and view are evolved in place into the one software 3D pipeline: its
  coverage rule — the converter's crossings rounded to its grid and its tie
  rule — stated as an integer half-plane predicate per edge that its row walker
  and a block evaluator share, proved one by test; homogeneous clip-space
  clipping keeping its guard band and inside-end cuts; perspective-correct,
  linear and flat interpolation; a depth stage for every depth format and
  compare operation, of which its reciprocal depth is the reversed-Z
  configuration; stencil; the four-sample lattice; and the general blend.
  `lib/gpu`'s software backend drives those stages: it shades, clips and sets
  up a pass's draws in bounded batches in parallel, then rasterises its bins in
  parallel, each bin's primitives in order, in place in the attachments'
  memory — bins meet where every attachment's texels start on a word, so they
  never share one — cleared on the first flush and resolved on the last. A
  pass's loads keep or clear; it has no discard loads or store operations,
  whose contents a device may choose. What a pass need not store it holds in an
  image made for passes alone (GP7.1), which no one can find holding anything.
  WinterSun's software engine is a configuration of the same stages.
- **The rules a picture depends on are stated.**
  - A point is the square of side `PointSize`, clamped to `1..=max_point_size`
    (one where the vertex stage writes none), centred on its vertex, discarded
    when its centre is clipped, `PointCoord` from its upper left. A line is the
    rectangle one pixel wide (or the stated width, a feature) about its
    segment, interpolated along it. Both are two triangles through the one
    coverage rule, and both face front.
  - Clipping weights a `NoPerspective` output linearly in framebuffer space,
    takes a flat output from the original primitive's provoking vertex (its
    first), computes depth bias once per original primitive, and drops a
    primitive with a non-finite position.
  - Four samples sit at the standard positions; depth is evaluated at each
    unless the fragment writes its own; a `Centroid` input is interpolated at
    the pixel centre if covered and at the first covered sample otherwise; the
    output `SampleMask` and alpha-to-coverage, by a stated pattern, narrow the
    coverage; an sRGB attachment resolves by averaging in linear light; an
    integer attachment does not resolve.
  - With `EarlyFragmentTests`, depth and stencil are tested and written in
    primitive order before shading, `FragDepth` is ignored, and nothing the
    shader does undoes them. Without it, they are tested before shading only
    where the result cannot differ — no storage or image writes or atomics, no
    `FragDepth`, and where the shader can discard or change coverage, no stencil
    fail or depth-fail operation but keep: a failing sample's outcome written
    then, a passing one tested again and written after shading. A pixel that
    fails an early test stays in its quad as a helper. The pipeline's sample
    mask applies before any test, and the `SampleMask` input and centroid are
    the coverage before them; a device may give a stage asking for its tests
    first what they leave of it. A primitive clipped to its guard band has its
    samples held to its viewport's rectangle, so a draw touches no pixel outside
    it. Quads of several primitives share a tile; every per-sample test, blend
    and write is made in primitive order.
  - Derivatives are fine, taken per quad row and column. The level of detail,
    its rounding and the anisotropic footprint follow stated formulas; these,
    filter weights, transcendental precision and coverage patterns are the
    implementation-defined results a hardware backend is compared with at a
    stated tolerance (§0b) — filter weights at the precision each device
    states of them (GP9.7 decision 24).
- **Isolation is of memory, not of time.** The software device is its
  process's own CPU, and one context's work can hold another's back until its
  deadline; a process serving mutually distrusting clients gives each a device
  of its own.

### 1.4 Outside the seam

What neither Vulkan 1.1 requires nor this section names as a stated feature —
geometry and tessellation stages, mesh and ray-tracing pipelines, per-sample
shading and the `InterpolateAt` family, whose capability Vulkan grants only
with it, sparse resources, and sample counts other than 1 and 4, among them —
is outside it until a consumer states its reason, and is revisited when §11's
first open decision sets GP10's target.

## 2. GP2 and GP11 — memory, submission, isolation

This is where the security properties live. GP2 built the model in `lib/gpu`,
complete on the software device; GP11 serves it from a driver to every client
process. The design is `docs/src/lib/gpu.md`'s.

**What GP2 guarantees.**

- **A context is the unit of isolation.** Its allocations, buffers, timelines
  and queues are its own, filed in generational tables (`lib/collections`'
  `SlotMap`) so a released object's handle is refused. A handle of another
  context or another device is refused wherever it is named. Memory is shared
  only by an export another context imports, and stays charged to its
  allocator.
- **Memory is typed and accounted.** A device enumerates its heaps and the
  memory types over them; an allocation is charged to its context's limit and
  its heap's size for all the device takes for it — the rest of a page, on a
  device handing memory out in pages — refused past the limit, then past the
  heap, then if the memory cannot be had, and given back when its last holder
  lets it go. Every
  request asks the limit for all it would charge the context, its tables'
  room included, before any heap. The host memory a
  context makes the device hold is charged to the same limit: its own state
  and every object when it is made, an update's bytes once when recorded, a
  submission for what it keeps queued and the tables its largest dispatch
  makes as it runs, and the room each of its tables and queues — objects of
  each kind, its jobs, a queue's order, a timeline's pending signals — grows
  to, charged before it grows and kept charged as long as it is kept, so an
  over-limit request is refused with nothing changed but the room a table or
  queue made ahead of it, and one context cannot
  spend the device's memory for every other; a table the host still refuses at
  run time loses the context as `Loss::OutOfMemory`, never as a fault.
- **Submission is checked whole, then queued.** Every buffer named is the
  context's, live, and made for the use; every range is within what it names;
  no copy writes a byte twice or, within one memory, reads what it writes; every
  signal advances its timeline; the deadline is within the device's; no fixed
  bound — command buffers, commands, points, copy regions, update bytes — is
  passed. A refusal names the command and changes nothing but the room its
  queues made ahead of it; nothing is clamped
  into range (§5.4, §23.1).
- **Order is explicit.** A queue runs its work in the order submitted.
  Timelines order work across queues and with the CPU, and a value is reached
  only once every signal up to it has landed; a fence is one submission's
  completion. A wait parks on the timeline it waits for.
- **Deadlines and loss.** Every submission carries a deadline counted from when
  it is the first its engine has to run, since an engine handed several jobs
  does not say when each starts. An overrun loses its own context, though its
  program let that context go: the engine keeps what ends a job apart from the
  context's own record. A lost context only releases what it holds; every
  other context goes on. Nothing retries forever (§2.1, §26.5).
- **Capacities scale, bounds stay fixed** (§24). The software heap is half the
  discovered memory and the tables grow on demand; the submission bounds are
  security bounds and do not move (§24.4).

**What GP11 adds** lands with the first hardware backend (GP5), since without
one there is no device for it to serve: the backend seam first (GP11.1), the
served device with GP5.3 (GP11.2), the IOMMU requirement last (GP11.3).

**GP11.1 — the backend seam.** The model — contexts, tables, charges, the
checks, order, timelines, deadlines and loss — is generic over a *backend*:
what memory is to the device, what each object the model files is to it, and
how a ready job runs on an engine. The software device is the first backend;
a hardware backend is its driver's own (§2.22).

- A backend states its `DeviceInfo` and its engines' depths; makes memory,
  zeroed, and reads and writes the host-visible kinds; states an image's
  requirements; makes the device's form of each object the model files that
  it needs one of, from the model's checked description — images, bind sets
  and pipelines for the software device, and views, texel buffers, samplers,
  layouts and modules as a hardware backend needs them (GP5.4, GP5.5); and
  runs a ready job and answers its outcome.
- **No backend's work is done under the device's lock** — a lowering, a host
  round trip. What the model checks and charges is had under it, what the
  backend makes is made with it let go and filed under it; memory and working
  memory are charged before they are made, as GP2 already makes memory, so
  neither is made only to be refused after.
- **Overlap is the model's, whatever a backend's texel layout.** Two views of
  one image meet where their aspects, levels and layers do; an image meets
  anything else where its placement — its offset and the size its requirements
  state — meets the other's bytes. Every backend therefore refuses the same
  submissions, and no refusal depends on the software device's layout.
- What only the software device has — word memory and its locks, its texel
  layout, lowering and its programs, working memory and its pool, its worker —
  is the software backend's own, behind the seam. No public surface changes.

**GP11.2 — the served device**, landing with GP5.3:

- **One handle type for every device.** Every public handle reaches its device
  through one object-safe host: the model over a backend in this process, or a
  channel to a served device. Each operation the model takes in phases — an
  allocation, a bind set, an image, a pipeline — is one host call, and two
  handles are of one device when they share a host.
- **The backend seam is public.** A driver implements `Hardware` for its own
  device (§2.22) and makes a `Device` of it: a backend sees each context made
  and destroyed, makes memory in a context, runs each ready job as a `Job` it
  answers, and is told of each context lost. What a backend makes it may wait
  on the device for; the model never holds its lock across one. The forms of
  bind sets of buffers and compute pipelines joined the seam with GP5.4,
  those of images, views, texel buffers and samplers with GP5.5, and those of
  render pipelines and passes with GP5.6; `Device::hardware` takes a
  description stating any queue, feature or use of a format.
- **`gpu-v1`** (`lib/abi/src/gpu.rs`): one request for each method of the
  seam, framed as every channel is — a magic, `GPU_VERSION_V1` and an op, a
  status word answering — its bulk bytes (a module's words, an update's bytes,
  a description, what a host-visible memory is read or written) in one region
  the client creates and grants at `Open`, of a size the channel bounds. The
  runtime copies a request's bytes out of the region before decoding them, so
  a client changing them under it is reading nothing back. A command buffer
  uploads in parts of a megabyte at most to a submission the runtime stages for its
  context, charged to the context, so a submission is bounded by the seam's
  bounds and the context's limit alone, never by the region: the smallest
  region holds any one command but a pass, and a pass longer than the region
  crosses as its first draws and then the rest. A module crosses whole, so the
  region a client grants — at most `lib/spirv`'s largest module — is what
  bounds one. Its decoders are total and fuzzed, and judge nothing the model
  judges — a flag set crosses as its bits — so a served device refuses what
  the device itself refuses, for the same reason; what the client derived
  while recording — an overlap, a push range — the runtime derives again.
- **The runtime** (`lib/gpu`'s `serve`) hosts one device for every client
  process. A client names its contexts by the ids the runtime answered it and
  its objects by their keys within them; the runtime finds the context among
  the caller's own, the caller its kernel-attested `proc_id`, before anything
  else, and the model's tables check every key, so no forged name reaches
  another client's context. A module is admitted again where it arrives
  (§1.2). A client's `Close`, or its exit watched from its `Open`, ends its
  session: its calls are refused from then on, those no worker has begun with them,
  and once the rest are answered every context it held is destroyed, so a `Close`
  answered finds nothing of the session left. An export is a random token the runtime answers, naming the memory
  until the export is let go, so one client imports another's memory only
  through a token that client handed it.
- **The serve loop never waits on a backend.** A request whose backend work
  may wait — a context made, memory made, a module lowered, a pipeline made —
  runs on one of eight workers; waits, exits, completions and the watchdog stay on
  the loop, a client's contexts destroyed by a worker as it exits or closes. Clients
  have their turns at the workers (`requests`): a worker begins the oldest request of the
  client longest without one; no client is on more than three quarters of them, nor what a
  client can make take long — memory and images zeroed, modules checked, pipelines made,
  and all a device makes whose host makes a context's things one at a time
  (`Hardware::IN_TURN`) — and each client on half of those, so eight pipelines
  asked for at once hold back no one; no request copies or carries more than a megabyte; and a
  client's requests each hold their own bytes' part of its region, so its drawing waits
  for none it is having made. The loop takes one call
  a turn from a wait set that hands out its ready sources in turn, so no
  stream of calls holds back an exit, a completion or the watchdog.
- **A wait is a deferred reply**: the runtime keeps the ticket and answers when
  the value lands, the context is lost or destroyed — its client's `Close`
  among the ways — or the timeout passes, or its timeline goes. What has
  fallen due, a timeout or an overrun, is answered at the top of every turn,
  so a channel never quiet long enough for the loop's own wait to time out
  still answers it on time. Each context's soonest timeout is kept in a heap,
  exact as its waits come and go, so what falls due is found among the
  contexts it is due in alone and the loop looks at no other time.
  A wait keeps the room for its answer from when it is held, and every reply
  is framed in place, so answering never needs memory: a loop short of it
  neither spins on a timeout, nor loses a landed value, nor names a loss as a
  want of memory, and a wait with no room to keep is refused as sent.
- **`Device::connect`** is the client: the same `Device`, its handles
  forwarding to the served device, so a consumer tells a served device from the
  software one only by what it states (§0 decision 5). An update's bytes are
  the client's own memory until its submission arrives, so a served device
  charges them then rather than when they are recorded. **`GPU_DEVICES`**, a
  System Information query, lists each served device's channel, ungated as
  `AUDIO_DEVICES` is: which GPUs a machine has is no principal's secret, and the
  channel refuses a caller without `CAP_GPU`. `sysinfod` reads it from the
  hardware tree: a node publishing `tairix,gpu` whose endpoint is the GPU
  channel block's for the node it sits under, as the kernel's bind rule
  guarantees. **`GPU_DEVICE_STATS`** lists what each one's driver tells of it on
  a statistics endpoint of its own, gated on `CAP_SYSINFO_HW`: its busy time,
  its clocks, and the memory and contexts its clients hold
  (`docs/src/abi/gpu.md`). A worker answers it, since the clocks are another
  driver's to tell and the loop waits on no one.
- **`CAP_GPU`** (§9 decision 2): the driver binds its device channel
  restricted-sender on it, so the kernel refuses a caller without it at
  dispatch. Every session holds it, as `CAP_DISPLAY`: a context reaches only
  what it was given and is charged for what it makes, so using the GPU is no
  more an administrator's act than drawing a window. Its first holder is
  `gpucheck` (`userland/apps/gpucheck`), run from a text session as
  `blendcheck` is, which runs the same work on each served device and on the
  software device and answers where they differ.
- **Per-client bounds**: at most `MAX_CLIENT_CONTEXTS` contexts a client, a
  fixed containment bound; each context's limit at most half the device's
  memory, the runtime's ceiling on what a client asks, so no context alone
  holds the device's memory from every other; everything a context queues
  charged to that limit (§2); and a client's requests in flight bounded by the
  kernel's per-sender lane (§24.3, §26.2).
- **Checking charged to its client.** A module's admission and whatever a
  backend makes of it before a pipeline is filed are charged to the requesting
  context, so no client spends the driver's memory for every other (§26.2).
- **The watchdog** is the serve loop's own deadline: its wait is bounded by the
  earliest running job's, tickless (§17.1). A device that meters its own work
  ends an overrun itself; one that does not — every hardware device here — has
  it answered overran at its deadline, its context lost and its backend told,
  and the job's own answer, when the device gives it, finds nothing to
  complete.

**GP11.3 — the IOMMU requirement** (decision 8): a device that no IOMMU
confines, on a platform with one, serves no context; where a platform has
none, the driver's `README.md` states the limitation. The kernel enforces it,
not the driver, whose bugs are the threat.

- **The rule is the GPU channel's bind.** `call_create` binds an id of
  `GPU_CHANNEL_ENDPOINTS` only for the driver loaded for that node, and only
  where the DMA path the kernel recorded for the node when it admitted the
  driver (`LoadedDriver::dma`) is translated, or is untranslated on a
  platform whose firmware declares no unit. Every other device channel keeps
  the node rule alone: their clients send data their driver places, where a
  GPU's clients run programs of their own on the device.
- **A platform declares a unit** where the hardware tree names an `Iommu`
  node, whatever became of it, or a firmware table describing units was
  malformed. A stranded node — behind a unit that translates nothing — is
  refused with an untranslated one, and `iommu.malformed=unconfined`, which
  publishes a malformed table's functions untranslated so the machine can
  boot from PCI storage, serves no GPU.
- **A refusal is audited** (`DEVICE_CHANNEL_UNCONFINED`, `4270`: the
  endpoint, the node and its path), leaves no endpoint and no grant, and
  answers the driver `PermissionDenied`. The driver records the refusal as
  the kernel gave it and goes on driving the display; it never learns how
  its node is translated (`plans/IOMMU.md` decision 5).

## 3. GP1 / GP5 / GP9 — the backends

**GP1 is the 2D driver `plans/FIX-DISPLAY-ACCELERATION.md` C delivered.**
`drivers/display/gpu_virtio` is a user-space driver on `lib/virtio` +
`lib/drvrt` + `lib/dma-barrier`, bound by discovery-match (§18.3), holding only
the register window, DMA constraint and interrupt its matched node requested.
The 3D backends below extend it; it serves the display path whether or not
anything above it follows.

**GP5 is the strategic one: Venus.** virtio-gpu's Venus capset carries
serialised Vulkan commands with SPIR-V modules to the host, which replays them
on the host's real driver. The guest side is therefore a Vulkan ICD — large but
**mechanical**, with no shader compiler and no instruction-set back end. That is
what makes "arbitrary shaders on real hardware" reachable on QEMU without years
of per-chip work, and it is why decision 3 chose Vulkan's object model: the
backend is a serialisation of the seam, not a translation of it.

GP5's pieces, in the order they land:

- **GP5.1 — virtio shared memory.** virtio's shared-memory capability
  (`cfg_type` 8: an id, a BAR, a 64-bit offset and length) is decoded where the
  others are (`lib/pci`'s `virtio_shared_memory`) and each region granted to
  the node's driver as a `HwResourceKind::MemoryRegion`, whose parts
  `mmio_map` maps with the caching the device states for each
  (`RegionCaching`: write-back, write-combining, or uncached as device
  memory), since a cached alias of memory the host keeps uncached loses
  writes. A region is granted only where a cacheable mapping is safe: on page
  boundaries, wholly within a
  prefetchable memory BAR holding nothing else the function names — no
  configuration structure, MSI-X table or pending bits — and with an id no
  other region claims; one refused is recorded and the node published
  without it. The driver maps and unmaps parts as it needs them (`mmio_map`,
  `mmio_unmap`; the driver host's `MemoryMapper`), so a region larger than its
  device window is used a part at a time, and `lib/virtio`'s `SharedMemory`
  frees a part's pages for another only once nothing maps them. virtio-gpu's
  host-visible region (id 1) is where a host-visible blob lies.
- **GP5.2 — virtio-gpu 3D.** The control queue is a `TicketQueue`
  (`lib/virtio`): many requests at once, each in a command slot of its own,
  each answered in its own time and attributed by its chain, so a late answer
  is its own request's. The display path keeps a batch's descriptors and
  slots, which no 3D work can take, and waits for its own answers alone, so
  no fence holds a display request back; a display request left unanswered
  holds back later display requests only. Bring-up negotiates 3D commands,
  blob resources and contexts initialised for a capset, reads at most sixteen
  capsets, and takes Venus work where the Venus capset (at most 1 KiB) is
  listed and the node holds the host-visible region — else the device draws
  in 2D alone, which is a first-class outcome and recorded with its reason.
  Every 3D command — a context made or destroyed, a host blob made or
  destroyed, mapped or unmapped, a `SUBMIT_3D` — is published and returns;
  its answer is a `Completion` carrying its sender's tag, in the order sent
  among those answered together. An object is named only once its making is
  answered; a refusal leaves nothing behind; an answer saying neither leaves
  the object unusable and its id never reused. Only a submission is fenced, on
  its context's ring (`0`–`63`, ring `0` the CPU timeline): a control command
  is answered as the device has carried it out, and QEMU answers a fenced
  unmap only as a later command's fence is reached, which unmaps filling the
  queue leave no room to send. The host never answers a ring fence on a
  context that is gone, so a context's destruction is refused while a
  submission to it is out. A blob is
  host memory placed at a page offset of the host-visible region, and its
  map's answer states the caching its part is mapped with. QEMU's device is
  `virtio-gpu-gl-pci` with Venus, blobs and the 64 MiB host-visible region
  under `egl-headless`, rendering through lavapipe, so a vertical needs no GPU
  and draws the same on every host. `tools/ci/install-qemu.sh` builds QEMU
  with OpenGL against virglrenderer pinned by release commit, built with its
  render server, which every Venus context runs in and distro packages do not
  all ship. The Venus vertical binds a fixture driver in the display driver's
  place that shares the driver's `Run` bring-up (`program`).
- **GP5.3 — the Venus backend's core**, with GP11.2: the protocol's encoder and its
  reply stream, at the versions the capset states; bring-up — an instance, the
  host's physical device, and for each context a device and its queues in a
  virtio-gpu context of its own, so the host keeps contexts apart as GP2 does
  and a lost context is let go by destroying its virtio-gpu context once its
  submissions are answered, which the engine requires (GP5.2); the
  `DeviceInfo` it states, the host's statement narrowed to what the seam names
  and held to its fixed bounds; memory, device-local and host-visible, the
  latter a blob in the host-visible region; buffers; copies, fills and
  updates; and each job one command buffer, each command after a barrier
  making everything before it visible to it, submitted with the fence that
  answers its completion.
  - **The wire** is what the renderer's decoders read: four-byte granules, a
    handle a 64-bit id the guest chooses, unique and non-zero within its
    context, a pointer or array a 64-bit marker or count, and a structure its
    type, then its extensions, then its members. Every command the encoder
    writes is held byte for byte to that grammar; any other stream is fatal to
    its context on the host.
  - **Each context** is a virtio-gpu context with its own instance — the
    renderer allows one — its device, and one queue for each queue the device
    states, each bound to a ring of its own. Beside them it holds two blobs:
    shared memory holding the reply stream the renderer writes each reply
    into, an exchange area, a release area the commands letting objects go
    cross on ring `0`, never behind a job, since whatever used those objects
    has finished, an area for a device-local zero-fill, which waits behind its
    queue's work alone, and the stream a job's commands travel through, executed
    in place and in parts, so a job is not bounded by what one request carries;
    and
    the feedback memory, host-visible and coherent, into which each job's
    last command writes its number, in a slot the job holds until that number
    is read — jobs on different queues end in any order — and a device-local
    zero-fill in a slot of its own, one fill at a time. A fence the render
    server retired proves nothing — it retires the fences of a worker that
    died — so a job is done only once its number is read back. Every object a
    context makes is made in an exchange of its own and named only once
    answered: a failed creation followed by a command naming its object is
    fatal to the context on the host. A lost context sends nothing more and
    answers the work and the exchange it holds at once, refused, since the
    model counts a job against its engine until it is answered and an
    exchange's caller waits untimed. Control orders and waited exchanges
    wait for the device's answer untimed: a device that stops answering its
    control queue has failed whole, and only jobs, whose length a client
    chooses, carry the watchdog.
  - **The region.** A part goes back to be handed out again only once the
    engine knows the device maps nothing into it, and memory a blob may still
    name is never freed: a map or unmap refused, or answered without saying
    what it did, leaves the part and the memory kept rather than risk one
    context's memory showing through another's. An allocation with no room
    waits for every part on its way back when it asked, and no other, before it
    is refused (`Region`).
  - **Memory** is one allocation the host's buffer requirements size, with
    one buffer over all of it, made for every use the seam names; a seam
    buffer is a range of it. A host-visible memory type is stated only where
    it is coherent, since the renderer maps nothing and flushes nothing. A host
    whose every device-local type is host-visible — a GPU sharing the CPU's
    memory, a software renderer — has the first stated again as one that is not,
    since each host-visible allocation takes room of the region, which holds far
    less than the device does. Memory
    is answered only once it is zeroed — host-visible memory through the
    driver's mapping, device-local memory by a fill — so no context reads what
    another left.
  - **What it states** is the host's statement narrowed: one queue family
    running transfers and dispatches — one running graphics work too where
    the host has one, since only such a family copies and clears depth and
    stencil, and without it no depth or stencil format is stated — and beside
    it the host's copy engine where it has one (GD7); drawing where
    the host draws with the software device's meaning (GP5.6); and of each
    format the uses its images, texel buffers, samplers, vertex buffers,
    attachments and resolves make where the host serves them (GP5.5, GP5.6),
    so the model refuses what the backend cannot run before it reaches the
    backend.
  - **The driver's threads.** The display path keeps the device: its loop
    alone publishes to the control queue and takes its answers. The GPU
    service and its workers reach the device through a desk the display loop
    serves last in each service of the device — after every display command
    it waited for, since such a wait takes the interrupt a 3D answer raised —
    rousing it on a port only the driver's own process may send to
    (`desk_endpoint_for`), and an answer thread hands each answer to the work
    waiting on it, so the display path waits for no GPU request. One unmap
    alone is with the device at a time, the
    contexts with any waiting taking turns (`Unmaps`), and what is ordered
    behind it passes those waiting: QEMU takes up nothing it is asked after an
    unmap, the display's commands among it, until no processor can reach the
    memory. An order keeps one place from
    its queueing until its answer is acted on, and what makes a context or a
    blob leaves its place to what lets it go (`Place`), so an end is never
    refused for want of memory. That thread also sends a context's
    waiting work, so nothing waiting on the desk holds a lock it takes: an
    exchange holds the shared memory only while copying.
  - **What a host would not do.** A host says no more of a blob or a mapping it
    has no memory for than that it would not, so that is told as want of memory,
    and only an answer that says nothing the driver can read loses the context.
    A device of the host's holds only so many memories and samplers at a time,
    which Vulkan has its user keep to: each context counts its own (`Few`). At
    that limit, as in a full region, what was on its way out when more was asked
    for is waited for before more is refused, and nothing let go after
    (`Departures`).
- **GP5.8 — work that never ends**: a context the watchdog loses is ended once
  the device has answered all it had, since QEMU answers nothing of a context
  already ended, and what is never answered keeps its slots and descriptors
  until the device is reset. A real GPU's driver ends such work itself; one
  drawing in software never does.
  - A lost context whose work is still out a minute on is ended all the same,
    so the host stops it. The thread answering the desk waits no longer than
    the next such minute.
  - What a context ended so still had out is counted (`Core`) as gone for good.
    Past half of what 3D work may have with the device no context is made, so
    the programs that run keep the other half.
- **GP5.4 — compute**: bind sets of buffers, compute pipelines and dispatches,
  direct and indirect. The seam carries their forms (`Hardware::set`,
  `Hardware::compute`, `JobCommand::Dispatch`, `Counts`); a description
  stating a format or a render queue is still refused.
  - **One meaning on the host.** A module is folded before it is sent
    (`Admitted::fold`, `plans/SHADER.md` SH8): every specialization constant
    the value the seam evaluated, and every value it could read before writing
    it defined — an `OpUndef` its null, every private, workgroup and function
    variable without an initializer given its null — so the host compiler
    receives no specialization to re-evaluate and no undefined value to
    resolve its own way. Nor is it left anything to assume: the guard pass (SH6)
    writes out the integer operations SPIR-V and Vulkan give no answer to,
    withdraws what the module promises of itself, and starts every output.
  - **What a program reads past its bindings or before it wrote it** has the
    software device's one meaning on the host, so the host must offer both:
    `robustBufferAccess` with `robustBufferAccess2`, a binding's size a whole
    number of the granularity the host bounds robust accesses at (the
    device's stated size alignments); and zero-initialized workgroup memory,
    without which one program's leftover workgroup memory shows through to
    the next. A host without either serves no GPU. The validator admits a
    workgroup variable's initializer only as its null.
  - **What it states.** A shader capability where the host runs it, the
    feature it needs enabled when the device is made: the core and chained
    features of 16-bit storage, 16-bit floats, 64-bit and 16-bit integers and
    the image ones. No subgroup capability: a Vulkan host decides which
    invocations form a subgroup and, for a SPIR-V 1.6 module, how many, so the
    seam's subgroup — the device's subgroup size of a workgroup's invocations,
    in order — cannot be had on it, and what a module computes would depend on
    the machine. The SPIR-V its Vulkan takes: 1.3 at 1.1, 1.5 at 1.2, 1.6 from
    1.3; the instance asks for 1.3 and the driver requires 1.1. No arrays of
    descriptors: an array indexed per invocation needs decorations the
    validator does not admit, so a binding holds one.
  - **Forms.** A bind set is a descriptor set layout and a pool holding the
    one set, the layout let go once the set is written; a compute pipeline is
    its module, its sets' layouts and its pipeline layout, the module and the
    sets' layouts let go once it is made.
  - **An indirect dispatch's counts** are copied into the job's slot of the
    feedback buffer and held to the device's by the pinned `indirect_counts`
    pass, then dispatched from there: counts past them are zeroed and the
    slot's fault word set, so nothing runs and the job is answered
    `Loss::Fault`, losing the context, as the software device judges it.
  - **Exchanges.** One whose commands or replies outrun the shared blob's
    areas — a host's extension list, a long module — crosses a blob made for
    it. Every refusal but the device's, or for its context's loss, comes before
    anything is sent, so what was made before it is let go; a release that
    cannot be queued loses its context, whose end frees everything on the host.
  - **`gpucheck`** runs, besides the transfers, every pass of the pinned set
    on its sample (`Pinned::sample`) and an indirect dispatch past the
    device's counts on each served GPU and on the software device, and holds
    the two to the bit; the Venus vertical runs it through the host's
    lavapipe.
- **GP5.5 — images, views, texel buffers and samplers**, their copies,
  clears and bindings, through the seam's forms (`Hardware::image`, `place`,
  `view`, `buffer_view` and `sampler`; `JobCommand::BufferImage`, `CopyImage`
  and `ClearImage`; `SetResource`'s image kinds).
  - **Typed sampling.** A layout states how each image is read and how each
    sampler reads (§1.1), and pipeline creation agrees a module's samplings
    with it (`plans/SHADER.md` SH9). Vulkan's samplers carry no sample type,
    and a host filtering an integer texel, or comparing through a sampler made
    to read, has no meaning the software device shares: the seam refuses both
    before any backend is asked.
  - **What it states** of each format: a shader's use of an image only where
    the host's robust image access reads past an image's edges as zeros, and
    any use of an image only where the host copies the format both ways, as
    an image is cleared once placed. A float depth format only where the
    host's unrestricted depth range keeps a depth copied in outside
    `0.0..=1.0`, as the software device keeps it. `Depth24PlusStencil8` is
    the host's 24-bit depth where it renders one, else its float depth and
    stencil, whose depth no buffer copy reads. From Vulkan 1.3, or with its
    extension (enabled before 1.3), each format's own word: a depth sampled
    only where it is also compared, and storage reached through a binding
    naming no format only where the format offers it, a module then reaching
    it so with no device feature; an older host compares every depth it
    samples, and its device features grant that reach to every format the
    seam stores, all of which they cover. A texel buffer's two uses are stated
    together or not at all, as the one buffer it views is made for both. Anisotropic
    filtering and mirror-clamp-to-edge where the host offers them, each
    enabled. A 2D image's side is held within the host's cube's, a
    sampler's level-of-detail
    bias is the host's in whole steps up to `MAX_LOD_BIAS`, a storage binding's
    alignment is a texel buffer's offset alignment too, and a storage image is
    bounded by the largest allocation.
  - **Images.** The host's image format properties are asked first, so an
    image past what the host makes of its format, kind, use and flags is
    refused as unsupported before one is made, asked as it is to be made, its
    format list included. An image is made cube-compatible where it is a
    square of one sample with six layers or more; a host making no such image
    of its format has it made without, and refuses only its cube views. It is
    made with a mutable format — from Vulkan 1.2 with the list of it and its
    sRGB twin — where it has a twin. Its requirements are asked of its
    context's device, their memory types named as stated and their bytes
    whole runs of the host's buffer-image granularity — from Vulkan 1.3 of its
    description, in the exchange that makes it, and before then of the image
    once made, since a query naming an image whose making failed ends the
    context. **An image reads zero once placed**, but for
    one no pass keeps, which nothing reads uncleared: bound, then in the
    context's utility turn taken from the undefined layout to the general one
    it is kept in for every use and cleared, answered only once the device
    has. Every command follows a full memory barrier, so the
    general layout needs no transition.
  - **Views** are made for the uses of their image that their format offers,
    so a storage image seen as its sRGB twin is a sampled view.
  - **Samplers.** One reads its border as floats and, where it clamps to its
    border, a second reads it as integers, both made in one exchange; a
    binding names the one its texels read as.
  - **Texel buffers** are views of their memory's one buffer, at the seam
    buffer's offset plus the view's.
  - **Copies and clears** name the host's regions in texels, a colour as the
    floats, signed or unsigned words its format reads, and a depth and
    stencil as they are.
  - **`gpucheck`** adds the image work — copies between buffers and images
    and between images; clears of colour, depth and stencil; and a dispatch
    that fetches a uniform texel buffer, writes a storage texel buffer and a
    storage image, samples an integer image and compares a depth image, every
    value exact on any conforming device — on each served GPU stating the
    uses it makes, held to the software device to the bit; the Venus vertical
    runs it through the host's lavapipe.
- **GP5.6 — render pipelines, passes and draws**, direct and indirect, through
  dynamic rendering. The seam carries their forms (`Hardware::render`,
  `JobCommand::Pass`), and `Device::hardware` takes a description stating
  any queue, feature or use of a format. The seam refuses what no host could
  run with one meaning: a vertex attribute off its alignment — its channel's
  bytes, or a packed format's texel's — in its offset, its buffer's stride or
  the binding's offset (`Error::Misaligned`), as Vulkan reads one there or
  nowhere; and a blend reading a second colour beside another target, the
  one target every host blends so (`Error::Interface`). A draw's scissor is
  its own within the pass's area, an empty one at the area's corner.
  - **What it states.** A family that draws only on a host of Vulkan 1.3 —
    where rendering without render pass objects and binding vertex buffers
    at their sizes are core, an older host's extensions for both bringing
    dependencies of their own — that gives a draw the software device's
    meaning:
    - lines as rectangles: the host's strict lines, else its line
      rasterization's rectangular lines, enabled and asked for by every
      pipeline;
    - a point whose size no stage writes one pixel wide, and an index buffer
      bound at its size (`maintenance5`);
    - every index a full word holds drawn (`fullDrawIndexUint32`);
    - each target blended as its own (`independentBlend`);
    - a depth bias clamped (`depthBiasClamp`);
    - four samples only at the standard positions (`standardSampleLocations`).

    Each feature is stated where the host offers it, and enabled there:
    dual-source blending, logic operations, depth clamping, wide lines, large
    points, stores from vertex and fragment stages, and indirect draws' first
    instances. Of each format, the uses a pass makes are stated where the
    host's optimal tiling offers them: a colour target, blended, a
    depth-stencil target, and a resolve into it. Four samples are stated
    where the host makes an image of four samples of the format at the widest
    side stated, for every use the seam's image of it may have: its
    attachment use, both transfers, sampling where offered, and its sRGB
    twin's views. The widest side is held to the host's framebuffer, an
    attachment being an image a rendering instance may cover whole. A vertex
    attribute is stated where the buffer features offer it. No sRGB format is
    stated resolved: before `maintenance10`, which the Venus protocol carries
    none of, a host may average its samples encoded or decoded as it chooses,
    and the seam averages them decoded. Without `multiDrawIndirect` an
    indirect draw reads one record. The viewport bounds are the host's
    rounded inward, the largest point and the widest line the host's in whole
    pixels.
  - **Render pipelines.** A render pipeline is its two modules, folded as a
    compute one's are, the layout's set layouts and pipeline layout, and one
    graphics pipeline naming its targets' formats. The viewport, scissor,
    stencil reference and blend constants are dynamic. The modules and set
    layouts are let go once the pipeline is made. A target is written in the
    channels its write mask names that the fragment stage writes, so a
    channel no output writes keeps what it held, as on the software device.
    Vulkan defines no value for such a channel, so the seam refuses a
    pipeline whose blend factors or alpha-to-coverage would read one
    (`Error::Interface`) rather than give it a meaning a host could differ
    on.
  - **Passes.** A pass is one rendering instance in the general layout every
    image is kept in. Each colour target is loaded or cleared as the pass
    says and stored, where a pass keeps it at all, and averaged into its
    resolve view as the pass ends; the depth and stencil of its one view are
    each loaded or cleared. Each draw's
    scissor, within the pass's area, is narrowed to the pixels its viewport
    covers: the software device holds every sample to the viewport, and a
    host clips a triangle there but draws a point's square or a line's
    rectangle whole. A draw binds its vertex buffers and indices at their
    sizes (`vkCmdBindVertexBuffers2`, `vkCmdBindIndexBuffer2`), indices in
    whole ones and an empty range at its buffer's start, so a robust read
    past one reads nought, as on the software device. Between consecutive
    draws only what changes is bound again.
  - **Indirect draws.** Where the device states first instances, a draw
    reads its records where they lie. Where it does not, each draw's records
    are copied into the job's feedback slot before the pass and checked there
    by the pinned `indirect_records` pass, one check a draw, each after a
    barrier since each reads and writes the slot's fault word. A record
    naming a first instance is zeroed and the fault word set, so the job
    answers `Loss::Fault`, as the software device judges it. The 256 records a
    slot holds bound the device's indirect count. A pass whose records outrun
    the slot runs as successive rendering instances, each copying its records
    only after a barrier past the draws before that read the slot, loading
    what the last stored, only the last resolving. An instance whose draws
    read no record copies and checks nothing.
  - **What a host may compute differently**, each within Vulkan's bounds:
    coverage at sub-pixel precision; interpolation; a value converted to a
    normalised target, blended into one or resolved, which only nought and
    one convert to alike everywhere; the samples alpha-to-coverage keeps; a
    depth bias's least step; a line's width and a point's size, to the host's
    granularity; whether a point centred outside the clip volume is drawn
    where its square reaches the viewport (the host's
    `pointClippingBehavior`), and the samples near where a line leaves the
    clip volume, which Vulkan lets a host clip there or not; and which
    samples of a pixel a viewport's edge falls within a point or line covers.
    Everything else in a draw has the one meaning above.
  - **`gpucheck`** adds the render work, and every value it reads is exact
    on any conforming device: triangles halving rectangles on the pixel grid
    or on half pixels between the standard sample positions, points and a
    line centred on pixel rows, varyings flat, tags from the fragment's
    coordinate, unsigned normalised targets given nought and one alone, and
    four samples averaged into a float target. Instanced strips, depth-tested and stencilled — a
    culled mirrored one among them — then an indexed strip with a restart
    under a scissor, and an indirect strip added into the colour through an
    offset viewport, render an unsigned normalised target and an integer one
    within an area a row short of them; a pass keeping that colour draws two
    of its channels alone, a list and an indexed fan with a restart; points
    and a line draw into a float target; four samples, some masked, resolve;
    and last, in the same context, a record naming its first instance draws,
    a device stating no first instances having to lose that context. Each
    step runs on the first queue family stating its work. It runs on each
    served GPU stating a family that draws and the uses it makes, held to
    the software device to the bit; the Venus vertical runs it through the
    host's lavapipe, and its software device is held to a model of Vulkan's
    rules in `gpucheck`'s tests.

The alternatives are named and refused for this role. **virgl** carries a
Gallium/TGSI-flavoured stream and would make the guest speak a GL-shaped
dialect — the compatibility tail of §0b with none of its compatibility. **drm
native context** forwards a real driver's uAPI, which means implementing that
driver's uAPI anyway.

**Where the device advertises only 2D**, which is the common QEMU
configuration, the device still accelerates transfer, scanout and flips and
rendering stays software. That is a first-class outcome with its own tests, not
a degraded one.

**GP9 is the first real instruction-set back end**: the Pi 4's V3D 4.2 driven
natively, its compiler, command builder and memory model TAIRiX's own. Mesa's
V3D sources (MIT) and the GPL-2.0+ `v3d` driver are the references read;
nothing of either is transcribed. The Pi 5's V3D 7.1 encodes its
instructions and its register file differently and is not GP9's. Its
settled decisions:

1. **The kernel drives the V3D's MMU.** The V3D reaches memory only through
   an MMU of its own, whose registers fill one page of its hub window
   (`0x1000`–`0x1fff`) holding nothing else the driver drives. A user-space
   driver programming it could point it at any page in the machine, so the
   kernel drives it as a translation unit (`kernel/iommu/v3d`), keeps that
   page from the driver as it keeps every unit's registers, and the V3D
   reaches what the kernel mapped for its driver, as a device behind a
   system IOMMU does (decision 8). Its node is then translated, and its GPU
   channel binds as GP11.3 requires.
2. **Each context is an address space of its own, and contexts take turns.**
   The MMU walks one table at a time, so each context is a domain of its
   own, made current by the kernel at the driver's request; no two
   contexts' work is on the device at once, and the MMU's caches and the
   V3D's are cleaned between them.
3. **The kernel holds the V3D's power and reset.** Its power domain and its
   reset are the PM block's (`brcm,bcm2711-pm`), and either leaves the MMU
   off, so whoever cycles them could run work untranslated. The kernel
   powers the domain, pulses the reset at the driver's request, and restores
   the MMU with no domain current before the driver drives the device again;
   no driver is granted the PM block. The V3D's clock stays the firmware's,
   asked for through the firmware-clocks driver: stopping a clock clears no
   register.
4. **Compiled code is data, checked whole.** The SPIR-V→QPU compiler runs in
   a minimum-capability sandbox, the driver's own binary spawned in a worker
   role (`lib/sandbox`). The driver admits a program only once every
   instruction is one the V3D defines, every branch lands within the
   program, and no register is read before it is written on every path, so
   no context reads another's leftovers in the QPUs' register files.
5. **The front of the lowering is shared.** What the software device's
   lowering does before it chooses registers — inlining, the structured
   layout, reading each instruction into an operation family, uniformity,
   pointer roots and explicit layouts, the built-ins — is device-neutral, and
   is the one front end, `lib/shaderir`, the interpreter and the QPU compiler
   both lower from. The QPU's half — selection, scheduling, register
   allocation, the uniform stream — is the driver's. `lib/codegen` compiles
   scalar integer code to a CPU's calling convention and has no lanes,
   divergence or second ALU to place an instruction in. What every back end
   does need, ordering an edge's copies so none overwrites a value another
   still reads, is `lib/codegen`'s one sequencer, in the software device's
   form — fallible, values several words wide read where they lie,
   O(n log n) — so the QPU compiler brings none of its own.
6. **A QPU model is the test double; the Pi is the oracle.** QEMU emulates no
   V3D. Host tests hold the encoding to Mesa's published vectors, which no
   reading of ours wrote, and compiled programs, run on a QPU model in the
   driver's tests, to the software device. Each item that drives the device
   is accepted on a Pi 4 by `gpucheck`, as the board's bring-up was
   (`plans/PI.md`).
7. **MG4 needs compute alone.** The pinned set is 32-bit compute over storage
   buffers and push constants (`lib/shaders`), so GP9.1–GP9.6 reach MG4, and
   images, drawing, 16-bit arithmetic and subgroups follow it.
8. **The V3D runs no 64-bit arithmetic.** The QPU's datapath is 32 bits wide,
   and an `Int64` or `Float64` operation emulated lane by lane runs slower
   than the software device runs it on the CPU beside it, so the V3D declares
   neither capability and a module needing one is the software device's.

**GP9.1 — the QPU instruction set.** `drivers/display/v3d`'s `qpu` models a V3D
4.2 instruction as the hardware holds one: an ALU instruction's add and multiply
operations, each with its destination, its output pack and its operands — an
accumulator, or the register file through the instruction's two read addresses,
the second of which a signal may make one of the 48 small immediates, or how far
a move's operand is rotated across the lanes — with each operand's input unpack;
the condition flags, or the destination of a signal that writes one; the
signals, one of the 4.2 map's combinations; and a branch's condition, flag-mask
selection, its destination and that of its uniform stream, and its offset in
bytes. Decoding is total: a word either decodes to the one instruction it
encodes or is refused — an opcode, operand selection, signal, flag combination,
magic address, small immediate, branch condition, flag-mask selection or
destination the hardware does not define; a destination an operation does not
take, or of a kind its encoding does not hold; and a field the instruction does
not read holding other than zero. Mesa's table also names `fxcd` with mux A 1 or
2 and `fycd` with 5 or 6, but never packs them and tells them from 0 and 4 by
nothing, so no canonical model can hold them: they are refused, as no program
needs them. The VPM loads write only the register file — `ldvpmp` among them, as
Mesa's packer requires — the magic bit naming the output segment for the loads
that have one. Encoding refuses a model no word encodes, and a model is
canonical: a field the operation does not read holds its fixed value, so every
word that decodes encodes back to itself and every model that encodes decodes
back to itself, but that a pair told apart only by its operands' order — `fadd`
and `faddnf`, `fmin` and `fmax`, the operations `AddOp::reorders_operands` names
— comes back with its operands in the order the encoding requires; the forms no
order gives, `faddnf` and `fmax` of two operands of equal order, are refused.
One table places every operation in the encoding, and both directions read it.
An instruction is shown in Mesa's notation — which is how the encoding is held
to Mesa's disassembler vectors — but that every signal shows, where Mesa's omits
`ucb` and `rot`; opcode 187 with mux B and A 2 is `iid`, which Mesa's compiler
emits and its decoder, giving 3.3's `vdwwt` no last version, shows as `vdwwt`;
and magic address 44 is `tmuhscm`, which Mesa misspells.

**GP9.2 — the shared lowering front end.** `lib/shaderir` holds the IR every
GPU back end lowers from and `lower`, which lowers an admitted entry point into
it under `Specialized`'s constants: calls inlined, blocks laid out in
structured order with the loops among them, the blocks no branch reaches and
another entry point's variables left out, each instruction read once into the
IR's operation families, every pointer rooted with its access chain walked
into steps and each load's and store's explicit layout planned, and the
built-ins given or carried by ports. Its registers are virtual — a value's run
of words, varying or uniform, the constants' words below them — and a value is
uniform where it is the same in every lane a back end runs together: the
workgroup's id only where the back end's `Lanes` say each group of its lanes
holds one workgroup. An edge's phi copies are one parallel move, and a
switch's cases come sorted, each literal distinct. The front end keeps the
lowering budget the software device had, a broken validator guarantee is
`Fault::Malformed`, and `bounded` is how it and every back end build. The
software device sequences each edge through `lib/codegen`, a cycle broken
through scratch planes above every register, and allocates registers over live
ranges; its interpreter runs the IR's operations as they are.
`lib/codegen`'s `moves::sequence` is the one sequencer: generic over a place's
class and word, a move of several words reading its source where it lies,
destinations disjoint and a source inside one destination or none, any other
overlap refused rather than sequenced wrongly; O(n log n), fallible, a cycle
broken through a temporary once nothing else can go. `lib/codegen`'s backends
sequence their edges and calls through it, a refusal a `CompileError`.

**GP9.3 — the QPU compiler.** `drivers/display/v3d`'s `compile` turns an entry
point's `ir::Shader` into a `Program`: its instruction words; its uniform
stream, one entry for each read in the order the program reads, each a
constant or a value the driver supplies at dispatch — a push-constant word, a
binding's address or range, the dispatch's workgroup counts, the bases of the
workgroup memory and the scratch; its thread count; and the scratch and
workgroup memory it needs. A batch is sixteen lanes, and the shader is lowered
with `Lanes::OneWorkgroup` only where the workgroup's size is a multiple of
sixteen, so a batch never holds two workgroups' lanes. Its settled decisions:

1. **What the V3D does not run is refused by name**: 64-bit scalars, and a write
   of an image declaring no format (GP9.7 decision 15).
2. **Every value is the IR's.** Arithmetic wraps, division by zero gives
   zero, a shift past the width gives zero, a float converted to an integer
   saturates with `NaN` as zero, and an access past what its pointer reaches
   reads zero and writes nothing, a binding's range and a variable's words
   checked scalar by scalar. Integer and bit operations, conversions,
   comparisons, rounding, sign, minimum, maximum and clamp agree with the
   software device to the bit, every `NaN` alike, as does a float sum,
   difference or product. A float operation reads a subnormal operand as a
   zero of its sign and may flush a subnormal result, as the V3D's arithmetic
   does: `ldexp`, `frexp` and the square root of a subnormal answer as of that
   zero. A minimum, maximum or clamp of singles is the hardware's `fmin` and
   `fmax`, one instruction each where a comparison and a selection of a stated
   answer beside a `NaN` take three; one of halves, and GLSL's numeric ones, are
   those three. A quotient, a square root, an inverse square
   root, an exponential, a logarithm, a sine, a cosine and an arctangent agree
   within the precision Vulkan states for each, the SFU's reciprocal and
   inverse square root taken as it answers them (GP9.20 decision 6); every
   function whose precision Vulkan
   inherits from a formula is built on that formula. Where GLSL or Vulkan
   leaves a value open — a root of a negative, the sign of a zero, a divisor
   past 2<sup>126</sup>, which operand a minimum, maximum or clamp answers where
   one is a `NaN` — the V3D's need not be the software device's.
3. **A uniform branch is a branch; a divergent one is predicated.** Each lane
   holds the block it waits for in an execute register; blocks run in
   structured order, each enabling the lanes waiting for it, one no lane
   waits for is skipped by a branch no undispatched lane votes in, and a loop
   repeats while any lane waits for its header. A store, an atomic and an
   edge's copies are predicated on the lanes taking them, and a value a
   divergent loop leaves is written only by the lanes still in it. Every lane
   issues each memory access: one that must not — out of bounds, or not
   running the block — sends it to its context's discard region
   (`program::Uniform::Discard`), so no lane reads back what the TMU last
   held for another. A skip stopped at a loop's latch lands in blocks the
   skipped block still dominates, so every value they read that the skip
   passed is zeroed at the entry of the first block skipping there, but for a
   phi made whole before the loop, which lanes that left it still hold.
4. **Memory.** Buffers and workgroup memory are reached through the TMU, a
   workgroup's memory placed once at entry by its place in its job's slab (GP9.6
   decision 6) and zeroed by its invocations before they run. Push constants are
   uniforms at constant offsets and read through the TMU from their copy beside
   the stream at computed ones. A private variable every access of which is at a
   constant offset lives in registers, any other in its lane's scratch. A store
   writes its data before its guard is computed: the guard's flag lives to the
   address, and a value read while it does is spilled last (decision 5). A
   scalar lies in its buffer where its offset is below how many places one of
   its size may start at, worked out once in a block, and an index into a
   run-time array, from an offset the compiler knows, is held to what a pointer
   reaches by one comparison. Loads queue until a word is needed, the TMU's
   queues would overflow or the block ends; a queued word is collected before
   anything computes on it, and an instruction reading or writing one still
   queued is refused, since allocation could hide that read from admission
   behind an earlier occupant's write.
5. **Registers** are allocated by linear scan over the program's own order, each
   interval widened over the loops it crosses: the order the predicated program
   runs in, so a value live into a block a skipping branch reaches is live
   across what runs between. Accumulators hold intervals no thread switch
   crosses; the register file is 32 registers at four threads and 64 at two.
   Four threads are tried first, without spilling, then two, which spill to
   scratch through the TMU — two also where four run out with nothing they may
   spill — and last two whose stores are waited for before anything but another
   access, as nothing computed while one is under way may be spilled; a uniform
   or a constant is read again rather than spilled. A value's spill code goes
   round every window it would fall in: an access of the TMU, what crosses the
   lanes (GP9.10), and a write of flag A or rtop with what reads it, as its
   thread switch loses both. A value read or written inside that last is held
   over it all the same, so is spilled once nothing else may be, and never where
   what reads the flag is in a later block. Flag A holding each lane's activity,
   pushed from the execute register and that unwritten since, needs no window:
   it is pushed again, the execute register never spilled. Whether flag A holds
   the activity, met over every way into a block, and whether it or rtop is read
   later, are found over the blocks' graph. A word the next instruction
   completes — one a flag chooses between two values, or a half rounded over
   another — is stored once, after both. A round spills every value its scan
   runs out of registers for, in one rewrite, and where each lane's scratch lies
   is worked out once, as the program starts.
6. **Scheduling** lists each straight run after allocation over dependences
   linear in its length, each on the last instruction that orders it,
   pairing an add and a multiply operation and merging the signals the 4.2
   combines, under its sequence rules: two register-file reads or one beside a small
   immediate, one peripheral and one uniform read an instruction, the SFU's
   latency, a thread switch's and a branch's delay slots, the last thread
   switch and the program's end. A result an SFU writes lands two
   instructions on, so nothing reads or overwrites its place before.
7. **The driver admits only what it checked.** `admit` holds a program to:
   every word an instruction the V3D defines; every branch landing within it,
   outside any delay slot; the sequence rules; the TMU's data and addresses
   and a sync written whole, so every lane issues each access; every register — accumulator,
   the thread's part of the register file, flags, the multiplier's rtop —
   written on every path before it is read, the payload alone written at
   entry and a thread switch losing the accumulators, flags and rtop; the uniform stream read at one position
   on every path and never past its end, each entry one the driver supplies;
   and every path reaching the program's end. The compiler runs in the
   driver's compile sandbox (`lib/sandbox`), the driver's own binary in a
   worker role its `Run` serves (GP9.6); `admit`, not the process, is the
   trust boundary. The request carries the module's bytes as the driver
   admitted them, its entry point's place and its specialization's values; the
   worker reads the module itself, so nothing past the validator reads a
   client's module in the driver. A program is believed only where it is of
   the workgroup those values give and admission passes it, and a reply that
   is not retires its worker. Each pipeline has a worker of its own, started
   with its request and retired after it, so a module that subverted one
   compiles nothing of another's, and the compile runs on one of `lib/gpu`'s
   serve workers, off the serve loop and apart from the engine.
8. **A QPU model** (feature `test-support`) runs a program over a dispatch:
   batches of sixteen lanes, the register file divided among threads,
   accumulators and flags, the uniform stream, the TMU's general memory
   operations, the SFU's latency, a thread switch losing what it loses and a
   barrier across a workgroup's batches. Its QPUs run one after another, each
   its threads in turn at their thread switches, so a batch reading what a
   later QPU's batch writes, with no barrier between, reads it unwritten, a
   thread switch after the stores notwithstanding. Compiled programs run on
   it agree with the software device as point 2 states, the pinned set to the
   bit.

What the model holds of the 4.2 — the payload, flags, latencies and the TMU's
configuration words — is Mesa's reading (MIT), so the Pi, not the model, is
the oracle GP9.6 answers to.

**GP9.4 — the V3D's MMU in the kernel.** `kernel/iommu/v3d` drives the V3D
4.x MMU as a translation unit whose one master is the GPU it is part of. Its
settled decisions:

1. **The unit is its master's own.** An integrated family is matched on its
   master's compatible and names the page of the master's window its
   registers fill: the V3D's hub window at `0x1000`. The kernel guards that
   page from every process, takes the unit over and gives the master one
   stream, its group of one; the rest of the window is the driver's. The unit
   reads the GPU's own status from the first page of the hub and core
   windows, which the driver maps too, and the kernel maps a page of a unit's
   registers once, refusing a window that overlaps one it made. The master is
   no `Iommu` node, so a driver loads for it as for any device.
2. **A context is a domain, and one is current.** A domain is a flat table of
   32-bit entries, one per 4 KiB page, physically contiguous, placed below
   the unit's 32-bit reach as every table a unit walks is placed below what
   it names (`TableMemory`), and sized from
   the context's reach under the MMU's address cap: 1 KiB of table a MiB,
   and a MiB more, so a cap read either way reaches no entry past the table.
   The domain reaches every MiB under its cap, all the table holds, so a
   driver states the reach it needs and never the table's shape.
   A run aligned to 1 MiB or 64 KiB in both spaces maps as superpage or
   big-page entries, each still naming its own page. Each domain
   has a page of its own that an access it does not map is sent to, so no
   context reads what another's faults wrote: the page of no domain current
   is scrubbed at every reset while the GPU is held, and a domain's before
   it is freed. Making a domain current waits for the GPU's traffic to fall
   idle (decision 8), points the MMU at the domain's table, cap and page — a
   cap that shrinks written first and one that grows last, so no walk
   between the writes reads past the table it is in — cleans the MMU's
   cache and then the TLB, which refills through it, each waited for, and
   waits for idle again — once, a switch from one context to the next
   passing through no blocked table; no domain current is a table mapping
   nothing. The MMU is repointed only so; a map into the current domain
   writes its entries while the traffic flows and cleans the caches once,
   however many runs the carve has. Entries are written through the CPU's
   cache and cleaned to the point of coherency, since the MMU's walks do not
   snoop it: a map whose entries cannot be written back is refused. The
   V3D's own caches sit ahead of the MMU, indexed by device address, so
   whatever they write back is translated by the table current then; the
   driver cleans them between contexts (GP9.5).
3. **A removal is confirmed by a clean and an idle GPU.** An unmap from the
   current domain is confirmed, and its frames freed, only once the MMU's
   cache and TLB are cleaned and the GPU's traffic then falls idle: no access
   translated before the clean is outstanding. A clean that fails, or a GPU
   busy past the bound, has its traffic stopped (decision 8), the removal
   confirmed once that drain completes. A domain not current is in neither
   cache. A drain the GPU never completes confirms nothing: its stop stays
   requested, so it begins no access, and what it removed is kept until a
   later drain completes or a reset settles it. A context a switch may have
   left walked counts the GPU's stream until then, and is not ended. No
   removal is batched: each is confirmed in its owner's own free, as only
   the owner knows when its GPU runs nothing (`plans/IOMMU.md` IOM20.1).
4. **Faults are drained at the driver's requests.** The GPU's interrupt and
   the hub's interrupt mask are its driver's — the hub and the cores share
   one line — so a drain resting on them would rest on the driver. The MMU
   raises no interrupt: the unit reads its sticky fault state and the
   refused address at every switch, removal, reset and the driver's end,
   keeping eight between drains and counting any past them lost, and the
   kernel drains them at each of the driver's requests, each removal and the
   driver's end, recording each against the stream as any unit's. Only a
   write violation says which way the access went. A stream the kernel
   silences for a storm stays silenced, no context made current, until the
   driver resets the device or ends.
5. **The kernel holds the reset and the AXI bridges.** The Arch HAL's
   optional `DeviceReset` slice drives a reset a node's `resets` names where
   cycling it would defeat translation; the BCM2711 port drives the PM
   block's, the block kernel-driven so no driver is granted it. On the
   BCM2711 the V3D's power domain is that reset and the V3D's two AXI
   bridges, the GRAFX domain staying the firmware's: a `power-domains` the
   V3D states must name the same block or the unit is refused, and one
   stating none is taken over on its reset alone. Discovery records a
   device's resets and power domains whole or not at all, so one naming a
   supply the walk cannot name states neither, and its unit is refused. From take-over the V3D
   is held in reset with both bridges stopped, reaching nothing until its
   driver asks. A reset — the first one powers the device — holds it,
   releases it with its register bridge alone, sets the MMU up with no
   domain current, then opens its memory bridge, so no access it makes before
   the MMU is on leaves it. A register bridge the GPU never acknowledges, its
   clock not running, leaves it held and refuses the reset: the kernel
   touches no register no clock drives. Only take-over, a reset and the
   owner's end hold the GPU: a switch, removal or map whose clean or idle
   wait fails stops its memory traffic alone, its register bridge running,
   until its driver resets it.
6. **The driver's windows are closed while its device is held.** A driver
   of a device the kernel holds in reset enters with its device windows
   held: it maps none until a reset of the device answers, none again after
   a reset that did not, and none while one runs, and `device_reset` is
   refused while it maps any. No register access of the driver's meets a
   stopped bridge, and no thread of it starts work between the release and
   the MMU's restoration. Whether a node's unit is inside it is decided once,
   on its DMA path at admission.
7. **The driver names contexts by handle.** `dma_context_create` makes a
   context of the caller's node from its DMA grant, reaching at least a
   stated reach, and answers a grant of its own; a carve taking the DMA grant
   takes a context's in its place and maps into it; `dma_context_select`
   makes one current, the DMA grant naming the first context as a carve's
   does; `dma_context_end` ends one neither current, mapping a carve, nor
   counting the stream after an unconfirmed switch, and every context ends
   with the driver. A node whose unit makes no domain current at its owner's
   request is refused a context. A context's table and page are charged
   against the driver's address-space limit until its grant leaves the
   table, ended or revoked with its node, and the first context's once, from
   the driver's first carve, context, select or reset, until it ends or its
   node leaves the tree; one minted after a removal's walk passed is revoked
   at once.
8. **The memory bridge stops only to contain.** Stopping it with accesses
   outstanding loses the next job's access to memory — the Pi 4's
   `frost_reduce` hang, its TMU's write never landing (D2142) — and stopping
   and restarting it once the GPU has worked corrupts the GMP's count of
   outstanding accesses until a reset, reading below zero with its overflow
   flag set under no traffic at all (D2143). So a switch and a removal never
   cycle it: each waits up to 100 µs for the GMP to count no access
   outstanding and the TFU to run nothing. The GMP counts every access of the
   core from issue to completion ahead of the MMU, and the TFU is the only
   other master the MMU translates for, so an idle GPU after a clean holds no
   access translated before it. The driver maps those status registers but
   cannot reset the GMP, which on the BCM2711 has no reset but the PM
   block's, and a count the GPU corrupted reads busy, its overflow flag among
   the busy bits. A GPU busy past the bound is running work: its traffic is
   stopped there, a removal confirmed once that drain completes, and stays
   stopped until its owner resets it. The driver gives memory back only while
   its GPU runs nothing (GP9.6 decision 12), so a healthy one never meets the
   bound.

What the MMU, the PM block and the bridges do — the entry format, the address
cap, the page for unmapped accesses, the sticky fault state, the GMP's and the
TFU's status, a bridge's stop and its acknowledgement — is read from the
GPL-2.0+ `v3d` and `bcm2835-power` drivers; the GMP's status idle, after a
stop under traffic and after a bridge cycled once the GPU has worked is as the
Pi read it. GP9.6's run on the Pi verifies it through GP9.5's `Run`, the first
caller: an access past a context's reach faults and reaches nothing, switches
and removals leave the GMP's counts sound, and a reset without the clock
refuses rather than hangs.

**GP9.5 — the V3D bound.** `drivers/display/v3d` binds the V3D's node and
serves its transfers through `lib/gpu`. Its settled decisions:

1. **The node is enabled by an overlay of its own.** The pinned tree leaves
   the V3D disabled for the firmware's display stack; the image's
   `tairix-gpu` overlay enables the `v3d` label alone, apart from the display
   overlay, so either is enabled without the other.
2. **The DMA grant follows the MMU's output.** The GPU issues what its own
   MMU outputs, physical addresses, so the aarch64 port grants the node a
   `Dma` window only where its bus passes them through unchanged: the bus's
   one identity window from address zero, or no bound where no bus between it
   and the root has one. A grant bounds addresses only from above, so a bus
   rebasing them, or passing them through above zero, grants nothing, and the
   driver ends for want of a grant rather than reach memory at the wrong
   address.
3. **The clock is the firmware's, paced to work.** `lib/vcmailbox` names the
   V3D's firmware clock (5) among those `rpi_firmware` serves and the mailbox
   admits rates for. The driver holds it at its most (a floor at the rate the
   link describes as its most, asked at the first raise and at each one after
   until the clock says, a clock stating no most refusing) from a job's start
   and releases it once the GPU has idled 1 s, longer than any display's
   frame interval, so work at a frame's cadence never waits on a raise. A
   refusal is recorded and leaves the GPU at the rate it has; the firmware's
   clocks never stop, so neither jobs nor the reset wait on one.
4. **One identity.** The V3D's `compatible` is `lib/partids`'
   (`bcm2711::V3D_COMPATIBLE`), which the aarch64 port's grant, the kernel's
   unit and the driver's bind table all read, as is the name of the window
   its cores share (`bcm2711::V3D_HUB_WINDOW`), which the unit sits in and
   the driver maps. The mailbox admits no request from the GPU's driver,
   whose clock is asked of `rpi_firmware`, so neither the unit nor the driver
   links the mailbox's client.
5. **What a device keeps for a context is the context's.**
   `Hardware::create_context` is told the context's limit and answers the
   bytes the device keeps for it besides, which `lib/gpu` charges to the
   context as its own state, by the host-memory ruling. `dma_context_create`
   answers what the kernel charges for the domain, written before anything is
   charged or made so a refused write leaves nothing to undo; the V3D answers
   that charge, its domain's table, and its arena, and Venus its context's
   blob bytes.
   `Hardware::allocate` answers likewise what of the device's memory an
   allocation takes past its size — the rest of a carve's last page, the rest
   of a blob the host rounded up — charged with it to the context's limit.
   The device holds each such charge for as long as it keeps that memory: the
   model charges in one lock hold and hands the device's share to the backend
   as an `Upkeep` (`Hardware::keep`, `Hardware::pay`), which the V3D holds
   with a context's domain until the domain ends, through a reset where one
   is needed, and with each carve, and Venus with each memory until the host
   has carried out its free. Memory a device lets go only as its context ends
   — a lost context's, or one whose free the host refused — is owed
   (`Upkeep::owe`): kept on the context's limit and its heap until nothing
   names the context, its budget holding a counter per heap made with it, so
   owing allocates nothing and cannot fail. An allocation failing after the
   host made its memory frees it at once without holding its charge across
   the free: a device holds a charge only once the memory is whole.
6. **A context's reach is shaped to its limit**: three blocks of the
   largest carve within what the limit leaves past the arena, or of the
   arena where that is larger, as each carve is a naturally aligned power of
   two above the block holding address 0, so two are whole and the largest
   allocation the limit allows always has one beside the arena. The kernel
   fills the table that reach needs, so the driver knows nothing of its
   shape. The table is not taken from the limit first, as the reach shapes
   it, so near a power of two the block may be one too large and the table
   twice its need. An allocation is at most 1 GiB, three of which stay
   within the GPU's 32 bits.
7. **One memory.** One heap of half the machine's memory
   (`shared_memory_heap_bytes`, the software device's figure) of one type,
   device-local, host-visible and host-coherent: the CPU maps the GPU's
   memory uncached.
8. **One engine, one job at a time.** One thread owns the windows and the
   interrupt, parked on a wait set of the interrupt and a nudge. The one
   transfer family's engine holds one job, so a job's deadline starts about
   when the GPU does and no other context's job is begun when one hangs.
   Each frame's binning job and rendering job is started by its list's end
   address and answered by its interrupt. A job's frames run back to back,
   none of another job's between them: each switch between contexts costs a
   clean, and the job's deadline bounds what another context waits. The
   interrupt is watched only while the GPU is up, as only its windows clear
   what it raises, and the thread that cannot wait ends the driver rather
   than leave every job to wait out its deadline.
9. **Caches.** The L2T and the slice caches are invalidated before every
   binning and rendering job, and the TMU's write combiner and the L2T cleaned
   before a context is switched away from, within 100 ms or the GPU is reset.
   A transfer through the tile buffer writes nothing through the TMU, so no
   job needs a clean of its own, as Mesa's `v3dv` cleans only after TMU
   writes. A write barrier precedes each doorbell and a read barrier follows
   each frame's answer.
10. **The binner's overflow pool is given once.** A frame binning nothing
    never asks past its tile memory; an ask is answered from the arena's
    4 KiB pool, and a second is a fault that resets the GPU. The pool is
    taken back before every binning, so none starts holding one another
    frame was given, which the GPU model holds the driver to.
11. **The GPU is reset before a lost job goes.** The watchdog answers an
    overrun and tells the backend through `lost`; the engine resets the GPU —
    its windows given back, `device_reset`, mapped again and settled — and
    only then lets the job and its memory go. A switch the kernel refuses
    with the GPU's traffic stopped, or overtaken, resets the GPU and is made
    once more; one it cannot record loses the job's context as out of
    memory, the GPU untouched, and one to a domain let go with the GPU's
    grant loses it as a fault, nothing reset. A switch away from a context
    gone that the kernel will not make resets the GPU, which leaves no domain
    current. A reset the kernel refuses leaves the GPU as it was and touched
    no more: the job it may still be running is answered at once and held,
    with all it reaches, until a reset stops the GPU, and each later job
    tries that reset first, answered lost where it is refused again — never
    answered done unrun.
12. **A context's end is the engine's.** A dropped context hands its domain
    and arena to the engine, which makes the `Dma` grant's domain current in
    place of one that is, lets the arena go and ends the domain; one the
    kernel will not end yet ends at the next reset. Room for every live
    context's end is reserved as it is made.
13. **The driver holds no `unsafe`.** Its carves are `lib/rt`'s DMA regions
    and its registers `lib/abi`'s windows, mapped through `lib/drvrt`'s
    `WindowGrant`, each mapping made afresh, and given back around each
    reset.
14. **`gpucheck` holds a device to what it states.** One stating no family
    that computes is held to its transfers alone: no pinned pass and no
    dispatch past its counts.
15. **The bundle is a GPU driver's**: `/System/Drivers/display_gpu/v3d/Run`,
    named by the class of device it is, apart from the display rendezvous.
16. **A select of the context current is confirmed.** Selecting the context
    already current asks the unit whether the stream is still translated
    there, so one silenced, or traffic a failed switch stopped, since it was
    made current answers `DeviceFault`: the engine never runs a job over a
    blocked table believing its context current. A switch whose drain finds
    faults is confirmed the same way, since a storm among them may have
    silenced the stream it just switched.
17. **A job is answered by its own interrupts.** An access its context's
    domain does not map reaches that domain's fault page alone and is the
    kernel's to record against the GPU's stream, a storm silencing it until
    a reset. Every address a transfer uses is a carve of the job's own
    context, which the GPU model holds the driver to, so a fault is the
    driver's or the GPU's defect, surfaced in the kernel's record and never
    as another context's data. The model's GPU running late runs each job,
    and a binning's resumption with its overflow pool, only once delivered,
    reading memory as it then stands; its binner,
    renderer and dispatcher each hold one job, so a job queued over one not
    yet run is a breach, as is a rendering kicked before its binning ran.

What the control lists, the tile buffer, the binner's memory and the caches
do is read from Mesa's `v3dv` (MIT) and the GPL-2.0+ `v3d` driver; the GPU
model holds the driver to it, and the Pi holds the model.

**GP9.6 — compute on the CSD.** The V3D serves compute pipelines and their
dispatches through `lib/gpu`, each dispatch run as compute shader dispatcher
(CSD) jobs. Its settled decisions:

1. **What the GPU only reads, it cannot write.** `shm_create_dma` takes the
   access its device needs, `DmaAccess::Read` or `ReadWrite`. A translated
   node maps a `Read` region without write permission, which every unit
   family's conformance holds; an untranslated node cannot hold its device to
   that, so it refuses `Read` before anything is drawn. A pipeline's program,
   the bytes the QPU fetches past it, its uniform stream and its push
   constants' copy are one `Read` carve, which the V3D's MMU, its write
   violations aborting, keeps any program from rewriting.
2. **A driver's worker is the driver that was verified.** The kernel keeps
   the image the driver host verified on a driver's capability record where
   its authority admits a spawn in some mode, and a `spawn` of `@self` runs
   those bytes under the manifest request the load verified: no program store
   resolves a driver's path. `CAP_SANDBOX_SPAWN` is in the autoload ceiling
   and the V3D's manifest requests it; the worker is a parser sandbox holding
   no capability and none of the driver's grants.
3. **A worker per pipeline** (GP9.3 decision 7), its spawn paid on a serve
   worker, never on the serve loop or the engine. A compile answering no
   program is told to `lib/gpu` as out of memory where the compiler or its
   worker ran out, too large past a bound or where the worker was killed,
   malformed, a missing entry point, and otherwise unsupported.
4. **A pipeline's memory is charged before any is carved** — each carve's
   whole pages and the tables the host keeps for it, through `Keep::charge`.
   Beside the `Read` carve, a program taking either has one `ReadWrite` carve:
   workgroup memory for each of the slots a job's workgroups take (decision
   6), then a thread's scratch for each of the four thread indices of every
   QPU. Each part starts a cache line of its own, what the QPU fetches past a
   program or a stream before the next, and a part the program does not take
   is named by the context's discard line.
5. **Packing.** A workgroup of fewer than sixteen invocations shares a batch
   with the others of its supergroup, `16 / size` of them, unless its program
   computes across its lanes (GP9.10 decision 3); a larger one takes
   `⌈size / 16⌉` batches of its own. A workgroup holds at most what the QPUs run
   at once at two threads, `min(256, 32 × QPUs)`, so a barrier never waits on an
   invocation that cannot start.
6. **Slabs, and a slot of workgroup memory each.** A job holds no more
   workgroups than its pipeline's workgroup memory has slots — enough to
   fill 1 MiB, never fewer than the core holds at once, 16 supergroups — nor
   more than its batches allow. A grid past that runs as several jobs: whole
   planes along z, else whole rows along y, else runs of a row along x, each
   job writing its first workgroup's x, y and z into the stream, so the
   program numbers its workgroups as one job would. A workgroup's memory is
   the slot of its place in the job's slab, x fastest, found once at entry
   from the payload's ids and the dispatch's counts, which serve every slab
   since one spans the whole of each axis before the one it is cut along.
   The payload numbers a workgroup only by its place in its supergroup,
   which supergroups held at once share, so no slot follows from it (D2144).
   A job starts only once the last is answered, so no two share a slot.
7. **A dispatch's jobs.** Its push constants, each binding's address and range
   — its descriptor found by `PipelineStage::first_descriptor`, the numbering
   `Sets::resource` reads — and its workgroup counts are written into the
   stream under one lock before its first job. A job writes the CSD's queued
   configuration from its second word to its seventh, then its first, which
   queues it, and is answered by its interrupt. What a job wrote is cleaned —
   the TMU's write combiner, then the L2T — before anything runs after it or
   it is answered, and read past a read barrier. An indirect dispatch's counts
   are read once the jobs before it are cleaned: none runs no job, and one
   past 65535 loses the context as a fault. Every job's floats propagate NaNs.
8. **Atomics are the TMU's.** Each atomic on a buffer or workgroup word is
   one TMU operation — add, exchange, compare-exchange, the signed and
   unsigned minimum and maximum, and, or, xor — its comparand written before
   its new value. A subtraction adds the negated operand, as Mesa's drivers
   do, and an increment or decrement adds one or minus one, so the TMU's own
   subtraction, which they never use, is not relied on.
9. **The limits stated** are 16 KiB of workgroup memory a workgroup and of
   registers and scratch an invocation, 65535 workgroups along each axis, 256
   bytes of push constants, four bind sets, buffers at a multiple of a 64-byte
   line and subgroups of sixteen lanes, in one family that transfers and
   computes.
10. **The GPU model runs the CSD**: a job's program on the QPU model over its
    workgroups, holding the driver to the configuration it writes, no TMU
    store to `Read` memory, no L2T dropped while it holds what the TMU wrote
    and nothing reaching that memory before it is cleaned.
11. **A reset stopping work reports it.** Before it resets the GPU the
    engine records what the GPU's status registers read and what its activity
    counters counted of the work (events 24955 and 24956): the CSD's state
    and the job it runs, the control list executor's threads, the memory
    protection unit, the QPUs', caches', TMU's and L2T's activity and the
    core's memory traffic. The counters are zeroed as each frame or compute
    job starts, so a report counts the work it stopped alone. It states where
    work stalled on hardware no model reproduces. The GMP's own reads are not
    counted, as they load a protection table the driver never gives it.
12. **What is let go waits for a quiet GPU where the GPU may reach it.** A
    memory or pipeline let go in the context whose domain is current is given
    back by the engine only while the GPU runs nothing — nothing of a job on it,
    nor any a refused reset may have left running — since the kernel confirms a
    carve of the current domain gone only once the GPU falls idle, and stops the
    traffic of one busy past its bound, which would stop a job mid-flight (GP9.4
    decision 8). One in any other context goes whatever runs, as a domain not
    current is in neither of the MMU's caches (GP9.4 decision 3). Its charge
    stays until then, and room for each is had as it is made, so letting go
    never allocates. The GPU model records a carve of the current domain let go
    while the GPU runs as a breach. Giving a carve back takes the kernel as long
    as a frame may take the GPU, so the engine gives back one thing of each kind
    a step, each context's in turn, begins one job at most, and looks at the GPU
    between: neither what a program lets go nor what it queues holds another's
    work up, but that a job waits for what its own context had let go as it came
    to be the next on an idle GPU, a frame of its refused memory for what any
    had let go by then, and those behind it with it.

On the Pi 4 `gpucheck` agrees with the software device: the transfers, the
dispatches, the pinned set and the corpus, from TAIRiX's own ISA (MG4).

The CSD's configuration, the payload's ids and its workgroup number — a
workgroup's place in its supergroup, as the Pi's workgroup memory showed —
the 16 supergroups the core holds at once, a supergroup's residency across a
barrier, the TMU's operations and the MMU's write violations are read from
Mesa (MIT) and the GPL-2.0+ `v3d` driver; the GPU
model holds the driver to them, and GP9.6.4's run on the Pi holds the model
to all but the write violations. Those answer a store no compiled program
makes, so no interface provokes one: the run would need a program built to
fault, which the kernel records as a security event against the GPU's stream
(`plans/IOMMU.md` decision 9), and GP9.6.1 already holds every unit family
to mapping `Read` memory without write permission.

**GP9.7 — images.** The V3D serves images, views, texel buffers and samplers
through `lib/gpu`, and the compiler compiles image operations. Its settled
decisions:

1. **An image's layout is the TMU's.** The TMU finds every level of an image
   from its first level's address and size, so the driver lays each image out
   as the TMU derives it (`layout`). A 1D image is raster, each row whole
   64-byte lines; the TMU reads no other image raster. Every other image keeps
   a layer's mip chain smallest level first, its first level on a page of the
   memory's banks, each layer a whole chain on 64 bytes after the one before,
   and a 3D level's slices back to back. A level no wider or taller than a
   utile is a line of utiles, one at most two UIF blocks wide UB-linear, and
   any other UIF: columns four blocks wide, padded so pages of one bank lie at
   least half a page apart down a column, and swizzled on every other column
   where a column is a whole page cache tall. Levels past the second take
   their power-of-two padded sizes from the first's; the second starts a page
   where it is more than a column wide and may be swizzled. A four-sample
   image holds each level at twice its width and height, its first level UIF.
2. **Copies and clears are dispatches.** The tile buffer stores each tile
   where the frame's own tile grid puts it, so it copies a subresource only
   whole and from its origin, which is all Mesa's driver uses it for, and Mesa
   draws every other region. Each copy and clear is a dispatch of a pinned
   program (`lib/shaders`) moving texels through the TMU, which reads and
   writes every layout itself, so every region of every layout takes one path.
   A texel moves as the unsigned integer format of its size, so a copy is bit
   for bit, and a stencil written beside a depth rewrites its texel with the
   depth's bits kept.
3. **The pinned programs are compiled once**, as the driver starts,
   through one worker of its compile sandbox, and admitted as any program
   is; a driver whose moves will not compile does not open. Each is laid out
   once, from its line of a carve no address is held of, so each context
   only writes them into one carve the GPU reads alone, beside its arena,
   and their bytes are charged with it. A context's reach counts the
   arena's and the moves' blocks together, so a block of its largest carve
   stays whole beside them.
4. **The TFU is not used.** It converts whole levels between layouts and
   builds mip chains. The seam asks for neither, and a dispatch makes every
   move the TFU makes, so the TFU would be a second path to hold to the
   software device. It stays idle, which the kernel's idle wait reads (GP9.4
   decision 8).
5. **State lies beside the stream.** The TMU reads a view's or a texel
   buffer's texture state and a sampler's state, 24 bytes each, at the
   address a configuration word names. A program lists the records it reads;
   each takes a 32-byte slot of its pipeline's read-only carve after the push
   constants' copy, written from the bound descriptor under the lock its
   dispatch writes the stream under. A set holds no device memory, and a
   record exists only where a program reads it. A cube array's view has two:
   its cubes for sampling, its layers for a texel access.
6. **A return is 32 bits, or a half where the module takes one.** The TMU
   returns a channel a word, which holds each format's channels as the software
   device converts them; or two a word, each a half, of a float lookup the
   module marks relaxed in precision, since which way it rounds one no
   reference states.
7. **Past a view, the shader answers.** Each texel access's coordinates,
   level, layer and sample are checked against the view's sizes, which the
   stream carries, before the TMU is asked. A read past the view reads a
   clamped texel and answers a texel of zeros as its format decodes it —
   zeros but a fourth channel the format may lack, one word the stream
   carries for each view; a write past it is not issued, and returns
   nothing, so no lane reads back what the TMU last held. Mesa's reading that the 4.2 answers a fetch past
   its image with zeros is not relied on. A four-sample image's sample `s` of
   texel `(x, y)` is texel `(2x + s mod 2, 2y + s div 2)` of its doubled
   level.
8. **A texel pointer is a byte of its image.** An atomic on a storage texel is
   a general-memory atomic, as a buffer's is, at the address the shader
   computes from the view's level as `layout` does — a row's texels for a 1D
   image, and for every other tiling one index of its four-by-four utiles,
   six steps the stream carries (`layout::UtileStep`), beside the level's
   slice and layer strides — and a lane past the view sends it to the
   discard region. The TMU's texture atomics return their word to
   every lane that issues them, so one past the view could be kept neither
   from writing nor, unissued, from reading back.
9. **The IR carries an image's declared shape**: its dimension,
   arrayedness, samples and storage format, which choose a lookup's registers
   and a store's packing at compile time. The software device reads its view
   as before.
10. **A descriptor element that is not constant** — which no module the
    validator admits names, indexing descriptors and choosing images
    refused, but which the IR may carry — is answered by the
    operation issued once for each of its binding's descriptors, up to the 64
    a buffer's choice takes, each lane keeping the answer of its own: the
    configuration word naming the state is a uniform. A write is issued only
    by the lanes naming the descriptor it is issued for.
11. **Compute samples at a level.** A sample without one, or a query of one,
    reads derivatives across a quad, which only a fragment stage has (GP9.8
    decision 7). A sample given derivatives takes its level from them in the
    shader, isotropically.
12. **A texel buffer is a raster 1D texture** whose 28-bit width the state's
    width and height fields split, read and written through the TMU as an
    image is.
13. **The model's TMU is Mesa's reading of a lookup.** One to three
    configuration words come by `wrtmuc`: P0 the texture state's address and a
    mask of the channels returned, P1 the sampler state's and the 32-bit
    return, P2 offsets and a gather. The coordinate registers are written in
    any order before the write that issues the lookup: `tmusf` a fetch, or a
    texel written of exactly its own words of data before it, at integer
    coordinates and a level past the first seen in `tmub`, reading no sampler;
    `tmuslod` a sample at the level `tmub` holds; `tmuscm` a cube's, its level
    off and in `tmub` or a gather; `tmus` a gather of the first level seen. A
    sample's level of detail is its level and the sampler's bias, held to the
    sampler's range, and a lookup whose coordinates count texels — of one
    level, as `lib/gpu` binds one — at a level of zero; a texel's channels
    decode as its type holds them, sRGB made linear and a depth type's as the
    4.2 reads it (decision 25), and a border replaces them before the swizzle
    as a texel does; a comparison compares the reference with the depth as its
    type reads it, as the Pi 4 compares (decision 25), and a fixed-point
    depth's reference outside `0..=1`, which no run has measured, faults; a
    gather returns the swizzled channel of its footprint in raster order. The
    TMU finds each level where `layout::Chain` lays it from the state's first,
    and texels are picked by `tairix_gpu::addressing`, as the software device
    picks them. Where Mesa's reading is silent the model faults
    (`Fault::Lookup`): a level left to its quad outside a fragment stage, a
    third word of halves, a sampler for a fetch, a coordinate written twice or
    not by every issuing lane, a lookup left unissued at a thread switch. What
    those rules are is stated once (`lookup::Lookup::shape`), and admission
    refuses a program breaking one. A lookup of what its texture or sampler
    does not hold is another fault (`Fault::Texel`), which admission leaves to
    the context's own memory: a fetch or write past it, a state whose levels
    lie elsewhere. A thread's writes toward one access, the
    issuing write included, fit its share of the TMU's sixteen input slots,
    which a compiled lookup's thread count leaves room for. The model filters
    exactly; the V3D states Mesa's eight bits of a texel and of a level for
    its filter's weights (decision 24), and GP9.7.6's run holds the hardware's
    filtering to them.

14. **A computed gather offset is held to the offsets every device takes**,
    `tairix_spirv::TEXEL_OFFSETS`, -8 to 7, which the validator holds a
    constant one to: on the V3D in `tmuoff`, and on the software device too,
    so an offset Vulkan leaves undefined answers alike on both.
15. **A storage write is packed as its image's declared format**, in the
    shader, exactly as the software device encodes it. A write to an image
    declaring no format is refused, and the V3D states no format written
    without one.
16. **A lookup's writes choose its threads.** A program whose lookup queues
    more writes than a thread's share of the TMU's input queue — four on four
    threads — runs on two, whose share of eight holds every lookup the
    compiler emits. Configuration words are read from the stream by
    `wrtmuc`: a record's texture state with the words returned, a record's
    sampler state with the per-pixel mask, the width of a return and the
    bound sampler's texel coordinates, or those flags alone for a texel's
    access, and a constant third. Admission wants the second of every lookup:
    unasked, the TMU answers a quad's covered lanes alone, and the rest would
    hold what another context left. It wants a texel written as the words its
    format takes too, which the pipeline's layout says (`Layout::stores`): of
    fewer, the TMU would take what it was given last.

17. **A move is a side read, a side written and a texel's size.**
    `lib/shaders`' `texels` set is 45 programs, each reading a row, a 2D
    level's layers or a 3D level's slices and writing one, its texels as
    one of the five unsigned integer formats. A row is a texel buffer's
    raster texels: a buffer's region, a 1D image's level — laid out as a
    texel buffer is — or the one texel a clear's source repeats, staged in
    the arena, so a clear is a copy from it. A source is fetched through a
    binding naming no format; a target is written as its format, so a
    stencil read with its depth lands in a buffer as the byte its format
    holds, and a 32-bit one keeps the bits a push word names, the other
    plane's of a depth or stencil written alone.
18. **A row past a texel buffer's state is moved in pieces.** A row's
    state holds 2<sup>28</sup> − 1 texels from a base on 64 bytes; a region
    whose buffer rows lie further apart is cut into whole slices, else rows
    of a slice, each piece a dispatch from a base of its own, so no state
    reaches past the region it moves.
19. **A four-sample image moves over its doubled levels**, where decision 7
    places each sample: a copy's region or a clear's level is moved as the
    texels twice as wide and tall that hold its samples.
20. **The V3D states what the compiler and the TMU serve.** Every format the
    TMU reads is sampled; filtered where Mesa's `v3dv` table filters its type
    — a depth's read and compared types both — never an integer, a 32-bit
    float or a depth; read and written by texel and through storage texel
    buffers, naming its format or none, where the compiler writes its storage
    format; read through uniform texel buffers but for sRGB and a shared
    exponent, as `v3dv` reads a buffer; what is drawn into is GP9.8 decision
    18's. Images take 4096 texels an axis and 2048 layers, as `v3dv` states
    the 4.2's; texel buffers 2<sup>28</sup> − 1 texels, the state's; a storage
    image an allocation; samplers are biased up to 14 levels as `v3dv` states.
    Its family transfers depth and stencil planes, which the moves reach.
21. **A clear's texel is `lib/gpu`'s.** `ClearValue::texel` encodes a value
    as a copy of its plane holds it, the software device's own encoding, so
    a clear writes the texel the software device writes. The V3D's own
    depth-stencil texel holds its depth above its stencil's byte, rounded
    as `lib/gpu` rounds every unsigned normalised value, a half up.
22. **The model's TMU reaches a narrow texel's bytes alone**, as the TMU
    writes it through a byte mask and reads whole lines of mapped pages: a
    texel buffer ending mid-word is reached to its last texel, and no
    neighbour of a texel written is rewritten.
23. **The Pi's run holds what a run can see.** A copy reads and writes a
    level through one state, so a tiling misread alike both ways is
    invisible; what shows is a level sized or strided apart from where the
    TMU reaches it, which leaves a neighbour's texels. `gpucheck`'s image work
    therefore copies through images whose levels fall in every tiling —
    linear tiles one utile tall and taller, both micro-tile widths, UIF, UIF
    with the XOR swizzle and with its columns padded, rows — each level of
    each layer its own texels, cleared and copied in part between them and
    read back whole (`tests/integration/v3d_check` holds its shapes to every
    tiling `layout` lays out). Each format the device samples is fetched,
    holding its texture type and swizzle to the software device's decode: a
    channel of fixed point read as its own code — within the half steps
    either side of it, in the sRGB domain for sRGB, and the format's range
    (`Format::read_bounds`) — since Vulkan states no rounding of the
    conversion and lavapipe reads 61/255 a place from the correctly rounded
    quotient and sRGB 221 a sixth of a percent from the transfer; every
    other channel to the bit. A depth is a code of as many bits as its texel
    holds, to 24, so every device holds it as one code; `Depth24PlusStencil8`'s,
    of the device's own bits, which no buffer copies into, is cleared into a
    layer a texel and copied into place, and read within a step of the 24
    bits it keeps at least either side, as a device may keep either code
    beside a float it is given. Each depth is compared at every texel with a
    reference just below what it may read as and one just above, which every
    conforming device passes — its comparisons held as its reads are;
    filtered samples hold the filter to decision 24; the corpus's lookups —
    gathers, samples at a level, comparisons, queries, storage and texel
    pointers — run as a family needing no four-sample image, which is a
    family of its own. A device's agreement names each step and family it
    was not held to, so a run shows on its face what it checked.
24. **A filter's weights are stated.** A device states the bits of a texel
    and of a level its filter's weights are taken to
    (`Limits::sub_texel_precision_bits`, `mipmap_precision_bits`, Vulkan's
    `subTexelPrecisionBits` and `mipmapPrecisionBits`): from Vulkan's floor
    of four, which a description below is refused for, to a word's 32. The
    V3D states Mesa's eight and eight, Venus the host's, and the software
    device the bits its `f32` coordinates keep across its widest image and
    its deepest level. A filtered sample is held to the software device's
    within a step of each weight across the texels and levels it weighs, and
    a step of its format.
25. **A depth is read through the colour type of its bits.** The 4.2's
    depth types read a depth as its bits at the top of 24 over 2<sup>24</sup>
    — a 16-bit 59102 as 59102 / 65536, `0x3f66de00` — so a 16-bit code past
    half reads nearer the code below and a shader copying a depth loses it.
    A view's sampled and texel states read `Depth16Unorm` as `R16` and
    `Depth32Float` as `R32F`, which read every code as its own; a sample or
    gather comparing a reference names a record of its own
    (`RecordKind::Compared`), the view's depth type, and admission takes a
    reference exactly where a lookup's state compares, the TMU comparing
    through no other. `Depth24PlusStencil8` has no colour twin and reads
    through `Depth24X8`, its 24 bits over 2<sup>24</sup> within the step
    decision 23 holds it to. The TMU compares a reference with a depth as
    the depth type reads it too: a 16-bit 59102 compared with `0x3f66de66`,
    just under the half code below its own depth, answers 0. So the compiler
    gives the TMU each reference held to its format's range and carried into
    that reading (`texture::Reference`): multiplied by what all ones reads
    as, 1 − 2<sup>-16</sup> or 1 − 2<sup>-24</sup>, then held to nought and
    that; a float depth's is given as it is. The three words are the view's
    (`ViewField::ReferenceScale`, `ReferenceFloor`, `ReferenceCeiling`), so
    one program serves every depth format. A reference equal to any code's
    depth then meets that code exactly, at every code of both widths, and a
    comparison answers as against the depth as its format defines it. The
    model reads and compares through the depth types so — the 24-bit one by
    the 16-bit one's rule — and faults on a fixed-point depth's reference
    outside `0..=1`, which a program holds there itself; GP9.7.6's run holds
    both.

On the Pi 4 `gpucheck`'s image work agrees with the software device: every
tiling, every format sampled, every depth compared, the filtered samples and
the corpus's lookups.

The layouts are read from Mesa's `v3dv` (MIT), whose slices the TMU agrees
with, and `layout`'s tests hold the driver to vectors Mesa's own functions
computed; the texture types, swizzles and the two states' fields are read
from it too, and GP9.7.2's tests hold the packing to Mesa's own packer. A
lookup's protocol is read from Mesa's compiler. GP9.7.6's run on the Pi holds
each to the TMU as far as decision 23 lets a run see it.

**GP9.8 — drawing.** The V3D serves render pipelines and their passes through
`lib/gpu`, each pass a frame its binner bins and its renderer renders, or a few.
Its settled decisions:

1. **A pass is one frame, rendered where its area lies**, but where its draws'
   tests must be kept apart (decision 8). A frame is its targets' extent; its
   draws are binned once and rendered in order over the supertiles its area
   meets, each tile loaded from every target the pass keeps, drawn and stored
   whole. The tile buffer's form of each format it renders holds the format's
   every value, so a tile's pixels outside the area are stored as they were
   loaded. Of a pass's several frames only the first clears, each after it
   loading what the last stored, and only the last averages.
2. **A program fetches its vertices.** An attribute is loaded through the TMU
   as a storage buffer's words are, from the element its lane names, held to
   the last its buffer holds whole: a lane past it loads from a line of zeros
   the GPU only reads, so the attribute decodes to zeros with a missing alpha
   of one. An element no wider than its channels' alignment promises is loaded
   as the words holding its first and last byte, and shifted. The 4.2's own
   fetch bounds an index in a way Mesa's reading leaves open, and this one is
   exact. The hardware is given the one attribute it must have (Broadcom's
   GFXH-930), which no program reads.
3. **A program numbers its vertices and instances.** The hardware counts both
   from nought, and the stream carries what each is added to, so both wrap in
   32 bits as every device's do. The hardware's own count of vertices and
   indices is 24 bits: `Limits::max_draw_index` states the largest index a
   draw reads and one less than the most vertices a draw of no indices makes,
   refused past it at submission, or for a record as the draw runs. An index
   in a buffer past it names some other vertex, held to its buffers as any is.
   A draw's indices are counted in 31 bits, more than any buffer of the V3D's
   holds: a record of more loses its context.
4. **The hardware is given no index past its buffer**: a Pi 4 reads no nought
   there, whatever size the index buffer's packet carries. Only a record can
   name one (§1.2), and the CPU reads every record (decision 15), so one
   running past its buffer is drawn from a list of its own: the indices held
   of it, then noughts. A primitive of two noughts has two corners alike and
   covers nothing, so one nought serves every topology but points, and a count
   however wild costs no more than the buffer it names. The list is copied as
   the pass is written, into blocks its context keeps (GP9.11 decision 3), each
   no smaller than those before it together and charged as it is made, and the
   watchdog ends the copy as it ends the pass's writing. A record within
   its buffer, as an honest one is, costs a comparison. The model counts an
   index read past its buffer as a rule broken.
5. **Three programs, compiled in turn by a pipeline's one worker.** The
   fragment stage's is first and names the components of its inputs it reads,
   in order; the vertex stage's writes those alone; and the coordinate
   stage's, which the binner runs, is the vertex stage with every output but
   its position and point size dropped. `lib/shaderir` drops an output and all
   that only it needs (`Shader::keep_outputs`). A pipeline with no fragment
   stage runs a pinned one that writes nothing, compiled for it as its own
   would be. The draw that averages samples (decision 12) is the driver's own,
   compiled once with the texel moves and laid after them in each context's
   carve.
6. **A fragment loads its varyings as it starts**, each component once in the
   order its program names them, since the hardware hands them out in turn:
   interpolated with the pixel centre's W, or the centroid's, or without one,
   or the first vertex's. A point's place on its square is two more the
   hardware makes, ahead of them, its row counted up from the square's lower
   edge, so the program takes that from one.
7. **A quad computes together where a derivative asks.** A program taking a
   derivative, a sample's implicit level or a level's query runs its loads,
   samples and branches for its quads' helper lanes too, by the TMU's per-quad
   mask and the branch's quad vote, so each derivative subtracts values its
   own quad computed; a store, atomic or image write is made by covered lanes
   alone, a helper reading nought back, from an atomic load too. A program
   taking none runs no helper. Every derivative is the hardware's, taken per
   row and column. A sample's implicit level, its bias, its anisotropic
   footprint and a level's query are the TMU's; one given derivatives takes
   its level from them isotropically, whatever its sampler. What a footprint
   covers is one rule (`tairix_gpu::addressing::Footprint`): an anisotropic
   sample averages as many places along its longer side as it is times as long
   as its shorter, up to its sampler's and to the texels it covers, each at
   the level that share of the side covers a texel of. The software device
   averages by it too, and a level's query answers the level a sample reads,
   held to the view's levels.
8. **Depth and stencil are tested where the seam says.** A program that cannot
   change a sample's fate — no discard, no written depth, sample mask or
   coverage from alpha, no store — or that declares early tests leaves both to
   the hardware, which makes them before it runs; so does one that only narrows
   its coverage where the tests change nothing held. Any other writes its depth
   to the tile buffer itself, its own or the rasteriser's, once its coverage is
   final, which makes both tests then; so does one reading its coverage as an
   input where a pixel holds four samples, since the tests would narrow what it
   reads. One declaring early tests writes the tile buffer its colours alone
   and discards them alone. A fragment must write something of the tile, so one
   that leaves its depth to the hardware with no colour to write, as a depth
   pass's does, gives the first target a pixel the hardware masks whole, of a
   value that costs no instruction. **What a stage tested first stores shows
   when its tests were made**, and a Pi 4 does not always make them first:
   while depths a program wrote are on their way, it runs the first five quads
   of a draw in a tile before it tests them, their colours and depths alone
   held to the tests after. Nothing says it waits for those of the tile before.
   So a draw whose stage declares early tests and tells when they were made,
   where any of them may drop or write something, shares no frame with one
   whose program writes its depth: the pass begins another, its depths settled
   and loaded again. A pass that does not mix the two, as few do, stays one
   frame.
9. **The early depth buffer hides only what the tests would drop.** It holds a
   bound on each quad's depths, the farthest of a frame going nearer or the
   nearest of one going farther, and drops ahead of shading what lies past it.
   The frame goes the way of its first draw to use it whose comparison goes
   one. A draw uses it where its depth is tested before its program runs, by a
   comparison passing at most the depth held and those to one side of it, where
   no stencil held would change for a sample it hides, and only while no draw
   has moved depths the other way. A draw going neither way — `Equal`, `Never`
   — may be hidden by it but never gives it depths, which would be a failing
   fragment's. A depth pass fills it for the colour drawn over what it laid. It
   is off for a frame without depth and for one loading depth of odd size or
   four 16-bit samples (Broadcom's GFXH-1918).
10. **Coverage is the software device's.** Coverage from alpha is its count of
    lowest samples, a written sample mask narrows it, and the pipeline's mask
    is the hardware's, each made before any test the program makes. The 4.2's
    four samples lie at the standard places.
11. **Colour goes to the tile buffer as its target holds it**: half floats for
    a normalised format or one of halves, words for a 32-bit or integer one,
    each channel the pipeline does not write masked in the hardware. The first
    kind alone are the formats stated blended, and a factor reading the alpha
    of a target that has none reads one. A target whose texels the tile holds
    more finely is held within their range — an sRGB or ten-bit one's halves
    from nought to one, an eleven-bit float's from nought up — by a clamp a
    Pi 4 makes of what a fragment writes, *before* any blend: what a blend
    leaves past the range stays past it, and nothing leans on where. So **the
    tile buffer blends only where that is right**: a target held as its texels
    are, by any blend; a normalised one held as halves by those that never
    leave nought to one, which a rule says of each equation exactly; and one of
    unsigned floats by those that take nothing away, light added to light among
    them, the seam leaving a device to hold a channel below nought there before
    a blend or after (`ColourForm::blends_by_tile`). A target keeping no alpha
    is left the source's, which nothing reads. **Elsewhere the fragment program
    blends**:
    it reads back every sample of each such target, once the fragments before
    it are done with the pixel and before it writes anything, and writes what
    its equations leave, which the clamp then holds. Its record asks for one
    primitive to a batch, so none holds two fragments of one pixel, and all
    that needs no colour held is computed before the first read, from which
    threads sharing a pixel wait for one another. The hardware's one blend
    constant is held from nought to one where a normalised target it blends
    reads it, and a float target reading it beside is then the program's.
12. **The tile buffer clears and resolves whole supertiles**, which the
    renderer is given whole. Where the pass's area is every pixel of the
    supertiles it meets, a target is cleared in the tile buffer, by a clear of
    every buffer, as Mesa's drivers clear, and its samples averaged as the
    tile is stored. Elsewhere a clear is made first by the texel moves, over
    the area's rectangle, and the target loaded; and a resolve is a second
    frame, a pinned program fetching and averaging each pixel's samples into
    the resolved image within the area. One aspect of a depth-stencil pair is
    always cleared so, the tile buffer clearing both or neither (Broadcom's
    GFXH-1461). A clear's colour in the tile buffer is `ClearValue::held`,
    what `lib/gpu`'s own texel of it reads as, so it stores that texel.
13. **A pass's memory is its context's.** Its lists, each draw's streams, push
    constants, state records and shader record lie in memory the GPU only reads;
    the binner's tile state and lists in memory it writes. Both are kept for the
    context's next pass, in blocks each frame has to itself until it is rendered
    (GP9.11 decision 3). What the most one frame has taken is assured the
    context: `Hardware::run_bytes` is told the context and answers what a job's
    passes need past that, so a submission past the limit is refused with
    nothing changed, and the engine takes what it makes out of the job's own
    charge (`Job::keep`), which has back what is not made after all. What is
    assured is cut once 128 frames together have needed no more than a quarter
    of it, or a frame alone is refused memory, and only while no other job of
    the context is charged against it (`Job::alone`), to no less than the job
    that runs may need yet, nor, for a refusal, than a binner in hand has been
    given: the program could take that room, and the binner then be refused
    beside what it has.
14. **The binner's memory grows as it asks.** A frame starts with every tile's
    first block; each time it asks, the engine gives it a block as large as all
    it has, charged as it is made, or as near that as there is memory for. A
    block stays for the next frame that asks: the binner asks before it is
    wholly out, so what it was given is no measure of what it took. One the
    context's limit or the machine refuses, its frame the oldest in hand, none
    behind it to take from and nothing left that can make way (GP9.11 decision
    3), resets the GPU, which waits on it, and loses the context as out of
    memory.
15. **A record is read before its pass runs.** An indirect draw's records are
    read by the CPU once the jobs before are cleaned; one whose draw the V3D
    does not make loses the context as a fault. Records numbering their
    vertices and instances alike share vertex and coordinate streams, and the
    draw has one fragment stream.
16. **State is packed once.** A pipeline's fixed-function packets are packed
    as it is made and appended where a draw changes pipeline; a draw appends
    the viewport, scissor, reference and blend constant that differ from the
    draw before. The clip window is the pixels whose centres the viewport
    holds, within the scissor, so a viewport's edge between a pixel's samples
    takes the whole pixel or none of it.
17. **A stage is admitted by what its pipeline gives it.** Beside decision 7
    of GP9.3: a vertex stage reads only the rows the hardware fills and writes
    every row of its output on every path, since the VPM's memory holds what
    another context's vertices left; a fragment stage reads the payload its
    record asks for, takes exactly its varyings on every path, each constant
    only once the hardware has landed it, and writes the tile buffer after a
    last thread switch of its own alone, whole, each target once in order, as
    its pipeline states them: that switch waits for the fragments before it to
    be done with its pixels, without which Mesa says a tile's read hangs the
    GPU, and a program started past it makes none. It sets its lanes' coverage
    only to nought or to a value the walk proves within the coverage as it
    stands: a lane covering what the hardware gave it nothing of would show what
    another context's fragments left there. One whose pipeline has it blend reads those targets
    back first, as stated, and from then on takes nothing from one lane to
    another, branches on nothing and hands the TMU nothing: a lane beside no
    fragment may have read a pixel another context left there.
18. **The V3D states** four colour targets, 64 components between stages, 16
    attributes and buffers, viewports of 4096 pixels, points to 512 and lines
    to 32 pixels wide, fragment stores, records naming a first instance, 65535
    records a draw, and samplers anisotropic to 16. It states no store from a
    vertex stage, which runs once for each tile its primitives meet, no two
    sources, logic operation, depth clamp or sampling per sample, which the
    4.2 lacks or Mesa makes by reading the tile buffer back.
19. **The models are the software device's stages.** The GPU model reads the
    lists and records from memory, runs vertex batches and fragment quads on the
    QPU model, and covers, tests and blends with `lib/raster`, so a picture it
    leaves is the software device's wherever both are exact. Where a Pi 4 may
    run a quad before it tests it, the model always does. It faults on a packet
    out of place, state a draw reads that no packet stated, a vertex put
    otherwise than its viewport puts it, a tile buffer read or stored holding
    what a tile before left there, one blending past the range its clamp holds a
    fragment to, a tile loaded or stored where no level lies, a frame whose
    early depth would cull what the test passes, and memory reached past its
    use.
20. **What selection leaves twice, or for nothing, is not run.** Blocks a
    structured construct alone kept apart are joined; a write every path makes
    another over before it is read is dropped, and a copy of one value is read
    where it was copied from; what then has no reader is dropped. Registers
    prefer what they copy, and a result takes what its operand leaves. The
    schedule fills a branch's delay slots and a thread switch's from the words
    before them, ends a thread in its last three, and loads a varying a word.
21. **What the GPU fetches ahead lies in memory it reaches**: the QPU a word
    past a stream and an instruction past a program, the list executor 256
    bytes past a list. Each part of a carve leaves room for what is fetched
    past it, and both models fault where it is not there, as the MMU would.

What the drawing packets, the shader record, the VPM, the payload, the tile
buffer's writes and the errata mean is read from Mesa's `v3dv` and `v3d`
(MIT), and the binner's asking for memory from the GPL-2.0+ `v3d` driver.

**GP9.9 — 16-bit numbers.** The V3D computes with halves and 16-bit integers,
keeps them in buffers and push constants, and passes them between stages. Its
settled decisions:

1. **A 16-bit scalar is its word's low half, the high half clear**, as the IR
   holds it, so what reads a word whole reads the number.
2. **A half is computed as the single it is and rounded once**, to the nearest,
   a tie to even. What adds, compares, multiplies or converts one reads it where
   it lies, through its operand's unpack. A sum, a difference, a product or an
   integer made a half is rounded by the ALU that computes it, whose pack writes
   half a word: over an operand that ends there, or over nought where the other
   ALU can set it. A single holds twice a half's bits and two more, so rounding
   that is rounding once. Any other result is rounded by `vfpack`.
3. **A 16-bit integer is computed in its whole word**, its high half cleared
   only for what reads the word whole. Two signed ones are ordered at their
   words' tops, and a product is `smul24`'s, which reads no rtop.
4. **Division is by way of singles**, a word's too. A 16-bit quotient is one
   product by a reciprocal taken 2<sup>-19</sup> over, whose whole part is the
   quotient; a word's is two by one taken 2<sup>-20</sup> short, neither past
   the truth, and one correction. Both are exact wherever the SFU's estimate
   lies within 2<sup>-12</sup> of the truth.
5. **Memory is reached two bytes at a time**, by the TMU's own access of 16
   bits: a load leaves the word's high half clear and a store writes its low
   half. A push constant is the half of its word in the stream.
6. **Between stages a half goes as its single**, which the hardware
   interpolates, and is rounded in the fragment stage; a 16-bit integer goes as
   its word. A colour target takes a half's single and an integer's word, a
   signed one's sign carried up it.
7. **Admission lets a half be written into a register or an accumulator alone**,
   with no flag beside it, and counts it as writing none of a word nothing else
   wrote.
8. **What only the Pi tells**: how a pack rounds and that it leaves its word's
   other half; an unpack in each operation that takes one; a two-byte load's
   high half and a two-byte store's neighbours; and `smul24` reading no rtop.
   Mesa's `v3dv` states 16-bit arithmetic from the 7.1 on alone, so nothing
   vouches for the 4.2's but a run.

**GP9.10 — subgroups.** The lanes of a batch are a subgroup, and a program of
any stage has them elect, vote, broadcast, cast ballots and fold together. Its
settled decisions:

1. **Lanes meet by a rotation.** The 4.2 computes across a batch only by the
   multiply ALU's move of an accumulator so many lanes up, and by `r5rep`, which
   gives every lane the first's. What no order changes is folded in four steps,
   each lane taking in as many as it has from one, two, four, then eight below,
   or, of one word alone, in two of three times as many, since a rotation waits
   on what it rotates (decision 4). A scan is the four, but that a lane with
   none so far below is done. A sum or a product of floats takes each lane in
   its turn, as the IR has it, and a scan of one shows every lane each in turn,
   of which it takes those up to its own. A `NaN` in a minimum or maximum is met
   as the identity, and the first lane's answer given to all, since zeros of
   either sign would leave each its own.
2. **A lane takes part where it runs and has multisample flags.** The hardware
   starts a lane for each invocation, vertex and quad's pixel it has, and the
   rest have none; nor has a fragment's helper. One taking no part is written
   over with what changes no answer before another reads it, and a helper
   answers nought.
3. **A subgroup is one workgroup's**, so a program computing across lanes keeps
   its workgroups apart, each in batches of its own, and any other packs them as
   it did. A lane's place in its subgroup is its place in its batch or, where
   workgroups share one, its invocation's index.
4. **What crosses the lanes lives in accumulators** from where it is written to
   where it is last read: it is given them before the rest are placed, and no
   spill code falls inside. It is rotated no sooner than two words after it was
   written, whichever ALU or signal did and in whichever block: an instruction
   writes its lanes four a clock, and a Pi 4 rotates the last of them as they
   were into the first a word after.
5. **Admission lets nothing cross the lanes but the program's own.** What a lane
   never started holds may be another context's, so a rotation, a spread and the
   first lane of a flag are admitted only of what every path is proved to have
   made in every lane, or to have written over in each whose flags say it was
   given nothing. Those flags tell of the lanes' coverage until it is narrowed: the
   TMU answers the lanes covering something as it is asked, so one discarded since
   holds what it last held for another. The compiler therefore chooses by them
   before it narrows. None is where workgroups share a batch, or once a lane has
   read the tile; and once the tile is reached at all nothing goes by the coverage,
   which a depth written there narrows unsaid. No ALU writes `r5` by its own name,
   which gives each quad's others what its first lane holds.
6. **A device is held to its own width.** What a subgroup answers depends on how
   many it holds, so `gpucheck` runs its reference as wide as each GPU. Which
   vertices or fragments one holds is the device's choice, so a picture asks
   only what is so whichever they are.
7. **What only the Pi tells**: that a lane never started has no multisample flag
   and one started has, in a dispatch and in a vertex stage; that an ALU's write
   lands in it all the same; that `flafirst` answers one in the first lane of a
   flag and in no other; how far a rotation goes, and which way; that the add
   operation beside one reads its own lanes; that every lane of what was written
   two words before is rotated as written; and that `r5rep` spreads the first
   lane's to all sixteen. Mesa's `v3dv` states these operations from the 7.1 on
   alone, so nothing vouches for the 4.2's but the tests Idein runs on the board
   (`py-videocore6`, MIT; `qmkl6`, BSD-3-Clause) and a run.

**GP9.11 — jobs side by side.** The V3D's binner, renderer and compute
dispatcher are queues of their own. A frame is written and binned while those
before it are drawn: the next of its submission and, past a submission's last,
the first of its context's next (`engine::lane`). Up to eight frames of three
jobs are in hand, since the frame an application shows ends with a copy of its
picture, which would otherwise take the one place behind it. What it holds to:

1. **Only one context's work is on the GPU.** The MMU walks one table, so
   nothing of another context's starts until the GPU is idle and its caches
   are cleaned. A reset stops every queue and loses that one context alone.
   `lib/gpu` hands over a further job only of the context running, and only
   while no other context's comes before it (`Depth::of_one_context`); the
   swapchain hands its image out again once the frame drawn into it is queued to
   be copied out, as with one frame under way none is queued behind another.
2. **Independence is proved, never assumed.** A command sees everything the
   commands before it wrote, and the seam has no barrier to say less. A frame
   is written and binned early only where its records, its indices, its
   attributes and what its coordinate stages' bindings reach meet nothing the
   frame rendering writes: its attachments, its resolves and what its fragment
   stages may store. What the next frame's fragments read is no bar, as its
   own rendering waits for the one before. `lib/gpu` judges it, as it judges
   whatever meets, keeping what a bind set's vertex stage reaches apart from
   what its fragment stage does. A frame with other work before it — a copy, a
   dispatch, a clear made by the texel moves — waits.
3. **Each frame keeps its memory until it has rendered**: its lists, its
   streams, its index lists and all its binner was given. What a context keeps
   for its passes is pools of blocks (`kept::Kept`), each a frame's own from
   when it is written and free once it has rendered. What the most one frame
   takes is charged as GP9.8 decision 13 charges it, but that what no submission
   was charged for, its index lists and what its binner asks, is of the
   context's limit first (`Job::keep_beyond`), and the lists' is needed no
   longer than it is in hand. Every block past that only lets frames lie beside
   each other, so it is asked of the limit as something the context can do
   without (`Job::spare`) and refuses the program nothing. It goes once the
   limit needs its room, the GPU rests, the machine is short of memory, which
   the pressure band says (`Platform::scarce`), or the kernel refuses the
   context any; and one no frame of 128 has taken goes too. Letting a carve of
   the current domain go stops a running GPU's traffic (GP9.6 decision 12), so a
   context's blocks are given back only while none of its work runs.

   **Writing ahead never costs a context its work.** A frame refused memory
   beside others is written once the oldest of them is rendered, and one refused
   it alone once what can go has made way: what its context keeps or is assured
   past what the job needs, what programs have let go and contexts gone, and
   then, each time the kernel refuses it again, what one more of the others can
   do without. A binner refused it waits likewise; once its frame is the oldest
   in hand, those written behind it are taken back, what they had serves it, and
   they are written again after, and what lies in no domain the GPU reaches
   makes way. A context short of memory so draws one frame at a time as before.
   Only a binner the kernel itself has no more for is worse off for what lies
   beside its frame, by the memory the GPU only reads of those behind it, which
   cannot be let go under it.
4. **A start loses nothing a running program wrote.** It flushes the L2T, which
   writes every dirty line back before it drops it; what the TMU's combiner
   still holds reaches the L2T after. So a frame whose draws store or spill
   overlaps like any other, barred by what it shares alone. What ends work lets
   the combiner go before its clean, or the last words written stay behind.
5. **Each queue is answered by its own interrupt**, two in one read among them,
   and an ask for memory is the binner's. The clocks work while any queue does.
   A hang report names which queues ran, its counters zeroed only on an idle
   GPU.
6. **The writer attends to the GPU.** One thread writes the lists and answers
   the interrupt, and a frame of 1,800 draws takes it 12 ms, so it looks at the
   GPU between draws and between the pieces of an index list it copies: a queue
   that ends meanwhile is given its next work then, not when the list is done. A
   client copying into or out of memory the engine also reaches lets it in
   between pieces.
7. **A submission ends as its own last frame has rendered**, whatever of the
   next is binned, and its deadline counts from when the one before it was
   answered. What the running context lets go wants an idle GPU, so while any
   waits none of its submissions starts beside the last, and what was let go by
   the time that ends goes before the next; another's goes meanwhile. A frame
   that cannot be written loses its context once those in hand have ended or
   been reset, and nothing behind it starts.
8. **The GPU model finds a wrong overlap whatever order it runs in.** A test
   picks which queue runs next, or a seed does. The model records the lines each
   piece of work reads and writes, and a breach is two alive together, or the
   CPU and one, reaching a line either writes. Each queue's threads have indices
   of their own, so frames sharing a pipeline's scratch are no breach. Passes
   drawn back to back leave the software device's pictures in every order, and a
   count shows that frames did overlap.

**Why across submissions.** Timed on a Pi 4 over 1280×720 scenes, two
submissions at a time, each way against the same work one queue at a time. The
game's frame (GP7's: 1,809 draws, 163,000 triangles) takes 13 % less time with
the next submission binned beside the last one's rendering where every clock is
at its most, 20 % less with the CPUs at 600 MHz, and no less with overlap kept
inside a submission. Many small triangles take 19 to 25 % less, a
few large ones nothing, being all rendering. Writing a frame ahead without
binning it spares nothing. A binning and a rendering each run slower beside the
other, sharing the QPUs, and still end sooner; the pictures were alike however
they overlapped.

**What may follow**, held to the same measure: a dispatch beside a frame, each
dispatch writing a stream of its own as each draw does.

**On a Pi 4** `gpucheck` agrees with the software device with frames overlapped,
submissions of several heavy passes back to back among its work and stages that
spill beside each other. A thread's index is its own whichever queue started it,
and binning and rendering share the VPM in halves, as the GPL-2.0+ `v3d` driver
and Mesa's `v3dv` (MIT) have it.

**GP9.13 — vectors in one access.** One general access of the TMU moves up to four
words of a lane, and wraps at the end of the 16-byte block it starts in (Mesa's
vectorizer states it). A matrix read of a uniform buffer is four accesses, where
one for each scalar would be sixteen. Its settled decisions (`compile::runs`,
`compile::memory`):

1. **A run ends within one block.** Words are joined only where the compiler
   knows, from their pointer's steps, that one block holds them for every lane: a
   step of some stride leaves known what the stride and a block have in common.
   On a Pi 4 words joined without that rule drew the game's vertices elsewhere.
   The GPU model wraps as the hardware does.
2. **A load is held to its buffer by its first word.** A storage buffer may end at
   any word, so each word a run brings past its first is cleared in the lanes
   whose buffer ends before it. A uniform buffer's size is a multiple of a block,
   so its runs are held whole or not at all.
3. **A store writes its run whole or nothing.** Where its buffer ends partway
   into a block, the words of a run that end cuts are then stored one by one, in
   code every lane branches past for a buffer that ends where a block does.
4. **A place the compiler knows is checked by whoever writes the stream**, which
   gives the zeros' address where the buffer does not hold the bytes
   (`Uniform::Within`). No instruction checks it.
5. **A vertex's words are joined as its pipeline's strides and offsets lie**, which
   is where they do for a buffer bound at a block's start. The program holds
   both ways of fetching them, and each draw says which its buffers allow
   (`Uniform::BoundOnBlocks`).
6. **Two halves are a word** where the compiler knows their offset a multiple of
   four.

On a Pi 4 matrix products over a uniform buffer take 37 % less time so, a kernel
of 16-bit vectors 23 %, and frames of small triangles, whose vertices read their
attributes so, 10 to 13 %. `gpucheck`'s corpus moves runs of words from every place
in a block, and has a vertex and a fragment stage that spill.

**GP9.14 — the clocks a working GPU needs.** The V3D runs at 500 MHz while it
works, which its own cycle counter shows on a Pi 4. Its way to memory runs at
the core clock, which the display engine's driver keeps at what the screen
takes, as little as 200 MHz at 1080p where the part runs at 500. The image's
`tairix-gpu` overlay links the V3D's node to that clock after its own, and the
driver holds both at their most from an idle GPU's first work until it rests
(`rt::RtClocks`), by the user's ruling that the GPU have the part's full speed:
the clock's controller runs it at the highest any holder asks
(`docs/src/drivers/clock.md`), so an idle desktop's power is untouched. A node
linking no second clock is served as it is. What divides the core clock for a
bus of its own divides it by the most it may be raised to, the I2C controllers
among them.

On a Pi 4 at 1080p, the core clock at 200 MHz against 500: the game's frame
takes 89.5 ms against 78.4, many small triangles 65 against 54, a few large ones
376 against 321, and a 1280×720 picture's copy 25.9 against 23.2. The CPUs' own
way to memory runs at that clock too, so they hold it up themselves while they
work (`plans/CPUFREQ.md`).

**GP9.15 — whole pictures copied out by the tile buffer.** A copy between an
image and a buffer was a dispatch moving a texel a lane (GP9.7.5): 23 ms for a
1280×720 picture on a Pi 4, nearly a third of the game's own drawing, and a
presented frame ends with one. Its settled decisions (`pictures`):

1. **A frame of no draws a layer.** Each tile is loaded from the image in its
   tiling and stored to the buffer in rows, its texels as the unsigned integers
   of their size, which the tile buffer keeps bit for bit.
2. **Only what tiles hold whole.** A tile is stored whole, so a region starts at
   a supertile's corner; it may end anywhere, as the frame ends there too. Its
   format is all its texel holds — a stencil beside a depth is not — and its
   image has two dimensions. A copy's other regions are moves, in the order it
   names them.
3. **It is a frame like a pass's**: written into the memory its context keeps,
   binned beside what draws its picture, and what comes after is begun beside
   it. What reads the buffer it lands in to shade its vertices waits, by the
   judgement that holds a pass's frames apart (`Commands::shades_beside`).

**On a Pi 4** `gpucheck` agrees with the software device, every picture it reads
back copied out so, a region at a tile's corner among them. The copy alone is
timed by GP9.17's run, whose frames wait on little else.

**GP9.16 — whole pictures copied in, across and cleared by the tile buffer.** A
picture is copied out in 3.0 ms on a Pi 4 (1920×1080, GP9.15), stored alone in 1.7;
the dispatches that move a texel a lane took 47 ms to copy one in, 54 across and 44
to clear, since the TMU writes general words so slowly. So each of them is a frame
for each layer too. Its settled decisions (`pictures`):

1. **In**: each tile is loaded from the buffer's rows, as a buffer's own copies
   already are, and stored to the image in its tiling. **Across**: loaded from one
   image's tiling and stored to the other's, where the region has one origin in
   both, since a tiled image is moved no part of a tile. **Cleared**: nothing
   loaded, every tile cleared to the texel and stored.
2. **GP9.15's rule decides which**: whole tiles, a format that is all its texel
   holds, an image of two dimensions; and as a tile is stored whole, what lands in
   an image ends at a supertile's edge or its level's. The dispatch keeps the rest,
   and the two leave the same bytes, held to each other on the GPU model.
3. **What is drawn beside one is judged as beside a copy out**
   (`Commands::shades_beside`): vertices read from anywhere the image lies wait for
   it, and fragments, rendered after it, do not. So the pass that samples a texture
   is binned while that is copied in.
4. **The texture formatting unit is not used.** It moves only whole levels, and the
   tile buffer already moves a picture at 5.5 GB/s, about what a Pi 4's memory
   gives; it would be a second engine to bring up, wait on and reset for nothing
   gained.

**On a Pi 4** `gpucheck` agrees with the software device, pictures copied in, across
and cleared so among its work. What each takes there is still to be timed, by GP9.19.

**GP9.17 — a presented picture written where the desktop reads it.** A frame
copied into the context's own memory has then to be read into the window's by
the driver's CPU, which maps that memory uncached, since the V3D does not snoop:
a Pi 4 shows whole 1080p frames so every 48 ms, however little there is to draw.
Its settled decisions:

1. **The copy out lands in the window's frame.** `Context::map_client` makes a
   shared region of the client's memory of its context, on a device stating a
   memory type for it (`MemoryProperties::CLIENT`), and a buffer over the
   window's frames is what the swapchain copies its image into. No other
   context's domain holds it, and the driver maps none of it. A device that maps
   no such region — the software device, Venus — keeps the copy it has.
2. **It is transferred, never drawn in.** A buffer over it is a copy's source or
   destination alone, so nothing the GPU fetches from it is another process's to
   change under it. It is charged to the context as an allocation is.
3. **The kernel owns the mapping** (`dma_region_map`, `kernel/core::sharedreg`).
   A shared region is mapped into a translated device beside every process that
   maps it, each holding it by a reference: its frames return to the allocator
   only once every one has let go, a device once its unit confirms it. Frames
   the unit cannot name are refused and the client copies; the V3D's MMU names
   the whole of a Pi 4's memory once it has stated its width. What a hung GPU
   could not be confirmed to have lost is asked again once it is reset.
4. **It stays cached memory to the CPUs**, which the session composes from and
   its client may read. It is cleaned before a device that snoops no cache is
   given it, and settled from then on by a call naming the bytes (`shm_sync`),
   the kernel's to carry out and bounded: no process is given cache maintenance
   of its own. Whole cache lines are settled, so no process writes a window's
   frames while the device does.

**On a Pi 4** `gpucheck` agrees, pictures written into its own memory among its work.
A 1080p frame written in place took 30 ms to show against 48 for one the driver's CPU
copied; the copy itself is 3 ms of that, and the rest went as GP9.18 landed.

**GP9.18 — a promoted window's frame scanned as it lies.** What is left between
the GPU's copy and the screen is the session's: a promoted window laid into the
buffer the display scans, 16 ms of every core of a Pi 4 for a 1080p frame, beside
which the GPU's next copy takes 15 where it takes 3 alone. So a frame misses one
refresh in two. The HVS cannot scan the window's own frame instead: it has
no translation unit, so it reads contiguous memory below 1 GiB alone, and
nothing would take back what it was pointed at. So the client is lent what it
can scan:

1. **The display's driver still allocates every buffer its hardware reads**
   (`plans/FIX-DISPLAY-ACCELERATION.md` decision 1). A window promoted is offered
   frames (`WindowEvent::FramesOffered`), and as its client asks for them
   (`WindowRequest::TakeFrames`) the session has the driver make a set of three for
   that window alone (`AcceleratedDisplay::lend_frames`) and lends each to the
   client, which maps them into its context as it does its own (GP9.17).
   They are zeroed as they are allocated and never scanned for anything else, so
   a client neither reads what the desktop drew nor writes where it draws. A
   driver with no memory for them, and a client that asks for none, leave the
   window presented as it is now; only a client that asked is offered them again.
2. **Nothing trusted is drawn in a frame a client was lent.** What must cover a
   promoted window — a prompt, the lock screen, a menu — is a layer over it or
   the desktop's own frame, in memory no client holds, and is on screen before
   the lent frames are let go. A client changing a frame it has presented alters
   its own picture and no other.
3. **One set is out at a time, and nobody passes it on.** Told it has the set no
   more, the client
   draws into its own frames again and gives it up, and the kernel frees it
   once the client's GPU context, the session and the display's driver have each
   let go, each confirmed. A client may keep it: so the driver counts the set until
   its memory has returned, whoever holds it (`shm_lives`), lends no other
   meanwhile, and budgets it apart from what the desktop's own next mode needs. A
   region is granted on terms (`ShareTerms`): lent, its holder maps it nowhere and
   passes it on for a device alone, and one passed for a device is passed on no
   further, so the client's GPU driver maps it into its device and no helper of the
   client's holds a set past its end. The most a client gains by keeping one is
   that the next window promoted is laid by the CPU, and by giving each back and
   asking for more, one set made a second.
4. **The compositor judges what it promotes, as it does now, and tells the
   display to read no alpha.** A layer the session states opaque
   (`AccelLayer`) is scanned with its alpha taken as full, so a translucent
   pixel in a frame no CPU looked at shows as an opaque one and nothing beneath
   it is ever owed. The client claims nothing.
5. **The desktop reads a lent frame where it lies.** It is cached memory to the CPUs
   (GD12), settled as one of them first reads what was presented in it, so
   composing from it costs what composing from the client's own does: the window
   keeps its set while others lie over it, while a blur or a recording reads it, and
   while the engine refuses it a layer. The loan ends as the window leaves the
   display: hidden, or beneath another that has the screen to itself. It ends as well
   as the screen goes dark, when the display lets go of nothing it reads and a client
   drawing in its frames would wait on it. The window's newest picture is then copied
   out of the set, off the desktop's loop and with nothing waiting for it, so that
   the memory can be lent again.
6. **A lent frame is named only while it is lent**, as the frames after the
   window's own, whose region it keeps. The window is told as they are taken back
   (`FramesTaken`), and a present naming a frame of a set taken back is refused as
   one naming no frame of the window is, its client's own frames then lacking all of
   the picture. A lent frame is handed back to its client only once the display
   reads it no more, by the answer to the present that hands it over.

**On a Pi 4** `gpucheck --present` keeps the display's own pace at 1080p: 523 of 526
frames were scanned where they were drawn, 17.0 ms apart, where the lay's took 28.

**GP9.19 — a GPU timed by the image it runs.** What a Pi 4's GPU takes over a copy
or a lay was read from images built for one measurement. `gpucheck --time` reads it
from the image the board runs, so one build is compared with another by running
both. Its settled decisions (`tairix_gpucheck::time`):

1. **What the desktop and a presented frame ask of a GPU, at a screen's size**: a
   picture copied out, in and across and cleared, the desktop's translucent lay, a
   picture drawn over another, memory filled and copied, and the least work there
   is. A device is timed at what it states it runs, and the rest is named.
2. **A round is as many as last 50 ms**, in one submission but for the least work,
   which is waited for each time. The rounds that find how many are left out, since
   the clocks may still be rising, and the middle of five is told, so a round
   something else ran through moves nothing.
3. **No time is wrong.** It judges none, keeps none and compares none; only a
   refusal fails it. Each is recorded (`44006`), so a run is read from a board's
   serial line.

Each job is held on the software device to what it says it does, and the V3D's model
runs them all. The MG3 vertical runs the command itself on a Venus GPU, and passes
only where it tells a time for every job.

**GP9.20 — shorter programs.** A scene's shading on the 4.2 is bound by how many
instructions its fragments run: eight QPUs at 500 MHz work out some twelve thousand
million lanes a second, and a pass whose programs are cut by a tenth is drawn in a
tenth less. Its settled decisions (`docs/src/drivers/v3d.md`, *The compiler*):

1. **What a constant decides is settled in the shared front end.** One module
   serves many pipelines by specialization, and what each leaves out must cost it
   nothing on any back end, so `lib/shaderir` settles it as it lowers.
2. **Passes are between selection and allocation, each of one thing.** Selection
   reads an IR instruction by itself and knows nothing of its neighbours; copies
   read through, work done twice, flags, choices and halves each have a pass over
   the machine code it leaves, held on random runs to giving away what it was
   given. What a shader's own flow and memory ask of them is worked out once,
   before any.
3. **A run is ordered while every value has a place of its own.** Registers given
   over the order of the source tie what has nothing to do with each other
   together. Order is by what most waits on first, until as many values are held
   as the threads share registers for, and by what lets go of them past that. The
   scheduler after allocation still pairs and fills.
4. **A program is as short as its registers allow, and threads are worth little
   beyond that.** What a thread waits for of the TMU the others fill. Daymark's
   rocks, timed on a Pi 4 at two threads, took 56 ms where their instructions alone
   are 47 to 62, so two all but fill it, and four are worth a sixteenth. A program
   that outgrows four threads' registers reads its uniforms again before anything
   else gives way; then it is tried at four with its lookups asked for apart, and at
   two with them together, and the sooner done of the two is taken. What then must
   spill has none of the passes that lengthen values' lives.
5. **A lookup is asked for what is read.** The words nothing reads are not
   returned, and where the module says a half will do, two come to a register.
   Lookups that want nothing of one another are issued together, so one switch of
   threads waits for them all.
6. **The SFU's reciprocal and root are taken as they are**, but where an integer's
   quotient must be exact. Vulkan's bounds for what is made of them allow it,
   Mesa's compiler for the same hardware does it, and `gpucheck`'s corpus holds the
   board to it. Refined, each took four instructions more.
7. **A condition pays where whole batches agree.** An `if` takes about six
   instructions, so a few are worth skipping only where sixteen lanes beside one
   another seldom differ: Daymark's are where a count of the quads that ran says so.
8. **A variable is read as what it was last given**, by the lanes it was given for
   and for as long as they are the ones running: nothing else says so of a shader
   that gathers a sum in one, as most front ends write them, and its copies in and
   out were a quarter of it.
9. **A discarded fragment runs on, covering nothing**, as one beside a primitive does.
   Waiting for the end instead had all after it made for some lanes alone: a cut-out
   of one lookup takes 25 instructions where it took 31. It waits still before a loop
   every lane goes round together, which a batch discarded whole has no vote to leave.
10. **Measured and left out**: packing operations as registers are chosen, always two
    threads, several orders tried, reading a copy of a variable as the variable,
    and work alike in every lane done once a draw. Each made the programs of the
    three sets longer, or shorter by less than it cost to compile.

The desktop's passes went from 14,069 instructions to 12,248, which the skips they
gained are in, and WinterSun's from 1,683 to 1,434. A shader holding forty words
over thirty loads takes 544, nothing spilled, where it took 1,135.

## 4. GP6 — presentation

A rendered surface is presented through the **one** existing display path: a
window, composed or laid on the compositor's accelerated layer seam
(`plans/FIX-DISPLAY-ACCELERATION.md`), and promoted to the screen alone when it
covers it (`plans/COMPOSITOR-WORK.md` Stage J, the fullscreen `plans/WINTERSUN.md`
P3 asked for). The swapchain is a renderer's view of that path: acquire, render,
present, and the flip that shows the frame reported back.

The division is worth stating because the two are easy to conflate: **the layer
path places and blends finished pictures; `lib/gpu` computes the pictures.** A
game's cost is not in placing images — terrain is a depth-tested perspective
mesh under a per-pixel weighted material blend, lighting is an accumulation
pass, weather is thousands of sprites — none of which a stack of hardware
planes expresses. Using the layer
path for that would mean composing a scene from hundreds of planes no hardware
has.

What a frame costs between the renderer and the screen:

| | cost |
|---|---|
| a served device's pixels into the app | the device writes them into the window's frame itself where it reaches it (GP9.17), else its driver copies them there (GP6.2) |
| the app's frame to the screen, promoted | laid straight from the app's frame into the buffer the display scans, on every engine (GP6.4) |
| when the frame was shown | the flip's moment and the frame's fate, per present (GP6.1) |

Apps keep their own frames (`plans/FIX-DISPLAY-ACCELERATION.md` decision 1):
the desktop reads them where they lie as it composes, and where the window is
promoted they are laid straight into display memory instead (User ruling,
2026-11-24). A device drawing straight into the buffer the display scans is
not reached on any engine TAIRiX drives: virtio-gpu's host renderer reaches no
guest memory without a host `udmabuf`, and scanning a host blob out
(`SET_SCANOUT_BLOB`) needs a GL display no vertical can hold to a picture
(`plans/FIX-DISPLAY-ACCELERATION.md` decision 2); on the Pi it is GP9.18's for a
window, and the desktop's own pixels are not a GPU's to compute (GD11).

### 4.1 GP6.1 — the flip's moment and each frame's fate

- **The display service times what it shows.** A present answered `Shown` is
  timed when the driver's call returned; a queued one when its latch was taken
  from the driver's events — the interrupt that ended the frame — or when its
  deadline abandoned it. `PresentReply` and `DisplayEvent::Presented` carry the
  moment (`at_ns`, monotonic), and a latch the presenter's port could not take
  is posted later with the moment it happened, not the one it was delivered
  at. `RemoteDisplay::on_screen` is the newest present known shown, with its
  moment.
- **A window present carries a serial.** `WindowRequest::Present` names one the
  client chose, nonzero and strictly above the window's last; another is
  refused, changing nothing. `tairix_window::WindowClient` numbers its presents
  and answers each serial.
- **The session finishes every present it accepted with one
  `WindowEvent::FramePresented { window_id, serial, at_ns, shown }`** naming
  it or a later serial of the window:
  - when the display took the desktop frame carrying its pixels — the reply's
    moment for a shown frame, the latch's for a queued one — `shown` saying
    whether the window's pixels are in that frame (`Compositor::on_display`);
  - when the desktop frame its latch belonged to changed nothing on screen, at
    that moment or, behind a frame queued on the same configuration, at that
    frame's latch, `shown` saying whether the window's pixels are on screen as
    they stand;
  - when the display could not take that frame yet, with the next it takes;
  - when that frame could reach no display, unseen, at that moment;
  - when a resize or a released region dropped it, or the latch refused it,
    before the session showed it, unseen, at once — a refused frame still
    tried again, so the window's pixels catch up.
  `shown` is read when the frame is handed, so a queued frame answers for
  what it showed.
  A window closed first is told nothing, and each window is told its fates in
  serial order. A run folds to the newest — a later serial answers for every
  one before it — in the session's hold-back and in the client's reader, so a
  client behind costs one event, not one a frame.
- **Rate and phase.** A flipping display (the HVS) reports the flip; one that
  shows synchronously (virtio-gpu, the framebuffers) the moment the device
  answered the present, which is the rate with no phase
  (`plans/FIX-DESKTOP-SPEEDUP.md` E.5). Either way a client paced by its fates
  draws one frame a display frame, and none the screen does not show.

### 4.2 GP6.2 — transfers into a client's own memory

- **`Device::attach` registers memory of the caller's own** for transfers: a
  shared region, or for a device in the caller's own process any buffer. A
  served device's driver maps the region's grant (`GpuOp::Attach`): at most
  `MAX_CLIENT_ATTACHMENTS` at once and `GPU_ATTACHED_MAX` bytes in all, each a
  containment bound on what one client makes its server map — the whole of
  each grant, whatever extent it names. `GpuOp::Detach` and the client's exit
  let them go; a refused attach keeps nothing mapped.
- **`Allocation::read_into` and `write_from`** move host-visible memory into
  and out of an attachment with one copy, made by whoever maps both — the
  driver for a served device (`GpuOp::ReadInto`, `GpuOp::WriteFrom`), the
  process itself otherwise. Every range is checked against the allocation and
  the attachment and refused past either, never clamped.
- **The served `Read` and `Write` lend the client's region** to the backend, so
  a read is one copy in the driver and one out of the region, not three.
- A frame of a served device that maps no client's memory (GP9.17) reaches the
  app's window with one copy in the driver: the device copies the image into
  host-visible memory, the driver that into the window's frame.

### 4.3 GP6.3 — the swapchain

- **`tairix_window::swapchain::Swapchain`: a window whose frames a `lib/gpu`
  device draws.** It owns the image the renderer draws — the window's size, in
  `Bgra8Unorm` or `Rgba8Unorm` after the window's format, a colour attachment,
  sampled, a transfer source and destination, and storage where the format takes
  it — and the window's frame region, mapped into the context where the device
  reaches it (GP9.17), else attached to the device beside a host-visible staging
  buffer of two frames' room. The objects belong to the renderer's context and
  are charged to its limit.
- **Acquire, render, present.** `acquire` hands out the image, and whether it
  holds nothing drawn yet, when the present
  mode allows and the session can read no longer the frame it would be filled
  into. One image is enough for two frames: the next is drawn into it after the
  copy of the last out of it, on the one queue. `Fifo` is the vsync flip: one
  frame is on its way to the screen and one is drawn behind it, each presented
  once the last has been shown, so every frame is shown and a device has work
  while the last is filled and flipped. `Mailbox` has one under way and asks
  only that the session has a frame to give: a renderer faster than the display
  has its intermediate frames shown to nobody, for the least latency.
  `present(queue, damage)` copies the rows the frame lacks — the damage, and
  what changed since it was last filled — from the image into the frame or the
  staging buffer on the renderer's queue, after the work queued before it.
- **Which frame is free.** A present's answer hands over the frame after it. The
  frame after that one is taken ahead of the next present only once the newest
  presented is on screen (`FramePresented`, `shown`): the session then reads
  that one alone. With one set aside unseen, the next frame waits.
- **No wait on the device runs on the loop.** The app's worker
  (`tairix_rt::work::Worker`, the one deferral mechanism) owns the region: it
  waits on the copy's fence and settles the rows, or reads them in from the
  staging buffer. The loop presents the frame once the worker answers, and a
  frame the worker could not fill is presented by nobody and drawn again whole.
  A machine granting no worker fills each frame where `present` asks, and
  `present` then presents it and says so, nothing being left to wake the loop.
- **One pane.** The window's lifecycle is `WindowPane`'s — a hidden window, a
  frame the session still reads, a region the session released and the app
  re-attaches — and a pane's frame is filled either by an encode from a
  surface, as every window is, or by the device: reserved, filled, then
  committed.
- **Resize** has the worker make the image, region and any staging buffer of the
  new size beside those the window has, and let the old ones go once `service`
  has told the session of the new. One size is made at a time, always the last
  asked for; one outrun while it was made is shown all the same, `interim`, so a
  window follows a drag at the pace its device can make frames and only the last
  size moves it (`WindowHost::window_reframed`). A **release** and a
  **re-attach** go through the same worker.
- **`FramePresented`** advances the pacing and gives the renderer the flip's
  moment; a lost context or device leaves the window standing and the
  swapchain refusing, to be made again.

### 4.4 GP6.4 — promotion in one copy, on every engine

- **A promoted window is laid straight from its client's frame into the buffer
  the display scans.** On a layer engine that is the layer it is promoted to;
  on a display drawing its own frames — virtio-gpu, the framebuffers — it is
  the display's own frame, through `Presenter::present_drawn`, so such a
  display promotes too: its frame is the window alone, unscaled, unfaded and
  uncaptured, the pointer on the cursor plane or hidden
  (`Presentation::Promoted`). Each buffer catches up from the frame on what it
  missed while the other was shown, as a baked layer does.
- **The frame is the window's content**, as every window's is
  (`plans/FIX-DESKTOP-SPEEDUP.md` stage M): the compositor reads it where it
  lies, so nothing is owed to a copy. What a frame laid into the display's own
  frame showed is owed to the back buffer and recomposed once anything else can
  be seen. The client is held off the frame on show, so a promoted window draws
  one frame a desktop frame, whatever its present mode.
- **Opaque by what was written.** Each pixel is judged as it is laid
  (`ClientFrame::lay_judged_into`): one short of opaque ends the promotion that
  frame, which is composed instead — on a layer engine the frame carries the
  scene this once and the next is planned knowing the window is translucent.
- The session's `WINDOW_SIZED` witness names the path, `promoted` on
  virtio-gpu included.

### 4.5 GP6.5 — shown end to end

`gpucheck --present` opens a window, asks for full screen before it presents
anything, and draws a stated scene through the swapchain
(`tairix_gpucheck::Scene`): an opaque blue ground, a band of colours, a row of
checked tiles and the first tile copied to the far corner, recorded as a clear
and copies, so every device leaves the same bytes. It draws on the first served
GPU, else on a software device sized for the screen; presents `Fifo` until
`Escape` or a close; and fails unless every present it made was reported shown,
each on its own. `gpucheck_present_qemu_aarch64` launches it from a terminal on
a desktop whose only display is a virtio GPU, the pointer on its cursor plane:
the session's `WINDOW_SIZED` witness names the window full screen at the
scan-out's extent, `promoted`; the screen is the scene the host draws on the
software device, to the byte; and the check exits clean.

## 5. GP4 / GP8 — the two compile times

The same pipeline object, reached two ways.

**Build time (GP4) — the pinned set.** The OS's chrome (GD6, GP4) and the
game's passes (GP7) are first-party SPIR-V modules **built in Rust** by `plans/SHADER.md`'s builder,
emitted by an xtask, committed to the tree, and verified on drift — the pattern
`cargo xtask c-header --write` and `cargo xtask font-atlas` already establish.
The consequences are the point: the desktop carries no runtime compiler surface
at all, the modules are reviewable artefacts with pinned conformance cases, and
a change to a shader either produces identical output or fails the gate.
Authoring them in Rust rather than a shading language is also what keeps §1
intact — TAIRiX writes no third language.

**Run time (GP8) — untrusted admission.** A module supplied by an application
is decoded and validated in `plans/SHADER.md`'s sandbox, and only a validated
module becomes a `ShaderModule`. This is the path a third-party game uses and
the one the threat model in §0a is written against.

- **Source or module.** WGSL source is compiled in the program's own `wgsl`
  sandbox worker and admitted where it returns; SPIR-V a program supplies is
  decoded and admitted in that program. Either way the served device admits it
  again where it arrives (§2), and a hardware backend's lowering guards what
  its device does not (`plans/SHADER.md` SH6) when the pipeline is made.
- **`gpucheck --shader FILE`** is the first consumer: WGSL or SPIR-V told apart
  by the module's magic word, its compute entry point run over a storage
  buffer of a stated length on each served device and on the software device,
  the buffers compared, and a neighbouring context's memory — filled with a
  marker before the run — sought in every word it left. A refused module
  answers its refusal; a dispatch that overruns is answered as the loss it is,
  and the device then runs the next. The served runtime answers a wait as its
  context's loss wherever that loss came first, however late its loop looks,
  and the CPU waits on a submission its deadline twice over, since the
  deadline runs only once the device starts the work; a submission answered
  neither way in that time is a kernel the device never answered.
- **MG3's vertical** launches it on Venus with an honest kernel, one indexing
  past every kind of memory it can reach, one that never ends, and modules the
  validator refuses: the first agrees with the software device, the second
  reads only zeros and nothing of its neighbour, the third is lost while the
  device keeps serving, and the last are refused by name.

A consumer cannot tell the two apart at the seam, which is the property that
keeps this one API rather than two.

### 5.1 GP4 — the chrome's passes

GP4 pins the chrome GD6 left to the CPU: first the compositor's per-frame
chrome (GP4.1), then the furniture painter's draws (GP4.2); the game's passes
are GP7's (User ruling, 2026-11-20).

- **Compute passes, not fixed-function draws.** Every chrome pass reads the
  pixel it lays over, because the compositor rounds its over at the frame's
  ordered dither, which no fixed-function blend can. So each is a compute pass
  over the rectangle it lays, written with `lib/shaders`' kit as GD6's are.
- **One definition, two engines.** The rule a pass draws lives in
  `lib/raster`: the compositor draws through it, and the pass's conformance
  case holds the pass to it bit for bit on the software device. The window
  manager keeps only its policy — which windows cast at which level, the ease,
  the theme's reach and radii.
- **GP4.1's passes**, each over one rectangle of the frame, its rectangle and
  dither in its push:
  - `body`: one window's client pixels within their drawable extent, the
    backdrop plate past it on the client's rows, the four furniture strips,
    the client's rounded cut and the window's opacity, described in a
    storage buffer of words (more than portable push constants hold). A
    pixel is what
    `tairix_raster::Body` lays there, through `Pixel::laid_over`: a client
    pixel the cut leaves partly uncovered gives way to the furniture, and a
    source whose alpha is nought lays nothing on every row, the cut rows' per
    column path included.
  - `shadow`: one caster's drop shadow, `tairix_raster::drop_shadow` — the
    biweight kernel's running sum and the blurred corner notches each
    `DropShadow` builds, laid out once in a table buffer for as long as the
    theme and scale stand, and the caster's bounds and silhouette, its
    opacity and how far it has risen between the two levels in the push. A
    pixel is the general evaluation; the CPU's straight-edge and solid fast
    paths are proven equal to it. A level the lift gives no share is not
    evaluated, nor any pixel the silhouette covers.
  - `resample`: the desktop drawn at one size resampled into a window of the
    output, as `Surface::resample_window_into` filters it. The plans are
    `lib/raster`'s, computed on the CPU because they take 128-bit
    arithmetic, and handed to the pass as taps; a pair of identity plans is a
    copy, as on the CPU.
- **Thirty-two bits, by stated bounds.** The passes compute in 32-bit words
  so every backend, the V3D included, runs them unchanged. A corner radius of
  at most `MAX_PASS_RADIUS` keeps the supersampled distances' squares in a
  word, a caster's bounds within `MAX_PASS_COORDINATE` of the origin keep its
  offsets in one, and the resampler's taps sum to at most 1.25 in magnitude,
  which keeps both its accumulations below 2³¹. A layout past a bound is
  refused when it is described, never wrapped.
- **GP4.2's passes** are the furniture painter's primitives, each held to its
  `lib/raster` call bit for bit; a rectangle fill, a plain or faded picture and
  an overwrite are already GD6's `fill`, `over` and `copy`:
  - `plate`: a rounded rectangle laid over what is there (`fill_round_rect`)
    or replacing it (`set_round_rect`), square at a radius of nought.
  - `wash`: a straight colour, ramped from a top colour to a bottom one down
    its rows, washed over a rectangle at a weight per pixel taken from up to
    two planes, rounding once at the frame's dither: a vertical gradient
    (`fill_vertical_gradient`), a masked wash (`wash_region`) and a washed
    shape (`wash_polygon_subpixel`). A mask is a caller's function, so it
    reaches a device as the plane its caller fills.
  - `ring`: a ring washed solid or lit by the key light (`wash_ring`), and
    laid as a plate's rim (`frame_ring`); the bevel's normal length is an
    integer square root taken a bit pair at a time in 32-bit words.
  - `coverage`: a scan-converted shape's alpha a pixel, written to a plane,
    from the converter's own pieces of each row
    (`CoverageRows::pieces`): an edge's crossing of a row boundary takes
    64-bit products, so the CPU clips the edges to the rows and the pass walks
    each pixel's cells. A stroke is its quads (`stroke_quads`), each covered
    and laid in turn.
  - `mask`: an ink laid through a coverage plane at nearest (`cover_span`):
    a glyph, a tinted mask (`blit_tinted`), and a covered shape
    (`fill_polygon_subpixel`, `fill_polygon`).
  - `picture`: a picture laid cut to a rounded rectangle (`blit_rounded`) or
    toned toward grey and weakened (`blit_desaturated`).
  - A plane is one word a pixel, its value in the low byte, so no two
    invocations write one word. A shape's window is at most `MAX_PASS_SHAPE`
    pixels a side, a piece runs at most that far across its row, and a row
    holds at most `MAX_ROW_PIECES` pieces, which keep the walk's products and
    its summed cover in a signed word.

### 5.2 GP7 — the game's 3D view

WinterSun describes a frame once — its camera, meshes, grounds, light and
figures — and an engine draws the whole of it: the software one every machine
has, or this one on a device that states what it needs, chosen once by the
device the window is given (§8). Both take their constants and rules from one
place, and this one's picture is held to the software engine's within a stated
tolerance (`plans/WINTERSUN.md` §3).

1. **One pass, lit as it is shaded.** The software engine fills a geometry
   buffer, lights it and resolves its silhouettes in turn. Here a fragment is
   lit as it is shaded, the four samples a pixel holds resolve its silhouette,
   and the sky and the figures are drawn into the same pass. A model of the
   game's frame drawn in three passes over a stored geometry buffer took a
   Pi 4 59 ms at 1280×720, most of it storing pictures and reading them back.
2. **What a pass alone needs, it alone holds (GP7.1).** An image made
   `ImageUsage::TRANSIENT` is an attachment every pass clears and nothing else
   names (`docs/src/lib/gpu.md`), so no one can find it holding anything and
   its meaning is fixed with no store operation to state. The V3D clears one in
   its tiles whatever the pass's area, and stores it only where a later frame of
   the same pass reads it: one whose draws' tests are kept apart (GP9.8 decision
   8), and a resolve over part of a supertile (decision 12). It keeps its place
   in memory for those, unzeroed. Venus makes the host's a transient attachment,
   stored only between the rendering instances of one pass.
3. **A quad is drawn by the least program that draws it whole (GP7.2).** Ground
   of one material and no steep corner, ground of several, and ground that is
   steep or hangs, which reads its materials in the plane it most nearly faces,
   each have stages of their own, and none of them branches: a material too
   light to show takes no share of its pixel however it is read. What changes
   evenly over a triangle — how much ground a pixel spans, which picks the level
   a material is read at, and how far the mist and the fog close over it — is
   found at its corners. A tile is wrapped, and its level clamped, by its
   sampler, and the sun's gain is read from a table by the normal. On the V3D
   the three take 54, 128 and 146 instructions a fragment, at four threads.
4. **The device keeps what the next frame draws again (GP7.3).** A mesh is
   carried to its memory once, the first frame it is drawn, into a slab holding
   the meshes of its side; each names its vertices where its slab has them, its
   quads' indices are sorted by the stages that draw them, and a run of them
   takes one five-word record of an indirect draw. A slab's meshes stand about
   as far off as one another, so the slab with the nearest is drawn first and
   hides the most of what is behind it before that is shaded. A mesh the view
   has left is let go before memory is asked for, and its slot is another's once
   the frames that read it are drawn, so what one frame carries never waits for
   one under way. A frame hands over its figures, its records and what it is the
   first to draw, in one write. An emptied slab and a drawn frame's staging
   memory are kept for the next until a frame finds none: it is asked for once
   more after they are given back, and refused only then.
5. **No frame waits for what is made (GP7.3).** Each ground lies in its
   material's flat tone until its tiles are made, the coarsest level first, and
   a window keeps the frame it has until the images of another size are made:
   one worker makes both, lets go of the images a window has outgrown, and makes
   the engine before any of them (`gpu::desk`).
6. **The pictures are held to each other over squares (GP7.3).** Two engines put
   an edge on other samples and read a material at another level here and there,
   so an eight-pixel square's mean is what is compared: half of a picture's lie
   within one code of the software engine's, all but a hundredth within 4½ and
   all but a thousandth within 8 — 6 and 16 where the frame is stretched over a
   larger window — and none past 16, which is what a crest thinner than a pixel
   may leave: this engine draws it by the samples it covers, and the other by
   whichever pixel's middle it lies on (`likeness`). Every view, light, size and
   shortage the tests draw is held to it, and what the engine keeps from one
   frame to the next is held to what an engine that drew nothing before draws.
7. **Small draws share a record on the V3D (GP7.4).** Records of an indirect
   draw that number their vertices and instances alike take one shader record
   and a few words each, and are read from memory hundreds of bytes at a time.
8. **A window has one engine (GP7.5).** The client looks for a GPU and makes the
   engine on a worker while the realm is generated, and opens the window as a
   first-in, first-out swapchain, whose returned images pace its frames. A
   refusal — no memory, a lost device, a frame the session would not take —
   closes that window and opens one the software engine draws, stated on
   `stderr` and recorded (45 002); a machine with no GPU records nothing. The
   governor is told the longer of what the CPU and the device took over a frame.
9. **It draws on what a device has (GP7.2).** Depths are a surface's reciprocal
   held by singles, or by `Depth24PlusStencil8` where a device states no float
   depth, as Intel's Vulkan does not; every image but what the CPU writes lies in
   the memory the device reaches fastest, which the Venus driver states apart
   from what the CPU reaches (GP5.3), since the region that reaches it holds
   sixty-four megabytes on QEMU and two sizes of a window's images do not fit.
10. **Measured (GP7.6).** `wintersun --time` times the reference scene on every
    engine a machine has. On an i7-13700HX the software engine takes four cores
    22 ms a frame at 1280×720 and 44 at 1920×1080. Through the Venus back end on
    that PC's own Vulkan drivers, its Intel graphics take 3.3 ms a megapixel — 3
    and 7 ms a frame — and an RTX 3090 too little to tell from an empty
    submission; the CPU describes and hands over each frame in 0.7 ms.

### 5.3 GP12 — Daymark

`daymark.app` is the desktop's default wallpaper as a place: a headland with its
lighthouse over a cove, flown round for two minutes from one evening to the next,
every frame drawn as it is watched (`docs/src/userland/daymark.md`). It is there to
show what a Pi 4's GPU and four cores do between them, and to measure a board by.

1. **A frame is its moment's alone.** Where the eye is, the light, the sea and every
   bird are worked out of the second the journey is at and of nothing drawn before,
   so a moment is held, sought, timed and compared as it stands, and the journey
   comes round to where it began without a seam. What grading leaves of an earlier
   exposure is worked out, not remembered, and so is how far the eye has come since a
   frame before it: waves that pass a pixel by between two frames are told by how
   rough they leave the sea, as those too small for it are, and would else flicker.
2. **The cores work out what changes, the GPU what is seen.** Each frame's waves are
   summed by Fourier transforms of three squares of sea and its sky laid out, in
   bands over every core, and its blades, rocks and patches of land picked, while the
   GPU draws the frame before.
3. **One pass at four samples draws the scene**, nearest first, with the depths of
   what hides most laid ahead. Two squares of shadow before it and a mirrored scene,
   three eighths as large each way, are all it reads; its glow, the sun's shafts and
   its grading are over its own resolved light.
4. **What is not there costs nothing.** Night, near, varied ground and the mirror are
   switches of a pipeline, not branches, and a frame has the pipelines its moment
   wants.
5. **Nothing in it is a picture of itself.** The land, its rocks, its turf and its
   tower are made as the program starts, on every core, in a few seconds under a
   bar. Three surfaces alone are learnt from the wallpaper, as squares of one measure
   that tile (`cargo xtask surfaces`).
6. **Full size is the default, and *Upscaling* a choice.** Frames come as often as
   the GPU keeps up with at the window's size. Turned on, they are drawn smaller, to
   five eighths of each side at the least, as the display is to have a new one every
   turn, every other or every third, and at half only where nothing else fits; a
   journey held is drawn whole.
7. **It is measured as it is watched.** `--time` draws six stretches of the journey at
   1280×720 and 1920×1080 and tells how many came a second, what the middle one and
   the longest took the GPU, and what the cores took to work it out and to hand it
   over, each recorded (46 001 to 46 006), so a board's serial line says what its
   screen would.
8. **It goes on through what it is refused.** An image larger than the GPU has, or than
   there is memory for, leaves it drawing at the size it had; frames the desktop will
   not map, and a frame there is no memory for, are asked for again each second and as
   memory comes back; and a picture held still is drawn again where the last of it went
   to nobody. The swapchain tells all of it (`supplied`, `coming`, `unseen`,
   `refused`), so a program has only to answer.

**On a Pi 4**, before GP9.20 and the passes' own shortening, a frame at 1280×720 took
the GPU 84 ms by day and 125 past the rocks. By the GPU's model the shading of the
same two now takes about half and about a third of what it did.

## 6. Layering and what stays true

- `lib/gpu` depends only on `lib/*` (§17.4) and reaches a device through the
  existing display/driver IPC seam.
- It carries no board or SoC name (§2.20). Device specifics live in the driver
  leaf, which may know its hardware because that is its job; V3D's quirks belong
  in the V3D driver and nowhere above it.
- Drivers stay user-space and capability-bound (§4, §18.3).
- The software backend is never removed, on any target.
- The headless build (§17.3) is unaffected: nothing here is required to boot,
  log in, or run a text session.

## 7. GD — the desktop's 2D work

Where a desktop frame's pixel work runs: on the CPU (`lib/raster`, the
reference and the fallback on every target), on the display engine's planes
(`plans/FIX-DISPLAY-ACCELERATION.md`), or on a GPU through `lib/gpu`. The order
is binding, as `plans/FIX-DESKTOP-SPEEDUP.md`'s is: stop moving bytes nothing
shows; then let the display engine blend what it can blend without changing the
picture; then compute what remains on a GPU where one exists. Every item evolves
the layer seam or the compositor in place.

### 7.1 Where a frosted window's drag goes

A Switchboard-shaped window — 928 × 560, the frosted ground's 43 px blur,
rounded and casting — dragged 6 px a sample, sixty samples back and forth over
a wallpaper and an opaque window at 1920 × 1080, measured on the host through
the real compositor, one core, SSE2:

| per sample | composited | layered |
|---|---|---|
| time, median | 0.64 ms | 0.027 ms |
| time, mean | 0.74 ms | 0.15 ms |
| blurred, mean | 5 356 px | 5 356 px |
| blurred, the drag's first move | 135 364 px | 135 364 px |
| encoded, into the display's own frame | 543 914 px | 6 126 px |
| copied into the display's frame | 0 px | 0 px |

Laid on the engine, the window's own pixels move as a free layer over its
frost's layer (GD4), the engine blends the glass, and the base presents only
the strip the frost uncovered (GD1). The frost is laid from its field (GD8): a
sample inside the field blurs nothing, the first move blurs the field's margin
— about the border every sample blurred while the frost replicated at its
window's edges, 125 924 px — and 7 of the 60 samples blur at all. On the engine
the frost layer is the field itself, cropped (GD9): a sample inside the field
writes the frost's corners into display memory and nothing else, and the mean
is the samples that cross the margin, each rewriting the hidden frost buffer
from the field. The frame and the base are composed straight into the
display's own memory (GD2), so nothing is copied into it: sent from the
compositor's own frame instead, the composited drag copies 543 867 px a sample
and its median is 0.74 ms. The same window unblurred is a free layer alone and
a sample composites nothing.

### 7.2 What each engine can take

- **The Pi 4's HVS** places, crops, scales and blends planes as it scans out,
  writing no memory. It cannot blur. It blends wider than 8 bits a channel and
  has an output dither, `SCALER_DISPDITHER` at 0x14: per channel, five bits
  every eighth from bit 0, the mode in bits 1:0 (1 carries the rounding error
  along the line, 2 adds a ±½ LSB triangular noise restarted each frame, 3
  both) and the output's depth in bits 4:2 (0 RGB888, 1 RGB666, 2 RGB565, 3
  RGB555, 5 36-bit, 7 30-bit), as a Raspberry Pi engineer described it
  (Raspberry Pi forums, topic 324770). Undithered, its blend steps a smooth
  gradient into the plateaus `plans/FIX-DESKTOP-SPEEDUP.md` B.5 removed;
  dithered to RGB888 with mode 3 it matches the desktop's own, as `blendcheck`
  shows on a Pi 4 panel.
- **The Pi 4's V3D 4.2** is programmable, reached through GP2–GP4 and GP9. Its
  published peak — 8 QPUs × 4 lanes × 500 MHz — issues fewer integer operations
  than the four A72 cores' NEON units, 4 × 8 16-bit lanes × 1.5 GHz, so for the
  desktop's integer blend and box blur it offloads the CPU rather than outruns
  it.
- **The BCM2711's DMA4 engines** copy rectangles in 2D mode (BCM2711 ARM
  Peripherals, chapter 4) at no better bandwidth than a core: an offload, worth
  measuring only once GD1 and GD2 leave a copy worth moving.
- **Other display engines** — Intel's universal planes, AMD's DCN planes,
  NVIDIA's window channels — are layer engines of the same shape, each a
  `drivers/display` leaf stating its own `AccelCaps`, band-free blending
  included. Their 3D and compute engines are many times the CPU and are where
  GD6 pays; their copy engines are GD7's.

### 7.3 The items

**GD1 — the base presents only what it shows.** A composite layer — a
flattened one or a frost — is opaque across its whole rectangle, so the base
beneath it cannot be seen: a layered present names as the base's damage the
composed region less every composite layer's rectangle, and the display copies
only that. The back buffer still
holds the full composite, which is what the layer is baked from. A free layer
hides nothing, because its content may hold fully transparent pixels. The base
pixels left stale beneath a layer are composed again before they can show: a
layer that moves, joins the base or is given back marks where it lay.

**GD2 — the composite writes where the engine reads.** A flattened footprint is
written into the buffer its layer shows next by the pass that composes it; only
what that buffer missed while the other was shown is encoded from the back
buffer. The base is composed into the display's own back frame —
`Presenter::present_drawn` for a frame, `BaseFrame::Drawn` beneath layers — with
what that frame missed encoded from the back buffer, so the compositor's own
frame serves only a display with no frame of its own, which is remembered
rather than asked every frame. Both halves keep the back buffer as the one
source every frost and catch-up reads.
- **A frame is planned before it is composed.** The plan names every output
  pixel the frame encodes, which is what the display is handed to bring its
  frame up to date with; the composite then runs into whichever frame the
  display holds.
- **Nothing a composite layer covers is drawn into the base**, the catch-up
  included, since the base beneath it is never seen.
- **A frame no display drew is composed into the back buffer alone** and owed,
  so the next frame catches it up from there; the compositor's own frame,
  left behind, is brought level whole before it is next sent.

**GD3 — the engine states whether its blend bands.** `AccelCaps` states whether
the engine's blend of a translucent layer reaches the panel deeper than 8 bits
a channel or dithered — what the software path's per-pixel dither guarantees.
The compositor hands the engine translucency either way (§0 decision 10): a
window whose content is partially or wholly transparent but which reads no
backdrop rides a free layer, its content blended by the engine, a frosted
window's over its frost (GD4). A window-wide opacity stays flattened
everywhere: the one surface that carries one, the library popup's fade, is
frosted too. The statement is reported — the Switchboard's graphics facts,
`sysinfo`, `blendcheck` — and never claims more than the metal showed.
- **The metal comparison** is `blendcheck` (`userland/apps/blendcheck`), run
  from a text session. One screen, one grey ramp, three panes of dark glass:
  the production dithered blend, the same blend undithered (what banding looks
  like), and the engine blending the same glass as a layer of its own, with
  what the driver states printed beside it.
- **The HVS dithers its blend.** Each channel the engine starts has its dither
  set to RGB888 with mode 3 while the channel is stopped, never under a running
  one, which has been seen to lose the picture; the other channels' fields and
  HDMI1's mux in the same register are left alone. Undithered, the HVS's pane
  matched the undithered one; dithered, it matches the dithered one, so the HVS
  states band-free blending.

**GD4 — a frosted window as two planes.** A frosted window at full opacity is
its own pixels on a free layer above a frost layer: the composite of
everything beneath its rectangle with its frost applied, opaque. The frost
layer is a composite zone like a flattened footprint — its pixels are
composed to `Depth::Frost`, stopping at the window's frost — so zones never
overlap and a zone crossing a frosted window of the base takes its whole
window to the base. A move recomposes the frost where it lay and where it
lies, laid from its retained field (GD8); the window's pixels only move, and the
engine blends them over the frost, banded where the engine bands (§0
decision 10). A change of the window's own pixels re-bakes its free layer
alone, and a change beneath it its frost alone. A frosted window given one
layer, or refused its frost's buffers, is flattened — the refusal kept until
its rectangle changes — and the two planes cost a second pair of buffers the
size of its rectangle. A window's layers are had together or not at all, so its
pixels never go on a layer without their frost.

**GD8 — the frost is a function of what lies beneath it.** A frost samples the
backdrop past its window's rectangle, replicating only at the screen's edges,
and reads the layers beneath composed without frosts of their own: a frosted
window beneath contributes its pixels over what lies under it, unblurred. A
frost is then the same at a screen pixel wherever its window lies and whatever
any other frost does, so what is retained is the blur itself — a *field* over
the window's rectangle — and the shape-weighted mix is taken from it as the
frost is composed.
- **A move inside the field blurs nothing.** The frost is copied from the
  field and only its corners are mixed, over the layers composed beneath them;
  nothing else beneath the glass is composed. A window's first move gives its
  field a margin of the blur's radius about its rectangle — about the border
  one sample blurred before — and a move past that shifts the field in place
  and blurs the slab entered, so a drag pays one slab per margin crossed
  rather than its border every sample. A narrower margin would cost the same
  priming per line for less travel, and one held only ahead of the motion
  thrashes on a pointer's jitter.
- **A change beneath stales only its reach.** A change to the layers beneath
  a frost stales the field and recomposes the frost within the frost's reach of
  it, and nothing of any other window's frost. Recomputing one frost no longer
  drops the frosts above it.
- **An unretained frost is computed where it is drawn.** A window the ration
  leaves without a field is frosted where the frame recomposes it, its
  backdrop composed into the frost plane over the frost's reach.
- **At half resolution.** The blur is taken on cells two pixels square,
  anchored at the screen's top-left, blurred by half the radius and spread
  back bilinearly (`plans/FIX-DESKTOP-SPEEDUP.md` D.5), so a frost reads, and a
  change reaches into it, `2·⌊radius/2⌋ + 2` pixels. A field at the window
  radius costs two fifths of the full-resolution blur it replaced, and a
  margin slab a third to a half.
- **What it changes.** The edge of a frost now shows the backdrop past the
  window rather than its own edge replicated; under the dark theme's glass
  that differs by at most 9 levels, and only within the reach of the edge.
  Treating a frosted window beneath as unblurred differs by its blur's residue
  seen through two panes and blurred again — a few levels where any is visible.
  Against the full-resolution blur, on photographs, the window radius keeps
  98% of pixels within a level and is at most 12 off at the hardest edges; the
  chrome radius, 7, keeps two thirds within a level and is at most 26 off. A
  window translucent as a whole with no blur, which nothing in the desktop
  draws, retains nothing: a blur of radius zero is no longer the backdrop as
  composed, so it composes through the blend path.

**GD9 — a frost layer is its window's field, cropped.** On a layer engine, a
frost layer's buffers are the size of its window's field and hold it in
screen order — the blur, and at the window's corners the shape's mix over what
lies beneath them — and the engine shows the window's rectangle of it (a
layer's source crop, which `AccelLayer` already carries).
- **Baked from the field, not the frame.** Only the corners are composed in
  the back buffer; everything else is encoded from the field. A frosted
  window's own zone therefore lays its frost's corners alone, and no composite
  zone is encoded into the heap frame, which the base never presents there.
- **What a drag writes.** A move inside the field writes the corners it left
  and arrived at, and the base the strip it uncovered. A shift of the field
  past its margin moves the field's rectangle, which rewrites the buffer the
  engine is not showing, from the field. Wherever the field is blurred again,
  both buffers are written there.
- **A frost layer needs a retained field.** The frame settles the ration before
  it plans its layers and fits the field of every window it lays on a frost
  layer before it bakes one; a frosted window the ration leaves without a
  field, or whose field cannot be had, is flattened — the one layer of its
  footprint over what lies beneath it — until its rectangle changes.

**GD5 — the screen fade as a lone layer's opacity.** On an engine that states
`per_layer_opacity`, a fade is a stack of one layer shown at the reveal's opacity
over the engine's black: the base, holding every window and the pointer; a
promoted window the pointer draws nothing over; or a desktop the engine scales.
A multi-layer stack flattens into the base at the fade's first step, and every
step after it hands the engine an opacity and moves no pixel, where the software
reveal re-encodes the whole screen into display memory. The software reveal is
not dithered (`Pixel::dimmed`), so the engine's is no worse; the pointer fades
with it because a fade takes the pointer off the cursor plane into the frame.
- **The base carries an opacity.** `Base` is the base layer — its pixels, a
  `BaseFrame` copied in or drawn in place, and the opacity it is laid at — and a
  base with nothing new names the frame on screen again at the new opacity.
- **Frames hold one strength.** A layered stack is encoded at full strength and
  the software path at the reveal; the frames are encoded again, whole, only
  where the strength they hold changes, so a fade the engine stops taking is
  finished in software at its strength and nothing is dimmed twice.
- **Only an opaque base's refusal means no frames.** A drawn base the display
  refuses as unsupported without drawing it marks the display as holding no
  frame of its own only when the base was opaque; at an opacity, the refusal
  may be of the opacity, which ends the stack instead.

**GD10 — black as no layer.** A solid window holds no pixels, only a colour,
so covering the screen in it costs no memory and composes as one fill a row.
Where the topmost window is solid opaque black over the whole screen, unshaped,
undecorated, with nothing of the pointer drawn over it, the layered present
hands the engine no base and no layer: an empty stack shows the engine's own
background, opaque black, which is part of every engine's contract. It needs no
layer room, scaling or opacity, so it is taken on any engine, ahead of the fade
and the scaled desktop, whose black it equals.
- **Everything beneath is held.** Every layer is given back and the base's
  damage is held exactly as beneath a promoted window, and replayed when the
  black goes.
- **An unchanged stack presents once.** While a hidden-base stack — the black
  or a promoted window — stands unchanged at the same reveal, a frame whose only
  changes are beneath it presents nothing. A sink that has seen none of it, a
  new one or a display another presenter drew into, is owed it again
  (`owe_output`).
- **The pointer's plane stands.** On the HVS an empty stack is the pointer's
  plane alone over the channel's background, so a hardware pointer stays over
  the black; an output coming up while it stands is given it.

**GD12 — display memory the CPUs cache.** The Pi 4's display engine snoops no cache.
Its buffers mapped past the caches cost every store the desktop makes in one a trip
to memory: a 1080p frame laid so takes 16 ms of every core of a Pi 4, where one core
copies as much between memory it caches in 6.
- **How a carve is cached is its driver's to say** (`DmaCaching`, stated to
  `shm_create_dma`): `Coherent`, past every cache in every process, for what CPU and
  device pass to and fro in words; `Settled`, through them, for what a CPU draws a
  great deal in, as every display driver's buffers are (`RtDeviceMemory`). It holds
  for every process that maps the carve, so no two mappings of it disagree. On a
  device that snoops there is one kind, and settling is nothing.
- **Whoever draws settles, before the present that names it**, by a call that names
  the bytes (`shm_sync`): the presenter the rows of its own frame and its pointer's
  image, the compositor what it drew in each layer (`LayerPresenter::settle`), the
  driver what it writes itself. A settling refused shows nothing. Rows are settled
  whole: a row's bytes nobody wrote cost next to nothing, and a run of rows is one
  call. Settling the whole of a 1080p frame takes 0.43 ms.
- **A frame lent to a client is settled by whoever first reads it**, once a present,
  since its client's device draws there past the caches; one the display shows and no
  CPU reads is never settled (GP9.18).

Measured on a Pi 4 at 1080p, three programs loading beside it: all four cores draw a
frame into display memory in 9.1 ms where past the caches it took them 14.6, and one
core reads a frame back in 7.0 where it took 244.

**GD6 — the desktop's passes on a GPU.** The frost's passes — `frost_reduce`,
`frost_blur` along each axis, `frost_spread` and `frost_mix` — and the
compositor's dithered premultiplied `over`, `copy`, `fill` and channel-order
`encode` are the first members of the pinned set, in `lib/shaders`
(`plans/SHADER.md` SH3). They are compute passes, so they need neither GP3.4's
draws nor the rest of GP4, and land ahead of both (User ruling, 2026-11-10).
Each is `lib/raster`'s own integer arithmetic, so the tolerance its conformance
cases state is zero: run on the software device, the frost equals
`halved_reference` and, mixed back, `Surface::frost_halved_from`, the over
`blend_span`, and the encode `ChannelOrder::encode_run`, pixel for pixel. The
dither's biases and the rounding point are read from `lib/raster` as each module
is built. Where a GPU's natural arithmetic draws the frost faster and looks the
same, `lib/raster` adopts that definition rather than the GPU emulating the
CPU's (§0 decision 11), and the stated tolerance moves with it.

**GD7 — copy engines as `lib/gpu`'s transfer queue.** A device whose copy
engines move bytes beside its shader cores states them as a queue family of
their own that runs transfers alone, so the uploads and read-backs a consumer
queues there run beside its other families' work rather than behind it.
- **What a family runs is its capabilities' Vulkan meaning, on every
  device.** A family running transfers copies between buffers, fills and
  updates, and clears colour unless it is a copy engine. It copies a depth or
  stencil plane to or from a buffer, copies one between multisampled images,
  or clears one only where it states `DEPTH_STENCIL`: its engine draws,
  whether or not the device states its draws, and one that draws and
  transfers states it (`QueueFamily::clears_colour`,
  `QueueFamily::transfers_depth_stencil`). A copy engine starts a buffer's
  side of a copy with an image on a whole word, and every family keeps an
  image's side to its `Granularity`: blocks of a power of two texels along
  each axis — each offset whole blocks, each extent too or reaching the
  level's edge — or whole levels; any family but a copy engine copies single
  texels. The model refuses anything else before a backend sees it, so a
  consumer is refused alike by every device.
- **Venus states the host's copy engine.** The family running dispatches
  states `DEPTH_STENCIL` wherever it runs graphics work, drawing stated or
  not. Beside it, the host's first family running transfers and nothing else
  — no compute, graphics, video or protected work — is stated second, its
  queues within the rings the first leaves and its granularity the host's;
  where Vulkan's rules make no granularity of the host's, no copy engine is
  stated. Every buffer, and every image made for copies, is then made
  concurrent across the two, so what one family writes the other reads with
  no ownership transfer, and an image no copy reaches stays the first
  family's; each family has a command pool of its own, a job's command buffer
  its queue's; and the feedback slots hold every engine's jobs at once.
  lavapipe has no copy engine, so a host stating one — an NVIDIA host's
  family of two — is held only to the renderer's model in the tests: the
  x86_64 port maps no write-combining memory yet (`plans/FINISH-x86_64.md`
  F1), and such a host's memory maps no other way.
- **The software device states none.** Its one worker runs every engine's
  work, so a copy queued on a second family would wait behind the dispatch it
  was meant to run beside.
- **`gpucheck`** runs the transfers on every family stating them, each held to
  the software device's, and every other step on the first family running
  each command it records.
- **The BCM2711's DMA4 engines take none of the desktop's copies.** After GD1
  and GD2 a frame copies nothing into display memory, and what it still moves
  it changes: the session's decode clamps each channel to its alpha, a
  promoted window's lay judges each pixel's, and a composed row is encoded
  into the display's frame from the cache it was composed in. Where a plain
  copy remains — a view's picture into its layer, the cursor's image — it is
  small, and the engines are no faster than a core, which copies at
  2.2–2.8 GB/s (tinymembench, sbc-bench); not coherent with the cores' caches,
  they read memory a core just wrote only once it is cleaned to the point of
  coherency, a pass over the same bytes. They are a transfer family's on a
  device of the board's (GP9).

**GD11 — the desktop's pixels are the CPUs' and the planes'.** No compositing engine
is built on a GPU. One would draw GD6's passes as fragment stages into frames the
display scans, and what that costs was timed on a Pi 4 (`gpucheck --time`, GP9.19), the
board whose GPU TAIRiX drives itself:
- **What a GPU could win is already nobody's work.** A picture drawn over another
  takes it 7.3 ms at 1080p, 285 million pixels a second, and the four cores draw a whole
  desktop frame in 9.1 with three programs loading beside them (GD12). Only a change
  of the whole screen is large enough to tell the two apart, and those move no
  pixel: a fade is a layer's opacity (GD5) and a drag a plane's place (GD4, GD9).
- **What the desktop does draw is small, and a job is not.** The least job takes
  0.53 ms, in which the cores compose some 120,000 pixels: more than most frames
  change.
- **The windows' pixels lie in the wrong memory.** They are their clients', cached for
  the CPUs that drew them, so each would be settled or copied for the GPU to read.
- GD6's passes as they stand are dispatches, and one that lays a translucent surface
  over the screen takes 297 ms: a workgroup writes its pixels one lane at a time where
  the tile buffer stores a tile.

GD6's passes stay in the pinned set, held to `lib/raster` to the bit, and the question
is asked again of a GPU that draws a screen in about a millisecond.

## 8. Refused by name

- **OpenGL, OpenGL ES, or a GL-shaped compatibility layer**, for §0b.
- **Implementing Vulkan or WebGPU *conformantly* as a specification**, or
  claiming partial conformance under either name (§2.19). The object model is
  borrowed; the conformance claim is not made.
- **An external graphics crate, or Mesa in any form** (§1, §2.12).
- **A GPU-only code path with no software equivalent**, and any consumer branch
  of the form "if accelerated, draw it this way" (§17.3, §2.2). An engine
  chosen once by the device a session was given, as the display's layer engine
  is, is not such a branch: each engine draws the whole
  of one definition.
- **A private game or compositor back-channel to the device** (§17.3).
- **A second rasteriser or blend path.** The software backend's 3D stages —
  clipping, coverage, interpolation, depth, stencil, multisampling and
  blending — are `lib/raster`'s, evolved in place into the one software 3D
  pipeline (§1.3; §2.2).
- **Executing a shader module the validator did not admit**, in any mode,
  including a "trusted first-party" bypass. The pinned set is validated too — it
  is cheap and it keeps one path.
- **Clamping an out-of-range submission into range** instead of refusing it.
- **A hand-picked constant as a device capacity** (§24.1), or widening a
  validation bound to admit an oversize module (§24.4).

## 9. Charter amendments this work requires

Each needs sign-off before the item that depends on it; none is assumed.

1. **§16.4 — a new curated shared-library class.** If third-party applications
   reach the GPU (GP10), they must link an OS-provided GPU library
   *dynamically*, so one security update covers every consumer. §16.4's set is
   closed and lists no graphics-device class. Until GP10 the seam is statically
   linked by first-party consumers and no amendment is needed; GP10 cannot land
   without one, nor before a program can load a library at all (`plans/RUST.md`
   R2). **Blocks GP10.**
2. **A new capability gating GPU context creation. Signed off.** Against
   §5.2's three tests: it guards a class of resources rather than one object
   (all device-memory allocation, submission, and DMA-capable mapping); no
   existing capability expresses it — `CAP_SHM` grants shared memory, not
   device submission, and `CAP_DRV_LOAD` is the driver's, not the client's; and
   it arrives with its enforcement point and a live holder rather than ahead of
   them, which is GP11's driver endpoint and its first client. The software
   device needs none (decision 7). **Lands with GP11.**
3. **§3 map entries** for `lib/gpu`'s changed description and for
   `plans/SHADER.md`'s crates. Prose within a section; no gate implication.

## 10. Verification

- **GD1**: a frosted window dragged over a layered stack presents as the base's
  damage only what no flattened layer covers, counted on a mock engine; the
  engine's screen equals the software composite of the same scene after the
  window has crossed, left, and been given back its layer.
- **GD3**: the capability crosses the wire and is refused where malformed; a
  translucent window rides a free layer whatever the engine states, and the
  engine's screen then matches the software composite within one level. The
  HVS sets a channel's dither only while the channel is stopped, and leaves
  the other fields of its register as it found them.
- **GD4**: a frosted window is an opaque frost layer beneath a free layer of
  its own pixels; its drag bakes the frost again and only moves its pixels,
  blending none of them in software; its own change reaches its pixels and not
  its frost, a change beneath reaches its frost and not its pixels; given one
  layer it is flattened; a frost crossing a frosted base window takes its whole
  window to the base; every screen matches the software composite within one
  level.
- **GD8**: every frost equals a naive reference — the unfrosted composite
  beneath, blurred at half resolution with replication at the screen's edges
  and mixed at the shape's coverage — whether its field was retained, shifted,
  staled or never kept; a drag inside the field blurs no pixel and composes
  beneath the glass only its corners; a drag past it blurs only the slab
  entered; a change beneath
  recomposes only its reach and no other frost; the Switchboard-shaped drag of
  §7.1 is measured against GD4's.
- **GD9**: a drag inside the field writes the frost layer only at the corners
  it left and arrived at and composes nothing but the corners and the
  uncovered strip; a shift rewrites the hidden buffer; a change beneath reaches
  the frost layer where the field is blurred again; an unretained frosted
  window is flattened; no composite zone is encoded into the frame; the
  engine's screen matches the software composite within one level throughout.
- **GD2**: a frame drawn into a display's own memory shows what the same frame
  sent from the compositor's does, through frosts, the pointer, a fade, a
  refusal, a smaller desktop and a removal, and a base drawn beneath layers
  what one copied in does; a display drawn into is sent no frame; a display
  with no frame of its own is asked to draw once, and sent the whole output as
  it stands; a flattened layer's composed pixels are in the buffer it shows
  next before its bake; a base with nothing new draws and encodes nothing.
- **GD5**: a fade presents no pixel after its first step on an engine with
  per-layer opacity, and each step's screen matches the software reveal within
  one level.
- **GD6**: every committed pass is admitted and needs exactly the bindings and
  push words its pass states; each, run on the software device, equals the
  software path to the bit (`lib/shaders/tests/conformance.rs`); `cargo xtask
  shaders` fails `ci` on a module drifted from its source.
- **GD10**: a solid black cover presents an empty stack, gives every layer
  back and holds what changes beneath it, presenting nothing more until it goes
  or a sink is owed it; any other colour, a short or translucent cover, a
  window above it or a pointer drawn over it is not blank; a solid window
  composes what the general blend does and fills over everything beneath it;
  the display ABI carries an empty stack and the HVS shows it as the pointer
  over black, to an output coming up too.
- **GD12**: a carve says how it is cached and every process that maps it, its creator
  among them, caches it so, a settled one cleaned as it is made; every present of a
  presenter whose device goes past its caches, however its frame was drawn, shows
  that device the whole frame; a layer is settled where it was drawn and nowhere
  else, one settled short or not at all failing every layered test there is; a
  settling refused shows nothing and owes the frame.
- **GP1**: binds by discovery-match under `devmgr` on aarch64 `virt`, riscv64
  `virt` and x86_64 q35; resource create/transfer/flush/flip; flip completion
  parks on the interrupt; the display seam drives it end to end.
- **GP2**: a handle of another context or device is refused wherever it is
  named; a submission with one bad command is refused whole, names it, and
  changes no byte, signal or fence; a range past what it names is refused, not
  clamped; memory is reached from another context only once imported; limits
  fail closed after the attempt; a value is reached only once every signal up
  to it has landed; an overrun loses its own context alone, is ended though
  that context is gone, and is timed from when the job ahead of it ended; the
  submission path agrees with a byte-array reference under fuzzing.
- **GP11**: a client reaches only its own contexts; a caller without the
  capability is refused at dispatch; queued work per context is bounded; the
  watchdog's timer ends an overrun while every other context survives; a
  device not behind an IOMMU where the platform has one serves no context.
  - **GP11.1**: the software device's tests pass through the seam unchanged
    but where an overlap is now decided by placement and subresource, a view
    of another level or layer of an attachment's image admitted and an image
    placed over it refused; over the software backend and a test backend of
    another texel layout, what a binding reaches decides the same and an image
    is placed by each backend's own requirements; no object's making holds the
    device's lock.
  - **GP11.2**: a client names no context or object of another client however
    it forges an id; a refused request changes nothing; a waiting client wakes
    when its value lands, its context is lost or destroyed, or its timeout
    passes; a client's exit releases everything it held; every decoder is
    fuzzed and total; `Device::connect` runs the seam's tests against a
    served device and agrees with the software device on every one.
  - **GP11.3**: the kernel binds a GPU's channel for a translated node, and
    for an untranslated one where the firmware declares no unit; where it
    declares one — through a malformed table too — an untranslated or
    stranded node is refused, audited, with no endpoint and no grant left,
    while another device's channel on it binds as before. Live, the Venus
    vertical is served on `q35` with no unit and behind VT-d translating the
    GPU, and refused beside a virtio-iommu its PCI host bypasses, the
    device's 3D work still running.
- **GP3**: every seam method has a software implementation and a host test; a
  program compiled against the seam runs unchanged with no device present.
  - **GP3.1**: every format round-trips its texels; images, views and copies
    are refused past every bound; GP2's copy throughput is measured before and
    after the word memory.
  - **GP3.2**: a bind set of every kind is made whole and each of its checks
    refuses; a bind set holds its memory past every handle; a pipeline layout
    is what an entry point is agreed against, stage visibility included.
  - **GP3.3**: every admitted instruction and `GLSL.std.450` instruction a
    compute shader runs has an interpreter test, and a test fails if one is
    added to the allow-list without one; the lapping-loop CFG and an early return out of a loop
    reconverge; two contexts on one device, the second reading every undefined
    form after the first ran, read zero; one module run on one and on several
    cores gives the same bytes; an access past every resource kind, through a
    range shorter than its block and a view narrower than its image, reads zero
    and writes nothing; a module looping forever, a huge straight-line block and
    a fan-out of calls each stop within a stated bound past the deadline, as
    does a job of many small dispatches; lanes rejoining out of module order —
    a join after both its branches, a case fallen into from one declared after
    it, a tile-shared value carried out of a loop another lane runs again —
    keep every value; the host memory a context makes the device hold is
    charged to its limit and refused past it; and a harness lowers and runs the
    fuzzed admitted modules over random inputs, held total and contained.
  - **GP3.4**: the instructions only a fragment shader runs — derivatives,
    implicit-level samples and queries, and discards — gain their interpreter
    cases, and the coverage test's fragment exception goes; `lib/raster`'s row walker and block evaluator agree on every
    sample under a property test, and WinterSun's pictures are unchanged
    through the evolved stages; points, lines and fans, a near-plane clip of
    each interpolation qualifier, centroid, per-sample depth, `SampleMask`,
    alpha-to-coverage, `EarlyFragmentTests`, overlapping quads in one tile and
    every resolve each pin their pixels; a pass of many bins and flushes
    renders whole; every indirect record draws what the direct draw it names
    draws; `tests/fuzz_gpu.rs` generates images, bind sets, passes, draws and
    dispatches as it does copies, an admitted one held to a twin of several
    participants drawing each record directly.
- **GP4**: the pinned modules are regenerated reproducibly, verify-mode fails on
  drift and runs in `ci`, and every pass's conformance case pins its software
  output: the body over random layouts — decorated and plain, cut and square,
  presented short of the client, translucent and opaque, partly off the frame
  — against `Body`; the shadow at either level and easing between them, square
  and rounded, beside, beneath and across its caster, against the CPU's rows;
  the resample reducing and enlarging along each axis and at one to one,
  against `resample_window_into`; plates over and replacing, gradients and
  masked washes, rings solid, lit and framed, shapes of several self-crossing
  contours under both fill rules covered against `CoverageRows::row` and laid
  as fills, strokes and design-grid fills or washed through a mask, tinted
  masks, and pictures rounded and toned, each against its `Surface` call; and
  a layout past a bound is refused.
- **GP5**: the pinned set executes through Venus and matches the software
  reference within its stated tolerance; a 2D-only device degrades to software
  rendering with accelerated transfer and flip, and *that* path is tested, not
  assumed.
  - **GP5.1**: a shared-memory region is granted only to its node's driver and
    only where it is memory a page mapping confines, a part past it is
    refused, a part is reused only once unmapped, and what one mapping writes
    another reads; QEMU's x86_64 virtio GPU's host-visible region reaches its
    driver whole. The region holds memory only once a blob is mapped into it,
    so reading it back on QEMU is GP5.2's.
  - **GP5.2**: requests answered out of order each reach their own waiter; a
    long fence holds no display request back, nor do unmaps waiting; contexts,
    blobs and their mappings are made and let go against QEMU's Venus device,
    more at once than its queue holds and then a memory needing the room of
    them all, and what one mapping of a host-visible blob writes another reads.
  - **GP5.3**: the encoder's output matches the protocol byte for byte for
    every command it writes; a served device's copies, fills and updates
    through Venus equal the software device's; a lost context's virtio-gpu
    context is destroyed and every other context goes on, held until its end
    is answered. A memory stays charged until the host has carried out its
    free, which crosses while a job waits for room in the job area; memory a
    lost context lets go stays charged until the context goes; a pipeline
    refused before anything was made holds up no release; and all that was made
    is let go with no memory to be had.
  - **GP5.4**: every compute command and reply held to the renderer's
    grammar; a host's statement narrowed to the capabilities it runs and
    refused short of either robustness level or zero-initialized workgroup
    memory; a dispatch run by a renderer of the test's own on the software
    device leaving what the pass leaves; an indirect dispatch past the
    device's counts losing its context alone with nothing run past them; a
    module longer than the exchange area crossing whole; a pipeline or set
    the host refuses, or whose making is refused part way, leaving nothing
    behind; an exchange waiting on the host holding back no part of a job;
    and every pass of the pinned set agreeing with the software device to the
    bit, in `gpucheck`, through QEMU's Venus.
  - **GP5.5**: every image command and reply held to the renderer's grammar;
    a host's statement narrowed to the formats it copies both ways and reads
    robustly, a float depth only with its unrestricted range, a 24-bit depth
    stood in for, a depth compared and storage reached unformatted as the
    host's version says, and the sampler features enabled where offered; on a
    renderer of the test's own that keeps texels in a layout of its own and
    refuses what Vulkan's valid usage refuses, an image made as described,
    reading zero whatever its memory held, copied, cleared and bound to
    dispatches leaving what the software device leaves; an image past what
    the host makes refused with nothing left behind; a pairing the layout's
    sampling types refuse refused at pipeline creation; and the image work
    agreeing with the software device to the bit, in `gpucheck`, through
    QEMU's Venus.
  - **GP5.6**: every render command and reply held to the renderer's
    grammar; a host's statement narrowed to one of Vulkan 1.3 drawing with
    the software device's meaning, four samples only at the standard
    positions and where the host makes the widest image of them, no sRGB
    format resolved, and the drawing features enabled where offered; on a
    renderer of the test's own that refuses what Vulkan's valid usage
    refuses — two commands reaching one buffer's bytes, either writing, with
    no barrier between them among it — every kind of draw leaving what the
    software device leaves, ranges and scissors at their edges bound as the
    host's valid usage has them, a scissor held to its viewport, each target written only in the channels its fragment stage
    writes and only within its pass, four samples resolving alike, a host's
    own lines drawn as the rectangles asked for, and records the host draws no
    first instance of checked on the device — a record naming one losing its
    context, and a pass whose checked records outrun the slot running as
    several rendering instances that leave the same; and the render work
    agreeing with the software device to the bit, in `gpucheck`, through
    QEMU's Venus.
- **GP6**: a GPU-drawn window reaches the screen through the one display path,
  promoted where it covers it, each frame's fate reported.
  - **GP6.1**: a reply's and an event's moment cross the wire, and a latch
    posted late keeps the moment it happened; a present at or below the
    window's last serial is refused and changes nothing; every accepted present
    is finished exactly once by its serial or a later one — shown, composed
    unseen, carried by a frame that changed nothing on screen or by one that
    could reach no display, dropped by a resize or a release — and a closed
    window is told nothing; a queued frame's fate waits for its latch, through
    a frame the display could not take yet and one that changed nothing on its
    configuration, and says what that frame showed; a refused present is
    finished unseen once; fates go in serial order; a run folds to the newest;
    the decoders are fuzzed.
  - **GP6.2**: an attachment past either bound is refused and maps nothing; a
    range past the allocation or the attachment is refused, not clamped;
    `read_into` and `write_from` move exactly the bytes named on the software
    device and through a served device, the server copying once; a client's
    exit lets its attachments go; the decoders are fuzzed.
  - **GP6.3**: on the software device and on a served one, a frame reaches the
    window's region as the image held it, and only the rows it lacked;
    `Fifo` presents again only once the last present finished, `Mailbox`
    whenever the session has a frame to give; a hidden window, a frame the
    session still reads, a released region and a resize each leave the window
    right; a fill that failed is drawn again whole, into the frame it was
    filling; a present waiting for room holds the next frame back; a resize the
    worker has no room for tells the session nothing; the device is waited on
    only by the worker, and with none `present` fills and presents the frame
    itself; a fate no newer than the newest leaves it.
  - **GP6.4**: a promoted window's present is laid once, into the layer it
    is promoted to or the display's own frame, and not into its content; a
    composite, a capture, a picture, a decoded present and a reshape each find
    the content brought up to the frame first, and a reshape, a removal or a
    release lets the frame go; a present behind a kept frame is answered once
    the latch shows its own, a refused latch and a dark screen have the kept
    frame given back first, and a resize lets it go; a pixel short of opaque
    ends the promotion that frame; every screen equals the software composite
    of the same scene.
  - **GP6.5**: launched from a terminal on virtio-gpu, `gpucheck --present`'s
    window is promoted, the screen is the host's rendering of its scene, and it
    reports every present shown.
- **GP7**: the game's frame drawn on the software device is the software
  engine's picture within the stated tolerance (§5.2 decision 6), and
  `cargo xtask shaders` holds its committed passes to their sources.
  - **GP7.1**: a transient image is refused every use but a pass's, any aspect
    another names it by and a pass that loads it; the V3D stores one only where
    a later frame of its pass reads it, and Venus's is made a transient
    attachment. `gpucheck` draws passes over them, and each fuzz harness makes
    them among its others.
  - **GP7.2, GP7.3**: each view, each light, ground with no tile yet and a frame
    stretched over its window are held to the software engine's; an engine that
    drew other views, lights and qualities, frames queued behind one another and
    frames refused for want of memory draws what one that drew nothing else
    does; and tiles made beside the frames are asked for once each, the coarsest
    first, behind the images of another size.
  - **GP7.4**: records numbering their vertices and instances alike share one
    shader record in the driver's lists, and every one draws what its own draw
    does; the driver's model of the GPU runs the game's whole frame, four
    pixels in five the software device's to the bit and all but one in thirty
    within two codes (`v3d_check`).
  - **GP7.5, GP7.6**: `wintersun_client_qemu_aarch64`'s second binary runs the
    game on a board whose only display is a Venus GPU: opened, full screen and
    promoted, restored to the very pixels it opened with, and maximised, each
    read from the screen and held to the scene the host's software engine draws.
    QEMU's monitor finds no surface of a screen OpenGL draws, so `tools/qemu`
    reads that one through its VNC server. `timing` draws the scene over and
    over on either engine, a frame at a time, and refuses one it has no memory
    to draw as it is to look.
- **GP8**: a hostile module is refused or contained; a compromised compiler
  sandbox can reach nothing; the fuzz corpus is clean (`plans/SHADER.md`).
  `gpucheck --shader` answers a refused module's refusal, agrees with the
  software device on an honest kernel and on one indexing past everything it
  can reach, finds no word of its neighbour's marker, and survives a kernel
  that never ends; the MG3 vertical runs each on Venus.
- **GP9**: the pinned set, compiled to QPU code, agrees with the software
  device to the bit on a Pi 4.
  - **GP9.1**: every V3D 4.2 vector of Mesa's disassembler tests decodes to
    its text and encodes back to its word, its `fadd`, `faddnf` and `fmax`
    with their operands swapped included; every combination of each ALU's
    opcode, muxes and destination fields, every signal and condition field,
    every branch field and random words either decode and encode back to
    themselves or are refused, and no combination names two operations —
    the write addresses, branch offsets and branch read addresses a spread
    of each; every slot model of every operation, and every model mutated
    from a decoded one, either encodes and decodes back to itself or is
    refused; each refusal is named in each direction it arises in.
  - **GP9.3**: every pinned pass compiled and run on the QPU model leaves its
    buffers as the software device does to the bit, as do every integer
    operation and programs of each divergence, loop, memory and spilling
    shape, each divergence defect found a test of its own; every selection
    reads no temporary not written on every path to it; every float
    operation lies within its bound on an exact and a coarse SFU, on its
    operands or on them with each subnormal flushed, integer and truth
    results to the bit; the allocator's spill code splits no flag from its
    reader and stores a value defined in a TMU window past it; the scheduler
    keeps an SFU's result from being read or overwritten before it lands; the
    compile sandbox answers the pinned set as the compiler does and retires a
    worker over every reply it cannot believe. `fuzz_qpu_admit` holds admission
    total over mutated programs and replies, all it admits reading nothing
    unwritten on the model, and `fuzz_qpu_compile` holds compiling total over
    generated modules — breaks, continues, returns, switches, bottom-tested
    loops and uniform choices among them, every atomic on an invocation's own
    words, private arrays indexed only by constants and operands loaded just
    before their use — and their mutants, all it compiles
    admitted and contained on the model, and a module of neither floats nor
    shared writes leaving its output as the software device does, to the
    bit.
  - **GP9.5**: against the GPU model, an update, a fill and copies of sizes a
    frame, a row and a run of frames cut land every byte where the software
    device's would and nowhere else; contexts take turns, cleaned between and
    each job's caches invalidated; a context's domain ends only when neither
    current nor holding memory, its table and arena charged until it does;
    the binner's pool is given once and taken back before every binning; a
    hang, a fault, a refused switch, a stuck cache and a refused reset each
    reset the GPU or fail its jobs as decision 11 states, no job answered
    done unrun; the clock works from a job and rests after an idle second,
    and one that will not change leaves the GPU running. A GPU running late
    writes nothing of a job before its delivery and reads its list, and a
    resumed binning its pool, as they then stand, its binner, renderer and
    dispatcher each holding one job, and a rendering kicked before its
    binning ran is a breach. `fuzz_transfer` holds the model to the software
    device over random transfers from contexts in turn, some dropped with
    work queued, the GPU now and then running its jobs late, asking for its
    pool, refusing a switch, refusing its clock, sticking a cache, faulting a
    binning, hanging a job or refusing a reset: every answer and byte alike,
    a fault, hang or refused reset losing its own context alone, every domain
    and carve given back. Every control-list packet
    encodes as Mesa's packet table places it. The port grants the GPU its
    bus's window and nothing through a rebasing one, and each overlay's
    labels are the pinned tree's. On a Pi 4 the image's driver serves and
    `gpucheck` holds it to its transfers, GP9.6's run, the 4.2 answering the
    model's reading and GP9.4's.
  - **GP9.6**: a translated node maps a read-only region that its device
    reads and never writes, on every unit family, and an untranslated one
    refuses it with nothing drawn; a driver's `@self` runs the image its load
    verified. Against the GPU model every pinned pass is compiled by a worker
    of its own and dispatched, leaving its buffers as the software device
    does; a grid run as one job and as slabs of planes, rows and runs of a
    row numbers its workgroups as one job would, on a GPU running each job at
    once and on one running it late; every workgroup lands in one slab and a
    slot of its own; workgroups the core holds at once each keep workgroup
    memory of their own, the model numbering each by its place in its
    supergroup as the payload does, and a dispatch past its workgroup
    memory's slots runs as jobs that each fit; an indirect dispatch reads the
    counts the dispatch before it wrote, one of no workgroups runs no job and
    one past the counts loses its context with none run; every atomic on its
    own word answers as the software device's; a pipeline's program and stream
    lie in memory the GPU only reads, one its context's limit cannot hold is
    refused before anything is carved, and one the kernel refuses memory
    gives its charge back at once; memory let go while a job of its context
    runs, or while a refused reset may leave one running, is given back only
    once the GPU runs nothing, charged until then; no `Breach` is recorded, and
    each of the model's compute rules records its own, a carve of the current
    domain let go while the GPU runs, queued, waiting or hung, among them. A
    workgroup spanning QPUs shares its memory across a barrier, and a memory
    barrier alone leaves a later QPU's words unwritten, so a barrier the
    compiler left out is caught. `gpucheck`'s whole work runs on the V3D over
    the GPU model (`tests/integration/v3d_check`), the engine stepped on a
    thread of its own as its `Run` steps it, and agrees with the software
    device: every family whose capabilities, formats, features and limits the
    V3D states is held, nothing breaches the model and the engine records
    nothing. On a Pi 4 (GP9.6.4) `gpucheck` holds the V3D to its transfers, its
    dispatches and the pinned set, and so confirms what the model reads of the
    4.2: the CSD's configuration by every dispatch; each workgroup's memory its
    own, in the slot of its place in the job's slab, and a supergroup's batches
    resident together across a barrier, by the corpus's barrier families
    (workgroups of one to 256 invocations, about a thousand invocations a
    dispatch, each invocation's word its own); and compare-exchange's comparand
    written first by the atomics family's equal and unequal comparands.
  - **GP9.7.1**: 130 images of every texel size and tiling, mip chains,
    layers, 3D slices and four samples are laid out level for level as
    Mesa's own slice setup and tiling functions lay them out, compiled
    outside the tree, and every texel's offset agrees with theirs over grids
    of up to 2<sup>20</sup> texels; no two texels share a byte, every texel
    lies within its level and image, and a shape the TMU lays out no image of
    is refused.
  - **GP9.7.2**: 256 texture and 256 sampler states of seeded random fields
    pack as Mesa's own generated 4.2 packers, compiled outside the tree, pack
    them, its rounding of the fixed-point levels and bias included, and read
    back from its bytes; a view's state names where its image was placed and
    what it sees, and placing an image zeroes what it spans alone.
  - **GP9.7.3**: the model's TMU decodes each format's texel as its channels
    hold it; fetches seeded texels of views of every texel size, tiling,
    level, layer, slice and four samples where `layout` lays them, and a
    texel buffer's row past the width field; writes a texel's own bytes and
    no others; wraps, filters, picks and blends levels, compares and gathers
    as hand-derived tables say; holds a sample at a texel's centre and a
    gather at a texel's corner, over seeded images and samplers, to the
    fetches they read; and faults on each lookup Mesa's reading does not
    describe, a state misplacing its levels, and a program overfilling the
    TMU's queues or leaving a lookup unissued.
  - **GP9.7.4**: compiled programs' storage reads and writes, fetches at a
    level and offset, samples through every filter and address mode at a
    level, cubes, arrays and volumes, comparisons projected and gathered,
    gathers at constant, computed and four offsets, queries of sizes, levels,
    samples, elements and cubes, texel-pointer atomics in every tiling,
    texel buffers, rows and volumes, and a texel written in each storage
    format the software device writes, run on the QPU model over images laid
    out as the driver lays them and records written as a dispatch writes
    them, answer as the software device answers them — a level from
    derivatives to within the SFU's estimates; a descriptor each lane names,
    which only the IR yields, answers each lane's own; a four-sample image's
    samples are fetched from its doubled level; admission refuses a lookup's
    configuration words out of their order or their fields, its parameters
    unconfigured, a read issued by some lanes, a lookup past its thread's
    share of the queues, or one left across a switch or beside a general
    access; a texel pointer's address, after a thread switch has lost rtop,
    sets its own for each product and is admitted; each view's words, each
    texel's utile index and the program's records survive the compile
    sandbox's wire and land where a dispatch writes them.
  - **GP9.7.5**: every move, run on the software device over regions drawn
    from the run's seed between rows, layers and slices, carries its region
    bit for bit, keeps what a 32-bit move keeps and touches nothing else;
    every move compiles through one worker into lines of a carve the GPU
    only reads. On the GPU model every format the V3D makes is filled,
    uploaded at offsets off a line through padded rows, cleared, and copied
    into another of its size; every tiling, in full chains of 2D layers, 1D
    layers and 3D slices of a texel of each size, takes random uploads,
    clears and copies within it; 2D layers and 3D slices copy between them,
    as 1D rows of two formats do; and depth and stencil move a plane at a
    time, the V3D's own texels holding the other plane as it was — each
    image read back whole and held to the software device, over twenty
    seeds. A region whose rows lie past a texel buffer's state is moved in
    pieces that find each texel once; reads naming no format read every
    storage format as the software device reads it; and `gpucheck`'s whole
    work, its image work held, runs on the V3D over the GPU model
    (`tests/integration/v3d_check`) with no breach and nothing recorded.
  - **GP9.7.6**: `gpucheck`'s image work, on the software device, leaves
    each format's texels as their bits decode, a channel of fixed point held
    to its own code's half steps and every other to the bit, no float
    channel NaN, infinite or subnormal, its depth of its own choosing as the
    keyed depths cleared and copied into place, every depth passing both its
    comparisons, and each byte of a shape read back where its level and
    layer lie; a shape's byte, a fetched channel, a comparison or a filtered
    sample past what it is allowed is the difference named, a depth's other
    channels and a format a device does not sample are held to nothing, and
    an agreement names what a device was not held to. A depth of the
    device's choosing is read within a step of 24 bits either side — as a
    float, either code beside it, over all ones or 2<sup>24</sup> — and
    never three off, nor as 16 bits. On the V3D over the GPU model the whole
    work agrees with every format it samples fetched and every depth
    compared, both filtered formats sampled, the corpus's images among the
    families held, its shapes reaching every tiling `layout` lays out; a
    depth's samples and fetches keep its code, a comparison through each
    depth type answers as the software device's, a depth compared with its
    own fetch answers as equal, sampled and gathered, from code nought to
    all ones, a reference a whole one past either end of a normalised depth
    is held to it, every 16- and 24-bit code's depth carried meets the code
    exactly, the model's depth types read and compare a 16-bit 59102 as
    `0x3f66de00` — its comparison with `0x3f66de66` answers 0, and without
    the reference carried the work's difference is the Pi's own — and
    admission refuses a reference given to a state that does not compare or
    withheld from one that does. A description
    stating filter weights below Vulkan's floor or past a word is refused,
    Venus states the host's, and the software device's figure is the step
    an `f32` coordinate takes at its widest image and deepest level. On a
    Pi 4 the image work agrees with the software device, and so confirms
    what the model reads of the 4.2: each level of every tiling sized and
    placed where `layout` lays it out, each sampled format's texture type and
    swizzle, a depth read as its code — `Depth24PlusStencil8`'s within a
    step — and compared through its depth type with the reference carried,
    and the filter within decision 24's eight bits of a texel and of a level.
  - **GP9.8.1**: every drawing packet and record encodes as Mesa's packet
    table places it and decodes back, a value past its field and a bit no
    packet models refused; every colour format is held in the tile as Mesa's
    `v3dv` holds it, held to its range where the tile is finer; and a tile of
    every contents fills the tile buffer.
  - **GP9.8.2**: compiled vertex stages on the QPU model fetch every vertex
    format, step and end their attributes where their buffers do and place
    every vertex alike for the binner and the renderer; fragment stages
    interpolate each varying as it is declared, spill past their registers
    between one varying's load and the next, take derivatives and sampled
    levels a quad at a time as the software device drawing the same pixels
    takes them, discard, cover and test as their pipeline says, and blend by
    every factor and operation, over one sample and four and four targets at
    once, as the software device does. Which blends the tile buffer makes is
    exactly those a grid of every value finds never to leave its range, but
    for the few of unsigned floats whose terms only cancel.
    Admission refuses each of a vertex or fragment program's own offences by
    name. `fuzz_qpu_admit` and `fuzz_qpu_compile` hold every stage, a generated
    one drawn on both devices to the bit; and a program admitted that reads the
    tile leaves the same in memory and in every pixel it covers whatever lies
    beside them, though it is made to pass that on in each way there is.
  - **GP9.8.3**: the GPU model breaches its own rule for each thing changed in a
    frame the driver wrote: every packet of a draw's state left out in turn, a
    shader record asking for what its draw or the VPM does not give, a vertex
    put otherwise than its viewport puts it or by one of its two stages alone, a
    fragment tested otherwise than its record says, a tile read or stored stale
    or blended past its clamp's range, an early depth buffer that hides what
    passes, an index read past its buffer, and a list or a binner's memory with
    nothing past it to fetch. A fragment program that writes nothing of the tile
    is a fault.
  - **GP9.8.4**: `fuzz_pass` draws random scenes on the V3D over its model and
    on the software device — every topology, format, blend, depth and stencil
    state, passes over all, whole tiles or any part of a frame, indexed,
    instanced and from records, which run past their indices, and targets of
    every format blended past both ends of their range and back, an unsigned
    float's from nought up — and leaves the same of every target, with every
    domain and carve given back. For every short list of every topology, what a
    record running past its indices is given lacks only primitives of two
    corners past the end, and its list holds its indices and then noughts,
    charged, in few blocks however many lists, taken again by the next pass.
    Each stage reads its buffers, push constants and textures; stages past their
    registers draw the same, what the coordinate stage wrote cleaned before its
    frame is rendered; a fragment's stores land once a covered pixel, and a
    stage asking for its tests first, with a colour to write or none, stores
    nothing of what hides it, whichever of a pass's draws hid it. A pass begins
    a frame exactly where its draws' tests must be kept apart. A context keeps
    what its passes need, charged as they are submitted, makes none of it twice,
    cuts it only once 128 passes have long needed less and no work waits charged
    against it, and gives it back whole; a binner short of memory is given more,
    which the next pass starts with, one asking of every pass grows its
    context's memory no further than what passes need, and one the kernel or the
    limit refuses loses its own context, the GPU reset. A pipeline's three
    programs are one worker's, charged with its scratch.
  - **GP9.8.5**: a pass over part of a four-sample frame clears and averages
    that part alone, whatever a pass before it left unaveraged round it, and
    one over all of it does both in its one frame; `gpucheck`'s families
    needing four samples run on the V3D's model.
  - `gpucheck`'s render work asks the same of any device, and its **wide** part
    what only pictures of many tiles and thousands of cells do: depths tested
    both ways, a record's last index and a triangle's last corner read past
    their buffers, and another's indices up to the end of theirs, a page's end,
    a clear and cells over part of a frame, four samples averaged over part of
    one, and three targets of unlike formats written past their ranges, then by
    points whose indices run past theirs. It names every part of its work that
    differs, and for a picture how many texels and where, so one run on a board
    says all it found. The software device's pictures are held to Vulkan's rules
    painted apart from it, and lavapipe through Venus leaves the same. On the
    V3D's model the wide part runs the binner out of memory and uses the early
    depth buffer. Its **small** parts ask what the rest does not: a target of
    every format a device states and a depth of each, of one sample and of four,
    each sample of a pixel read apart, cleared over all and part, kept, masked,
    averaged, and blended past both ends of their range and back; and what a
    fragment stage does beside writing a colour — discards before and after its
    tests, a depth and a coverage of its own, coverage from alpha and read, a
    point's place, varyings with perspective and without, facings, and depths
    offset — each alone and beside a target it blends into; and what a stage
    asking for its tests first stores, whatever hides it: a depth loaded, one
    drawn just before it by a program writing none itself or by one writing its
    own, its own draw's, or a stencil, over whole quads, parts of them or some
    of four samples, and beside no colour. A test tells each way those rules
    might be misread from them, a Pi 4's five quads run too soon among them.
    Each part draws in a context of its own, so one a device refuses, or loses
    its context to, is named beside what every other left. A driver at fault in
    what a Pi run once found, and a V3D model doing otherwise than the driver
    believes in how a tile is read, written, clamped, masked and shared, a point
    placed, a varying interpolated, a face told or a depth offset, are each said
    by name.
  - **GP9.8.6**: on a Pi 4 the whole of `gpucheck` agrees with the software
    device but for what the V3D states nothing of, and so confirms what the
    models read of the drawing hardware: the packets and records, both vertex
    stages' VPM, a varying's order and interpolation, a point's, the tile
    buffer's formats, clears, clamps, blends, reads and four samples, depth
    early, late, written and offset, indices of either width up to a page's
    end, and the binner's asking for memory and what it reports left. Its
    pictures ask every setting the driver writes for a draw, but a pixel masked
    whole beside a target (GP9.12), and every lookup and instruction its
    compiler emits for one: each comparison, stencil operation, clear, blend
    factor, offset and its bound, viewport and culling, primitive and line
    width, triangles cut behind the eye and at either end of the depths,
    targets 4096 texels long, vertex format, 64 components between stages,
    spills, fragment stores, hidden each way a stage tested first may be, tiles
    joined into supertiles, every level of a chain as a target, and each wrap,
    border, dimension, offset, gather, bias, clamp, gradient, anisotropic
    footprint and comparison of a sampler. Host tests hold every picture to
    Vulkan's rules worked out apart from it, and each way those rules might be
    misread to being told by one.
  - **GP9.12**: of the draws over a depth pass, beside a colour, no quad that is
    hidden is shaded, each counted on the model; it shares its frame with a
    stage tested first; a draw of no colour whose tests the GPU puts off leaves
    the depths it would have; and its program, for a target of either form, is
    two thread switches and one write. `fuzz_pass` lays depths by no fragment
    stage beside targets and none, over depths a program wrote and under stages
    tested first. `gpucheck` draws colour over depths laid so beside targets of
    each width of pixel, going nearer and farther, and cut out in part by a
    stage that drops pixels, each row's in turn; lays depths of every format in
    one sample and in some of four; and stores over depths laid so, and beside a
    colour masked. With the driver untouched, a V3D model landing the masked
    pixel, dropping or laying untested the depths of tests put off, laying none,
    or covering samples a draw leaves out, is each told by a picture's name. On
    a Pi 4 they agree with the software device, and so confirm that a masked
    pixel leaves its target as it was and completes the tests put off.
  - **GP9.9**: on the QPU model, every half by each operation of one whose
    result Vulkan defines, every single beside a tie of two halves rounded as
    each mode names, pairs of any bits by each such operation of two, and every
    16-bit integer operation, at its edges and by constants, make what the
    software device makes to the bit, and a function of halves its half or the
    one beside it. A quotient of words, and one of 16 bits, is exact beside the
    multiples of divisors of every width, with estimates 2<sup>-13</sup> out. A
    16-bit scalar is reached alone wherever it is kept, every vertex format is
    read as 16-bit inputs, and `fuzz_qpu_compile` computes, keeps and passes
    16-bit numbers in every stage. More words, halves and chosen values than two
    threads' registers hold come back from scratch as they were. `gpucheck` runs
    ten families of 16-bit numbers and draws eight pictures of them; lavapipe
    through Venus leaves the families' words alike, stating nothing of a stage's
    16-bit interface. With the driver untouched, a V3D model taking any of
    decision 8's otherwise is told by a family's name. On a Pi 4 they agree with
    the software device, and so confirm them.
  - **GP9.10**: on the QPU model, every operation a module may ask of a subgroup
    — each fold of each kind, of one value or several, reduced or scanned —
    leaves in every lane what the software device does, to the bit, whatever a
    lane never started holds: in workgroups of less than a batch, of whole ones
    and of some of each, their lanes together, parted by a branch or leaving a
    loop in turn, and in batches of vertices and of fragments, some of them
    never given, discarded or beside a primitive. More values than two threads'
    registers hold are kept across folds. `fuzz_qpu_compile` asks them in random
    programs of every stage; `fuzz_qpu_admit` runs everything admitted twice, a
    lane given nothing holding something else each time, to one answer; and one
    instruction breaks each of decision 5's rules in a program otherwise
    admitted. `gpucheck` asks every subgroup instruction in workgroups of 1, 5,
    16, 24 and 64, and draws what vertices and what fragments compute together.
    With the driver untouched, a V3D model taking any of decision 7's otherwise
    is told by the name of a family or a picture. On a Pi 4 they agree with the
    software device, and so confirm them.
  - **GP9.2**: the software device's tests and `fuzz_shader` run every module
    through `lib/shaderir`; its own tests hold the front end — an edge's swap
    left one parallel move, a switch's cases sorted, the workgroup's id
    uniform only where a back end's lanes hold one workgroup, and the budgets,
    plans, folded chains and values read where they lie the software device's
    lowering held. The sequencer keeps every parallel move of random runs of
    words, parts read inside other destinations among them, refuses each
    overlap its rules forbid, and sequences a cycle of 2<sup>16</sup> moves
    with its chains in one save.
  - **GP9.20**: random straight runs, halves among them, give away after each pass
    what they gave before it, and `fuzz_qpu_compile`'s programs leave what the
    software device does in the way the compiler answers and in any other it tries.
    What only moves words is cut to those read, so a lookup partly read may be kept
    in a list. A program carrying more than
    sixty-four values out of one `if` is compiled and spills them. WinterSun's and
    Daymark's frames on the GPU's model are the software device's within what the
    chip's logarithm and half-width lookups are out by.
  - **GP12**: each part of the scene is held to what it is to be: the sea comes
    round, its halvings are its means and its last is level, the sky's light is what the air leaves of
    it, the land lies as its plan has it and its road is one a cart could take, a
    rock's every side is among those drawn of it, blades are laid once where they
    grow, nothing in the journey leaps and its end is its beginning, and a frame is
    its moment's alone. On the GPU's model its frames are the software device's: two
    pixels in three to the bit, and all but one in fifty within two codes. The
    Daymark vertical opens
    it on a Venus GPU in the desktop, and photographs it being made, then a moment
    held in its window and filling the screen, each of which it holds to the demo's
    own engine drawing that moment on the host.
- **Differential**: a frame through the seam matches the direct software path
  within tolerance, so the seam itself is proven not to change the picture.
- **`miri`**: `lib/gpu` and each driver here are enrolled from the first item
  whose tests drive `unsafe`: their own, for DMA and MMIO, or a dependency's
  no other enrolment interprets, as `lib/gpu`, which forbids `unsafe`, drives
  `lib/rt`'s locks. The V3D driver holds none — its windows are `lib/drvrt`'s
  and `lib/abi`'s, its carves `lib/rt`'s — and the `unsafe` its tests reach is
  its dependencies', each enrolled itself, so the driver is enrolled by the
  first GP9 item that gives it its own.
- **`loom`**: mandatory for each lock-free producer/consumer protocol whose
  correctness is an ordering claim — the hardware submission/completion rings
  (GP11) (§19.11). The software device has none. Its stop and fault flags
  carry no data, are only ever set and are read for their verdict after the
  runner's join, and its work cursor hands each claim a range of its own. Its
  worker's running flag is a set-once publication read with acquire
  ordering. The counts of the needs pipelines hold are added to under the
  device's lock and taken from under the lease's, and the set is fitted to
  them under both as it is lent, so a stale count only keeps a free set
  larger until the next look. A budget is taken from only under the device's
  lock and given back from any thread, so a stale read can only refuse.
  Every other hand-off is made under a lock or through `lib/parallel`'s join.
  The V3D driver's engine and backend share their work under a lock, and a
  context's loss is a flag the engine reads on the wake the nudge after its
  store sends through the kernel's wait set.
- **Performance is measured, not claimed** (§2.16): a stated scene at a stated
  resolution, software versus accelerated, recorded. A quoted measurement says
  whether the scene contained the frosted chrome that
  `plans/FIX-DISPLAY-ACCELERATION.md` explains still forces a software
  composite.
- **The floor** (§26.7): the resident GPU-resource budget is bounded and derived
  from discovered memory; a small machine with a large working set degrades in
  performance, never in correctness, and never panics.

## 11. Open decisions

1. **What GP10 actually publishes.** A Vulkan-shaped C surface generated from
   Rust definitions (§9) is the obvious answer and is enormous; a smaller
   TAIRiX-native surface is tractable but is a porting burden on every game. The
   decision needs MG2's measurements and a stated target for what "a modern
   game" means concretely, and is deliberately left open rather than guessed.
2. **Whether compute is exposed to applications at GP10 or held to first-party
   use.** Compute is in the seam from GP3 because the renderer needs it;
   publishing it to third parties widens the attack surface and is a separate
   decision.
