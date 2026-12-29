# RISCOS-EMULATOR — TAIRiX Bridge (`TAIRiXBridge.app`): RISC OS applications on the TAIRiX desktop

Binding under `AGENTS.md`. This plan owns TAIRiX Bridge's RISC OS layer and
`TAIRiXBridge.app` (title *TAIRiX Bridge*); the bridge's notices are
`userland/apps/tairix-bridge/README.md`'s. It has six parts:

- an ARM processor that runs 26-bit and 32-bit RISC OS code;
- a first-party RISC OS — its kernel, filing, graphics and font systems, BBC
  BASIC V and VI, the C library, the Wimp and the Toolbox — under which RISC OS
  applications run as TAIRiX desktop applications;
- machine mode: models of the Acorn chips, built in tiers, for programs that
  drive them directly (§12);
- the translator that runs hot code natively;
- the shared libraries this work hoists or adds (§13);
- the desktop facilities it needs (§14).

Read first (§15.18): `AGENTS.md` §2.2, §2.12, §2.16, §2.20, §5.4, §19.2, §19.5,
§19.6, §19.11, §24, §26, §27, §28; `plans/PCEMU.md` §0, §3 and §4 (the house
pattern: host calls, guest state in guest memory, three processes, the permanent
interpreter, BR26); `plans/BEEB.md` §0, §6 and §7 (the clean-room boundary,
an application's own documents folder, the reference harness);
`plans/OPENFILE.md` OF12 (the subtree grant); `plans/APPWIN.md`; `plans/COMPOSITOR-WORK.md`;
`plans/GUI-CONTROLS-DESIGN.md` §11.17–§11.18; `plans/NEW-MENUS.md`;
`plans/NEW-TASKBAR.md` T7; `plans/TOOLTIPS.md`; `plans/POINTING.md`;
`plans/DISPLAY.md` D13; `plans/FILES-INTERACTION.md`; `plans/SAVE-DIALOG.md`;
`plans/ICONS.md` I17–I18 and I21; `plans/VIEW.md` (the sprite decoder);
`plans/DRAW.md` DR6; `plans/APPDATA.md`; `plans/CAPABILITY_USE.md` CU6;
`plans/SOUND.md`; `plans/NETWORK.md`; `plans/FONT-SERVICE.md`;
`plans/DISK-IMAGES.md`; `plans/ARCHIVES.md`; `plans/ARXFS-METADATA.md`;
`docs/src/security/sandbox.md`.

## Ledger

| Item | What it is | Status |
|---|---|---|
| RO0 | This plan, its jump-sheet row and its `PLAN.md` row | done |
| RO1 | The `userland/apps/tairix-bridge/riscos` leaf subtree: its rows in the charter's layout and layering, and `deps-check`'s rule with its tests | done |
| RO2 | One association path: one table the file manager and the desktop both build, one matching rule Open With, icon-bar drops and folder picks apply, one store precedence, the records of an open, and a test that browsing launches nothing | done |
| RO3 | RISC OS names defined once: leaf and path spelling and filetype names in `lib/fsmeta::preset::acorn`, the `,xxx` suffix on `Filetype`, each content type's canonical filetype beside `lib/browse`'s table; the archive, ADFS, icon, window-protocol, picker, save-panel and document-host copies move onto them | done |
| RO4 | RISC OS colours and font names defined once: the `&BBGGRR00` colour word in `lib/colour`, the font-name map made public in `lib/drawing`; Draw's private copy and its re-derivation of the generic families are deleted | done |
| RO5 | `lib/softfloat`: exact binary16, binary32, binary64 and double-extended arithmetic in every rounding mode with its exceptions, exact decimal conversion, plus the FPA and x87 memory formats; the 8087 computes on it | done |
| RO6 | `lib/obey`: GSTrans, system variables, expressions, Obey parameters and `OS_ReadArgs` templates; `lib/icon`'s `!Boot` reader is rebuilt on its read-only mode | done |
| RO7 | `lib/openbasic`: the BASIC II and BASIC V/VI token tables, tokenising and listing; OpenMicro's ROM builder emits its keyword table from it | done |
| RO8 | `lib/vdu`: the Acorn VDU vocabulary, RISC OS's numbered screen modes and the 8×8 system character set; OpenMicro's MOS and `lib/image` move onto it | done |
| RO9 | The ARM integer core: the one A32 table, the interpreter, the 26-bit and 32-bit programmer's models, the two profiles, exceptions, the disassembler and encoder, the conformance vectors | done |
| RO10 | Thumb and Thumb-2, and interworking | done |
| RO11 | The FPA: every instruction and precision, rounding and exceptions, the transcendental results | done |
| RO12 | VFP and Advanced SIMD, through ARMv8-A's AArch32 additions | done |
| RO13 | The guest address space: pages and permissions, aborts, task slots, the 26-bit window, dynamic areas, host pages, write tracking, the memory policy | done |
| RO14 | The reference harness and the recorded observation corpus | done |
| RO15 | The kernel: SWI dispatch and errors, vectors, services, events, callbacks and tickers, heaps, system variables, `OS_Byte` and `OS_Word`, environment handlers, and the kernel's remaining SWIs | done |
| RO16 | Modules: the built-in inventory and its versions, guest modules in either mode, instances, `RMEnsure` and replacement | done |
| RO17 | The command line: `OS_CLI` through `CliV` with its aliases, prefixes and redirection, and the kernel's `*` commands — output and variables, files through FileSwitch's SWIs, `*Help`, `*Configure`, `*Status` and the Supervisor | done |
| RO18 | Territory, International, MessageTrans's SWIs with their file blocks in guest memory, ResourceFS and the built-in resources, the key handler and InternationalKeyboard | done |
| RO19.1 | FileSwitch's core, in the `filing` crate, its state kept through the kernel's seam for other crates' built-in modules: filing systems registered, selected and called through their entry points, guest or built-in alike; names, media, special fields, wildcards, path variables and canonical names; every reason of `OS_File`, `OS_Find`, `OS_Args`, `OS_GBPB`, `OS_BGet` and `OS_BPut`, open files and their buffers | done |
| RO19.2 | `OS_FSControl` whole and FileSwitch's commands: the directories, the listings, copying, wiping, counting and renaming with their options, access, types and stamps, closing and shutting down, file type names, services and upcalls | done |
| RO19.3 | ResourceFS as `Resources:` | done |
| RO19.4 | HostFS: the session's discs over the front end's file relay, its requests and their server over `lib/fscopy`'s tree seam, which PCEmulator's shared folders move onto; names and case through `acorn::path_to_riscos`, metadata through `canonical_filetype` made public with its subclass walk; confinement and errors, the read cache, `Transfer` and `Scrap` | done |
| RO19.5 | FileCore and RamFS: FileCore's disc format moved out of the ADFS driver into `lib/filecore`; FileCore's SWIs, commands and client entry points over it; RamFS's disc in a dynamic area within the memory policy | done |
| RO19.6 | Running files: `*Run` and each executable type's run action, the Obey module | done |
| RO19.7 | The user's own RISC OS disc: the documents folder as the shared session's own disc, `!Boot`'s skeleton, `Choices:`, the boot sequence's command-line half; BootCommands; MessageTrans reading files through FileSwitch | done |
| RO19.8 | FileCore's facilities RamFS does not reach, each recorded first: `FloppyStructure` for multi-zone floppies, `LayoutStructure` for old maps, `*Compact` on a new map, `*Defect` and the defect lists, `DiscFormat`'s gaps, `OS_FSControl` 52's object names, `DiscOp64`'s block | done |
| RO20.1 | BASIC's numbers, each recorded first: BASIC V's five-byte real with its arithmetic and conversions held bit for bit to BASIC V and its transcendentals rounded correctly within BASIC V's measured error; BASIC VI's doubles through the FPA's operations; numbers read and written under `@%`, `STR$` and `VAL` in each dialect | done |
| RO20.2 | The interpreter's frame: the `basic` crate, the BASIC and BASIC64 modules with `*BASIC` and `*BASIC64`; the workspace in guest memory as recorded — PAGE, TOP, LOMEM, HIMEM and END, the resident integers and `@%`, the variable catalogue and every value format, the heap and the BASIC stack; the program store and the prompt; errors, `ON ERROR`, `REPORT`, `ERR`, `ERL` and Escape; `LOAD`, `SAVE`, `CHAIN`, `TEXTLOAD`, `TEXTSAVE`, `CRUNCH`, `LIST`, `LISTO`, `NEW`, `OLD`, `CLEAR`, `LVAR` | done |
| RO20.3 | The language: every statement, function and operator of RISC OS 5's BASIC V run by the resumable machine — the control structures, `PROC` and `FN` with `LOCAL`, `RETURN` and array parameters, `LOCAL ERROR` and `LOCAL DATA`, whole-array operations, `LIBRARY`, `INSTALL` and `OVERLAY`, `EVAL`, `TRACE`, `QUIT` | done |
| RO20.4 | The machine interface and the system: `CALL` and `USR` with the routine table on host pages, `SYS`, `OSCLI` and `*` lines; `PRINT`, `INPUT`, `GET` and `INKEY`, files, `TIME` and `TIME$`; the graphics, sound and `MOUSE` statements as the VDU stream and the SWIs they are | done |
| RO20.5 | The assembler: `[` … `]`, `OPT`, labels, `ADR`, the `EQU` and `DC` directives, `ALIGN`, and every mnemonic RISC OS 5's BASIC assembler accepts, encoded through `arm`'s tables | done |
| RO20.6 | The remaining commands: `AUTO`, `RENUMBER`, `DELETE`, `HELP`, and `EDIT`, which starts the separate ARM BASIC Editor module as RISC OS 5's BASIC does | done |
| RO21.1 | The VDU drivers, each rule recorded first: modes, the VDU stream, `OS_Plot`, palettes, screen banks, screen memory, Teletext, the pointer, the ScreenModes module | done |
| RO21.2 | Segments (`PLOT` &A8–&AF): the chord rule as recorded, with the known difference at some chord ends that §8 states | done |
| RO22.1 | Sprite areas and sprites: `lib/image`'s sprite layouts, types and mode word forms the one definition, the pixels a mode word gives read by RISC OS 5.30's recorded rules; the system area as dynamic area 3 with `OS_Byte` 163 and `VDU 23,27`; every non-plotting `OS_SpriteOp` reason, files and taking from the screen | done |
| RO22.2 | Output to a sprite or its mask (60–62): every drawing path writing the destination's own form, save areas, `Service_SwitchingOutputToSprite` | done |
| RO22.3 | Plotting: the kernel's plots, SpriteExtend's scaled, tiled and transformed plots with translation tables, alpha and colour mapping, `PLOT` &E8–&EF, pointer shapes, screen save and load, with the known differences §8 states | done |
| RO22.4 | SpriteExtend's JPEG SWIs through `lib/image`'s decoder, the stored raster unturned | done |
| RO22.5 | SpriteUtils' commands | done |
| RO23.1 | ColourTrans's match: closest and furthest colour numbers and GCOLs for every depth and palette (current, a mode's default, given, a sprite's), the loadings, calibration's part, the cache and what invalidates it, `MiscOp` | done |
| RO23.2 | Setting colours: `SetGCOL` with its ECFs, `SetOppGCOL`, `SetColour`, `SetTextColour`, `SetOppTextColour` | done |
| RO23.3 | Tables and palettes: `SelectTable`, `SelectGCOLTable` and `GenerateTable` — byte, wide, 32K and transfer-function tables and the physical palette form — `ReadPalette`, `WritePalette` | done |
| RO23.4 | Calibration and the colour models: `SetCalibration`, `ReadCalibration`, `ConvertDeviceColour`, `ConvertDevicePalette`, CIE, HSV and CMYK, the `*` commands and the file writers | done |
| RO23.5 | Font colours: `ReturnFontColours`, `SetFontColours` | done |
| RO23.6 | ColourTrans's match taken by sprite blends, JPEGs and colour mapping onto palettised destinations, and the InverseTable and BlendTable modules that serve them | done |
| RO24.1 | Draw: every SWI through `DrawV`, `Draw_ProcessPath`'s stages in RISC OS's order and every destination, the fill's pixel classes, rules and clip, dashing, thickening and flattening by the recorded rules, with the known differences §8 states | done |
| RO24.2 | DrawFile: the file checked whole before anything is drawn, every object rendered through Draw, ColourTrans and SpriteExtend, text through the Font Manager (RO25.7), `DrawFile_BBox`, `DrawFile_DeclareFonts` and `*Render`; `lib/drawing`'s Draw format layer the one definition of the file | done |
| RO24.3 | SpriteExtend's matrix plots (55, 56) as the parallelogram Draw makes of the source rectangle through `Draw_TransformPath`, as RISC OS 5's are | done |
| RO25.1 | The Font Manager's frame: the `font` crate and module, handles and their use counts, font identifiers and their `\F`, `\E` and `\M` fields, `Font$Path` and `Messages` files, the catalogue (`Font_ListFonts`, `Font_DecodeMenu`, `*FontCat`, `*FontList`, `*FontInstall`, `*FontRemove`, `*FontLibrary`), scale factors and conversions, the cache's SWIs and commands, thresholds, errors | done |
| RO25.2 | Faces: the standard families as TAIRiX faces through a glyph relay to the font service; a guest's Acorn outline fonts on `Font$Path` (IntMetrics, Outlines, encodings) decoded in the worker; Base0, the Latin sets, Symbol and UTF-8 encodings | done |
| RO25.3 | Measuring: `Font_ScanString` and the calls built on it (`StringWidth`, `FindCaret`, `FindCaretJ`, `StringBBox`, `CharBBox`, `ReadInfo`, `ReadFontMetrics`), control sequences, kerning, justification and matrices | done |
| RO25.4 | Painting: `Font_Paint` through the worker's scan converter, anti-aliasing to the colour ranges (`SetFontColours`, `SetPalette`, colour tables, RGB colours), rub-out, underlining, the caret, the cache bounded by the memory policy | done |
| RO25.5 | `Font_SwitchOutputToBuffer`: text written as Draw path objects | done |
| RO25.6 | ColourTrans's `SetFontColours` through `Font_SetPalette` in modes of 256 colours or more, pinned | done |
| RO25.7 | DrawFile's text and text areas through the Font Manager, pinned against genuine RISC OS | done |
| RO25.8 | The desktop font as the TAIRiX interface face, the Font Manager's half: the session's desktop face, the `Desktop` ROM family resolved to it, and the Wimp's `Wimp$Font` variables naming it; the front end gives the desktop's text (RO28) and the Wimp reads it (RO39) | done |
| RO26.1 | SharedCLibrary's frame and the library kernel: the `clib` crate and module, its five `LibInit` SWIs, stub descriptions, entry vectors, statics, the root stack chunk, and every entry of chunk 1 | done |
| RO26.2 | Chunk 2's core: `_clib_initialise`, `errno`, `ctype`, `string`, `stdlib` with the heap in the program's memory, `setjmp`, `signal`, `assert`, `locale` and the multibyte functions | done |
| RO26.3 | Chunk 2's time and maths: `time.h` over the Territory and the clock, and every `math.h` function as RISC OS 5.30 computes it | done |
| RO26.4 | Chunk 2's `stdio`: `FILE` blocks as the headers lay them out, buffering, the standard streams, files through FileSwitch, the `printf` and `scanf` families as RISC OS 5.30 writes and reads; the PRM's 183 entries whole | done |
| RO26.5 | RISC OS 5's additions: chunk 2's entries past the PRM's and chunks 4 to 9, each recorded | done |
| RO26.6 | FPEmulator: its SWIs and contexts, and an FPA trap raised as FPEmulator raises it | done |
| RO26.7 | VFPSupport's contexts and the lazy context switch; CallASWI as RISC OS 5 answers for it | done |
| RO26.8 | Squash's two SWIs as RISC OS 5.30's module answers them, over `lib/compress::squash`, and a Squash file a volume of its one file (`plans/ARCHIVES.md` AR13); MimeMap from TAIRiX's shared type tables | done |
| RO26.9 | BufferManager; DeviceFS with SystemDevices' devices; PipeFS | done |
| RO26.10 | SharedCLibrary's heap growing a desktop program's slot as RISC OS 5.30's grows !Hopper's: the stubs' byte that allows it, the registered and the library's own slot extension, the slot and memory limit put back as the program ends, and the C heap's bins, chain, merging and growth, held to genuine recordings (§10) | done |
| RO27.1 | Contexts: one world for the session, and each context's processor, slot, environment, input, screen and suspended SWI its own, switched only where RISC OS could take a callback | done |
| RO27.2 | Relays that park: a pending relay suspends the program's SWI that made it, performed again with the reply; one inside a nested call waits in place | done |
| RO27.3 | The protocol: one total codec both ways over `lib/sandbox`, credited input, the screens' damage ring, the relays, launches and quits | done |
| RO27.4 | The worker: contexts scheduled in turns of the host's clock, the deadline wait, the guest's interrupts and the front end's commands taken by that clock however slowly the guest runs | done |
| RO27.5 | Containment: a frame that fails validation, a crash or a memory overrun ends the session, reported with the contexts that were running | done |
| RO28.1 | The bundle: the `app` crate, which the bundle walk finds below up to four grouping folders; `Run` as the front end and as the session worker; `AppInfo` with the capabilities this item uses; the icon, Help in every required locale, the `RISCOS` event range | done |
| RO28.2 | A session's start carried to its worker whole — the guest's RAM, the next slot, the real time, the zone, the keyboard, the desktop font, the pressure band, the caches' key the front end draws — with the memory policy dividing one ceiling between the guest and the worker; the zone store delegated to any application and the desktop's own zone published | done |
| RO28.3 | The relays: HostFS's roots served on a worker of each session's own, the documents folder asked for as the application starts, `Transfer`'s deliveries and the read cache's seed; glyph requests carried to the font service on a worker of their own; the boot sequence run as the session's first context | done |
| RO28.4 | Single-tasking screens: a window for each context's screen, its picture scaled by the desktop at the mode's pixel aspect, sharp or smooth; the text cursor and the pointer drawn over it; Full Screen; pause and Reset | done |
| RO28.5 | Input: the raw keyboard by RISC OS low-level key number, the buttons in either order, the pointer seamless until the guest sets it and locked after, input held within its credit | done |
| RO28.6 | Settings in the application's own store, edited in a form of their own: the button order, the memory ceiling, always-isolate, the screens' scaling | done |
| RO28.7 | The session window and the sessions: the Task Manager's view of each context's slot and the shared areas, quitting and pausing, up only for a problem or the user, who opens it from the slot's *Machines* menu; launches from the picker, drops and opened documents, each in the shared or an isolated session as its provenance says; a session's end told with why and its contexts; the desktop font kept current; the icon-bar slot, which outlives every window until its Quit | done |
| RO61 | Hourglass, whole: its SWIs and the pointer it shows, bridged as the desktop's busy cursor | done |
| RO29 | Sound: SoundDMA, SoundChannels, SoundScheduler, SharedSound, the voices, `audio-v1` | done |
| RO30.1 | The disassembler as Debugger 2.08 spells it, `Debugger_Disassemble` and `Debugger_DisassembleThumb`, held to the recorded `disassembly` corpus | done |
| RO30.2 | The Debugger module's commands: memory shown, altered and listed, `*InitStore`, `*Where`, the register dumps, breakpoints and the `Debug*` prompt | done |
| RO30.3 | The probe: breakpoints and watches, SWI and service breakpoints, the trace, stepping, stops at boundaries and in nested calls, the look, the protocol's debugger commands and events | done |
| RO30.4 | The debugger window, on `lib/machines`' `Debugger` over the session's `Machine`, which PCEmulator's window shares | done |
| RO31 | Machine mode, tier 1: the Archimedes running RISC OS 3.1 (its ARM3, layout, starting mode and version answers), VIDC1's colour registers and MEMC's video and cursor addresses on the frame clock, IOC's timer 1, which every session that runs 26-bit code has, what software looking for hardware reads of IOC and of the banks nothing is fitted to, the boundary table, the refusal, and the running again in machine mode, unasked where nothing is done twice and offered otherwise | done |
| RO32 | `!App` activation and the RISC OS application registry: double-click runs an application, directories are handed over as subtrees, declared types appear in Open With, resources are handed over at launch, isolation follows provenance, the user's choices of profile, machine mode and colours are kept and honoured | done |
| RO65 | An Absolute's AIF header held to RISC OS 5's own checks, each recorded first: its workspace and size fields, and what RISC OS 5 does with an image that declares 26-bit in a layout that admits none | planned |
| RO33 | The window model the Wimp needs: borderless and attached windows, client-initiated move and resize, relative moves and move deltas, restacking among one's own windows, root-viewport scroll bars, furniture selection, the work area | in progress |
| RO33.1 | The work area's size in `DesktopInfo`, kept current | done |
| RO33.2 | Moves: a top-level window placed on the work area before it is shown and moved by distances after, kept in the user's reach, its owner told what each fell short by; every move the user or the window manager makes reported as a delta, and the user's hold of the window with it | done |
| RO33.3 | Stacking: one's own window put directly behind or in front of another of one's own, never above another application's; every window told its depth among its owner's whenever it changes, and whether it was itself moved | done |
| RO33.4 | Root-viewport scroll bars: extent, offsets and line declared, beside or over the client, the window manager drawing them with the shared scroll bar and sending typed scroll requests | done |
| RO33.5 | Furniture: close and minimise support declared per window, a command it lacks left out of its title bar; a frame with no title bar | done |
| RO33.6 | Attached windows: a window attached to its parent at an offset, borderless or framed, following its parent, re-placed by its owner, at any depth, stacked and hidden with its family, taking the keyboard only when pressed | done |
| RO33.7 | Who may use what: attached, borderless and placed windows admitted to a bundle whose signed manifest declares it hosts a foreign desktop | done |
| RO33.9 | A window attached to the desktop itself: behind every window, borderless, pressed only where it is opaque, moved with the frame it presents | done |
| RO33.8 | Borderless top-level windows, and client-initiated move and resize during a press the window received, for the RISC OS look | planned |
| RO34 | Pointer: the middle button reaches window content; applications may set their own cursor images | planned |
| RO35 | Menus for a hosted environment: children built on demand, a window as a child, scrolling plates, rows that state no function, the popup grab | in progress |
| RO35.1 | Children built on demand: a row giving its child as it is reached, admitted to a host alone, a late gift refused, a chain at most eight plates deep, gifts kept over a restate where their rows still give one | done |
| RO35.2 | A window as a child: the owner's own top-level window hung where a plate hangs, given the pointer and keys, let go with its row's child; the owner's end of its chain | done |
| RO35.3 | Rows that state no function, admitted to a bundle whose manifest declares it hosts a foreign desktop | done |
| RO35.4 | Scrolling plates | planned |
| RO35.5 | The popup grab | planned |
| RO36 | Hosted icon-bar slots, with clicks and menus answered on demand | done |
| RO36.1 | The wire: a hosted slot declared and withdrawn — its label, its picture in a shared-memory frame, the windows it owns, its revision — and its Select, Adjust and Menu presses as events naming it; fuzzed | done |
| RO36.2 | The engine: hosted slots admitted only to a bundle whose signed manifest declares it hosts a foreign desktop, each routed by its process and slot, withdrawn with its client | done |
| RO36.3 | The bar: a hosted slot beside its host's own, the windows it owns its own and not its host's, its picture validated once, its Info panel its host's manifest naming the guest as hosted | done |
| RO37 | Drags and documents a hosted desktop hands the desktop | in progress |
| RO37.1 | A guest's drag carried by the desktop from the press it began with: its box or picture above every window, and where the pointer is, over which of the host's own, told its host; admitted to a bundle whose manifest declares it hosts a foreign desktop | done |
| RO37.2 | Save drags started by an application, and asking the desktop to open a held document | planned |
| RO38 | Tooltips long enough for hosted interactive help | planned |
| RO39 | The Wimp: tasks, slots, polling, messages, the Task Manager; the boot sequence's desktop half, `Resources` booted and `Tasks` started | done |
| RO39.1 | Outside the desktop: `Wimp_SlotSize`, `*WimpSlot`, the sprite pools with `*IconSprites`, `Wimp_SpriteOp` and `Wimp_BaseOfSprites`, and `*Pointer` | done |
| RO39.2 | Tasks: `Wimp_Initialise` at every version with its message list, `Wimp_CloseDown`, each task a context of its own with its handle and the processor handed between them in `Wimp_Poll`, a task's own `Wimp_SlotSize`, `Wimp_ReadSysInfo` 0 to 7 | done |
| RO39.3 | Polling: `Wimp_Poll` and `Wimp_PollIdle` with their masks, the poll word at both priorities, null events in turn and paced to the frame for a task that did nothing, the Wimp's order across tasks, and the filters `Wimp_RegisterFilter` sets | done |
| RO39.4 | Messages: sent, recorded and acknowledged, broadcasts given to the tasks alive when they are given, bounces, message lists with `Wimp_AddMessages` and `Wimp_RemoveMessages`; `TaskInitialise`, `TaskCloseDown` and `SlotSize` | done |
| RO39.5 | `Wimp_StartTask` running the new task to its first poll; the Task Manager's SWIs; the session window's list of tasks, quitting one with `PreQuit` and `Quit`; the boot's desktop half: `Resources` booted, `Tasks` started | done |
| RO39.6 | The desktop's modules RO39 provides or bridges: FilterManager's `Filter_` SWIs over the Wimp's filters; Desktop's `*Desktop`; the Filer, FilerSWIs, Filer_Action, Pinboard, RAMFSFiler and ResourceFiler bridged to the TAIRiX desktop (§9.2) | done |
| RO39.7 | The command window: a program the desktop starts shown only once it writes to its screen and held with a prompt at its end, and `Wimp_CommandWindow`; `Wimp_ClaimFreeMemory`'s area; `Wimp_SetWatchdogState` as RISC OS 5.30 answers it | done |
| RO39.8 | The Window Manager's other commands — `*WimpTask`, `WimpMode`, `WimpPalette`, `WimpKillSprite`, `WimpWriteDir`, `ToolSprites`, `WimpVisualFlags` — and its seventeen configuration keywords kept in CMOS as RISC OS 5.30 keeps them; `Wimp_ReadSysInfo` 8 to 24 | done |
| RO39.9 | A program the desktop starts in the desktop's mode from its first instruction, as RISC OS 5.30 starts one, its command window a text window over that mode (§9.1) | done |
| RO62 | DDEUtils, whole: the prefix, long command lines, and throwback over the Wimp's messages | planned |
| RO40 | The Wimp: windows, redraw, nested windows and panes, icons, the caret, templates, error boxes | done |
| RO40.1 | The window model: `Wimp_CreateWindow` with every flag, opening, closing and deleting, the session's stack, extents and scroll offsets, `Wimp_GetWindowState`, `GetWindowInfo`, `GetWindowOutline` and `SetExtent`, the virtual screen | done |
| RO40.2 | Redraw: each window's work area held in a surface, each rectangle drawn on the virtual screen — the desktop's screen memory, which a task may also write straight into, in a redraw or between two — and kept in the surface; `Wimp_RedrawWindow`, `GetRectangle`, `UpdateWindow`, `ForceRedraw` and `BlockCopy`; the rectangle, copy, post-rectangle and post-icon filters; the rectangles drawn crossing to the front end | done |
| RO40.3 | Icons: every kind, validation command, button type and ESG, the borders; `Wimp_CreateIcon`, `DeleteIcon`, `SetIconState`, `GetIconState`, `WhichIcon`, `PlotIcon` and `ResizeIcon`; drawn, selected, shaded and highlighted as genuine RISC OS 5.30 draws them | done |
| RO40.4 | Templates: `Wimp_OpenTemplate`, `LoadTemplate` and `CloseTemplate`, decoded in the worker and fuzzed | done |
| RO40.5 | The pointer, the caret and keys: `Mouse_Click` by button type, pointer entering and leaving, `Wimp_GetPointerInfo`, the caret's SWIs, `Key_Pressed`, `Wimp_ProcessKey`, and the Wimp's editing of writable icons | done |
| RO40.6 | The front end in the TAIRiX look: a TAIRiX window for each open Wimp window, its furniture, scroll bars and stacking as its flags and task give them, the desktop's work area as the virtual screen; the user's moves, resizes, scrolls and closes reaching its task as RISC OS sends them | done |
| RO40.7 | Error boxes: `Wimp_ReportError` as a desktop alert, holding its task until answered | done |
| RO40.8 | Nested windows and panes: `Wimp_OpenWindow` and `GetWindowState`'s nested forms, `Wimp_Extend`'s window tree, children drawn within their parent, panes as attached windows | done |
| RO40.9 | The desktop at each program's own depth, sixteen colours, 256 or 32 bits a pixel, by the user's choice, else its software's age, and deepened for one with more colours to show (decision 13) | done |
| RO40.10 | The desktop drawn on: a backdrop window over all of it shown as what its task draws, on the wallpaper beneath every window (RO33.9) | done |
| RO63 | Free, whole: `Free_Register`, `Free_DeRegister` and `*ShowFree`'s desktop window | planned |
| RO41 | The Wimp: menus in the TAIRiX look | in progress |
| RO41.1 | The tree between the Wimp and the desktop's chain as RISC OS 5.30 gives it its task: told whole once a turn where it changed, rows stating no function, a child given as its row is reached and `Message_MenuWarning`, a dialogue box as a window child or a tree's root, a writable row as a field, Adjust as the repeatable choice, answers credited in order with the desktop's input, `Message_MenusDeleted` and `Wimp_GetMenuState` | done |
| RO41.2 | Long menus scroll: a plate past what the desktop's shows is cut, and said, until then | blocked: RO35.4 |
| RO42 | The Wimp: drags, data transfer and the clipboard, bridged to the desktop | in progress |
| RO42.1 | Drags within a session as RISC OS 5.30 gives them: `Wimp_DragBox` at every type, `DragASprite` and `DragAnObject`, across the session's windows and onto its icons on the bar | done |
| RO42.2 | A drag that leaves the session or comes into it, data transfer and the clipboard | planned |
| RO43 | The Wimp: the icon bar, interactive help, quitting with the session | in progress |
| RO43.1 | The icon bar as RISC OS 5.30 lays it out: its two sides and their priority forms, closed up as icons go, and `Wimp_GetWindowState` of the bar, on a bar never shown and so never scrolled | done |
| RO43.2 | Each icon-bar icon a hosted slot: its sprite and text told the front end, Select and Adjust given its task as `Mouse_Click` on window −2, Menu the press that opens its menu | done |
| RO43.3 | Interactive help | planned |
| RO43.4 | Quitting with the session | planned |
| RO64 | SharedCLibrary's chunk 3, RISC_OSLib, as RISC OS 5.30's ROM library shares it: its interface from the Acorn C/C++ manual, what that leaves open recorded from genuine RISC OS, then built whole | planned |
| RO44 | The RISC OS look: furniture, tool sprites, menus and error boxes drawn by the emulator | planned |
| RO45 | The Toolbox, with every object module and gadget | planned |
| RO46.1 | The Internet module and Resolver over the front end's sockets | planned |
| RO46.2 | URL messages handed to the desktop's URL hand-off | blocked: the hand-off, `plans/BROWSER.md` BR4 |
| RO47 | Printing to PDF: PDriver over `lib/drawing` | planned |
| RO48 | TaskWindows, the command line in a window, and RISC OS programs run from the TAIRiX terminal | planned |
| RO49 | TextEdit opens and saves tokenised BASIC through `lib/openbasic` | planned |
| RO50 | Machine mode, tier 2, the timed machine: ARM2 and ARM3 cycles with MEMC's timing and DMA, the rest of IOC with the keyboard, the rest of VIDC1 and MEMC, raster effects, a modelled machine's speed for any 26-bit program | planned |
| RO51 | Machine mode, tier 3: the floppy controllers with raw disc images, I²C's CMOS RAM and clock, the RiscPC's VIDC20 and IOMD past its timer 1 | planned |
| RO52 | The guest-translation runtime hoisted from PCEmulator into `lib/*`, with PCEmulator moved onto it | planned |
| RO53 | The ARM translator: A32 and T32 blocks lowered to `lib/codegen`, a code cache keyed by physical page, the compiler sandbox, differential fuzzing | planned |
| RO54 | Native floating point: binary32 and binary64 in `lib/codegen`'s IR and backends, with FPA, VFP and NEON lowered through them | planned |
| RO55 | QEMU verticals on every native target | in progress |
| RO56 | Software acceptance over a recorded corpus | blocked: needs a corpus of real software a developer holds outside the tree |
| RO57 | Machine mode held to real hardware: RO14's harness run on an Archimedes and a RiscPC, their observations pinning what the data sheets leave open | blocked: needs an Archimedes and a RiscPC a developer holds |
| RO58 | wasm32 | blocked: the wasm32 port runs no userland (`plans/ARCHSUPPORT.md`), and its host cannot instantiate a generated module |
| RO59 | Processor captures from genuine cores: RO14's harness recording instruction vectors on a 26-bit ARMv4 machine and an ARMv7 or ARMv8 one running RISC OS 5 | blocked: needs those machines a developer holds |
| RO60 | The interpreter's access path: a frame's words reached from its TLB entry without the slot and box indirections, and a fetch cache validated by an MMU generation, held to host instructions per guest instruction class (a mixed ALU, load and store loop runs at about 10 ns an instruction today) | planned |

Items are built in ledger order. Each lands complete — tests, fuzz targets,
docs — before an item that depends on it starts. The gate runs once a session's
run of items is finished.

## 0. Binding decisions

1. **Applications first; a machine only for a program that drives one.** The
   emulator implements RISC OS's programming interface: the SWIs, vectors,
   services, `*` commands, file formats and data structures the PRMs document.
   - RISC OS applications' windows are TAIRiX windows, their files are TAIRiX
     files, and their sound goes through the TAIRiX audio path.
   - Acorn's chips exist only in **machine mode** (§12): a single-tasking
     program that drives them directly gets models of them for itself.
   - Those models are built in tiers, which `AGENTS.md` §27.5 permits once the
     user has been asked, and the user has authorised it. Each tier is complete
     within a boundary declared register by register: exact under its stated
     time model inside it, and refusing loudly beyond it.
   - A silent partial model stays forbidden: a register that does nothing, or
     an approximation that draws a plausible wrong picture.
   - A program that touches what no built tier models stops, and the front end
     names the chip and the register.
2. **One RISC OS: RISC OS 5's interface, with 26-bit compatibility.**
   - The kernel and every built-in module follow RISC OS 5.30's documented
     interface, the release RO14's corpus was recorded from, and each module
     records its version. It is a superset of earlier releases' interface
     for system-friendly software.
   - A 26-bit application or module runs with the processor in a 26-bit mode
     and gets the conventions RISC OS 3 and 4 gave it: the combined PC/PSR,
     flag preservation across SWIs, a slot of at most 28 MiB, and everything
     it is handed below 64 MiB (§3).
   - Version answers (`OS_Byte` 0 and 129, `OS_ReadSysInfo` 2's chips, module
     versions, the Wimp version) are RISC OS 5's. In machine mode `OS_Byte` 0
     and 129 and the chips are the modelled machine's RISC OS's (§12); its
     modules keep RISC OS 5.30's versions, since their interface is that
     release's, and the Wimp's answer is settled with the Wimp (RO39). The
     descriptive strings name the emulator, so the guest is told where it is.
3. **Every line is Rust, the guest's operating system included.** No binary,
   ROM image, font, sprite or message file from Acorn, Castle, RISC OS Ltd,
   RISC OS Developments or RISC OS Open is shipped or fetched.
   - The kernel, modules, BASIC and the Toolbox are Rust running as host calls
     (decision 5).
   - The ARM code the guest can see — vector defaults, library entry
     trampolines, BASIC's routine table — is emitted by the crate's ARM
     encoder, never assembled from text.
   - Resources (message files, the system font, the tool and file-type
     sprites) are authored in the tree.
   - A user may load their own modules and run their own copies of RISC OS
     components; they are guest code like any other.
4. **The clean-room boundary.** Implementation may read:
   - the published manuals: the PRMs, the RISC OS User Guide, the BBC BASIC
     Reference Manual, the Style Guide, and the manuals of Acorn's and RISC
     OS Open's development tools, the Acorn C/C++ manual's library reference
     among them;
   - the ARM Architecture Reference Manuals and data sheets: ARM2, ARM3,
     ARM610/710, FPA10, SA-110, ARM7TDMI, and the ARMv7-A and ARMv8-A AArch32
     manuals;
   - sources under a licence compatible with the tree's GPL-2.0-or-later,
     read for behaviour, structure layouts and documented constants; no code
     is copied;
   - black-box observation of genuine RISC OS run as an opaque program
     (RO14);
   - the RISC OS Open wiki's documentation, for facts only, each taken for
     the RISC OS version its page describes. Its text is never copied, and a
     page drawn from RISC OS's own sources — one naming a file of them as its
     source — is not relied on.

   Nothing else is read: leaked or unlicensed sources (the `RiscOS_371` tree
   included), sources under a licence the tree's is not compatible with —
   RISC OS 5's Apache-2.0 sources among them — disassemblies, and annotated
   ROM listings. Genuine ROM, module, font or message-file bytes never enter
   the tree, a fixture or a build. What a running RISC OS reports through a
   documented interface — a ROM module's title and version as `OS_Module`
   lists them — is observation, recorded as numbers wherever it can be.
5. **Host calls.** The kernel and the built-in modules are Rust, entered from
   guest code at a trap. There are two kinds of trap:
   - a SWI the dispatcher owns;
   - for an entry point the guest sees as an address (a vector's default
     claimant, a SharedCLibrary entry, a BASIC routine, a Toolbox handler), an
     encoding the architecture defines as permanently undefined.

   The second is honoured as a host call only when fetched from the emulator's
   own read-only host pages. Anywhere else it is the undefined instruction the
   modelled processor takes (`plans/PCEMU.md` decision 2).
6. **Guest state lives in guest memory where software reads it.** Each of the
   following is kept in guest memory in its documented layout:
   - system variables;
   - the module chain and each module's workspace;
   - the RMA and system heaps, in the `OS_Heap` format;
   - dynamic areas and sprite areas;
   - BASIC's program, variables, heap and stacks;
   - SharedCLibrary's `FILE` blocks, `ctype` tables, `errno` and locale data,
     as the library's headers lay them out;
   - MessageTrans file blocks and Toolbox objects.

   Rust holds only derived caches, rebuilt or invalidated from guest memory:
   a hash index over the variable chain, the decoded window tree, the Wimp's
   internal records that no program reads. A guest that writes over guest
   state therefore corrupts only itself. Nesting — a SWI calling a guest
   vector claimant that calls a SWI — is bounded and fails closed past the
   bound.
7. **The guest is hostile.**
   - Guest code, guest memory and every file a guest reads are untrusted. That
     covers images, modules, BASIC programs, sprites, templates, Toolbox
     resources, fonts, Draw files and message files. All of it is decoded and
     run only in the session worker, a capability-empty `lib/sandbox` worker.
   - The front end parses nothing a guest controls beyond the session framing.
     It validates every frame against what it asked for, and ends the session
     on the first frame that fails.
   - Every host call is total over guest state: a malformed request answers
     the error RISC OS gives. It never panics, loops without bound or
     allocates without bound.
   - Every chain or walk carries a hop bound: modules, vectors, callbacks,
     variables, heap blocks, menu trees, the window stack.
8. **Three processes.** They differ in what they hold:

   | Process | Does | Holds |
   |---|---|---|
   | Front end (`Run`) | windows, menus, slots, input, the audio stream, the file, socket and font relays, settings, the session window; relays compile requests and performs the BR26 install | the bundle's grant and the user's hand-overs |
   | Session worker | the ARM processor, guest memory, the kernel, modules and every task of the session; the interpreter and installed translations | nothing: a canonical sandbox with one spawn share |
   | Compiler | translates guest blocks into host code it stages | nothing: a canonical sandbox |

   The compiler never runs what it writes, and the worker never holds a mapping
   that is both writable and executable. The front end never reads compiled
   code.
9. **A RISC OS session is one guest world and one security domain.** Its tasks
   share one RISC OS world, as tasks on one RISC OS machine do: one set of
   system variables, one RMA and module chain, one Wimp task list and message
   bus, one clipboard owner, one filetype registry.
   - RISC OS has no file protection between tasks. Every grant any task of a
     session receives is therefore reachable by all of them.
   - What bounds a session is what it holds: the grants the user handed it,
     and the network only if allowed (§11.2). It ends with its last task.
   - The **shared session** hosts programs launched from the user's own
     storage.
   - A program launched from removable media, an attached disc image or
     archive, or a network share starts in an **isolated session** of its own,
     unless the user runs it in the shared session by an explicit choice at
     launch. The same applies to anything of unknown provenance, which is
     treated as foreign.
   - A setting can tighten this (isolate everything) but never loosen it.
   - An isolated session never receives the user's own RISC OS disc, the
     documents folder (§6).
   - Sessions interoperate only through the desktop's own protocols: drags,
     saves and the clipboard (§9.6–§9.7).
10. **Wimp tasks are co-operative; single-tasking programs get a screen of
    their own.**
    - Wimp tasks yield only at `Wimp_Poll`, as the Wimp makes them. A task
      that never polls freezes its session, not TAIRiX, and the session window
      offers to stop it.
    - A single-tasking program — a game, a BASIC program, a command-line tool —
      gets its own screen: its own VDU state, mode, palette and screen memory,
      in a window of its own. On RISC OS such a program would take over the
      desktop until it exited; here it takes a window.
    - It runs pre-emptively beside the Wimp's tasks, as a TaskWindow's program
      does. Each Wimp task, TaskWindow and screen is a **context**; the Wimp's
      tasks hand the processor to one another only in `Wimp_Poll`, so one
      runs at a time.
    - Contexts switch on a slice of the emulated clock, and only where RISC OS
      could take a callback: in USR mode, with no SWI in progress. No module is
      ever re-entered.
11. **The interpreter is permanent; a translation is an exact replacement**
    (`plans/PCEMU.md` decision 6).
    - The interpreter defines the processor's behaviour. It runs whenever
      translation is refused or unavailable, and it is the oracle the
      translator is differentially fuzzed against.
    - A translated block replaces the interpreter exactly over its guest bytes,
      and any write to those bytes drops it. Self-modifying code therefore works
      without `OS_SynchroniseCodeAreas`, as it did on ARM2 and ARM3.
12. **Time.**
    - The guest's centisecond clock is the host's monotonic clock since the
      session began. The exception is a context on a timed machine (§12), whose
      clock is its own cycles, paced to the host at the modelled machine's
      speed.
    - Its real-time clock is the host's wall clock plus an offset the session
      keeps. A guest may set its own clock; the host's is never touched.
    - Idle costs nothing. When every task waits in `Wimp_Poll` for an event
      other than a null and no context can run, the worker waits on its pipe
      with the next deadline: a `Wimp_PollIdle` time, a ticker, an
      `OS_CallAfter`.
    - A task that polls for null events gets the next one at once if it did
      measurable work since its last poll. Otherwise it waits for the
      display's next frame. An idle spinner therefore costs one poll a frame,
      and a background worker keeps its throughput. The threshold is 4,000
      units of work, some ten times a BASIC idle poll loop's measured 370 to
      450 and what sixty turns of a BASIC loop do.
13. **Presentation and scale.**
    - The desktop mode a session's Wimp sees is the TAIRiX work area over the
      room RISC OS's icon bar takes (`wimp::BAR_HEIGHT`), which lies under the
      desktop's own bar: a program that keeps above the bar has the whole work
      area, and one that puts something on the bar's edge has it there. Its
      depth is each context's, sixteen colours, 256 or 32 bits per pixel,
      rather than one for everyone, since software from before RISC OS 3.5 was
      made on a desktop of sixteen. The user's choice for the application
      decides it; else the first file the context runs does, sixteen colours
      for one dated before 15 April 1994, when RISC OS 3.5 came out, and 32
      bits for any other or one with no date. An application is as new as the
      newer of its `!Run` and `!RunImage`.
    - A program the user chose no colours for that has ColourTrans make a table
      onto the desktop from more colours than it sees is shown as many from its
      next poll, and `Wimp_SetMode` changes its caller's depth alone; every
      task is told of either as of a mode change. A window's surface holds 32
      bits per pixel whatever its task sees (§9.3).
    - The desktop's eigen factor is the one that brings an OS unit nearest its
      nominal
      1/180 inch at the desktop's scale, judged as a ratio, a pixel at most
      four units: 1 at the reference scale, 0 from 133%. Eigen 0 is RISC OS's
      high-resolution form, in which the Wimp takes `!Sprites11`.
    - Its furniture, in OS units, is the window manager's frame and
      root-viewport scroll bars. A change to the work area, scale or theme
      reaches the Wimp promptly, which follows it as a mode change.
    - Nothing is resampled: the guest's pixels are the screen's, so text and
      lines stay sharp at every scale. An OS unit is near its nominal size, as
      on a RISC OS machine's own monitor.
    - A single-tasking screen keeps whatever mode its program selects. It is
      scaled sharp at the mode's pixel aspect through `lib/crt`, shared with
      OpenMicro and PCEmulator.
14. **Input.**
    - **Buttons.** Select, Menu and Adjust are the primary, secondary and
      middle buttons, since the desktop's own secondary click opens menus.
      RISC OS's physical order (left, middle, right) is a setting.
    - **Keys for the Wimp.** Wimp tasks receive RISC OS key codes from the
      window's typed input, so the user's layout types what its keys say.
    - **Raw keys.** `INKEY` with a negative number and `OS_Byte` 121 and 129
      read the raw keyboard's state by internal key number. A single-tasking
      screen takes the raw keyboard for its window (`plans/DISPLAY.md` D13);
      the session keeps Ctrl+Alt+Delete and the lone Meta tap.
    - **The pointer.** It is seamless until the guest moves it itself (`OS_Word`
      21's set-position reasons). The window then takes pointer lock: relative motion is
      integrated into the guest's pointer, clamped to its bounding box, until a
      lone Meta tap releases it.
15. **Determinism.** The worker is a pure function of three inputs: the bytes
    it is given, its input events stamped in emulated time, and the clock
    readings it is handed. A recorded session therefore replays exactly, which
    is what the reference harness and the cross-target digest (RO55) rely on.
    Snapshots are not kept (§18).
16. **No auto-run.** Nothing a guest supplies runs without an explicit user
    action.
    - Listing or browsing runs no guest code anywhere: `plans/ICONS.md` I17
      reads `!Boot` as data and never runs it.
    - An application's `!Boot` runs once per session, when the application is
      first launched, before its `!Run`.
    - A resource application handed over at launch (RO32, §14) has its `!Boot`
      run when it is handed over.
    - The boot sequence on the user's own RISC OS disc (§6) runs when the
      shared session starts. Starting it is the user's launch, and the disc is
      the user's own. An isolated session runs no boot sequence.

## 1. The crate subtree (RO1)

`userland/apps/tairix-bridge/riscos/` is a leaf subtree, as `userland/games/` is: its crates
compose each other and `lib/*`, and nothing outside it depends on them. The
charter's layout and layering name it, and `deps-check` refuses an edge into it
from outside, even a transitive one, and an edge out of it to anything but
`lib/*` and its own crates.

The crates are `tairix-riscos-*`, listed here from the bottom of the dependency
graph up. Each owns one subsystem behind a stated interface:

| Crate | Owns |
|---|---|
| `arm` | The processor: the instruction tables, the interpreter, the programmer's models, the FPA, VFP and NEON units over `lib/softfloat`, the guest MMU mechanism (pages, permissions, aborts, write watch). It knows nothing of RISC OS. |
| `kernel` | The memory map and policy, SWI dispatch, vectors, services, callbacks, heaps, system variables, the module seam every other crate implements, `OS_Byte`/`OS_Word`, the CLI, Territory, MessageTrans, ResourceFS. |
| `filing` | FileSwitch, HostFS, the RAM discs, Choices. |
| `vdu` | Modes, the VDU drivers, `OS_Plot`, sprites, ColourTrans. |
| `machine` | Machine mode: the Acorn chip models, their boundary table, the machine clock and its event scheduler. It drives a screen context through `vdu`'s interface. |
| `draw` | Draw and DrawFile. |
| `font` | The Font Manager. |
| `basic` | BBC BASIC V and VI. |
| `clib` | SharedCLibrary and the floating-point support modules' SWIs. |
| `wimp` | The Window Manager, Templates, the Task Manager, drag modules, interactive help, the RISC OS look's renderer. |
| `toolbox` | The Toolbox and its object modules. |
| `sound` | The sound system and its voices. |
| `net` | The Internet module and Resolver. |
| `print` | PDriver. |
| `session` | The worker: contexts, scheduling, pacing, the protocol's worker side. |
| `jit` | The ARM translator's front end and code cache. |
| `app` | `Run` in its three roles, the front end, the bundle. |

Splitting or merging a crate later is in-place evolution. Moving a
responsibility across this table needs the plan updated in the same change.

## 2. The processor (`arm`; RO9–RO12)

### 2.1 Instruction sets and profiles

- **A32** from ARMv2 to ARMv7-A, plus ARMv8-A's AArch32 user-level additions:
  load-acquire and store-release, `SEVL`, CRC32, the floating-point additions,
  and the optional Cryptographic Extension. Each is reported through the ID
  registers the profile exposes.
- **T32**: Thumb and Thumb-2 through ARMv8-A's AArch32 integer additions,
  with interworking as each architecture version defines it and `IT` blocks
  as ARMv7 does (RO10). Its UNPREDICTABLE rules are ARMv8-A's, which permit
  R13 where ARMv7 forbade it.
- **The FPA** (RO11), **VFPv2 to VFPv4 with D32**, and **Advanced SIMD**
  including ARMv8's AArch32 additions (RO12).
- Absent, and undefined as on a core without them: Jazelle (`BXJ` is `BX`),
  ThumbEE, the Security and Virtualization Extensions, LPAE, and any coprocessor
  not listed here.

A **profile** fixes every implementation-defined choice. It fixes the stored PC
offset, unaligned access, `SWP`, the ID registers, the exception vectors' base,
which programmer's models exist and what an UNPREDICTABLE encoding does. There are exactly two outside machine
mode. Machine mode runs its programs on the 26-bit one with the modelled
machine's system coprocessor — an ARM3's, for the Archimedes — and its timed
tier adds ARM2 and ARM3 profiles, which carry their cycle timings (§12):

- **26-bit:** ARMv4 with the 26-bit models, as the SA-110 has them. A
  misaligned `LDR` returns the rotated word, as those cores did. An
  UNPREDICTABLE encoding executes as a core without a pipeline would, since
  classic software ran on cores that executed them. `STR` and `STM` of R15
  store the instruction's address plus 12, as the ARM2 to ARM7 did: software
  written for them returns through the word it stored, which the SA-110's
  plus 8 broke.
- **32-bit:** ARMv7-A with ARMv8-A's AArch32 additions, configured as RISC OS 5
  configures it. Alignment faults are on, so legacy rotated-load code faults as
  it does there. An UNPREDICTABLE encoding takes the undefined instruction
  exception, as the architecture permits.

A profile is chosen for each program a task runs:

- An AIF image's address-mode word or a module's flags declare it (§4.3).
- A program that declares nothing — an image without an AIF header, BASIC, an
  Obey file — runs on the 26-bit profile. The classic software that declares
  nothing predates the declaration. A built-in module's program in a slot past
  a 26-bit slot's top, which no 26-bit program could have asked for, runs on
  the 32-bit one.
- The user may choose the other profile for an application, as one chooses
  Rosetta for an application. The choice is kept with the application's
  registry entry (RO32), carried with the launch of the line that runs it,
  and holds for every program that launch's task runs, whatever each
  declares; the `!Boot`s a launch runs first keep their own declarations.
- A program in machine mode runs on the modelled machine's profile (§12).
- A session that admits no 26-bit code runs every program 32-bit.

A module or callback keeps the profile it was loaded under. A task's slot is
made for its launch's profile and takes the profile of each program that
starts in it (§3).

### 2.2 One table

Each instruction set has one encoding table. Everything that needs the
encodings is derived from it, so there is one definition of what the bytes
mean (`plans/BEEB.md` §1; `plans/PCEMU.md` §1.1):

- the decoder;
- the interpreter's dispatch, through a pre-decoded form cached per guest page;
- the disassembler (the Debugger module, RO30);
- the encoder used by the host pages, the test programs and BASIC's assembler.

Each instruction set has an encode and decode round-trip test, and the decoder
is fuzzed.

### 2.3 Programmer's models

- **26-bit.** R15 holds N, Z, C, V, I and F in bits 31–26, the word PC in bits
  25–2, and the mode in bits 1–0 (USR26, FIQ26, IRQ26, SVC26).
  - The model covers the `TEQP` family's PSR writes, `MOVS pc, …` and
    `LDM …^` restoring flags, and the 64 MiB address space.
  - Each 26-bit mode shares the banks of its 32-bit counterpart.
  - An exception taken in a 26-bit mode enters a 32-bit one, as on the SA-110.
    Exception entry in the 26-bit modes and the address exception are the ARM2
    and ARM3 profiles' (RO50), as those cores have them.
- **32-bit.** CPSR, an SPSR per exception mode, and the banks of FIQ, IRQ, SVC,
  ABT and UND. SYS shares USR's.
- **PC reads.** The PC reads as the instruction's address plus 8 in ARM state
  and plus 4 in Thumb state. Each write to the PC interworks or not, as the
  architecture version defines.
- **Exceptions** enter the guest's handlers through the kernel's vector model
  (§4.2), never through Rust panics.
  - Undefined instruction, prefetch abort, data abort and, on the ARM2 and
    ARM3 profiles, address exception reach the environment handlers. A `SWI`
    stops the processor for the kernel, which enters the vector when a guest
    has claimed it.
  - An unclaimed coprocessor instruction reaches the undefined-instruction
    vector, as on hardware.
- **Exclusives.** The exclusive monitor is single-core, as RISC OS is. It is
  cleared on every exception and on every context switch.

### 2.4 Floating point and SIMD

- **The FPA.** RO11 covers:
  - every data operation and its "fast" single-precision forms, `URD` and
    `NRM` included;
  - the transfers, compares and loads and stores in single, double, extended
    and packed-decimal form, and `LFM`/`SFM`;
  - the four rounding modes and the five exceptions with their trap enables;
  - the FPSR's system ID.

  Arithmetic is `lib/softfloat`'s, with FPA's extended format and its
  unnormalised values. Each rule is the FPA10 and ARM7500FE data sheets' or
  FPEmulator 4's observed black-box: `cargo xtask riscos-fpa` runs a
  developer's own copy of the module as an opaque program on the processor
  and records the vectors the crate replays (§17). A transcendental value and
  a packed decimal conversion are rounded correctly, where FPEmulator's are a
  few places off, and the harness holds them to FPEmulator's measured error.
  Where FPEmulator's answer depends on its own workings — an operand the data
  sheet leaves undefined, a caller in FIQ or Undefined mode, an aborted
  transfer — the FPA's hardware or the operand's value decides, as the docs
  page states. An enabled trap stops the processor
  for the session to enter the guest's floating-point exception path, as the
  FPE's would (RO26.6).
- **VFP.** VFPv4 with 32 doublewords and ARMv8's AArch32 additions, under
  the FPSCR's modes: rounding, flush-to-zero, default NaN, alternative half
  precision, the cumulative flags, and the short-vector `LEN`/`STRIDE` mode
  VFPv2 executes, which the 32-bit profile keeps (its MVFR0 says so).
  - Every result is the bits `lib/softfloat` defines, so every target computes
    the same ones.
  - Short vectors step within their banks, a first-bank destination or last
    operand a scalar; a reserved stride, a vector longer than its bank and a
    fused operation with either set are UNPREDICTABLE.
  - CPACR's grant of coprocessors 10 and 11 and FPEXC.EN gate the unit, so a
    disabled unit takes the undefined instruction exception VFPSupport's
    lazy context switch relies on (RO26.7).
  - The interpreter may use the host FPU only where that is proven
    bit-identical: a correctly rounded operation in round-to-nearest, with
    ARM's NaN and flag rules applied to its result. A differential test holds
    that path to `lib/softfloat`.
- **Advanced SIMD.** Every instruction of ARMv7 and ARMv8's AArch32 set, with
  its saturation flag, under the standard controls; and the Cryptographic
  Extension, whose AES steps run in constant time.
- **One table.** The VFP and Advanced SIMD encodings are rows of A32's table;
  T32's are A32's with the prefix moved or the condition `AL`, decoded and
  encoded through those rows under the `IT` block's condition.

### 2.5 Memory interface

- Every load and store goes through the guest MMU (§3). An access the page
  forbids is the data or prefetch abort the profile defines.
- A store into a watched granule reports itself. Granules are watched for
  screen damage and for translated code.
- Instruction fetch reads the same pages, so there is no stale-code window to
  model.

### 2.6 Conformance

- **Vectors.** The conformance vectors are per instruction and per profile:
  registers, flags, memory and the abort taken. Their sources:
  - captured from genuine cores a developer holds — a 26-bit ARMv4 machine,
    and an ARMv7 or ARMv8 one running RISC OS 5 — by the harness program RO14
    builds (RO59);
  - where a public vector set's licence is compatible, that set, with its
    notice kept beside it (`plans/BEEB.md` §7's SingleStepTests precedent).
    The `SingleStepTests` ARM7TDMI suite (MIT), which the NanoBoyAdvance
    emulator generated, holds the 26-bit profile to ARMv4 wherever ARMv4
    defines the result, and the 32-bit profile's Thumb and `BX` to ARMv4T
    wherever ARMv7 defines the same.

  `cargo xtask riscos-vectors` replays them and writes the samples a crate test
  replays.
- **Unit tests.** Each instruction class has them: shifter carry, the
  writeback forms of `LDM`/`STM`, the 26-bit PSR writes, interworking, and
  every floating-point exception.

## 3. The guest address space (RO13)

- **Pages** (`arm::mmu`). 4 KiB frames, numbered as physical pages, behind a
  global table and per-space tables, with a direct-mapped software TLB in
  front tagged by space. Each page carries User and privileged rights and
  whether it may be executed. Unmapped pages abort.
  - **The host pages** are read-only and executable (decision 5): no mapping
    lets the guest write a host frame.
  - A range's tables can be reserved, so a multi-page change never fails
    halfway; an area's whole reservation and a slot's reach are reserved.
  - **Reserved pages** (`OS_Memory` 23) stay free until something that knows
    takes them: an area's pre-grow handler only by answering `RESV`, a
    physical memory pool only by its flag; `OS_Memory` 12 recommends past
    them. A free page carries the free pool's flags, as RISC OS 5's does, the
    pool being a physical memory pool.
- **Two layouts**, chosen when a session starts:
  - **The shared session** admits 26-bit code. Everything a 26-bit context
    can be handed a pointer to lies below 64 MiB: the host pages, the
    stacks, the system heap and the RMA at the top of that window, the
    screen's place below them, and the dynamic areas a 26-bit caller creates
    below that, placed downward. The one exception is the desktop's screen
    memory, which a desktop outgrows the window for; a 26-bit program's data
    accesses reach it as the SA-110's do. A 26-bit task's slot is at most 28
    MiB. A 32-bit task's slot may also grow
    into the window's free space, but only while no 26-bit code is
    resident; a growth refused for that reason is the "no more memory"
    answer, and the session window says why.
  - **An isolated session whose application the user chose the 32-bit
    profile for** gets RISC OS 5's own layout: slots to 512 MiB, the RMA at
    `&20000000`, the system heap at `&30000000`, the host pages at
    `&FC000000`. It admits no 26-bit code: a 26-bit module is refused with
    RISC OS's error (RO16), and every program runs 32-bit. A layout is fixed
    as its session starts, before any program in it has declared anything,
    so the choice decides it (RO32); a program that declares 32-bit runs
    32-bit in the shared layout as well.
  - **The supervisor stack** starts a mebibyte its pointer never leaves in
    every layout, machine mode's too, as each RISC OS lays it out: a
    module's C code finds its static data's relocations at the pointer
    rounded down to a mebibyte.
  - **A task's slot** is made for its launch's chosen profile, or the
    layout's own where none was chosen, and is made again for each program
    that starts in it: the low pages that program's profile sees, counted as
    26-bit code while it is. A 26-bit program whose slot reaches past a
    26-bit slot's top is refused, as one too large to run.
- **The low 32 KiB** holds only the workspace software is known to read on
  the profile's RISC OS. A 26-bit task sees zero page at zero, the same
  frames as zero page at `&FFFF0000`, and its User mode writes it there and
  ScratchSpace, as RISC OS 3 let it: software of the Archimedes's years sets
  `OS_Byte` variables by storing to them. A 32-bit task sees a read-only
  compatibility page there, as RISC OS 5 on ARMv7 has one: the processor
  vectors, a warning that a string read through a null pointer reads, and
  zeros. `OS_Memory` 20 removes and restores it for every 32-bit task at
  once. Both see ScratchSpace at `&4000`, which a 32-bit task's User mode
  reads. The rest aborts.
- **Task slots.** Application space begins at `&8000` and is per task, a
  space of its own. A task switch swaps one pointer, so it costs O(1)
  whatever the slot's size. Translations survive switches because they are
  keyed by physical frame (§16).
- **Dynamic areas.** `OS_DynamicArea` whole, `OS_ChangeDynamicArea` and
  `OS_ReadDynamicArea`, reason by reason as RISC OS 5 defines them, with the
  free pool as the lever for application space and every handler, service
  and upcall made through one seam. RO15 adds the SWIs' entry, marshals their
  registers and runs the guest's handlers. The RMA and system heap are areas
  0 and 1 there, `OS_Heap` heaps that grow on demand, made by RO15 in the
  layout's places.
  - Screen memory for single-tasking screens lives in guest memory and is
    write-tracked by granule into damage (RO21).
  - **One screen place.** Every layout keeps one place for screen memory, area
    2, and each context's own screen lies there, so the address space a
    session's screens take is one screen's however many contexts run. A
    context set aside leaves its screen mapped until another's needs the
    place; the one set aside is then taken off it, its frames kept, and put
    back as its context runs again. The place's record names its holder and
    is handed on, never given up, so no host refusal leaves the place to
    another area.
  - **The desktop's screen memory** is one area for the session, holding its
    work area at the deepest any context sharing it sees (decision 13): the
    virtual screen (§9.3), which every Wimp task's context, and that of a
    program the desktop starts, holds as its area 2. A desktop outgrows the
    26-bit window, so it lies where a 32-bit caller's areas go; the first
    context to show the desktop makes it and the last to leave it removes it.
    A larger desktop is held on a larger area made before the smaller goes;
    every context sharing it is told where it lies after any change, and it is
    shrunk no further than any of them needs.
  - **A context's area 2 changes whole or not at all**: the one it had is set
    aside until the one it takes is in place, and put back where that cannot
    be.
  - **Screen memory asked for.** A program asks for its own screen's memory
    while it still shows the desktop, whose memory is the session's: the
    request moves nothing, is answered as done, and is what its own screen is
    made with.
  - **Video memory** is what the layout's screen place holds, as on a Risc PC,
    told apart from RAM by `OS_Memory` 7 and 8; an Archimedes has none. A
    26-bit program's own screen is made with all of it where there is the
    memory, since the software of RISC OS 3.5 to 4 uses it unasked.
- **Write tracking.** A store into a watched 256-byte granule reports it to
  each watcher, once until taken; the display and the translator watch
  independently.
- **Machine mode's layout.** A program in machine mode is loaded into its
  machine's layout instead (§12), since software that drives the chips
  hard-codes it. The chips' I/O space is device pages, which answer to the chip
  models rather than to memory (RO31).
- **The memory policy.**
  - **The session's ceiling.** A quarter of usable RAM, lowered by the user's
    limits and the setting, never raised; at most 32 bits of physical address,
    less its last 16 KiB, where the SA-110's translation table base says a
    table lies and no RAM is.
  - **What the guest is shown.** Its RAM size is the ceiling, and its free
    pool is the ceiling less what is used.
  - **Growth.** It happens before refusal (`AGENTS.md` §24.1). Exhausting the
    ceiling fails closed as the RISC OS error the call defines.
  - **Caches.** The font cache, the read cache and translated code are
    reclaimable under `lib/reclaim`'s pressure bands.

## 4. The kernel (RO15–RO18)

### 4.1 SWIs

- **Decoding.** A SWI number decodes into its fields: the owner bits, X (bit
  17), the chunk and the offset. `OS_WriteI` covers `&100`–`&1FF`.
- **Dispatch.** The dispatch table has one entry per chunk. Built-in modules
  register Rust handlers; guest modules register their SWI handler and decoding
  table.
- **Errors.** An error is V set with R0 pointing at an error block: a word for
  the number, then a terminated message. Errors are raised to the environment's
  error handler for a non-X SWI. An R0 that cannot point at a block is replaced
  as RISC OS 5 replaces it, but for a 26-bit program's own X SWI, whose module
  may answer it with a value there, as RISC OS 3 let it.
- **Flags.** Each mode keeps its own convention for N, Z and C. The 26-bit
  return goes through R14's combined PC/PSR; the 32-bit return keeps the
  caller's flags unless the SWI documents otherwise.
- **The rest of the dispatcher.** `OS_CallASWI`, `OS_CallASWIR12`,
  `OS_SWINumberToString` and `OS_SWINumberFromString` are complete.
- **Unknown SWIs.** A SWI no module provides goes to `UKSWIV`, whose
  default gives RISC OS's "SWI not known" error.
- **Waiting.** A program's own SWI that waits for input, having run no guest
  code, unwinds with the processor back at it and is performed again when
  input comes, carrying on from a continuation the kernel keeps (a timed
  read's deadline, a line's characters). Any other wait blocks in the host,
  and the processor takes the clock's interrupts meanwhile, as RISC OS's
  waiting SWIs enable them; callbacks wait for the SWI to return.
- **No partial modules.** A module is either provided whole or absent (§4.3).
  It is never partly provided.

### 4.2 Vectors, services, events, callbacks

- **Vectors.** Every software vector `OS_Claim` and `OS_AddToVector` serve:
  WrchV, RdchV, ByteV, WordV, FileV, ArgsV, FindV, GBPBV, FSCV, UpCallV,
  EventV, TickerV, KeyV, InsV, RemV, CnpV, MouseV, SpriteV, DrawV, ColourV,
  PaletteV, SerialV and the rest the PRMs list.
  - The most recent claimant runs first, as the PRM orders them.
  - The default claimant is a host-page entry into Rust.
- **Service calls.** Each one goes to every module's service handler in the
  module chain's order, as the PRM walks them; a built-in takes only the
  services it lists.
- **Events.** `OS_Byte` 13 and 14, delivered through EventV.
- **Callbacks.** Transient and permanent callbacks run only at callback-safe
  points.
- **The session's clock** (`clock::Moment`) is the host's, in nanoseconds since
  the session began. RISC OS's count is its whole centiseconds; a screen's
  frames, the sound's buffers and timer 1 (§12) fall between them, each at its
  own time. The host is asked every few thousand instructions whether it wants
  its word, and the worker wants one every millisecond, so an interrupt falls
  due by the clock and never by the work done.
- **Timed calls.** `OS_CallAfter`, `OS_CallEvery` and TickerV run on RISC OS's
  centiseconds.
- **Masked interrupts.** The kernel's interrupt-driven work — tickers, events,
  keyboard input, vertical sync — is held while the guest masks IRQs, and taken
  when it unmasks them, as hardware holds an interrupt.

### 4.3 Executables and modules

- **Executable containers**, decoded in the worker:
  - **Absolute (`&FF8`).** Loaded at `&8000` and entered there. Its AIF header
    is read only to classify the image (`kernel::aif`): `SWI OS_Exit` at
    `+&10` marks one, and the address-mode word's low byte gives 26 or 32;
    an image without a header is 26-bit (§2.1). The workspace and size
    fields are checked as RISC OS 5 checks them, once recorded (RO65). A
    compressed or self-relocating image runs its own header code, as on
    RISC OS.
  - **Utility (`&FFC`).** Run as RISC OS runs a transient utility: loaded into
    the RMA, entered with the documented registers, and freed when it returns.
  - **Module (`&FFA`).** The header's offsets are validated against the file
    before anything runs: start, initialisation, finalisation, service, title,
    help, command table, SWI chunk, handler, decoding table and code, message
    file, flags. The flags' 32-bit bit decides the module's mode.
  - **ELF (`&E1F`).** It runs exactly as on RISC OS, through the guest's own
    `!SharedLibs` when present. Otherwise it gets the error RISC OS gives. No
    ELF loader is built in.
- **The module inventory** (RO16). It classifies every module in RISC OS
  5.30's ROM — the IOMD build the corpus was recorded on, its titles and
  versions as `OS_Module` 20 lists them on that running machine, which the
  corpus's `rom-modules` reference records and a test holds the table to —
  as one of:
  - **provided** (complete), with the version whose interface it implements;
  - **absent**: hardware drivers (podules, IDE, SCSI, USB, PS/2, IIC, SDIO,
    serial and parallel ports, Econet and its filing systems, CMOS) and modules
    only those serve; the ROM's own applications (`!Edit`, `!Draw`, `!Paint`,
    `!Alarm`, `!Chars`, `!Help`), whose places TAIRiX's applications take;
    the network modules beyond the Internet module and Resolver (ShareFS,
    LanManFS, Freeway, DHCP, MbufManager), shares reaching a session through
    FileSwitch over TAIRiX's own; and DOSFS, TAIRiX reading DOS media;
  - **bridged**: provided, with its outside effect relayed to the desktop —
    among them the desktop utilities TAIRiX has its own of: the Filer and its
    helpers, Pinboard, the Task Manager, DisplayManager and the screen
    blankers. FileCore is provided, under RamFS.

  The inventory is a table in the crate, documented on the docs page; a
  provided or bridged module is present once its item lands. An absent
  module is invisible to `OS_Module`, `RMEnsure` and SWI lookup. A provided
  module is the kernel crate's `Builtin` seam: Rust behind a module image in
  the host pages. The other crates pass theirs to the session in
  `Config::modules`, each matched by its title to its row.
- **Guest modules** may be loaded in either mode, with instances
  (`Module%Instance`), the full initialise, finalise and service protocol,
  `*` commands, help, SWIs and message files.
  - A squeezed module is expanded as RISC OS 5 expands one. No manual
    describes the format and its sources are not the tree's to read, so the
    expander is written from what RISC OS 5 is observed to make of squeezed
    modules (RO14), with a fuzz harness of its own.
  - A guest module may replace a built-in one, as `RMLoad` replaces a ROM
    module.
  - The exception is a module that is a bridge: the kernel, FileSwitch and
    HostFS, the Window Manager, the Font Manager, SoundDMA, the Internet
    module. Loading over one of these is refused with an error naming the
    module. Without the bridge, the guest would have no way to reach the
    desktop.

### 4.4 System variables, GSTrans, expressions

- Variables of every type — string, number, macro, expanded, code (guest code)
  — live in guest memory. `OS_ReadVarVal` enumeration, wildcards and the
  `OS_SetVarVal` semantics are exact.
- GSTrans (`OS_GSInit`, `OS_GSRead`, `OS_GSTrans`), `OS_EvaluateExpression`,
  `OS_SubstituteArgs` and `OS_ReadArgs` are `lib/obey`'s (§13), run against the
  guest's variables.

### 4.5 `OS_Byte`, `OS_Word` and the rest

- **Reason codes.** Every documented reason of `OS_Byte` and `OS_Word` is
  provided. A reason that only concerns absent hardware answers as RISC OS 5
  does on a machine without that hardware.
- **Other SWIs.** The rest of the kernel's set is complete:
  - **Environment:** `OS_ChangeEnvironment` and every handler, `OS_Exit` and
    `OS_ExitAndDie` with `Sys$ReturnCode`, `OS_GetEnv` and the command tail.
    Escape is handled as `OS_Byte` 229 and 230 configure it.
  - **Information:** `OS_ReadSysInfo`, `OS_Memory`, `OS_PlatformFeatures`.
    The platform is "no hardware platform", and `OS_PlatformFeatures` reports
    exactly what the profile implements.
  - **Code areas:** `OS_SynchroniseCodeAreas` drops translations over its range.
  - **Text and conversion:** the `OS_Convert…` family, `OS_ReadLine`
    (including `OS_ReadLine32`), `OS_HeapSort` (including `OS_HeapSort32`),
    `OS_PrettyPrint`, `OS_Confirm`.
  - **Time and RAM discs:** `OS_ReadMonotonicTime`, `OS_ResyncTime`,
    `OS_ReadRAMFsLimits`.
- **RISC OS 5's additions**, re-derived from the RISC OS Open wiki and held
  to the reference machine's answers:
  - `OS_Memory` 12 recommends free contiguous pages at an alignment, within a
    physical range when one is given; 19 hands a DMA transfer's regions to
    the caller's functions, joined where they run on and marked for a bounce
    buffer where a write leaves part of a cache line; 20 is §3's
    compatibility page; 23 reserves pages (§3); 64 converts pages with wide
    addresses.
  - `OS_Heap` 7 and 8 claim aligned blocks: the alignment a power of two or
    none, the boundary a power of two no smaller than the block or the
    alignment. A refused claim of any reason leaves R2 zero.
  - `OS_AMBControl` serves RISC OS's own use: reason 9 has nothing to do, and
    every other reason is refused as unknown.
  - `OS_ReadLine` ignores a 32-bit caller's flags and returns R0 without
    them. `OS_PrettyPrint` expands from the kernel's dictionary, the PRM's
    table with token 22 empty, the byte after an escape the escape's own
    even where it is zero, which brings in R2's string.
- **Privileged calls.** `OS_ClaimProcessorVector` claims the processor
  vectors but FIQ's, `OS_AbortTrap`'s traps answering behind its claimants,
  for translation and permission faults alone, each claimant covering an
  access asked before it is declined;
  `OS_MMUControl` keeps the control register's soft copy and gives the
  `ARMop` routines, cache maintenance having nothing to do. Those that would
  reach hardware answer as RISC OS 5 does without it: `OS_Hardware` has no
  HAL entry and keeps the device table modules add to, `OS_ClaimDeviceVector`
  has no device and `OS_IICOp` no bus.

### 4.6 Territory, messages, resources, the keyboard (RO18)

- The Territory Manager and its territory follow the TAIRiX locale. The
  session's zone (`Config::zone`, from `lib/tz`) gives the UK territory its
  standard and summer readings, and a CMOS reset the locale's standard offset
  and whether its summer time is in force. They provide the PRM's territory
  interface — dates and numbers, the alphabet and its tables, collation —
  with RISC OS 5's observed answers where the two differ (the unknown-SWI
  number, collation's flags and numeric runs, carried ordinals).
- **Daylight saving** is RISC OS 5's interface, re-derived from the RISC OS
  Open wiki and the reference machine. The Manager's `Territory_DaylightSaving`
  keeps the state in CMOS, in force and kept by the rules, and asks the
  territory's `Territory_DaylightRules` entry for a year's bounds, so a guest
  territory's rules are its own; it never fails a question, and any refusal of
  bounds is its own error. The UK territory's rules are the session's zone's:
  daylight saving is in force wherever the zone's offset differs from its
  standard offset, in the years 1968 to 2099 genuine RISC OS 5's rules cover.
  Kept by the rules, it changes over at a year's bounds and at each new year,
  and every change is announced by `Service_TimeZoneChanged`.
- `Territory_ConvertTimeFormats` converts between ordinals and five-byte
  times and between local time and UTC, by the territory's time zone and
  either daylight saving as asked, its rules, or an adjustment in
  centiseconds; a local time is read as standard time to ask the rules, as
  RISC OS 5's is. RISC OS 5.30 reads its name though it writes the SWI as a
  number; the emulator names it both ways.
- `Territory_IME` gives no input method. `Territory_Select` and `*Territory`
  make a loaded territory current and issue `Service_TerritoryStarted`,
  setting nothing else up; CMOS keeps the configured one.
- MessageTrans is complete, with file blocks in guest memory; it reads a file
  FileSwitch serves once FileSwitch is in (RO19), and ResourceFS's own
  directly. Its matching, substitution and search order are the PRM's, held
  to RISC OS 5's recorded answers; an escape is expanded from a dictionary as
  RISC OS 5's is, from the emulator's own, which is empty. Where RISC OS's copies are unbounded — a lookup into no room, an
  error into less than its number and a terminator, menus past their buffer —
  nothing is written past the caller's room and "Buffer overflow" is the
  answer; the room MakeMenus reports left is RISC OS's.
- ResourceFS keeps the registered blocks and their files and serves them as
  `Resources:` through FileSwitch, read-only as RISC OS 5's is. The
  Messages module holds the built-in resources:
  - each module's message file, authored in the tree;
  - the Wimp's file-type sprites, `Wimp.Sprites22`, drawn at RISC OS's sizes
    from the TAIRiX file-type masters by `cargo xtask riscos --write-sprites`
    and held to them by the `riscos-sprites` gate, so a Save box shows the
    desktop's own pictures. They are sixteen-bit colour with an alpha mask at
    90 dots an inch, at that one resolution: the 26-bit layout's host pages
    are a megabyte, and RISC OS plots a sprite by its own resolution.
- The system font is not a resource. RISC OS keeps it in the kernel and
  International's tables, and so does the emulator: International defines an
  alphabet's characters from `lib/vdu`'s glyphs, which draw every character of
  every alphabet.
- The keyboard is RISC OS's key-handler protocol behind `KeyV`'s default, and
  InternationalKeyboard with TAIRiX's own layout for each of RISC OS's
  keyboards, drawn from each country's standard layout with its own Alt
  layer. None is taken from RISC OS's layout files. A dead key's accent is
  composed by Unicode's canonical composition.

  Error numbers are genuine RISC OS 5's where it was recorded giving them;
  a condition it never reports takes the lowest number of the PRM's range
  for its family that no recorded error uses. Their texts and the message
  files' tokens are the emulator's own words, the PRM's where it gives one.

## 5. The command line and scripts (RO17, RO19)

- **`OS_CLI` resolution** (RO17) follows RISC OS's order:
  1. `Alias$…` aliases, unless a `%` before the command skips them;
  2. the modules' command tables;
  3. a file found on `Run$Path`, run by type through `Alias$@RunType_XXX`.

  An unknown command is therefore the "not found" error the `Run$Path` fallback
  gives.
- **Run actions** (RO19). FileSwitch runs an application directory's
  `!Run`, an untyped or Absolute file as the application and a Utility from
  the RMA itself, and every other type through the `@RunType` alias RISC OS 5
  starts with — Module (`RMRun`), BASIC, Obey, Command (`Exec`), Text,
  Sprite, Desktop, TaskObey and TaskExec — handed the file's canonical name.
  The first file a context runs settles, by when it was made, how many colours
  its programs see the desktop in (decision 13).
- **Obey** (RO19). `*Obey` reads its file through FileSwitch a line at a time,
  or whole with `-c`, puts the parameters in with `lib/obey`'s substitution
  and runs each line through `OS_CLI`; `Obey$Dir` is the name as given up to
  its last full stop, GSTrans'd as `*Set` sets a string, and is left set. One
  option at most is taken, and a first word only where a name follows it. A program a line runs becomes the
  application, and the file goes on once it exits, as on RISC OS 5; one that
  fails ends the file. A line failing once the file has gone on fails the
  line that obeyed the file, or the program that ran it; a built-in's start
  raises its error as the program's. TaskObey and TaskExec run in TaskWindows (RO48), whose
  commands their run actions name.
- **Commands.** Every `*` command of every built-in module, each arriving with
  its module; the kernel's own are RO17's. Also BootCommands (RO19), the ROM
  module RISC OS 5 keeps the boot sequence's and applications' commands in:
  `X`, `IfThere`, `Do`, `Repeat`, `AddApp`, `AddToRMA`, `ShrinkRMA`,
  `AppSize`, `AppSlot`, `FreePool`, `SaveCMOS`, `LoadCMOS` and `SafeLogon`,
  each answering as RISC OS 5 was recorded answering; `bootcommands.scenarios`
  holds them to it. `Repeat` becomes the application to walk its directory,
  as RISC OS 5's does.
- **Input during work.** The keyboard is the interrupt's work, so Escape
  reaches the kernel while a program reads nothing, and a command that runs
  as long as its work takes the interrupt due at each step. A command reading
  lines waits in place rather than being performed again, so it keeps what it
  has done.

## 6. Filing (RO19)

- **FileSwitch.** Every SWI of `OS_File`, `OS_Find`, `OS_GBPB`, `OS_Args`,
  `OS_BGet`/`OS_BPut` and `OS_FSControl`, each with every reason; its
  commands, configuration keywords, services and upcalls; image filing
  systems on their hosts; each flag of a filing system's information word.
  The `filing` crate's corpus holds it to RISC OS 5 by a logging filing
  system's every entry call. Open-file handles go up to
  RISC OS's bound per session. The SWI numbers, reasons and flags it shares
  with the kernel are the kernel's one table.
- **HostFS.** The session's files appear as one filing system, `HostFS`, whose
  discs are the session's roots:
  - **the shared session's own disc:** the application's documents folder,
    `Home/Documents/RISC OS/` (`plans/BEEB.md` §6). The desktop session grants
    it writable at each session start, without a picker;
  - every subtree handed over at launch: the application, the resource
    applications, a folder from the picker;
  - a `Transfer` disc holding each file delivered by a drop or an open, under a
    directory of its own;
  - `Scrap`, a disc in the worker's memory bounded by the memory policy,
    which `Wimp$ScrapDir` names.

  ResourceFS is `Resources:`. A disc's name is its root's folder name, made
  unique within the session. A folder handed over at launch is held in its
  disc's root, which holds it alone, so its whole name ends in its own.
  HostFS is filing system `&99`; its calls cross `Host::relay` as
  `hostfs::protocol` requests, answered by `hostfs::server` over
  `lib/fscopy`'s tree seam, which the front end runs (RO27, RO28) and hands
  each delivered file with `Server::deliver`. Its read cache keys a
  file's blocks on the version of its data its volume names (identity and
  content generation), and a space in a host name is a hard space. Its open
  files are RISC OS 5.30's HostFS's: one may be deleted, renamed or saved
  over and still closes, its stamp read and written through the file itself,
  wherever its name has gone.
- **FileCore and RamFS.** `RAM:` is RamFS as on RISC OS 5: a FileCore client
  whose disc is area 5, a pool of pages the kernel makes at reset as large as
  `*Configure RAMFsSize` says, within the memory policy. The area's handler
  refuses a resize while the disc holds anything and otherwise restarts RamFS
  on a fresh disc of the new size. FileCore serves each client, guest ones
  included, as an incarnation of its own, over `lib/filecore`, the disc format
  the ADFS driver and the volume probe share. Placement, an open file's growth
  and settling, moves, allocation in whole sectors, disc specifiers, the names
  FileSwitch and FileCore refuse, and how each command reads its disc are RISC
  OS 5's, and `ramfs.scenarios` holds them to it. So are open files: open on
  many handles to be read but on no other while one may write, a locked file
  opened for update only to be read, an open object never renamed while the
  directory holding it may be, a path through a missing directory or a file
  read as nothing there; `open-files.scenarios` holds them. FileCore's own
  facilities are RISC OS 5's too, `filecore.scenarios` holding them:
  `OS_FSControl` 52's depth-first search and the two ways its buffer runs
  out; the defect lists, the boot block's sorted under their check byte or a
  disc's map's sector by sector, and a defect mapped out in whole sectors to
  the least fragment, joining a defect it meets and taking a sliver beside
  it; `*Compact` moving only one-piece fragments, the topmost file into the
  lowest gap, the file above the gap sliding into it, or the fragment above
  it to the last gap's end, a directory never down; `FloppyStructure`'s
  flags, its one-zone stream across a disc of more zones and its defect
  sweep; `LayoutStructure`'s root named after the disc, with no boot block;
  `DiscFormat`'s layouts; a big directory's name heap in entry order, the
  disc-address table below its tail, and its stored name rewritten when it
  is renamed. Where RISC OS 5 5.30 is itself faulty the bridge is sound:
  `LayoutStructure` lays out zone 0, which RISC OS 5 leaves without a
  fragment, and refuses an old-map record; a defect list is held to what the
  boot block holds; and the inputs on which RISC OS 5 aborts are answered.
  A record describing more disc than its zones or an image file reaches is
  refused, and `OS_FSControl` 52 enters each directory once, so a broken
  disc naming one from within itself is searched once. Under all of them,
  `lib/filecore` never lets an object reach the disc's own structures: no
  small file shares the map's fragment, an address in the defects or ahead
  of the root in the map's fragment is refused, and a map giving out space
  past the disc's end is refused when opened.
  Two facts no guest can record stand as designed: `DiscOp64`'s block, which
  needs a FileCore instance, and an old map's defects, which no RAM disc has
  (the lists are empty and a defect refused). A fixed directory renamed
  keeps the name it was made with, its parent rewritten when it moves:
  RamFS's directories are big, so no rename of a fixed one was recorded.
- **Its corpus.** The scenarios that need a filing system join the corpus
  with FileSwitch, holding what genuine RISC OS 5 was recorded giving through
  a file of type `&123` registered with ResourceFS: `*Load` with no
  `@LoadType` for it `&409`, `*Dump` past its end `&B7`, `*RMLoad` of it
  `&100`, input redirection from a file never registered `&D6`; `*L.` and
  `*Lo.` naming `*Load`, `*Li.` `*List` and `*T.` `*TV`, `*D.` refused with
  `&113`; and `OS_File` 5 on a ROM resource reading the stamp
  `&5B56B17646`.
- **The user's own RISC OS disc.** The documents folder is where the user keeps
  RISC OS applications and files, and it holds `!Boot` as RISC OS 5 lays it
  out:
  - `Choices`, which is `Choices:`;
  - `Resources`: the user's own `!System`, `!Fonts` and their kin;
  - the boot sequence's `PreDesk` and `Tasks`, run when the shared session
    starts (decision 16).

  The emulator makes `!Boot`'s skeleton where the disc has no `!Boot`, and
  never writes over the user's files. `System$Path` is set in every session
  before anything is booted, or before a machine's program, which nothing is
  booted for, to the ROM's resources, since programs are
  written to stop where it is not; the user's `!System`, booted with the rest
  of `Resources`, sets it to itself. The boot sets the boot and choices
  variables as the boot application does, obeys `PreDesktop`, then runs each
  object in `PreDesk` — files by their type, then directories by their
  `!Run` — keeping each failure and going on, a program it starts becoming
  the application and the boot resuming once it exits; a `!Boot` that is a
  file is run instead. The desktop half follows, as RISC OS 5's desktop
  boot runs it through the Filer: each application in `Resources` booted,
  then each object in `Tasks` run as a task of its own (RO39).
  - **Discs.** HostFS's roots reply names the shared session's own disc
    first. A session with none keeps `Choices:` on a memory disc beside
    `Scrap`, under the same bound, and runs no boot.
  - **Getting the folder.** The grant is asked for as the application starts
    and answered to its icon-bar slot, so it needs no window. The boot
    sequence and every program wait for it.
  - **A refusal.** A refusal leaves the session with `Choices:` in the
    worker's memory, and the session window says why.
- **Names.**
  - **Spelling.** RISC OS and TAIRiX spellings convert through
    `lib/fsmeta::preset::acorn`'s one conversion: the `.`/`/` and space/hard
    space exchanges, RISC OS Latin-1 ⇄ UTF-8, and the reserved bytes. A name that cannot round-trip
    is RISC OS's "bad name" error, never a mangled name.
  - **Case.** Lookups ignore case and preserve it, as FileCore's do. An exact
    match wins. Two names differing only in case, with no exact match, are
    refused as ambiguous, never guessed.
- **Metadata.** A file's filetype, load and exec addresses, attributes and
  datestamp come from one of three places, in order:
  1. its volume's `acorn.*` attributes, where the volume keeps them;
  2. the `,xxx` suffix, read and written;
  3. otherwise, the canonical filetype of its TAIRiX content type, or of the
     nearest broader type that has one (RO3, made public here), and else
     Data.

  Stamps convert through `Time64` and are range-checked: a stamp a format
  cannot hold is an error, never truncated.
- **Confinement.** Everything resolves beneath its root through the front end's
  confined resolver. A link that leaves the root does not resolve, and a write
  is refused where its grant does not allow writing. TAIRiX errors map to RISC
  OS's: not found, locked, access violation, disc full, write-protected.
- **Transport.**
  - **Requests.** Bytes cross as bounded relay requests on handles the front
    end minted over the grants. The front end serves them on a worker of the
    session's own, never its window loop, so one session's slow filesystem
    holds up no other's.
  - **The read cache.** The worker keeps a `lib/reclaim` read cache under a
    seed the front end draws.
  - **Writes and ensure.** A write is answered once the front end has written
    it, so a failed write is the guest's error. `OS_Args` ensure is a sync.
  - **Waiting.** A context waiting on a relay is parked, and the worker runs
    another.
- **Choices.** `Choices:` is `!Boot.Choices` on the user's own RISC OS disc, as
  on RISC OS 5, so a guest's choices are files the user sees and backs up with
  the rest. An isolated session's `Choices:` is in the worker's memory and
  ends with it.

## 7. BBC BASIC V and VI (RO20)

- **The interpreter.** BASIC is the `basic` crate's two built-in modules,
  BASIC and BASIC64, each started as the application by `*BASIC` or
  `*BASIC64`. It is a resumable machine: the program, every variable, every
  frame, every value an expression is working on and the place it has
  reached live in guest memory, so it runs on explicit stacks and never
  recurses on the host. A hostile program's depth therefore ends in BASIC's
  own "No room", never the host's stack, and every statement boundary is a
  point it can stop at and be resumed from, which RO27's scheduling takes.
  It reaches guest memory only with its caller's rights, as BASIC runs in
  User mode, so memory only the privileged modes may touch aborts.
  - **Worked out in place.** An expression that never leaves BASIC is worked
    out without the guest's stack, to a fixed depth (`machine/quick.rs`): one
    that calls a routine, draws from `RND`, or comes to an error is begun
    again on it, so there is one answer and one place an error is raised.
  - **Looked for once.** What a name in the program names, a variable or a
    routine, is remembered by where the program names it and held to the
    program's own words there, so an edited line is looked up anew; `CLEAR`
    lets go of it all (`machine/references.rs`). A line's number is found
    when something asks for it.
- **Recording.** Each part is recorded before it is built. The harness's
  numbers part has genuine BASIC V and BASIC VI evaluate its cases and
  records the bytes of each answer (`tests/riscos5/numbers.txt`); later parts
  run fragments and record what each prints, the bytes of the values it leaves
  and the memory it touches, a message by the kind a calibration line shows
  it to be (§17). The replay holds the emulator's BASIC to each.
- **Programs.**
  - Tokenising and listing are `lib/openbasic`'s (RO7). The program text is
    tokenised lines in BASIC V's layout: `&0D`, the line number, the length
    and the line's bytes, ending `&0D &FF`. That covers the line-reference
    encoding and the three extension tables.
  - `LOAD`, `SAVE`, `CHAIN`, `TEXTLOAD`, `TEXTSAVE`, `CRUNCH`, `LIST` and
    `LISTO` work byte-exactly on real programs. A text program is tokenised on
    load.
- **Workspace in guest memory.** PAGE, TOP, LOMEM, HIMEM and END; the heap and
  the BASIC stack; the resident integers and `@%`; the variable catalogue and
  every value format, laid out as BASIC V lays them out. Software reaches these
  through `CALL`'s parameter list, indirection, `DIM` blocks and string
  information blocks. The interpreter's name index is a derived cache.
- **The language.** Every statement, function, operator and command of RISC OS
  5's BASIC V. That includes:
  - whole-array operations, `SUM` and `SUMLEN`;
  - `CASE`, `WHILE`, `REPEAT`, multi-line `IF`;
  - `PROC` and `FN` with `LOCAL`, `RETURN` parameters and array parameters;
  - `LOCAL ERROR` and `RESTORE ERROR`, `LOCAL DATA` and `RESTORE DATA`;
  - `LIBRARY`, `INSTALL` and `OVERLAY`, one routine search over the
    program, each kind of library and the overlays in turn
    (`machine/libraries.rs`); `QUIT`;
  - the graphics statements (§8); `SOUND`, `BEATS`, `TEMPO`, `VOICES` and
    `STEREO` (§11.1); `MOUSE`;
  - files, `GET$#` and `INPUT#`, `TIME` and `TIME$`; `TRACE`.

  Every loop's end, and an error's return to its handler, takes the stack
  back by the one rule recorded for it: a loop's end closes what was left open
  inside it and puts back what a `LOCAL` in it saved; an error puts back
  nothing.

  BASIC VI is the same language over eight-byte reals. Where RISC OS 5's
  BASIC is itself faulty the bridge's is sound: a local array dimensioned in
  a loop's body is undimensioned again as each pass ends, where RISC OS 5
  leaves it naming the block the loop let go; `END=` moves every pointer into
  the stack with it or is refused (`machine/moving.rs`), where RISC OS 5
  loses some; and an overlay that has outgrown its room is refused, where
  RISC OS 5 loads it over the variables.
- **Numbers.** Integers are 32-bit.
  - BASIC V's reals are five bytes: a 32-bit mantissa, little-endian, its top
    bit the sign, then an excess-128 exponent; only the all-zero pattern is
    zero. Its arithmetic is BASIC V's to the bit: each result rounded once to
    nearest with ties to odd, but a subtraction keeping the larger operand's
    exponent truncated and an operand more than 32 places below the other
    ignored; an integer power from −64 to 63 by squares. `RAD` and `DEG`
    multiply by its own `PI`/180 and 180/`PI`, `INT` refuses a magnitude of
    2^31 where an assignment takes −2^31, and every function refuses where
    BASIC V does: `Accuracy lost` from 2^23, `Exponent range` from 89.5.
  - Its transcendentals — `SIN`, `COS`, `TAN`, `ATN`, `ASN`, `ACS`, `EXP`,
    `LN`, `LOG` and a real power — are rounded correctly, where BASIC V's are
    a place or two off and more near a multiple of π/2. The replay holds them
    to two places and those an argument's last place is magnified into, as
    RO11 holds the FPA to FPEmulator. A power whose exact value overflows is
    `Number too big` where BASIC V's own approximation stays below the
    largest value.
  - BASIC VI's reals are doubles kept as the FPA transfers them, the high
    word first. Its arithmetic and functions are the FPA's (RO11) under the
    program's own floating-point status, an exception it traps being the
    floating-point emulator's error; only a division by zero is BASIC's.
  - Text: `VAL` and a literal read every digit in BASIC V, with two exponent
    digits, rounded correctly where BASIC V, keeping a little less than
    every bit, reads a value at or just above a tie a place low; the replay
    holds it there to 2^-6 of a place. BASIC VI reads the first 19 digits
    through a packed decimal load, with three exponent digits. `STR$` and `PRINT` write BASIC V's exact value rounded half up,
    and BASIC VI's packed decimal store's 17 digits rounded half up again,
    under `@%`: the general, exponent and fixed layouts, digits bounded at
    11 and 18, the exponent left-justified in three places and four, the
    decimal comma flag, and `STR$`'s own flag.
- **The machine interface.**
  - `CALL` and `USR` enter code with the documented registers: A%–H% in R0–R7,
    and BASIC's workspace, parameter list and count in R8–R10. The routine
    table BASIC offers called code is on host pages.
  - `SYS`: names resolve through `OS_SWINumberFromString`, with string and
    number arguments, and `TO` with the flags.
  - `OSCLI` and `*` lines.
  - `POS` and `VPOS`, and the prompt's choice of opening a line, read the
    text cursor through `OS_Byte` 134, which the VDU drivers answer. A
    session without them has `POS` and `VPOS` meet the OS's error and the
    prompt take the cursor to be at a line's start, as genuine BASIC finds
    it under output redirection.
- **The assembler.** `[` … `]` with `OPT`, labels, `ADR`, the `EQU` and `DC`
  directives and `ALIGN`, accepting the mnemonics RISC OS 5's BASIC assembler
  accepts. It encodes through `arm`'s tables (§2.2).
- **Errors and the editor.**
  - Error numbers are BASIC V's, and each message says what BASIC V's says
    in the emulator's own words, authored in the tree (decision 3);
    `REPORT$`, `ERR` and `ERL`; Escape.
  - The prompt runs in a screen window (decision 10), with `AUTO`, `RENUMBER`,
    `DELETE`, `HELP`, `LVAR`, `NEW` and `OLD`; every command is a syntax error
    in a running program, as recorded. `HELP`'s topics are the emulator's own
    words.
  - `EDIT` issues the two commands RISC OS 5's BASIC does, ensuring the
    separate ARM BASIC Editor module from `System:Modules` and starting it.
    BASIC holds no editor of its own; RISC OS 5 provides none, and none is
    planned: a user's own copy of the module is guest code like any other.
- **Recording.** `tests/riscos5/` holds four corpora the reference harness
  records from genuine BASIC V and BASIC VI and the replays hold the crate
  to: the numbers' answers, programs run with `-quit`, assembler lines each
  assembled alone, and sessions typed at the prompt, whose messages a
  calibration session tells apart by kind.
- **Divergences.** Each deliberate divergence is recorded with its test, as in
  `plans/BEEB.md` §3:
  - the banner, the copyright text, `HELP`'s topics and the routine
    addresses are the emulator's own; the documented interfaces are
    reproduced;
  - BASIC V's transcendentals and its readings at a tie are rounded
    correctly (§7, Numbers);
  - a nested `[` inside a function an assembler operand calls assembles as it
    would anywhere, where genuine BASIC corrupts the outer instruction;
  - memory BASIC never wrote reads as nought, where genuine BASIC leaves what
    was there before: the resident integers at the start, a `DIM` block's
    unset bytes;
  - an error under a handler whose own routine has returned leaves the stack
    where it was met, where genuine BASIC goes back to where the routine was,
    and an overlay too long for its room is refused
    (`tests/interpreter.rs`);
  - `END=` moves what genuine BASIC loses or refuses to
    (`wimp/tests/tasks.rs`).

## 8. Graphics (RO21–RO25)

- **Modes.**
  - Numbered modes come from `lib/vdu`'s one table, with their geometry.
    Mode strings and selectors are `OS_ScreenMode`'s. A selector is shown at
    any size its screen memory holds and any rate from 40 to 160 Hz, whatever
    timings the monitor has, since the display is a window. Its lines are whole
    words, and colours that are another depth's are taken for its own depth's.
  - Depths: 1, 2, 4 and 8 bits per pixel palettised, and every direct-colour
    format RISC OS 5 defines.
  - Screen banks: `OS_Byte` 112 and 113.
  - Screen memory for direct writers is in guest memory (§3). There is no
    VIDC (decision 1).
  - The current monitor type, started from the configured one, is the VDU
    drivers': `*Configure MonitorType` sets it as it writes CMOS, and
    `OS_ReadSysInfo` 1 reads it, where without VDU drivers both stand on CMOS
    alone. The VDU status `OS_Byte` 117 reads is theirs too.
- **The VDU stream.**
  - Every code 0–31 and 127 with its parameter count from `lib/vdu`, VDU 23
    and its sub-codes, text and graphics windows, origins, the text and
    graphics cursors, paged mode, and output through WrchV.
  - Colours: `COLOUR`, `GCOL`, `TINT`, `OS_SetColour`, ECF patterns. The
    patterns lie where `OS_ReadSysInfo` 6's items 72, 73, 83 and 84 put them
    on RISC OS 5, zero page's `&1480`, `&14C0`, `&11FC` and `&11F8`, since
    software that reads them there writes them there.
  - Characters: the system font, with characters redefinable.
  - Cursor editing: with `OS_Byte` 4's default state the arrow keys enter
    copy-cursor editing in `OS_ReadC`, Copy reading the character under the
    second cursor, until a carriage return reaches the VDU, as the PRM's
    character input chapter sets out.
  - `VDU 1,n` reaches the printer even where the printer is otherwise
    disabled, as `OS_Byte` 3's printer bits leave it.
  - `OS_WriteN`, with the VDU the only stream, writes straight to the VDU
    drivers rather than through WrchV a character at a time, as the PRM
    says; with another stream active it goes through WrchV.
- **`OS_Plot`.** Every plot code, each pixel rule pinned by recorded
  observation:
  - moves and dotted lines with their end rules; points;
  - triangles, rectangles and parallelograms;
  - circles, their squared radius softened by its root; ellipses in RISC OS's
    fixed point, the width's ratio to the height to eight fractional bits,
    each row's root to eight, the shear stepped at sixteen and cut toward
    nought, a row widened to meet the one above where the shear parts them;
  - arcs ending where the ray toward the end point leaves the circle, moved
    up its column to the outline; sectors whose rays run a pixel past a
    corner of the circle where the sweep closes on them, in the end's first
    and third quadrants and the start's second and fourth; segments whose
    chord runs to the end direction's meeting with the circle, cut toward
    nought, and on to the row nearest the true meeting in the first and
    third quadrants — the one rule not held exactly, an accepted known
    difference: about one recorded geometry in eight differs from RISC OS 5's
    by a pixel or a few at the chord's end, mostly where the arc ends in the
    second or fourth quadrant (RO21.2);
  - the two flood fills; block copy and move;
  - every GCOL action.
  - Every shape is worked out within the window alone — lines and polygon
    edges from their places along them, a round's rows as asked for, a ray's
    exit by halving — so a guest's shape far larger than the screen costs
    what the window holds. A point more than 2²⁸ pixels out is held there.
  - `PLOT` &E8–&EF plot the system area's selected sprite: the foreground
    by its GCOL action, the background and inverse its shape as
    `OS_SpriteOp` 48 does.
- **The cursors** are drawn over the screen by the front end, never EORed
  into its memory as genuine RISC OS does, so a program reading its screen
  never meets them there: the one deliberate departure from RISC OS 5's
  screen.
- **Sprites** (RO22):
  - `OS_SpriteOp`, every reason, on system and user areas by name or pointer.
    Areas', headers' and mode words' layouts and forms are `lib/image`'s sprite
    structures; the pixels a mode word gives are read by RISC OS 5.30's recorded
    rules. A walk takes no more sprites than the area counts, each on a word.
    The area's size word gives only the room past what is held, the bare
    difference, as RISC OS 5.30 reckons it, so one never set gives all there
    is. A sprite is held
    whole — its bits, its blocks within it, memory behind it — before it is
    plotted or reshaped, reasons 41 to 44 taking its control block as it stands
    as RISC OS 5's do; one that does not hold together is refused where RISC OS
    5 reads on, a change reads its control block again once a module has
    answered for its mode, and a change is checked whole before it is begun.
  - Plotting is the emulator's own path into the destination's format: masked,
    scaled and transformed, with translation tables, alpha and colour mapping,
    each pixel rule pinned by recorded observation. Onto a deep destination a
    blend mixes each channel from the source pixel's own form, an eight-bit
    source at 256ths of its weight and a narrower one at the whole weight,
    its bits repeated where the destination's are wider. Onto a palettised
    destination a blend, a JPEG and a colour mapping match through
    ColourTrans's 32K table and BlendTable's rule (RO23.6). A matrix plot is
    the parallelogram Draw makes of the source rectangle's corners, held to
    the sprite, through `Draw_TransformPath`, as genuine SpriteExtend has
    Draw make it (RO24.3). Accepted known differences:
    a transformed plot stepping unevenly through source rows can take the
    neighbouring row at an exact tie, about a pixel in a hundred; a JPEG's
    pixels are `lib/image`'s, undithered; wastage is zeroed where RISC OS 5
    copies bytes from beyond a rectangle or row; the rest are on the docs
    page.
  - Output redirection to a sprite or its mask; screen save and load.
  - SpriteExtend's JPEG SWIs, through `lib/image`'s JPEG decoder, which gives
    the raster as stored as RISC OS 5's SpriteExtend reads it.
  - SpriteUtils' commands, their listings in the emulator's own words.
- **ColourTrans** (RO23): every SWI, pinned by observation.
  - **Matching.** A colour is matched by squared error weighed by the
    loadings, a grouped 256-colour palette at VIDC1's four bits a channel. A
    palettised match goes through the calibration, which is interpolated in
    16.16 and summed before it is cut. While output goes to a sprite with no
    palette, the screen's mode and palette are matched.
  - **The 32K rule.** It is the nearest entry by five-bit differences, with
    each colour's own cell taking its last entry. The standard palettes, the
    default of 256 colours and the desktop's sixteen, have the tables RISC OS 5
    keeps ready made, each cell matched by the default loadings, held to their
    recorded checksums. ColourTrans,
    InverseTable and BlendTable share it through `vdu/src/inverse.rs`. The
    current palette's table is of the palette as it is, not as last matched.
  - **Palettes as held.** Words keep the low byte they were given, and
    `OS_ReadPalette` reports how each entry shows. A sprite's palette is read
    no further than its pixels' colours.
  - **Tables' flags.** `SelectTable` reads R5 only for a sprite,
    `GenerateTable` always; neither takes the current palette for a sprite
    with none, whatever bit 1 asks.
  - **The rest.** The HSV, CMYK and CIE models, and the font colours' ramp
    rule.
  - **InverseTable and BlendTable** are provided. BlendTable matches a
    destination of fewer than 256 colours by plain squares, the last of
    equally near.
  - **SpriteExtend onto palettised destinations** translates each source
    pixel to a colour number first, then mixes as BlendTable does, an alpha
    on 256 colours in five-bit form, and matches through the 32K table or,
    below 256 colours, BlendTable's rule, an alpha's share in steps of 32.
  - Known differences are on the docs page.
- **Draw** (RO24), the `draw` crate:
  - Every SWI is `DrawV` with R8 its index; the convenience calls re-enter it
    as `Draw_ProcessPath`, so a claimant sees what RISC OS's shows it.
  - A path streams through RISC OS's stages in its order — closed, flattened,
    dashed, thickened, flattened again, transformed — into an output buffer, a
    count, a box, the path itself, or the fill, each stage handing on what it
    makes as it makes it, every element a step the host may stop.
  - Flattening is RISC OS's own recorded bisection, not `lib/bezier`'s, whose
    pieces are not RISC OS's; the fill scan-converts to RISC OS's pixel
    classes, its store bounded by the memory policy.
  - DrawFile checks a file whole, then renders each object through Draw,
    ColourTrans, SpriteExtend and the Font Manager.
    Each walk of nested groups and tagged objects overflows its supervisor
    stack where RISC OS 5.30's does, so no file nests deeper than the host's
    own stack follows.
    The file's layout is `lib/drawing`'s Draw format layer
    (`riscos::format`), which the drawing editor's reader and writer share.
  - Known differences are on the docs page.
- **The Font Manager** (RO25): every `Font_` SWI.
  - **Names and faces.** Fonts are named by RISC OS identifier
    (`Family.Weight.Style`). The standard families map to TAIRiX faces through
    `lib/drawing`'s one map (RO4). Those faces' outlines and metrics come
    through the font service's glyph protocol, relayed by the front end.
  - **Guest fonts.** Acorn outline fonts and metrics a guest supplies on
    `Font$Path` are decoded and rasterised in the worker.
  - **The path.** `Font$Path`'s elements are read as FileSwitch reads a
    path's, every space dropped. `*FontInstall`, `*FontRemove` and
    `*FontLibrary` take their directory GSTrans'd; the first two refuse a
    prefix ending in neither `.` nor `:` (&228), and `*FontLibrary` keeps a
    space after the directory in `Font$Prefix`, as RISC OS 5.30 does.
  - **Text.** Encodings (Base0, the Latin sets, UTF-8). `Font_Paint`'s control
    sequences, kerning and matrices.
  - **Colour and output.** Anti-aliasing to the colour ranges `Font_SetFontColours`
    and ColourTrans give. `Font_SwitchOutputToBuffer` writes to Draw objects.
    `ColourTrans_SetFontColours` in a mode of 256 colours or more calls
    `Font_SetPalette`. What it passes there is pinned with the Font Manager.
  - **The cache.** Bounded by the memory policy.
  - **The desktop font.** It is the TAIRiX interface face. The session's
    `Config` carries it — the font service's family and a size in sixteenths
    of a point, the shipped themes' family and no size where the host has no
    desktop. The `Desktop` ROM family resolves to it, and the Font Manager
    sets `Wimp$Font` to `Desktop.Medium` and the size variables where unset.
    The front end (RO28) fills it from the desktop notice's text, its size in
    points through the family's line box. The Wimp (RO39) reads the variables,
    answers `Wimp_ReadSysInfo` 8, and broadcasts `Message_FontChanged` when
    the desktop's text changes, the faces found again.
  - **DrawFile's text** and text areas go through it, pinned against genuine
    RISC OS.

## 9. The Wimp and the Toolbox (RO39–RO45)

### 9.1 Tasks, memory and polling (RO39)

- **Outside the desktop** the WindowManager module (the `wimp` crate) answers
  as RISC OS 5's does. `Wimp_SlotSize` reports the application space below
  the memory limit as the current slot, which only a task's own slot
  changes, and keeps the next in whole pages; `*WimpSlot` refuses a `-min`
  past the current slot and sets `-next`. The sprite pools are the ROM pool
  of the module's own sprites and the RAM pool, in the RMA, that
  `*IconSprites` and `Wimp_SpriteOp` 11 merge files into, a name tried with
  the Wimp's suffix first; `Wimp_SpriteOp` passes on the reasons RISC OS 5
  passes on, and `Wimp_BaseOfSprites` gives both pools. `*Pointer` sets the
  pools' `ptr_default` through `OS_SpriteOp` 36, or turns the pointer off.
  A program that is no task is refused `Wimp_SendMessage`,
  `Wimp_AddMessages` and `Wimp_RemoveMessages` with "Invalid Wimp operation
  in this context", and ends where it polls, as RISC OS 5 has it. A call of
  the desktop's half not yet provided is refused, naming itself.
- `Wimp_Initialise` takes every known version, with its message list; a
  program that initialises again replaces its task, and a context's end
  closes the task it ran.
  - **The tasks share the processor as RISC OS's do** (decision 10). Each is a
    context of its own, but one holds the processor, from its poll's return
    to its next poll, while every other waits in its poll, so no two tasks'
    code interleaves. A program that calls `Wimp_Initialise` while a task
    holds the processor waits there until the Wimp lets it in, ahead of any
    event. A poll that cannot wait — one the kernel could not perform again —
    keeps the processor, given only what the Wimp's order picks for it.
  - Each task has its own slot (§3). In the desktop a program's
    `Wimp_SlotSize` moves its slot, a task or not yet one, through the free
    pool in whole pages, wholly or not at all, as the active object itself so
    the program is not asked; it leaves the slot of one whose memory limit is
    not its end. A task's change is broadcast as `Message_SlotSize`, and that
    of a program that is no task told to none. R2 is the free pool as it
    stood before the call. Outside the desktop is the kernel's own context,
    where a single-tasking machine runs its program. `*WimpSlot` grows the
    slot to `-min` and shrinks it to `-max` as `Wimp_SlotSize` changes it,
    refusing a `-min` it still falls short of. SharedCLibrary grows a
    desktop program's slot past its heap only where the program's stubs
    allow it (§10). `Wimp_ReadSysInfo` 0 counts, for a program in the
    desktop, the twelve tasks RISC OS 5.30's ROM desktop runs, which the
    TAIRiX desktop stands in for.
  - `Wimp_StartTask` runs the new task until its first poll.
  - **The command window** (RO39.7). A program the desktop starts — by
    `Wimp_StartTask`, the Filer's commands or a launch — has a command window
    titled with its line, as RISC OS 5.30 gives each: its screen is out of
    sight until the program first writes to it, so a task's start opens no
    window, and `Wimp_Initialise` closes it unseen. `Wimp_CloseDown` gives the
    program one again, untitled. `Wimp_CommandWindow` opens one with a title
    of the program's own, marks one used, or closes one, with the prompt or
    without it. A program whose window was used holds it at its end with a
    prompt any key or click answers, as RISC OS 5.30 holds the desktop: the
    kernel runs a SWI a module names as a context's last act, before its end
    is told, its exit code or error kept. Only the program's own context
    waits.
  - **The desktop's mode from the start** (RO39.9). A program the desktop
    starts is in the desktop's mode from its first instruction, as RISC OS
    5.30 starts one, so one sizing its buffers from the mode it starts in —
    !CloseUp's screen grab — fits the desktop's screen. Its screen is the
    desktop's screen memory, and its command window a text window over it:
    the cells wholly within the box from an eighth to seven eighths of the
    screen across and from nine to twenty-three thirty-seconds of it up, in
    OS units, as RISC OS 5.30 placed one on every desktop it was probed at;
    the graphics window stays whole. Its first output clears the box white
    and writes in black, set as `OS_SetColour` sets them, the VDU variables
    keeping the mode's colours, as RISC OS 5.30 does. The display shows the
    box, or the whole screen once the program's text window reaches past it,
    as !HForm's `VDU 26` takes the screen; its damage, cursor and pointer are
    from that part's corner, and a pointer place the host gives is moved by
    it. Every context showing the
    desktop draws on the one screen memory, so what the box shows is kept,
    in room made as it opens, while its context is set aside, and put back
    unwatched by the display as the context runs again: no program needs a
    screen of the desktop's size. `Wimp_Initialise` leaves a written
    window's windows the whole screen at once and any other's at the task's
    first poll, and `Wimp_CloseDown` gives the box again with the cursor at
    its corner.
  - `Wimp_ClaimFreeMemory` lends one claimant at a time a dynamic area of
    its own, grown from the free pool to what is asked up to 4 MB and given
    back to the pool only while no one holds it, privileged code's alone, as
    RISC OS 5.30
    lends one; a claim past the area's most is refused with that most.
    `Wimp_SetWatchdogState` is refused as RISC OS 5.30 refuses every program
    it was seen called by.
  - **Commands and configuration** (RO39.8). The configuration keywords are
    kept in CMOS in RISC OS 5.30's fields, a value past one's reach made its
    nearest; the Wimp reads them as it needs them. What concerns the RISC
    OS look — `*ToolSprites`, `*WimpVisualFlags`, the font, the icon bar's
    and the furniture's settings — is checked and kept, the TAIRiX desktop
    drawing its own. `Wimp_ReadSysInfo` answers what it can model and
    refuses the reasons RISC OS 5.30 answers with its own workspace.
- `Wimp_Poll` and `Wimp_PollIdle` give the processor to the task the Wimp's
  order picks across the tasks, as genuine RISC OS 5.30 was probed giving it:
  a program waiting to become a task; a poll word of high priority; the
  queue's first entry (§9.2); a poll word; a null event. Poll words and null
  events go to the tasks in turn, from the one after the last given the
  processor. A poll word must lie outside application space, so the session
  can read it after every turn while its task waits. The pre-filter
  `Wimp_RegisterFilter` set is called once a poll, with the mask it may
  change, and the post-filter for each event the poll would give, which it
  may change or claim. A poll performed again redoes none of its work, so
  nothing its redraws, acts and filters called or relayed bars its waiting:
  the first redraw of the desktop's text may scan `Font$Path` through HostFS
  and the poll still waits, as !T1ToFont's and !Usage's do.
- The Task Manager's SWIs are provided. **The session window** is a native
  TAIRiX window that does the Task Manager's job: each task's slot and the
  shared areas' use, quitting a task, the command line (RO48) and settings.

### 9.2 Messages

- **Delivery.** Everything `Wimp_SendMessage` sends, messages and events
  alike, goes behind everything sent before in one queue. A broadcast is
  given to the tasks alive when it is given, in the order of the task table,
  the sender among them; a message or event its task masks is lost, as is a
  message its task's list does not take. A recorded message its receiver
  neither answers nor acknowledges by its next poll goes on at the queue's
  front, to a broadcast's next receiver or back to its sender.
  `Wimp_AddMessages` and `Wimp_RemoveMessages` change a task's list, and
  `Message_Quit` is always taken.
- **Inside a session.** Every standard protocol runs as on RISC OS: data and
  RAM transfer, the clipboard, drag claims, interactive help, iconising,
  changes of mode, palette and font, TaskWindows, quitting.
- **To the desktop.** Messages meant for RISC OS's Filer, Pinboard and Switcher
  are bridged, since the desktop is TAIRiX's: `Filer_OpenDir` opens the file
  manager on the granted folder.
  - **The Filer** (RO39.6) is the filing crate's, beside the HostFS whose
    roots it maps, and takes each command with the syntax and refusals RISC
    OS 5.30's gives. `*Filer_OpenDir`, and `Message_FilerOpenDir` and
    `FilerOpenDirAt` broadcast — the Wimp runs the command on their name in
    a context of its own, as RISC OS 5.30's Filer opens one from its poll,
    acknowledging nothing — show a directory on one of the session's
    discs through the desktop's reveal of a location the front end mints
    from the disc's own grant: the worker names a root and a path beneath
    it, never a handle, and the desktop decides whether to show it. A
    directory that is missing, a file, or on a disc of the session's own
    (`RAM:`, `Resources:`) is said in a box from the Filer, as RISC OS 5.30
    says one it cannot read. `*Filer_CloseDir` closes nothing: the file
    manager's windows are the user's. The TAIRiX desktop is always there,
    so no Filer command is refused for want of one, and `*Desktop_Filer`,
    `Desktop_Pinboard`, `Desktop_RAMFSFiler` and `Desktop_ResourceFiler`
    are refused as RISC OS 5.30 refuses them outside `*Desktop`.
  - **Preferences stay the user's.** `*Filer_Truncation`, `Filer_Options`,
    `Filer_Layout`, `Filer_DClickHold`, `Filer_Visibility`, and the
    Pinboard's `*Pin`, `BackDrop`, `AddTinyDir`, `RemoveTinyDir`,
    `PinboardOptions` and `Pinboard` are validated as RISC OS 5.30 validates
    them — a missing object or a bad switch refused alike — and change
    nothing outside the session: the desktop's file manager, pinboard and
    backdrop keep the user's own settings, so a session's boot sequence
    cannot rearrange them.
  - **Filer_Action** runs a copy, move, delete, access, type, count, stamp
    or find that FilerSWIs' `FilerAction_` SWIs hand it, in the session
    through FileSwitch, as a task of its own whose window shows its
    progress, a step between polls so the session stays live. It is the
    host's code: `Wimp_Initialise` and `Wimp_Poll`, which may wait, it makes
    through a stub in its module that comes back to it. Its work is a walk
    of units — an object met, a directory read, a directory left, a file's
    32 KiB chunk — each kept until done, so an error is tried again, skipped
    or abandoned; the operations shown against the whole are measured
    first. Its window shows after a second's work, at once where verbose or
    confirming, and for a question, an error or a find always; it stays at
    the end for a count, a verbose operation, or locked objects left. A copy
    or move onto or into itself is refused before any of it is done.
  - **FilerSWIs** sends what its SWIs are given from their caller, as RISC
    OS 5.30 lays the messages out: the directory at once, the leaves kept,
    one keeping for every task, until the next would not fit or the
    operation starts. What no message holds is refused as a buffer
    overflow.

### 9.3 Windows (RO40)

- **Creating and opening.**
  - `Wimp_CreateWindow` takes every flag, the new-format bits included.
  - A window's handle is a byte past its record in the RMA, a block that
    never moves, its icons charged to another: "Wind" and the owner's task
    number there as RISC OS 5.30's record starts, so a program reading
    through a handle, as BASIC menu code does, reads memory that is there.
  - Opening, closing and deleting; extents and scroll offsets.
  - `Open_Window_Request` stays the guest's to answer. The user's moves,
    resizes, scrolls and restacks reach it as the request RISC OS would send,
    one outstanding at a time and then for the latest of each
    (`tairix_riscos_app::asks`), what the user left alone being as its task
    has it. The desktop's window follows what its task then opens.
  - A window may go where RISC OS 5.30 lets it, probed: one opening is put
    wholly on the screen; an open one leaves it by the edges `*Configure
    WimpFlags` frees, all of them as it starts; its flag bit 13 keeps it on
    and bit 6 frees it of every bound. Its size is bounded as RISC OS's is, by
    its work area, by the least its definition, title and furniture give, and
    by what fits.
  - **Backdrops.** Flag bit 11 keeps a window behind those without it as RISC
    OS's stack does. One with no furniture over all the screen above the icon
    bar is how a program draws on the desktop itself: it is told as what its
    task has drawn that is not its ground, with the ground that encloses
    (`wimp/src/backdrop.rs`), and shown in a window attached to the desktop
    (RO33.9), so the wallpaper shows round it and takes the pointer there.
- **Redraw and update.** `Wimp_RedrawWindow`, `Wimp_GetRectangle`,
  `Wimp_UpdateWindow`, `Wimp_ForceRedraw` and `Wimp_BlockCopy` work over each
  window's work area, held in its TAIRiX surface. Only the rectangles drawn
  cross to the front end.
  - Each rectangle is drawn on the virtual screen, the desktop's screen
    memory (§3), as RISC OS draws on its one screen: what the surface shows
    there is put on the screen before its task is given it, and kept in the
    surface once drawn. Every drawing call takes the screen's own
    coordinates, a store straight into the screen's memory included, and
    what a task reads back of the screen, through the drivers or from its
    memory, is its window's. Each rectangle's graphics window counts from
    the task's origin, its graphics colours are the work area's own and its
    text goes at the graphics cursor, as after `VDU 5`; a loop's end leaves
    both windows the whole screen, the origin its corner and text at the
    graphics cursor. Output a task switched to a
    sprite stays there, and a mode of the task's own is left as it is.
  - The screen is at the depth the task sees (decision 13), the surface at 32
    bits per pixel. A pixel of a desktop of 256 colours or fewer is kept with
    its number beside its colour, and goes back as that number while it still
    shows that colour, else as the nearest (`vdu/src/desktop.rs`).
  - An update leaves out what already waits to be drawn again. The rows a
    rectangle covers cross to the front end once what was drawn is kept in
    them.
  - **Between its redraws** a task may draw straight onto the screen, as RISC
    OS lets it (`wimp/src/outside.rs`). The screen is held back from it until
    it uses it, and its windows are put there then, so only a task that draws
    so has them put there. What it writes is taken into its windows as it next
    calls the Wimp and at the end of each of its turns, and what it draws past
    them shows nowhere.
  - What of a window lies off the screen is not drawn, as on RISC OS, and
    waits to be until it comes onto it.
  - Each rectangle is drawn as RISC OS 5.30 draws it: the rectangle filter,
    the background, the post-rectangle filter, the task; the icons over what
    the task drew at its next `Wimp_GetRectangle`, then the post-icon
    filter. The copy filter is told before each copy the screen would make:
    a block copy, what stays in view as a window scrolls or is resized, and
    a window's whole outline as it moves alone.
  - `Wimp_SetIconState` draws a filled icon that needs no help at once when
    its own task asks, and leaves any other's box to its task.
  - A window's surface goes or changes only once a loop drawing into it has
    ended.
- **The screen the guest sees** is the desktop's work area in OS units, the
  icon bar's room below it (decision 13), so windows laid out against each
  other stand so on the desktop.
  - A window opens there where its task put it, and is moved by distances from
    then on, the user's and its task's alike (RO33.2), kept in the user's
    reach. How far short of its task's asking that leaves it is told its task
    as a move of the user's is.
  - A window its task puts wholly off the screen is not shown, as on RISC OS,
    with the panes it carries; one the user took there is.
  - When the work area changes, each window stays where it is on the desktop
    and its task is asked to open it at what that place has become. A window
    not shown is brought onto the new screen, as RISC OS 5.30 brings every
    one on a change of mode.
  - Pointer positions are window-local coordinates plus a window's place.
- **Nested windows** are composited by the emulator inside their parent's
  surface.
  - Each window keeps a surface of its own; within a tree the windows'
    regions never overlap, so each draws clipped to its own and a nested
    one's pixels are copied into its top-level window's surface, its border
    laid in its frame colour.
  - A change to a tree leaves each window to draw again only what it now
    shows that it did not show at that place in its work area.
  - A nested window's border and furniture are drawn by the front end in the
    TAIRiX look with the shared controls — its frame's title band and rim,
    and the root-viewport bars — over the top-level window's picture where
    they show, and handled as RISC OS handles them.
- **Panes** — windows with the pane flag and no title bar of their own — are
  attached windows (RO33) of the nearest window behind them that is no pane,
  the window the Wimp highlights while a pane has the input focus, framed
  where they have a border; a pane with a title bar is a window of its own.
- **Stacking.** Requests are honoured among the session's own windows through
  RO33's restacking. Raising above another application's window is the
  desktop's decision.
- **Window state.** `Wimp_GetWindowState`, `GetWindowInfo` and
  `GetWindowOutline` are exact, with furniture sizes reported in OS units for
  the look in use.
- **Furniture follows the window's flags in both looks.** A window without a
  close icon has no close control.
  - **TAIRiX look:** the window manager's frame with root-viewport scroll bars
    (RO33). The work-area colour is kept, the title-bar colours are the
    theme's, and a sprite in a title is not drawn.
  - **RISC OS look:** a borderless window whose furniture the emulator draws
    (RO44).
- **Error boxes.** `Wimp_ReportError` holds the calling task until it is
  answered, as it holds the RISC OS desktop. TAIRiX stays live meanwhile.
  - In the TAIRiX look it is a desktop alert titled "Error from …", with
    RISC OS's buttons and the extended custom ones.
  - In the RISC OS look it is a RISC OS error box.

### 9.4 Icons, the caret and templates

- **Icons.**
  - Every icon kind: text, sprite, or both; indirected.
  - Every validation-string command: allowed characters, display character,
    colours, keys, line spacing, pointer shape, border type, sprite names.
  - Every button type and ESG; selected and shaded states.
  - The Wimp's editing of writable icons, with the caret, cursor keys and
    `K`-key navigation.
  - `Wimp_PlotIcon`; and the ROM pool's icons (`file_xxx` and their kin),
    which hold only the arrow until they come.
- **Colours.** The Wimp's sixteen are `lib/vdu`'s until a program sets them,
  four bits a gun, and are the palette of every desktop of sixteen colours. On
  a deep desktop a sprite whose palette gives every pixel value its colour is
  shown in exactly those, and any other in the nearest of the 256 GCOLs; on a
  lesser one each is shown through ColourTrans's match (`wimp/src/pixtrans.rs`).
- **One mouse and one keyboard** serve the session's desktop, and every program
  showing it reads them as its own. What they give waits in the order it came:
  a program that reads it itself has it first, and the Wimp takes the rest once
  every task waits in its poll, a change of the buttons only once the click the
  one before it made has been given.
- **The caret.** `Wimp_SetCaretPosition` and `Wimp_GetCaretPosition`. The
  input focus follows the TAIRiX window with the keyboard.
- **Templates.** `Wimp_OpenTemplate`, `Wimp_LoadTemplate` and
  `Wimp_CloseTemplate`: the template format, wildcard names, the relocation of
  indirected data, and font references. Template files are decoded in the
  worker and fuzzed.

### 9.5 Menus (RO41, RO44)

- `Wimp_CreateMenu`, `Wimp_CreateSubMenu`, `Wimp_DecodeMenu` and
  `Wimp_GetMenuState` work over menu blocks the guest owns, re-read whenever
  they are shown.
- **TAIRiX look:** the desktop's own menu chain, using RO35's extensions:
  - `Message_MenuWarning` asks for a child on demand;
  - a window submenu (a Save box, an Info box) is a window child;
  - long menus scroll;
  - a guest row states no function;
  - a writable item is a quick-entry field;
  - Adjust is the repeatable choice (`plans/NEW-MENUS.md` M11).
- **RISC OS look:** the emulator draws RISC OS menus in popups under RO35's
  grab, with RISC OS's keyboard navigation.
- `Message_MenusDeleted` follows the chain's end in both looks.

### 9.6 Drags (RO42)

- **Drag types.** `Wimp_DragBox` with every type, including the user-drawn
  boxes that call guest routines. `DragASprite` and `DragAnObject`, and
  `User_Drag_Box`.
- **The Wimp's own** (`wimp/src/drag.rs`, `dragpicture.rs`). Where the pointer
  is taken to stay, what each kind moves, what the windows it passes are told
  and in what order are RISC OS 5.30's as probed. A window's drags are opens
  asked of its task; a box or a picture is told the desktop, which shows it
  (RO37.1); a box its task draws is drawn by the task's routines in its poll.
- **Inside a session.** A drag between a session's own windows, or onto its
  icons on the bar, stays inside the session: the desktop says which of them
  the pointer is over, and it is let go there.
- **Leaving the session.** A drag that leaves the session's windows becomes a
  desktop drag, carrying the type's class picture. A save drag (the guest's
  `Message_DataSave` to a window under the pointer) proceeds as follows:
  1. it becomes an application-started save drag (RO37);
  2. the target's `SaveInto` location grant becomes a disc of the session;
  3. the guest is answered `DataSaveAck` with a path inside it;
  4. the guest writes the file and sends `DataLoad`.
- **Arriving from the desktop.** A drop of files (`FileOffered` and
  `PlaceDropped`, or several items) becomes `Message_DataLoad` to the task
  owning the window, with each file on the `Transfer` disc. A drop on a hosted
  slot goes to the task's icon-bar icon.

### 9.7 The clipboard

- `ClaimEntity`, `DataRequest` and the transfer that follows move data between
  a session's tasks as on RISC OS.
- With the desktop: text crosses as text. Pictures cross as PNG, converted from
  a sprite through `lib/image`'s encoder, or rendered from a Draw file.
- Other types stay within the session.

### 9.8 Interactive help, the icon bar and quitting (RO43)

- **Interactive help.** When the pointer settles over a new icon, the emulator
  sends `Message_HelpRequest` for it. It declares the `HelpReply` as the
  window's tooltip over that icon, multi-line (RO38), so the seat's own dwell
  shows it.
- **The icon bar.** The bar is the Window Manager's own window, laid out as
  RISC OS 5.30 lays it out and answered as an unscrolled bar
  (`wimp/src/bar.rs`), but never shown: each icon-bar icon of a task is a
  hosted slot (RO36), carrying the icon's picture and text.
  - The Wimp draws an icon at its task's poll, in its context, over black
    and over white; the difference is its coverage, so the picture is
    premultiplied and its sprite's mask and its text's antialiasing survive.
    At most `BAR_PICTURE_MOST` pixels each way.
  - The worker tells the front end `BarIcon` as an icon is drawn,
    `BarIconGone` as it goes, before its task's end, and `BarOrder` as the
    icons' order along the bar changes; the front end's model believes each
    only as the worker could have sent it.
  - A slot's press reaches the Wimp as the desktop's `BarClick`: Select and
    Adjust are `Mouse_Click` on window −2 at the icon's middle, as its button
    type reports a click; Menu is reported whatever the type, and asks the
    task, which opens its menu at the bar. That menu is the slot's menu.
  - Drops are `DataLoad` to the icon.
- **Quitting.** A desktop session's end sends `PreQuit` to each task. An
  objection holds the logout, as an unsaved document in a native application
  does. `Quit` follows.

### 9.9 The Toolbox (RO45)

- **The core.** The Toolbox: objects, events, Res files and messages.
- **Every object module:** Window with every gadget, Menu, Iconbar, ColourDbox,
  ColourMenu, DCS, FileInfo, FontDbox, FontMenu, PrintDbox, ProgInfo, Quit,
  SaveAs, Scale, and the text gadgets.
- **Res files.** Decoded in the worker and fuzzed.

## 10. The C library and support modules (RO26, RO61–RO64)

- **SharedCLibrary.** Every function of the ANSI library and the RISC OS
  kernel library (`_kernel_…`), through every initialisation the stubs use:
  APCS-R, APCS-32 and the module form.
  - The PRM's chapter fixes RISC OS 3's interface: chunk 1's 48 entries and
    &31C bytes of statics, chunk 2's 183 entries and &B48 bytes, the stub
    descriptions, and the exported data's offsets. What RISC OS 5.30's 6.23
    adds past it — more entries, more chunks, larger statics — is recorded
    from genuine RISC OS (RO14) before it is built.
  - Each entry is a routine of the module's image, entered from the vector
    `LibInit` writes, in the mode and calling standard of the call that
    initialised it. A 26-bit client's vector holds a branch an entry, which
    reaches the host pages by the 26-bit PC's wrap, as the PRM's library's
    do; a 32-bit client's holds RISC OS 5's `LDR PC` an entry with the
    entries' addresses after them, twice the words the stub's limit gives,
    as RISC OS 5 writes it.
  - `LibInit` takes a chunk only once every entry it holds is built, so each
    item leaves the library as a release had it: a stub asking more entries
    than are built is refused as out of date, a chunk not yet built as
    unknown.
  - The library's guest-visible data is laid out as its headers define, so
    macro expansions compiled into programs read the right fields: `FILE` and
    its buffers, the `ctype` tables, `errno`, the locale tables.
  - The heap lives in the program's memory.
  - The library kernel's procedures — a language's initialisation, trap,
    event and finalisation procedures — are entered as continuations, never
    nested calls, so one that never returns (a signal handler's `longjmp`)
    leaves nothing of the library behind; only a new application's upcall
    calls the finalisation procedures nested, as RISC OS 5.30 does. `_main`
    enters `main` the same way.
  - A language named C has the C library's `Finalise` as its default
    finalisation procedure, which the PRM's example language — no procedure
    of its own, the name "C" — relies on.
  - Stack extension keeps the overflowing frame's real return in a frame
    record of the library's below it, as RISC OS 5.30 does, so backtraces
    walk through it; frame walks read with the caller's own rights and never
    abort.
  - The heap ends where `_kernel_init` was told the workspace does, unless
    the program's stubs set kernel statics +&115 as RISC OS 5.30's do and it
    was started in the desktop: then `_kernel_alloc` past the end asks the
    registered slot-extension procedure for the whole request, or grows the
    slot itself through `Wimp_SlotSize`, as recorded on RISC OS 5.30. Every
    end but a chained command's puts the slot back at `_kernel_init`'s size,
    and every end its memory limit.
  - The C heap is RISC OS 5.30's, its words where that library keeps them:
    small blocks binned by size, larger ones only marked and counted,
    requests carved first fit from a chain of free pieces — once `_main` has
    moved the base past the library's own blocks, small ones from the top of
    the last piece — a merge once the count exceeds what the chain holds,
    reaches a sixth of the heap and passes the request by 4092 bytes, and
    growth by what keeps a sixth free. Its rules are held to probes run on
    RISC OS 5.30, and to !Hopper's start-up recorded there and replayed. A
    module's library begins no heap as it is initialised: called in a
    privileged mode each block is one of the RMA's, called from its
    application the heap is begun in the application space, as recorded.
  - `_kernel_swi`, `_kernel_swi_c` and `_kernel_oscli` perform their SWI as
    the program's own, as RISC OS 5.30's library does, through a stub in the
    library's code (`SWI OS_CallASWIR12`), what the call keeps below the
    caller's stack: a SWI that waits for another task, input or its turn
    waits as the program's would. A privileged or nested caller, or one with
    no stack to spare, has the library perform it itself.
  - Where RISC OS 5.30 does other than the PRM describes and no program
    could rely on it — `_kernel_escape_seen` always 0, `copyargs` corrupting
    registers and branching through zero, a privileged stack extension
    hanging, unwinding leaving SL behind, `fmod` of a subnormal answering a
    value it could not be — the library does as the PRM describes;
    `docs/src/desktop/tairix-bridge.md` lists each difference. The C99
    chunks keep RISC OS 5.30's answers wherever they are its own working,
    and give C99's where its answer is a slip no program could rely on
    (`catanh` answering `casinh` for a negative-signed real part, `cacosh`
    of a NaN over an infinity, `log2f` reading a double's bias, `llroundf`'s
    lost borrow), no answer (`cproj`), or a stray value where C99 names the
    answer (`cacosh(±0)`'s rounding, a division helper's real part for a NaN
    operand).
  - Chunk 3 (RO64, after RO43) is RISC_OSLib, which RISC OS 5.30's ROM
    library shares rather than having each program link it; its statics
    are &990 bytes, and `LibInit` answers it as unknown until it lands. Its
    interface is the Acorn C/C++ manual's RISC_OSLib reference; what the
    manual leaves open — the entries a stub may ask for and their order, the
    statics, an entry's answers the manual does not fix — is recorded from
    genuine RISC OS before it is built, as RO26.5's chunks were. It lands
    whole once the Wimp its desktop functions call is built.
- **Support modules.** The FPEmulator SWIs, VFPSupport's contexts and
  CallASWI. VFPSupport and CallASWI are not in the IOMD ROM; they are listed
  after it with HostFS, as RISC OS 5's soft-loaded copies answer for them.
  - An FPA trap (`Stop::FloatingPoint`) is raised as FPEmulator raises it:
    the registers into the exception dump area, the FPA's into its own dump,
    then the error from `&80000200` (invalid operation, overflow, division by
    zero, underflow, inexact).
  - VFPSupport is the ROOL wiki's 0.18 interface, nothing of it recordable
    on RPCEmu: the version, context layout and errors are TAIRiX Bridge's.
    The unit is the 32-bit profile's processor's. CPACR is the gate: it
    grants the unit only while a context is active and loaded, so the lazy
    switch is VFPSupport's claim on the undefined instruction vector, which
    activates the context awaiting and runs the instruction again, its
    accesses the instruction's own. The elementary functions are
    `lib/softfloat`'s IEEE 754 functions, each table entry first executing
    an instruction of the unit's, so the gate stands before them.
  - CallASWI 0.15 provides nothing: RISC OS 5's kernel performs its SWIs.
- **Squash 0.31.** `Squash_Compress` and `Squash_Decompress` are
  `lib/compress::squash`, which holds the stream to RISC OS 5.30's module
  byte for byte and call by call: both of its compressors, the first call
  choosing between them (a whole input with room for all it can make
  compresses at once, anything else clears a full table every 32 KiB), the
  size queries, and the errors from &921. The workspace is the stream's
  whole state, saved and checked in the guest's memory; a call's input and
  output cross the host in bounded pieces. Where genuine Squash loses data
  or hangs — an empty input, a header-only stream, a code no table holds, an
  unaligned workspace, a stream carried on with nothing to carry — this one
  answers as its errors say; `docs/src/desktop/tairix-bridge.md` lists each.
  The archive driver serves a Squash file as a volume of its one file
  (`plans/ARCHIVES.md` AR13), so the files the guest writes open on the
  desktop.
- **MimeMap 0.19.** `MimeMap_Translate` between file types, their names,
  MIME types and extensions, and `*MimeMap`, answered from TAIRiX's own type
  registry (`lib/browse`'s media types and FileSwitch's type names) rather
  than a mappings file: the desktop and the guest give a type the one
  meaning. Each form's reading is RISC OS 5.30's: a name, MIME type or
  extension compared without case, a MIME type ending at a control
  character or a space, an extension only at its zero, its leading dot
  passed over, an unnamed type `&xxx`. `*ReadMimeMap` has nothing to read
  again.
- **BufferManager 0.39** (`kernel/src/buffers.rs`) is the default of `InsV`,
  `RemV` and `CnpV` while active, the kernel keeping only the keyboard's and
  buffers 4 to 8; it makes the mouse, serial and printer buffers at its start,
  in the RMA, and its records are charged there. Its SWIs, events, `UpCall`s 8
  and 9, wake-ups and service routine are RISC OS 5's as recorded.
- **DeviceFS 0.73** (`filing/src/devicefs*`) holds registered drivers' devices
  as `devices:$`, each driver and stream a block of the RMA. Its driver
  protocol — entries, registers, special blocks from validation strings,
  BufferManager buffers, `UpCall`s 6, 7, 10 and 11, services, I/O controls and
  monitoring — is RISC OS 5's; a wait parks on the host, never spins. Where
  RISC OS 5 hangs or aborts on a dead stream or a stale handle, this one
  answers as `docs/src/desktop/tairix-bridge.md` lists.
- **SystemDevices 1.34** (`filing/src/systemdevices*`) is six filing systems
  sharing one set of entries, told apart by R12. `vdu:` is the kernel's
  `*Type` filter (`kernel/src/listing.rs`) in the `DumpFormat` read at its
  start; `kbd:` is `OS_ReadLine`'s 255-character line; `printer:` follows the
  PRM's routing to `PrinterType$n` (the kernel's `Os::printer_file`), which
  RISC OS 5 on RPCEmu does not.
- **PipeFS 0.25** (`filing/src/pipefs*`) keeps each pipe's bytes and its three
  poll words in the RMA, its waits `UpCall` 6, untaken a failed read or a
  grown pipe, and its pointers, extents, persistence, consumption and
  `UpCall` 7s RISC OS 5's as recorded. `fuzz_devices` drives all three.
- **Modules whose desktop side waits for a later item** each land whole,
  never in part, right after it:
  - Hourglass (RO61, after RO28), in the VDU crate: its SWIs, delays,
    frames on pointer shapes 3 and 4 and what it gives back of the pointer as
    the screen corpus recorded them, drawn for TAIRiX. Each context's is its
    own, kept with its screen, so a program that exits or fails with it on
    takes it with it; a new application lets go of what the last left on,
    and a killed incarnation's is given back once its context runs. The
    worker tells whether a context's shows (`Event::Hourglass`); the task is
    busy in the session window, with the desktop's busy cursor over it while
    any task is. From RO39 a Wimp task's hourglass is to be the task's own
    in the same way.
  - DDEUtils (RO62, after RO39): the prefix and long command lines, and
    throwback, which is Wimp messages to the editor that registered.
  - Free (RO63, after RO40): `*ShowFree` opens its display in a desktop
    window.

## 11. Sound, network, printing

### 11.1 Sound (RO29)

- **The modules** are the `sound` crate's, held to RISC OS 5.30's recorded
  answers by the corpus's `sound` group and the probes its unit tests restate.
  - SoundDMA: the configuration and rates, the 8-bit logarithmic channels
    converted to 16-bit linear exactly as recorded, the linear handler,
    oversampling and mono, each buffer carried to the speaker's rate through
    `tairix_audio::resample`.
  - SoundChannels: the tables, the control blocks, `Sound_Control` and
    `Sound_ControlPacked`, pitch and tuning, the voice slots and the channel
    handler.
  - SoundScheduler: the queue and its capacity, tempo, beats and the bar, the
    three dispatches.
  - SharedSound: SoundDMA's linear handler; its handlers immediate and called
    back, their fill routines, and a handler's own rate converted through
    `tairix_audio::resample` with RISC OS's stepping accounting.
- **The voices.** WaveSynth's recorded table under its recorded envelope;
  StringLib's strings and Percussion's drums, one engine (`strings.rs`) whose
  samples are the recordings' own, a note held to them by its digest
  (`tests/voices.rs`).
- **Output.** Mixed in the worker and carried in the session's sound events to
  the front end, which plays each session through a `tairix_audio::live::Playback`
  of its own and tells the worker how the speaker stands, the frames taken
  counted for the run whatever speaker had them (`tairix_riscos_app::pacing`,
  which also leaves a silent, drained speaker's notices unwatched). The
  speaker's queue deepens where the front end writes late (`plans/SOUND.md`
  SND27). The frames the speaker still wants set the sound device's deadline on the
  worker's clock, so the stream paces the guest's sound handlers
  (`plans/BEEB.md` decision 8); a session with no speaker fills its buffers
  by the guest's clock.
- **Known differences** are the sound section's in
  `docs/src/desktop/tairix-bridge.md`.

### 11.2 Network (RO46.1, RO46.2)

- **The socket SWIs.** The Internet module's SWIs, with its events through
  EventV, are relayed to sockets the front end holds under `CAP_NET`. Buffered
  bytes per socket and sockets per session are fixed containment bounds.
- **The Resolver.** It works over `lib/resolver`.
- **What a guest cannot have.** There are no raw sockets: `CAP_NET_RAW` is not
  requested, and a raw socket is refused as RISC OS refuses one without
  privilege. `Inet$…` variables report the host's configuration, read-only.
- **Which sessions get the network.** The shared session uses the network if a
  setting allows it, which it does by default. An isolated session does not,
  unless the user allows it for that launch.
- **URLs.** A URL message no guest task claims goes to the desktop's URL
  hand-off (RO46.2, which waits for `plans/BROWSER.md` BR4).

### 11.3 Printing (RO47)

- PDriver's SWIs record each page's drawing into a `lib/drawing` document,
  saved as PDF through the Save panel. The drawing covers paths, text with its
  mapped faces, sprites and JPEGs.
- The emulator offers one printer, *PDF*. There is no TAIRiX print service, so
  nothing reaches paper (§18).

## 12. Machine mode: the Acorn chips (RO31, RO50, RO51)

A program that drives Acorn's chips directly runs in **machine mode**: a
single-tasking context given its own models of the chips. Inside the worker the
chips are guest state like any other, so nothing a program does to them reaches
the host. The boundary is about fidelity, not safety.

- **The boundary is one table.**
  - The table lives in the `machine` crate. Every register of the I/O space is
    either modelled, naming the tier that models it, or refused. A register one
    of whose bits a later tier models is listed bit by bit.
  - A test walks the whole space against the table.
  - **Exact inside.** A modelled register behaves as the data sheets define,
    under its tier's stated time model.
  - **Loud outside.** Reading or writing a refused register stops the program.
    The front end names the chip and the register, and the tier that models it
    where one does.
  - Nothing is a no-op but a write to what the machine does not fit, and
    nothing is approximated into a plausible wrong result.
  - **Cost.** The chips answer through device pages in the guest MMU (§3). A
    memory access that is not to a chip pays nothing for machine mode, but for
    a write to page zero: its guard on the processor vectors withholds the
    page's write right, so every write to the page takes the slow path.
- **Machine mode is chosen before the program starts,** because it changes the
  layout the program is loaded into.
  - A program outside machine mode that touches the chips stops with the
    reason. The front end runs it again in machine mode, unasked where it had
    done nothing yet, else asking first.
  - The choice is kept with the application's registry entry (RO32), and can
    be made in advance.
  - Machine mode is for single-tasking programs. A Wimp task that touches the
    chips stops with the reason, because its windows are TAIRiX windows with no
    VIDC behind them.
- **The machine is the one such programs were written for.** That is an
  Archimedes running RISC OS 3.1, or, from tier 3, a RiscPC running RISC OS 3.5
  to 4. Each brings:
  - its processor: the 26-bit profile with the machine's system coprocessor,
    tier 2's ARM2 and ARM3 timings, and tier 3's ARM610, ARM710 and SA-110
    timings;
  - its RISC OS's memory layout where software hard-codes it. On the
    Archimedes that is screen memory at the top of logical RAM, physical RAM at
    `&2000000` reachable only in supervisor mode, and the chips' I/O space
    above it;
  - its RISC OS's version answers (`OS_Byte` 0 and 129), which software
    checks to tell the machines apart, and the mode it starts a VGA monitor
    in, 27 under RISC OS 3.1, which sizes the screen memory software then
    works within;
  - its video chip's colour rules, such as VIDC1's sixteen palette registers
    and the fixed mixing its 256-colour modes use.

  The kernel keeps serving SWIs. The context's screen, palette, sound and
  keyboard pass through the chip models as far as the built tiers reach; one
  palette state serves both VDU 19 and VIDC.
- **Tier 1 (RO31): exact without cycle timing.**
  - **Modelled:** VIDC1's palette, border and cursor colour registers, and
    MEMC's video and cursor address generators (`Vinit`, `Vstart`, `Vend`,
    `Cinit`); IRQ A's status and IOC's control register, read, from the
    interrupts the program has yet to take and the frame clock; IOC's timer 1,
    the one RISC OS leaves to programs, on the session's clock and raising no
    interrupt; and what software looking for hardware reaches where none is
    fitted — Econet's bank, the I/O extension block's identity and the
    printer's data latch —
    whose reads find the bus's lines high and whose writes reach nothing.
  - **Refused:** the rest of IOC, VIDC1 and MEMC, every other read of the
    chips and the ROMs, writes to the processor vectors, and physically mapped
    RAM no part of RISC OS holds. The modes beyond 28 are refused too, since
    they would program VIDC1's timing.
  - **Vertical flyback** has no cycle to be timed in, so its pin is high for a
    stated span of the program's own work after each frame, 16,384
    instructions, which a poll of it counts toward.
  - **Time** is the context's frame clock, at the rate the mode's timings give.
    A colour change takes effect from the next frame, and so do `Vstart` and
    `Vend`. `Vinit` takes effect at the next vertical sync, because MEMC itself
    loads it there.
  - **Raster effects are refused.** The same colour register, `Vstart` or
    `Vend` changed twice in one frame is a raster effect, and tier 1 stops the
    program.
  - **Single-tasking.** A session in machine mode runs one program, with no
    boot, in the kernel's own context, whose screen is the machine's.
  - **Running again in machine mode.** Outside machine mode timer 1 answers,
    since RISC OS leaves it to programs on every machine, and the other chips'
    absence stops a privileged
    access to their addresses where the layout maps nothing: a translation
    fault anywhere but a stack's guard page, a mapped page's own answer and a
    guard page's overrun standing as they are. A 32-bit session has neither
    timer nor absence: no 26-bit code runs in RISC OS 5's layout, so its
    programs abort as on RISC OS 5's machines. A 26-bit program
    handed over is then run again in machine mode: the front end keeps a
    second descriptor on each handed program or application folder (`fd_dup`),
    a document's with its claimant's, until its task ends.
    - A program that only takes the machine's layout for granted touches no
      chip. One dated before RISC OS 3.5 that is no task and has chosen no
      mode, and has `OS_Word` 22 place the screen shown, takes the desktop's
      screen for an Archimedes's, whose memory it goes on to find ending at
      `&2000000` and to write. It is stopped there, as placing the screen by
      MEMC's `Vinit`.
    - It is moved there unasked only while nothing is done twice by it and
      machine mode may suit it: its launch has shown the user nothing, asked
      for no file to be changed, joined the desktop in no task, and has no
      other task running. A desktop notice says so, and leaves once it is read.
    - Anything else is asked about, and so is every program the user turned
      machine mode off for.
    - Either way machine mode is remembered for the application whose code
      ran — a document's claimant for a document — where the registry keeps it
      (RO32), so that application and the documents it claims run there from
      then on; the notice and the question say so, naming it. What it was
      found to need is no choice of the user's: it stays *Automatic*, and the
      registry may forget it for room, to find it again. A document runs
      there by its claimant's `!Run`, since machine mode boots nothing.
  - **Documented differences:** a single change inside a frame shows from the
    next frame, where hardware would split the frame it lands in; a frame no
    part of RISC OS holds shows as zeros; `OS_ReadMemMapInfo` answers 4 KiB
    pages until MEMC's page table (tier 2); a flashing colour written through
    VIDC1 stops flashing; the text cursor is drawn where the drivers place it;
    and outside machine mode a chip address the layout maps is memory.
  - **The screen window** shows the frame MEMC latched inside its border, as a
    monitor shows the mode, and draws the pointer in VIDC's cursor colours.
- **Tier 2 (RO50): the timed machine.**
  - **Cycle time.** Each instruction takes its ARM2 or ARM3 data-sheet cycles
    at the modelled machine's clock. MEMC's N- and S-cycle timing and the
    cycles video, cursor and sound DMA take are included. The context is paced
    to the host at that speed, and the translator counts the same cycles (§16).
  - **IOC, whole:** the interrupt and fast-interrupt controllers, timer 1's
    interrupt and the other three timers, the keyboard's serial link with the
    Archimedes keyboard's own protocol, and the control register's lines
    except I²C.
    - Interrupts reach the processor vectors the program installs, with the
      kernel's handler as the default claimant.
    - The kernel's timed services then run from IOC's timer and vertical sync
      in this context.
  - **VIDC1, whole:** its timing registers (the picture takes the geometry they
    program, overscan included), the hardware cursor's position, the stereo
    image, the sound frequency and the control register.
  - **MEMC, whole:** its control register; its sound DMA into VIDC1's eight
    logarithmic channels, through the sound system's log-to-linear conversion
    (RO29); and its page table with its protection levels.
  - **Raster effects** are then exact to the cycle model, and tier 1's refusal
    is lifted.
  - **Choosing a machine.** The modelled machine is part of the application's
    choice: an A3000's 8 MHz ARM2, an A5000's ARM3, and their kin. A 26-bit
    program outside machine mode may run at a modelled machine's speed too, for
    old software that times itself by the processor.
  - **A documented difference:** ARM3's cache replacement is pseudo-random on
    the silicon, so the model states its own.
- **Tier 3 (RO51): the rest of the machines.**
  - **Floppy controllers,** with raw disc images that record what a sector dump
    cannot, so copy-protected originals load. These are the WD1772 of the A3000
    and the A400 series, and the 765-family controller in the A5000 class's
    82C711. The latter is PCEmulator's µPD765A model, hoisted into `lib/*`
    rather than written twice (§13).
  - **I²C,** with the PCF8583's CMOS RAM and clock.
  - **The RiscPC,** for RISC OS 3.5 to 4 software: IOMD's interrupts, timers,
    keyboard and mouse ports and DMA; VIDC20; and the ARM610, ARM710 and SA-110
    timings.
  - **Still refused:** podules and expansion cards, and the hard-disc
    controllers (§18). Econet stays as tier 1 has it: not fitted.
- **Information.** The tiers are built from the chips' documentation: VLSI's
  ARM family data manual for the ARM2, MEMC, VIDC and IOC; Acorn's technical
  reference manuals; and the RiscPC's chip data sheets. What documents leave
  open — cycle-level and undocumented behaviour — comes from RO14's harness run
  on a real Archimedes and RiscPC. RO57 waits for that hardware.

## 13. Shared libraries this plan hoists or adds

Each item moves every existing copy onto the one definition in the same change,
with tests that fail before and pass after (`AGENTS.md` §2.2, §2.18). A new
`lib/*` crate enters `AGENTS.md` §3 and `PLAN.md` in the change that adds it
(`AGENTS.md` §6).

- **RO3 — RISC OS names, defined once:**
  - **Leaf spelling, in both directions.** `acorn::leaf_from_riscos` and
    `acorn::leaf_to_riscos` cross a leaf between RISC OS's Latin-1, a dot
    written as `/`, and TAIRiX's UTF-8. Each refuses, as `BadName`, what RISC
    OS could not have written — a space, a reserved byte, a control code, a
    character its Latin-1 lacks — and a crossing to `.` or `..`, so a name
    that converts turns back into itself. The archive driver, ADFS and
    `lib/icon` share it. A Spark or ArcFS member named as no RISC OS name can
    be is left out and its archive is not written back, which would lose it;
    ADFS leaves such an entry out of its listing.
  - **Path spelling.** `acorn::path_from_riscos` and `acorn::path_to_riscos`
    split a path of either side into leaves crossed to the other.
  - **The `,xxx` suffix.** `lib/abi`'s `Filetype` owns its text forms, since
    the window protocol in `lib/abi` reads them: `hex`/`from_hex` (the
    `acorn.filetype` value), the `suffix` writer and the strict
    `split_suffix` reader. `lib/path`'s `Ending` reads a name's ending through
    it, and the file manager's registry, the save panel, Paint and the
    document host's offered save name all read a name by that one rule.
  - **Filetype names.** `acorn::filetype_name` names the types RISC OS
    allocates itself, its reserved block `&A00`–`&AFF` and its generic data
    types `&E00`–`&FFF`. A type elsewhere belongs to the software that uses it,
    several programs naming one number differently, so the save panel shows it
    by its number.
  - **Canonical filetypes.** `canonical_filetype` in `lib/browse`, public, is
    the first filetype a content type's row lists — the reverse of
    `FILETYPE_TABLE` — or, for a type with no row of its own, the nearest
    broader type's along its subclass chain. `save_format` and
    `name_endings` read a type's own row alone, so a format RISC OS has no
    type for is offered with none.
  - **Spark's directory test** reads its load word through
    `decode_load_exec`.
- **RO4 — colours and font names:**
  - `Rgb::from_riscos_word` and `Rgb::riscos_word` in `lib/colour` are the
    `&BBGGRR00` colour word, a colour notation beside the hex spellings, which
    the sprite decoder and encoder and `lib/drawing` read and write.
  - `tairix_drawing::riscos::riscos_family_generic` is RISC OS's font-name
    map: Trinity serif, Homerton sans-serif, Corpus monospace.
  - CSS's generic families are the font protocol's vocabulary,
    `tairix_abi::font_ipc::GenericFamily`, which the font service resolves
    by manifest and a client names without naming an installed family.
  - Draw sets text in the first family of its family list the service always
    answers — a generic, a RISC OS family by its generic, a familiar family
    (Times, Courier, Arial) by the generic it stands for — else its first
    family, else sans-serif. It names no installed family.
- **RO5 — `lib/softfloat`** (`docs/src/lib/softfloat.md`):
  - The core holds binary32, binary64 and double-extended results exactly
    over operands with unnormal values. It rounds them once in IEEE 754's five
    modes and decides nothing about overflow, underflow or NaNs.
  - The IEEE layer adds default exception handling, the five flags, and a
    `Policy` for tininess, NaN propagation and flush-to-zero, which VFP sets.
  - `Decimal` converts between binary and decimal values exactly, to 1–38
    digits in any mode.
  - The elementary functions, in 128-bit significands, give the 8087's and
    the FPA's transcendentals.
  - The memory formats are binary64 in the FPA's word order, the x87's
    ten-byte extended layout, and the FPA's packed decimal, P and EP
    (`Packed`), drawn from the ARM7500FE data sheet, which the FPA reads and
    writes through.
  - PCEmulator's 8087 computes on the core. It keeps its own value classes,
    register wrap, chop-mode results, partial remainder, real indefinite and
    packed BCD. Its debugger writes registers through `Decimal`.
  - `lib/drawing` stores a Draw file's doubles in the FPA's word order through
    it.
  - The FPA (RO11) keeps its own rules over these formats: which encodings are
    infinities, NaNs or illegal, how a digit above nine and a NaN's payload
    read, and how many digits STFP writes.
- **RO6 — `lib/obey`** (`docs/src/lib/obey.md`):
  - GSTrans with every escape, the system-variable types with
    `OS_SetVarVal`'s and `OS_ReadVarVal`'s semantics, and
    `OS_EvaluateExpression` on RISC OS's operator stack, so a malformed
    expression gives RISC OS's error.
  - `OS_SubstituteArgs`, and `OS_ReadArgs` with its buffer laid out as the
    call leaves it.
  - All of it is pure over a `Variables` store, which the kernel (RO15)
    implements over guest memory and `Store` in host memory.
  - Every reading is bounded by a budget of references; the kernel chooses
    one for trusted guest text.
  - Where RISC OS 5 reads past a string or crashes, the documented intent is
    kept.
  - The read-only mode reads an Obey file as data. It reads only `Set`,
    `SetMacro`, `Unset`, `If` and `IconSprites`, and skips a line that names
    its command by an alias or an abbreviation, or opens a redirection.
    `lib/icon`'s `!Boot` reader is built on it, nested `If`s and any
    condition included.
  - RO32's registry extends that read-only reading to the type claims.
- **RO7 — `lib/openbasic`** (`docs/src/lib/openbasic.md`):
  - The 113 keywords BASIC II and BASIC V spell and number alike are defined
    once. Each dialect's table lists every keyword in its tokeniser's order
    with its flags, BASIC II's typed one byte a token and BASIC V's with its
    prefixed tokens.
  - Each dialect's tokeniser and `LIST` under `LISTO` are its own: BASIC II's
    as its ROM's, BASIC V's as RISC OS 5's, warnings, structure indent and
    statement splitting included. Each counts its listing depth in the width
    its original does, so a listed line is bounded by its own length.
  - The line-reference encoding, the program image read and built, and a typed
    line's text as each dialect stores it.
  - OpenMicro's BASIC builds its keyword table, its statement, function and
    command tables, and every token it tests from these tables. Its tokeniser
    and lister are tested against the library's on the emulated machine, with
    programs drawn afresh each run.
  - Where RISC OS 5's lister lists nothing for a token it has no spelling
    for, the token lists as nothing.
  - Its other consumers are the emulator (RO20) and TextEdit (RO49).
- **RO8 — `lib/vdu`** (`docs/src/lib/vdu.md`):
  - The control codes 0–31 and 127 with the parameters each gathers, which
    the BBC and RISC OS define alike, and VDU 23's operations: those RISC OS 5
    performs, the rest passed to the unknown-VDU 23 vector, and characters
    defined from 32.
  - VDU 25's plot codes: the shapes, and how a point is given and coloured.
  - RISC OS 5's numbered modes 0–53 with every mode variable
    `OS_ReadModeVariable` reads, the variables' numbers, the `ModeFlags`
    bits and the default mode. Mode 7 is RISC OS 5's sixteen-colour
    Teletext, 640 by 500.
  - The default palettes, the desktop's sixteen colours with those a sprite of
    two or four and no palette is shown in, and the 256-colour modes'
    arrangement of a pixel's top four bits over the entry its low four select, as RISC OS 5.30 reads
    its palette back; `lib/image`'s sixteen-entry sprite palettes take it.
    Modes 3, 6 and 7 are text modes, in which no sprite may be.
  - The 8×8 system character set in TAIRiX's own designs: OpenMicro's for
    32–126, and new ones in its style for the rest. RISC OS's arrangement runs
    32–255, ISO 8859-1 with RISC OS's own characters at 128–159 and its
    unassigned codes showing their number. The BBC's runs 32–127, with the
    pound sign at 96 and a hatched block at 127.
  - OpenMicro's MOS builds its font, its control-code table, DELETE, VDU
    23's tests, its plot codes and its default palettes from it, for the
    Model B and the Electron alike.
  - `lib/image` reads a sprite's numbered mode through it, so modes 3 and 6 are
    refused as mode 7 is, and mode 47's pixels are square, as RISC OS 5 has
    them.
- **RO51 — the µPD765A floppy controller.** PCEmulator's model moves into a
  `lib/*` crate, and PCEmulator moves onto it, before machine mode's A5000-class
  controller, a member of the same family, is built on it.
- **RO52 — the guest-translation runtime.** These parts of PCEmulator's
  translator are not x86-specific: the code cache's watched-granule
  invalidation and heat, the compiler role and the held compiler, and the
  native executor's entry, with its miri-enrolled `unsafe`. They move into a
  `lib/*` crate, and PCEmulator moves onto it.
- **RO54 — `lib/codegen` floating point.** IEEE binary32 and binary64 values
  and operations, with the rounding and NaN behaviour defined by the IR and
  held to `lib/softfloat`. This is shared with `plans/UNIVERSAL.md` U2's Wasm
  compiler.

`lib/binfmt` is unchanged: the emulator loads no ELF itself (§4.3).

## 14. Desktop facilities this plan adds

Each item amends the plan that owns the facility in the same change, and keeps
that plan's guarantees: an application is never told where its windows are on
the screen, but one hosting a foreign desktop, of its own windows on the work
area alone; window management stays the window manager's; identity stays
manifest-attested.

- **RO2 — one association path.** What RO32 builds on:
  - **One table.** `tairix_browse::association_of` is the one rule for which
    installed bundles open documents: a command or an application, in a place
    its signed kind may run from. The file manager walks the program stores,
    the system's and then the account's own; the desktop walks every store for
    its identity index; both build the same table.
  - **One matcher.** `AppAssociation::opens` is the one matching rule — a
    file's own type or any broader one it is a subclass of, declarations
    matched however they are cased. Open With, a drop on an icon-bar slot and
    a folder pick all apply it.
  - **One precedence.** `lib/appstore`'s walk finishes each store before the
    next, so visit order is precedence: the system's stores before the user's
    however deeply either bundle is filed, then shallower before deeper, then
    folder and name order. `applications_for` ranks by specificity and keeps
    that order at one specificity.
  - **Records.** A document handed to an application is recorded under
    `DOCUMENT_HANDED`, with the bundle and whether it may write; one no
    application claims under `DOCUMENT_UNCLAIMED`, with the type it was taken
    for. Neither carries the document's name. Launches and their refusals are
    the load gate's records.
  - **Browsing launches nothing.** Listing, sorting, selecting and descending
    — into a folder, a RISC OS application folder, or a bundle browsed rather
    than run — read only folders and name nothing to launch or open; only
    activating a program or a document does.
- **RO32 — RISC OS applications on the desktop.**
  - **Activation.** A `!Name` directory holding `!Run` is a runnable unit, on
    the file manager's listings and the desktop pinboard alike. Double-click
    launches it through the handler that claims RISC OS applications — a
    bundle installed in a system store, since it is handed the folders a
    launch boots, so a user's own bundle's claim is a display hint only;
    Shift+double-click, or the context menu's *Open as Folder*, opens it as a
    folder, as RISC OS's Filer does. The directory is handed over as a subtree
    (`HandOverTarget::Application`): the desktop mints the handler a
    `GRANT_SUBTREE` delegation, read-write where the user may write it.
  - **The RISC OS application registry** (`desktop-session::riscos`). Per
    user, kept by the desktop in its private scope, most recently seen first,
    at most 64 entries: past the bound the least recently seen holding no
    choice of the user's goes first. For each application it holds:
    - its location and provenance — on the user's own storage, strictly
      beneath their home, or not;
    - the filetypes it claims and whether it provides resources, read from its
      `!Boot` as data through `lib/obey`'s read-only mode in a parser sandbox,
      never run;
    - the user's choices for it: its processor profile, and machine mode —
      automatic, with the machine it was found to need; on, with the machine
      modelled; or off (§2.1, §12).

    Its record keeps the choices, and an application of the user's own,
    across sessions; another's is kept only while it holds a choice or a
    machine it was found to need. How an
    application is registered depends on where it lives:
    - on the user's own storage, when a file surface first shows it, as RISC
      OS's Filer "sees" it: the file manager tells the desktop by the folder's
      location (`RiscOsApplicationSeen`), the pinboard by its own listing;
    - on removable media, an image, an archive or a share, only when the user
      launches it from a file surface or the desktop runs it: a hand-over from
      any other client runs it unregistered, so no client can make an
      application claim documents it never sees.

    The record is read once, at the session's start. A launch asked before it
    is read is answered busy rather than run without what the user chose, and
    a choice made before it is read is made over what the record holds, never
    over an empty one.
  - **Using the registry.** Open With lists the applications the registry
    knows to claim a document's filetype below every signed claim, each with
    its sprite (`QueryRiscOsApplications`, answered to the file surface
    alone). Double-clicking a RISC OS document hands the emulator the most
    recently seen claimant's directory and the document
    (`HandOverTarget::RegisteredDocument`), taken from the file surface alone,
    the one caller the registry's keys are told, since the claimant's folder
    goes on with the session's own authority.
  - **The user's choices**, made in advance from the context menu of an
    application's folder — *Machine Mode* ▸ *Automatic*, *On* or *Off*,
    *Processor* ▸ *As the Program Declares*, *26-bit* or *32-bit*, and
    *Colours* ▸ *Automatic*, *16*, *256* or *Millions* — or by a
    program's being run again in machine mode (RO31), which remembers it for
    the application whose code ran, a document's claimant for a document, and
    says so
    (`RememberRiscOsChoices`, the file surface's and the handler's alone, each
    change naming only the choices it makes). They travel with each launch.
  - **Launches.** The desktop opens what a launch boots off its loop and
    queues it with what it runs as one group of open targets, each folder
    marked a resource, the document's claimant, or the application run
    (`RiscOsRole`); the handler is started where none runs, and held until
    it can be handed over.
    - It boots the registered resource applications on the user's own
      storage outside the documents folder, read-only, then the claimant.
      An isolated session gets the documents folder's `!Boot.Resources`
      applications read-only besides, in FileCore's catalogue order, never
      the folder itself.
    - The emulator takes a group whole or not at all, places it by decision
      9 over the volume of every folder and file whose code it runs, and
      holds each folder as a disc of the session's own: a folder handed over
      again is the disc it was, with the access its new grant gives. A
      session holds 64 discs, `Transfer` among them, and refuses one more as
      full. Each `!Boot` runs once per session, counted once its line has
      run, on the least slot, waited for before the next line, then the
      application's `!Run` or the document.
    - Once every group it read is taken and every grant it let go released,
      the emulator tells the desktop (`WindowClient::open_targets_taken`),
      which hands the application's next group over only then, so none of
      its grants can be a delegation of the last still pending.
    - An application the user chose machine mode for runs in machine mode,
      and so does a document it claims, by the claimant's `!Run`; one chosen
      32-bit in an isolated session gets RISC OS 5's own layout (§3); a
      chosen profile holds for every program its task runs.
  - **The emulator's claims.** Its manifest claims RISC OS applications and the
    executable and script types (Absolute, Utility, Module, BASIC, Obey,
    TaskObey, TaskExec, Command, Desktop). It also claims a generic RISC OS
    document type, through which every filetype no native application claims
    resolves to it, ahead of TextEdit's `application/octet-stream` fallback.
- **RO33 — the window model.**
  - **Borderless windows.** Top-level windows with no frame.
  - **Attached windows.** A window placed relative to its parent and kept there
    as the parent moves, re-placeable by its owner, at any depth, stacked and
    hidden with its family. One may be attached to the desktop itself in place
    of a window: what a hosted desktop's programs draw on the wallpaper,
    behind every window, never framed, taking the pointer only where it is
    opaque and never the keyboard.
  - **Client-initiated move and resize.** Allowed only during a press the
    window received; the window manager performs them.
  - **Moves.** A top-level window placed on the work area before it is shown,
    since a hosted desktop's programs lay their windows out on one screen;
    then relative moves, which commute with the user's, each kept as reachable
    as a drag keeps a window and told what it fell short by. The user's moves
    are reported as deltas, each saying whether they have hold of the window
    yet, and their letting go is told.
  - **Stacking.** Restacking among one's own windows, never above another
    application's.
  - **Scroll bars.** Root-viewport scroll bars declared over the channel:
    extent, visible area, scroll offsets and scroll requests, the window
    manager drawing them (`plans/GUI-CONTROLS-DESIGN.md` §11.17).
  - **Furniture.** Per-window furniture selection: which controls are shown,
    or no title bar at all.
  - **The work area's size.**
  - **Who may use what.** Borderless, attached and placed windows are admitted
    to a bundle whose signed manifest declares that it hosts a foreign desktop
    (`APPINFO_FLAG_HOSTS_DESKTOP`, read from the installed manifest the kernel
    attests the caller runs; refused `PermissionDenied` and logged
    otherwise). So is the RISC OS look's drawing of its own furniture, the one
    exception to "no application draws its own chrome"
    (`plans/COMPOSITOR-WORK.md` §0).
    Moves, resizes, stacking and minimising stay requests the window manager
    performs.
- **RO34 — pointer.**
  - The middle button reaches window content as a third client button.
  - An application may set its own cursor image: bounded, validated, its
    hotspot inside the image, composited by the seat, and shown only over its
    window's content.
- **RO35 — menus for a hosted environment.**
  - **Children on demand.** The chain asks the owner for a child when the
    pointer reaches its row, with a settle deadline; an unanswered or refused
    request leaves the row childless.
  - **A window as a child.** A child may be the owner's own window, placed
    where a submenu hangs and living within the chain. It concludes the chain
    when its owner says so. This brings back what `plans/NEW-MENUS.md` D19
    deleted for want of a client; RISC OS's Save and Info boxes are that
    client.
  - **Scrolling plates.** A plate may scroll past the rows it shows, with every
    request still bounded.
  - **Unstated rows.** A hosted environment's rows may state no function — the
    one exception to M10, since the host cannot know a guest row's function.
  - **The popup grab.** For the RISC OS look's own menus: pointer and keyboard
    go to the owner while its popups are up, and a press elsewhere dismisses
    them.
- **RO36 — hosted icon-bar slots.** A hosting bundle may present a slot per
  guest icon. Each carries the guest's label, bounded and validated picture
  pixels, its own windows, and clicks and menus answered on demand.
  - Every hosted slot is attested to the host. Its Info panel is the host's
    signed manifest, naming the guest application as hosted, so a slot cannot
    pass for a native application.
- **RO37 — hand-offs started by an application.**
  - **Carried drags.** A hosting bundle may have a drag its guest began shown
    from the press still held in its own window: a box or a picture above
    every window, kept where the guest keeps it, for as long as that press is
    held (`WindowRequest::CarryHostedDrag`, `docs/src/desktop/wm.md`). It is
    told where the pointer is past that window's edges and which of its own
    windows and slots is there, and nothing of another application's.
  - **Save drags.** An application may start a save drag of a document it
    holds (name, type, picture). A drop target answers with `SaveInto` and its
    location grant, as for the Save panel's drag.
  - **Opening a held document.** An application may ask the desktop to open a
    document it holds a descriptor for with that document's default handler.
    The recipient gets the same descriptor; no path is opened on the caller's
    behalf. The emulator uses this for a guest's `Filer_Run` of a type no guest
    claims, and for `!Help` files.
- **RO38 — tooltips for hosted help.** A tooltip may carry multi-line text up
  to the RISC OS `HelpReply`'s bound. The bound is set by the format it
  carries.

## 15. The session, the worker and the front end (RO27, RO28)

### 15.1 The session worker

- **One worker per session.** It is `Run` re-entered in its session role over
  a `lib/sandbox` duplex session, single-threaded, with one spawn share.
- **Contexts (RO27.1).** The kernel holds a session's contexts in one world
  (`kernel/src/context.rs`); the current one's own are the world's, each
  other's set aside and exchanged at a switch.
  - A context's own: its processors (register banks, FPA, VFP registers,
    CP15's thread registers, its profile), its application slot, its program
    environment with buffers of its own, its input (the keyboard buffer, soft
    keys, the raw keyboard and the key handler's workspace, the mouse and the
    mouse buffer; one showing the desktop reads the desktop's one mouse and
    keyboard instead), its VDU state and a dynamic area 2 of its own, the zero
    page RISC OS keeps per task and screen (escape, redirection, the VDU's
    colour blocks and changed box, the library words, the domain), the
    `OS_Byte` variables of its screen, keyboard and streams, its GSTrans
    state, its FPEmulator context and default context, VFPSupport's active
    context, its scripts, and a SWI suspended in a wait. Another crate holds
    a value for a context with `hold_context_extension`, whose end gives back
    what the value held.
  - The session's: system variables, the RMA and system heap, the module
    chain and workspaces, vectors, callbacks, events, every other dynamic
    area, the clock, CMOS, files, and the machine's `OS_Byte` variables.
  - A switch happens between slices, where RISC OS could take a callback: no
    SWI, call or interrupt in progress and the program in USR mode (or about
    to be replaced by a pending transfer, or not running). It clears the
    exclusive monitor and saves and lets go of the VFP unit while its
    context's area is mapped.
  - A session-wide cache of the screen records whose screen it read:
    ColourTrans's palette.
- **Relays that park (RO27.2).** `Host::relay` answers a request at once or,
  where the kernel lets it, leaves it pending (`kernel/src/relay.rs`). A
  pending request suspends a SWI the program called directly, as an input
  wait does (`Wait::Relay`), and the SWI is performed again once the reply
  comes (`Os::relay_answered`), every relay its earlier performance made
  answered again from the context's replay of them, in order. Only a request
  that changes nothing the other side holds may park (HostFS's
  `Request::changes`), and only while the SWI has made no request that does,
  so a performance again never repeats a change: the filing systems leave no
  trace of the unwound attempt, which `filing/tests/relays.rs` holds a
  program's filing SWIs to against an at-once host. A changing request, every
  relay after it, a relay inside a nested call and the Font Manager's glyph
  requests (made part way through a paint) wait in place. A SWI's replay is
  bounded; past the bound its relays wait in place.
- **Scheduling (RO27.4).** The worker (`session/src/worker.rs`) gives each
  context that can run a turn in turn, a centisecond of its port's clock and
  `TURN` instructions at most, and waits on its
  port with the soonest deadline when none can (decision 12). A waiting
  context is woken by what it waits for or its own timed work
  (`Os::deadlines`' `own`: its key repeating, its screen's next frame), one
  parked on a relay only by its reply; the session's (`session`: the timed
  calls, the interval timer, the zone's change) wakes one waiting context to
  take the clock's interrupt, the current one where it can. While the current
  context cannot be set aside it alone may run, and the wait counts only the
  deadlines of contexts that may, so a deadline passing always gives a turn.
  A context entered with its own work due takes the interrupt in the same
  centisecond another took it, and a SWI waiting to be performed again takes
  a pending interrupt whatever its caller's mask. The guest's clock is the
  port's since the session began; the kernel makes up a second of a late
  clock's work at most. Lines a context drew that the ring had no room for are
  sent, each such context visited in turn, while others run.
- **The worker's lifecycle.** Run and hold apply as they come; while held,
  nothing runs, a context waiting in place or part way through its turn
  included, and no launch is made. A launch makes the context, its slot and
  its mailbox, tells the front end, then runs its command line, so every event
  of a context follows its `Launched`; what its making does before that is the
  session's own. A context's end runs before the front end is told of it, so
  nothing of it follows its `Ended`; the end closes the files its spool, exec
  and redirection handles held, and a relay it makes then is waited for in
  place, though the context is parked on another. Each context's input, kept
  commands and parked reply have their room from the start; a switch there is
  no memory for ends the session as `End::NoMemory`.
- **Crashes (RO27.5).** A worker that crashes, overruns its memory or sends a
  frame that fails validation ends its session. The front end's model
  (`session/src/front.rs`) believes an event only where the worker could
  have sent it, its refusal the reason the session is condemned with
  (`SandboxSession::condemn`); a session that ends is reported by `Why` (the
  worker's own stop wherever its exit status names one, however its end was
  first seen, else the sandbox's `WorkerEnd`, or what could not be believed)
  with the command lines of the contexts running. The front end tells the
  user (RO28). Nothing is
  silently restarted, because a fresh worker would not be the world the user
  had.

### 15.2 The protocol (RO27.3)

The protocol is one total codec both ways, every message decoded whole against
fixed bounds (`session/src/protocol.rs`). RO27.3 carries the run loop, credited
input (`session/src/credit.rs`), the screens and their damage ring
(`session/src/ring.rs`: 8 MiB, records of a quarter of it at most, placed alike
on both sides), the file and glyph relays, launches and quits; each later item
adds the messages its part needs — windows, menus and the rest of the
interaction with the Wimp's (RO33–RO43), sockets with §11.2's, sound with
RO29, grants with RO32's activation:

- **The run loop:** run and stop; input events, credited so a context that
  reads no input never closes the window behind them; timers.
- **Windows and screens:** create, open, close, the furniture and the look;
  damage rectangles naming bytes in the share. The share is a damage ring,
  whose space the front end releases as it copies each rectangle out.
- **Interaction:** the Wimp's menu tree, told whole where it changed, after
  the windows it shows and gone before its task's end, and the user's answers
  to it, credited as the desktop's input and in order with it; slots, drags,
  the clipboard, alerts and their answers, tooltips.
- **The relays:** file requests on minted handles; socket requests; glyph
  requests; sound frames. Each relay carries what the frame bound allows, so
  a load makes few, and names the context it is for and whether that context
  is parked on it: a context is parked on one at most, and one is waited for
  in place at a time. Launches and quits unanswered are bounded by
  `WAITING_MOST`, which the front end's model keeps to.
- **The session:** launches with the grants they bring, quitting a task,
  settings, diagnostics.

The front end believes a reply only when it answers what was asked, within what
that request could produce, and an event only where the worker could have sent
it (`front::Front`, §15.1).

### 15.3 The front end

- **Responsiveness.** The window loop never waits on a worker, a file, a socket
  or the font service. File, socket and glyph relays run on workers of their
  own, and a burst of guest damage is copied and presented once per pass of
  the loop (`AGENTS.md` §28).
- **The session's side** (`session/src/host.rs`) drives one worker over
  its `SandboxSession`: it sends what the front end asks only where `Front`
  lets it, believes every event through `Front`, copies each damage record
  out of the ring into its own memory and gives the ring's space back once
  the command saying so is queued, and holds input past a context's credit
  in the emulators' shared input queue (`lib/machines::input`), motion run
  together and the desktop's menu answers in their places. A later band or desktop font not yet told is replaced by the
  next, so a worker that reads no commands spends its ring and is contained
  without growing anything on this side.
- **Starting a session (RO28.2).** The first command is `Begin`, once: the
  guest's RAM, the decoded pages each processor keeps, the next slot every
  launch is given, the real time, the zone, the keyboard, the desktop font,
  the pressure band, the platform — the shared layout, RISC OS 5's own for a
  32-bit choice (§3), or machine mode's machine — and the key the session's
  caches hash a guest's choices under. The front end's file worker draws the
  key as it starts the worker, since a canonical sandbox can draw no random
  bytes, and a session it cannot key does not start. A later band and a later
  desktop font follow as commands of their own.
  - **Memory.** One ceiling bounds the worker: a quarter of usable RAM, lowered
    by the user's address-space limit and the setting. The guest is given what
    the ceiling leaves once the worker's own needs are taken from it — its
    frames' bookkeeping, the decoded pages, its relay buffers and the ring —
    and the worker is spawned held to the ceiling (`WorkerMemory::Machine`).
    The next slot is an eighth of the guest's RAM, no less than 640 KiB and no
    more than its layout gives a launch's first program — a 26-bit slot in the
    shared layout, RISC OS 5's 512 MiB in its own — since a slot's pages are
    committed when it is given; RO39's Task Manager makes it the user's to set.
    A line running an application's `!Boot` is given the least slot instead,
    all a `!Boot` needs. The front end's copies of a session's screens are
    charged to a quarter of the ceiling; a screen that does not fit is not
    shown, and the session window says so.
  - **The zone** is the one the desktop's clocks read, which the `Desktop`
    notice carries beside the machine's. The front end takes the store
    through `TakeZoneStore`, which the desktop answers any application (the
    store is public and read-only), reads it on its file worker, and hands
    the worker the store and the zone's name; the worker holds them for its
    life. Where the desktop has no store, or it cannot be read, the session
    reads UTC and the front end says why.
  - **The keyboard** is the RISC OS keyboard laid out as the host's keys are:
    TAIRiX's seat types the US layout, so the session's configured keyboard
    is the USA's.
- **The relays (RO28.3).**
  - **Files.** Each session's HostFS server runs on a worker of the
    session's own, its wake on the loop's wait-set under the session's token,
    over its grants: the shared session's own disc, the documents folder,
    asked for as the application starts, before the worker does; `Transfer`,
    holding each file a launch delivers, those delivered before the session
    started kept for its worker; the read cache's seed from the front end's
    CSPRNG. At the session's end the worker lets the server go after what it
    was asked before, and only then leaves the wait-set and stops.
  - **Glyphs.** A glyph request is held to the one request the Font Manager
    makes, `FontRequest::Outlines`, and carried unchanged to the font service
    on a worker of its own; the font service's reply goes back as it came.
  - **The boot.** A session's first launch is its boot (`Command::Boot`):
    `filing::boot::start` run as a context of its own, on the user's own disc
    in the shared session and setting `Choices:` and `System:` alone elsewhere.
    Every
    failure it kept is told before its end, and no other launch is made until
    it has ended. Its screen is a command window's (§9.1), out of sight until
    the boot writes to it, and no prompt holds its end.
- **Single-tasking screens (RO28.4).** Each context's screen is a window whose
  picture is the screen at its own pixels, which the desktop scales into the
  largest rectangle of the mode's pixel aspect the window holds, sharp or
  smooth, the border's colour round it. A picture the desktop refuses to scale,
  or there is no memory for, is asked for again — at the window's next size, or
  its next paint — and the session window says once why the screen is not
  shown. The text cursor and the pointer, which
  the worker describes as they change, are drawn over the picture and never
  into the screen, and the desktop's own pointer is hidden over a screen whose
  guest shows one. The cursor inverts the lines it covers and flashes at a
  sixteenth or a thirty-second of a 50 Hz field rate, as `VDU 23,0,10` chose.
  Each window's bar, above the picture since the secondary button is the
  guest's Menu, opens its menu: Full Screen, sharp or smooth scaling, pause
  (`Command::Pause`), Reset, which ends the context and launches its
  command line again in the same window, and the session's debugger (§15.4).
  It is followed as every machine window's is (`lib/machines`): a click
  chooses and closes it, a secondary click on a row that acts in place chooses
  and keeps it up, and its rows are restated as the screen's state changes
  them.
- **Input (RO28.5).** A screen takes the raw keyboard: each edge goes to the
  guest as its PC keyboard's low-level key number (`intkey::low_level`), and
  every key and button held is released when the window loses the keyboard.
  Select, Menu and Adjust are the primary, secondary and middle buttons, or
  in a RISC OS mouse's order across the primary, middle and secondary, as the
  setting chooses. The pointer goes as a place in OS units until the guest
  sets the pointer or the mouse itself (`OS_Word` 21,3 and 21,5), which the
  worker tells; the window then takes pointer lock at the next primary click
  and sends its motion, until a lone Meta tap releases it.
- **Settings (RO28.6).** Kept in the application's own store through
  `lib/appconf`'s registry and edited in a `lib/controls` `FormDialog` in a
  window of its own, each committed where its control settles: the button
  order, the memory ceiling, always-isolate, and how the screens are scaled.
  The look arrives with RO44, the shared session's network with RO46.1, and a
  territory to choose with a second territory.
- **The session window and the sessions (RO28.7).**
  - **When it is up.** Running a program shows the program and not its
    machine: a session has no window until it has a problem to tell, a program
    run ended having shown nothing, or the user asks — from the slot's
    *Machines* menu, which lists each session as a numbered machine with what
    it runs, or by opening the application itself. What stops nothing the user
    asked for is kept in the window and does not bring it up. Closing it leaves
    the session running, and ends one with nothing left to run.
  - **The window** is the Task Manager's: each context with its command line,
    its slot and screen memory and whether it is paused; the shared areas' use
    and the free pool, as the worker tells them when they change; quitting,
    pausing and resuming a context; launching; the settings; and why the
    documents folder was refused or the boot failed.
  - **Launches** arrive from the picker, from drops on the session window, from
    the documents the desktop opens with the application, each delivered on
    `Transfer` and run with `*Run`, and as RO32's hand-offs: application
    folders, each held as a disc of the session's, with the resources and a
    document's claimant they boot; RO48 adds the terminal. A launch whose
    code all lies on the documents folder's own volume runs in the shared
    session; one with any anywhere else, or of no known provenance, runs in
    an isolated session of its own, unless the user runs it in the shared
    session from the window's own command, which always-isolate withdraws.
    The lines a launch runs wait in order for the boot, and each `!Boot` for
    the one before it to end.
  - **An ending.** A session that ends is told on its session window and stderr
    and recorded, with why and the command lines of its contexts. The shared
    session is started when something is first to run in it and, with nothing
    running, goes on until its window is closed; an isolated one ends with its last
    task, unless it ended for a reason to tell: a
    task's error or its stop where it was not moved to machine mode, an offer
    to run it there, a launch that could not run, or a program that showed nothing. Closing every window leaves
    the application on the icon bar, whose click opens a machine's window
    again; only the slot's *Quit* ends it (`plans/APPS.md` §10.2).
  - **The desktop font.** A session's desktop font is the desktop notice's
    text: its family, and its size in sixteenths of a point through the
    family's line box. A change of the desktop's text is carried to every
    session (`Command::Font`) for the Wimp's `Message_FontChanged` (RO39).
- **The bundle.**
  - **Manifest.** `AppInfo` requests what the front end uses: `CAP_SANDBOX_SPAWN`,
    `CAP_SHM`, `CAP_LOG_EMIT` and `CAP_CONSOLE_WRITE`. `CAP_NET` arrives with
    RO46.1's sockets and `CAP_JIT_MAP_EXEC` with RO53's installs. It declares
    `documents-folder = "RISC OS"`, with `document-access = "read-write"`,
    and RO32's claims (§14); the hosted-desktop property arrives with RO33.
  - **Contents.** The icon, Help in every required locale, and the docs page
    (`docs/src/desktop/tairix-bridge.md`).
- **Diagnostics.** Events go into the `RISCOS` range of `lib/log` as each is
  first emitted: a session started or ended and why, a worker ended for what
  it sent, and the isolation chosen at launch; a stop at machine mode's
  boundary joins with RO31 and a refused module replacement with the kernel's
  report of one.

### 15.4 The debugger (RO30)

There are two debuggers: the guest's own, the Debugger module a RISC OS user
types at, and the session's, a window of the front end that sees the whole
session from outside it as an in-circuit emulator would.

- **The disassembler (RO30.1)** is `arm`'s instruction text (§2.2) spelt as
  Debugger 2.08 spells it: block transfers by their IA/IB/DA/DB forms, a
  PC-relative transfer and `ADR` by the address they reach, a SWI by its name
  from the session's SWI table, immediates in Debugger 2.08's widths, and
  ARMv5T's Thumb as it was written before unified syntax. Remarks follow at
  column 27, each of one kind: the architecture or extension an instruction
  needs, the CP15 register an access names, a warning about its operands, or
  the character or number an immediate is. A remark's words, and the words
  for an undefined or unpredictable encoding, are the emulator's own.
  - `Debugger_Disassemble` writes an A32 word's text at an address, and
    `Debugger_DisassembleThumb` a Thumb halfword's: R0's low halfword alone,
    a Thumb-2 halfword read as Debugger 2.08 reads it, as half of an ARMv4T
    `BL`. Both answer R1 the text in the module's buffer and R2 its length.
  - The session's debugger lists what the stopped context's processor
    executes, ARM in the same spelling and Thumb in unified syntax
    (`a32::processor_listing`, `t32::processor_line`): a word is undefined
    exactly where the profile's own decode (`a32::executed`,
    `t32::executed`) finds no instruction — a CP15 register its coprocessor
    lacks among them (`Cp15::has`) — and any other is spelt whatever its
    should-be bits hold, warned exactly where the profile's architecture
    leaves it unpredictable, with no remark of what it needs. Thumb lines
    follow the IT state, Thumb-2's 32-bit encodings included, which
    Debugger 2.08 never shows, the stopped context's own at its PC. What
    depends on state, not encoding (an FPA context not started, VFP closed,
    CP15 privilege, what the mode, data or address leaves unpredictable), is
    not reflected. `fuzz_arm` runs each word alone on the interpreter, on the
    profiles executing the unpredictable, to hold the decode to it, and every
    `SRS`, whose bank alone decides it, on the 32-bit profile. The Debugger
    module decodes as Debugger 2.08 does (`listing::LISTED`).
  - **The corpus.** `kernel/tests/riscos5/disassembly.txt` holds every word
    BASIC's assembler corpus laid down, six of every A32 row's words, eight
    Thumb halfwords of each top byte and the address space's edges; the
    reference harness's `disassembly` part records what Debugger 2.08 wrote
    for each into `disassembled.txt`. A remark or phrase is recorded by the
    kind its calibration case shows it to be, never as its text, so neither
    RISC OS's words nor the emulator's are compared.
- **The Debugger module's commands (RO30.2)** answer as Debugger 2.08's do,
  in the emulator's own words: `*Memory` in bytes, halfwords, words or
  doublewords over a range given by an end, a length forward or back, or a
  base and two lengths; `*MemoryA`, which alters memory and says what was
  there, or edits it a unit at a time; `*MemoryI`'s listing; `*InitStore`;
  `*Where`, which names the area an address lies in; `*ShowRegs`, the
  register dump the kernel keeps at an exception, and `*ShowFPRegs`,
  FPEmulator's. `P` reads a physical address through the page map. Error
  numbers are Debugger 2.08's as probed: `&16B`, `&DC`, `&800`, `&803`.
  - **Breakpoints** (`kernel::probe`, at most 16) are held by the
    processor's debug unit (`arm::cpu::debug`), never planted, so memory
    always holds the program's word; one in application space stops only the
    task that set it. A breakpoint reached dumps the registers, shows them
    and enters the `Debug*` prompt, where the commands are typed without
    their `*`; `*Continue` runs the instruction where it stands, and Escape
    raises its error in the program.
- **The probe (RO30.3)** (`kernel::probe::session`) is the session's
  debugger in the worker, held by the kernel while the window is open and
  never otherwise.
  - It holds at most 32 breakpoints, each valid and none twice: code at an
    address in whichever context reaches it, memory written or accessed in a
    range, a SWI by number with or without its X bit, and a service by
    number. A watch withholds from its pages' TLB entries the rights an
    access it could see needs, so only those pages take the MMU's slow path,
    which tells the watches (`Mmu::set_watches`); an unwatched access costs
    nothing. The kernel's accesses for the program are told too
    (`Mmu::tell_watches`), and stop at the next boundary; a look's are not,
    nor the kernel's copying of a context's own bytes at a switch.
  - **Boundaries.** The processor's debug unit checks at each instruction
    it begins and asks its bus for a watched access (`Bus::watched`); an
    interrupt due where it has something to judge — a breakpoint gone on
    from, a step, a stop asked, a return, a watched access — waits for the
    next boundary (`DebugUnit::holds_interrupts`). The unit is handed between
    the session's two processors with the register file
    (`Processor::carry_debug`). A SWI breakpoint stops before the SWI is
    performed, the PC past it: one called through `OS_CallASWI` or
    `OS_CallASWIR12` stops as the SWI it names, the shared C library's own
    SWIs as made at its caller's call (`Os::perform_called`), and one a
    vector claimant passes on stops once. A service breakpoint stops in the
    service's dispatch. A stop holds
    the session where it is: one inside a nested call — a vector claimant, a
    module's SWI handler — waits in place (`Host::debug_request`), answering
    the window's looks, until it is sent on. What the unit keeps for the code
    it runs — the stepping, the breakpoint being passed — and a watched access
    not yet reported are set aside with their context at a switch
    (`DebugUnit::park`, `Mmu::put_watched`). Attaching or detaching releases
    any step or stop asked, parked steps included, which the Debugger
    module's breakpoints may keep the unit on through.
  - **Stepping.** *Step* runs one instruction, into a `BL` or a SWI handler
    of guest code; *Step Over* runs a `BL`, `BLX` or SWI to the instruction
    after it, in the same mode with R13 at or above where it stood; *Step
    Out* stops after the first return — `MOV`, `MOVS` or `BX` from R14, a
    load of the PC based on R13, or an `LDM` restoring R13 with the PC, as an
    APCS frame's `LDMDB R11,{R11,R13,PC}` does — with R13 at or above the
    frame. A step ends in the context that asked it and survives a
    breakpoint passed on the way; a stop of the session's on a Debugger
    module breakpoint, sent on with *Continue*, then gives the module's
    prompt.
  - **The trace** keeps the last 256 SWIs and services each context made,
    with its caller's address and R0 to R3, while the window shows it; a
    look answers the stopped context's.
  - **The look** answers from the session as it stands, running no guest
    code: the FPA's registers and, when enabled, VFP's; up to 16 lines before
    the code address and 48 from it, Thumb-2's 32-bit encodings spelt as the
    disassembler spells them; up to 2048 bytes of memory as far as they
    read; 64 stack words; and the trace. A stop carries the registers of the
    mode stopped in with the CPSR and SPSR.
  - **The protocol.** `Debug` commands carry the attach, breakpoints, a stop
    request, the sends-on and looks, each a few bytes in order with the
    credited input; `Stopped` and `Seen` events carry the reason, the
    registers and the answers, and `Taken` how many requests the worker has
    taken, so the front end never has more than `DEBUG_MOST` unapplied. The
    front end mirrors the probe's set to refuse what it would — a second
    break before a stop, a go while running — believes a stop only while
    attached and running, an answer only to the look out, no larger than
    asked, each line printable, and drops what was said of a probe since
    taken off until each detach sent is told.
- **The window (RO30.4)** (`app::debugger`, `run/debugging.rs`) is a
  top-level window of the session, opened from a screen window's menu:
  Continue, Break, Step, Step Over, Step Out and *Add Breakpoint…*; the
  status; the listing with its current line and breakpoint marks; memory,
  the registers with what changed marked, the stack, the breakpoints and the
  trace. All but what is a session's alone (`app::debugger::Riscos`, its
  `Machine`: the instruction set a look reads in, the stack, the trace, the
  floating point units marked against the stop before) is `lib/machines`'
  `Debugger` — the panes, the controls, the keys, one look out at a time with
  the latest winning and turns of the wheel adding up, each part a change
  reaches painted once a turn, a refusal undone and said in the status
  line — hosted in its `DebugWindow`, with *Add Breakpoint…* its dialog, as
  PCEmulator's window is too. The front end keeps the last of the worker's
  request room for a detach, so closing the window always takes the probe
  off.

## 16. The translator (RO52–RO54)

- **The front end.**
  - A block of A32 or T32 instructions is lowered to one `lib/codegen`
    function, entered with the processor frame, the page map and the helper
    table.
  - The block ends at a control transfer, at a SWI, at a mode or PSR change,
    and before an instruction it does not translate. An instruction whose
    access would abort or touch a watched granule exits the block before it,
    leaving the interpreter to take it.
  - Flags are kept as the operation that set them, computed only where read.
  - **Cycle counting.** In a context on a timed machine (§12), a block counts
    its cycles exactly as the interpreter does. It exits once the next machine
    event falls due, so the chips and interrupts see the same instant under
    either engine.
- **Floating point and SIMD.** Lowered to calls of the interpreter's own
  `lib/softfloat` functions, which are exact, until RO54 lowers binary32 and
  binary64 natively. RO54 lands when measurement shows the calls dominate.
- **The code cache.** In the worker, keyed by physical frame and offset,
  profile and Thumb state. The same module code in every task therefore shares
  one translation, and slot switches invalidate nothing. Granules are watched
  from the request on; a store into one drops every block over it.
  Translations are held within the memory policy's `TransformCache` share.
- **The compiler sandbox.** `Run`'s third role, holding nothing. The front end
  installs its output into the worker with `code_install` under
  `CAP_JIT_MAP_EXEC` (`plans/PCEMU.md` §4).
  - A compiler that crashes, overruns its deadline or answers what cannot be
    believed is replaced, and the block stays interpreted.
  - Repeated failure, a platform that refuses the install, or a session
    without the capability runs interpreted throughout.
- **Proof.** A differential harness runs random machines and code through the
  IR interpreter and each target's model, held to the ARM interpreter: state,
  memory, aborts and every helper call. `fuzz_translator` is its fuzz target.
  The only `unsafe` is the native entry, enrolled in miri.

## 17. Verification

- **Processor.** Vectors per profile (§2.6), `lib/softfloat`'s own suite, and
  FPA, VFP and NEON vectors.
- **Kernel, modules and BASIC.** Scenario tests in the host suite. Programs
  built with the crate's encoder and `lib/openbasic` run on the emulated kernel,
  and their screen, memory and files are compared with expectations from the
  PRMs and the recorded corpus.
- **Machine mode.**
  - Every modelled register is tested against its data sheet's behaviour.
  - The boundary table is walked whole: each address is either modelled with
    its tests, or refused, and the refusal names its chip, register and tier.
  - Scenario programs drive each tier's chips.
  - RO57 holds the tiers to observations of real hardware once a developer has
    some.
- **The reference harness (RO14).** `cargo xtask riscos --reference <dir>`
  works like this:
  1. It writes the harness program, a BASIC V program built with
     `lib/openbasic`, and a `!Boot` that runs it, into `<dir>`'s `hostfs/`.
  2. The program runs the corpus scenarios on a genuine RISC OS and records
     what each left: registers, the flags the SWI defines, errors by number,
     and memory in the blocks a scenario makes, a register or pointer shown
     against a block's address since the two machines place blocks apart. Where `<dir>` holds RPCEmu running RISC OS Open's ROM, the
     command runs it headless until the harness is done; on a machine a
     developer holds, the developer boots it from `hostfs/` and runs the
     command again.
  3. The recorded observations are imported into fixtures. An observation
     kind that names the machine, once one joins, has the emulator's own
     names put in.
  4. A scenario marked `ours` keeps the fixture that states the emulator's own
     behaviour. One marked `reference` reads the machine itself, the ROM's
     module list among them: it is recorded and never replayed, a test of its
     own holding the emulator's record of the machine to it. One marked
     `lasting` changes the machine in a way RISC OS cannot undo, and the
     harness, running every scenario on one machine, runs it last.
  5. Before the scenarios, BASIC V types `lib/openbasic`'s programs, then saves
     and lists each; after them, the harness runs `lib/obey`'s cases. Each
     crate's answers are written beside its cases, and its replay holds it to
     them.

  Every file the import writes names the RISC OS version and each ROM image's
  SHA-256. The import refuses a recording carrying twelve bytes in a row of a
  ROM image that the corpus's own files do not hold, in its text, in the words
  a step shows in consecutive registers or in the bytes a scenario's memory or
  a `lib/obey` case's buffer was given, but for a run mostly of `&00`, spaces
  and `&FF`
  (`plans/BEEB.md` §7). A message BASIC prints is recorded by the kind a
  calibration line shows it to be, never as its text. The SWI layer (RO15)
  replays the corpus on the kernel; screens and files join the scenarios as
  the items that draw and file land. Processor captures need genuine cores
  (RO59).
- **Fuzzing.** Every decoder of untrusted input has a registered harness in the
  change that adds it: AIF and module headers, templates, Res files, message
  files, Acorn fonts, BASIC programs, Squash, the session protocol in both
  directions, and the translator. So does every service a guest calls with
  hostile registers: the kernel's SWIs, FileSwitch, the Wimp, BASIC, the C
  library.
- **QEMU (RO55).** `tests/integration/riscos_qemu_{aarch64,riscv64,x86_64}`
  boot the production image. `riscos_qemu_aarch64` writes an Obey file at a
  terminal that echoes and then waits at the supervisor prompt, runs it
  through the bridge as the desktop hands a document over, and, once the
  program's screen is on the desktop, opens the session's debugger from the
  screen's menu, puts it behind the icon bar it covers and chooses the
  program's machine from the slot's *Machines* menu, passing with all three
  windows on the desktop; a status window opening before it is asked for
  (`STATUS_OPENED`), a refused screen (`SCREEN_REFUSED`) or the
  session ending first fails it. A second vertical in the same crate runs a
  program that writes VIDC1, and passes once it has been moved to machine mode
  unasked, its screen on the desktop and the notice of it read and gone by
  itself. Each is to go
  on to the following:
  1. A first-party `!App` test application, a BASIC Wimp task built by the
     fixture, launches from a test volume.
  2. The vertical checks its window's dump, its hosted slot and a menu choice,
     then that it quits cleanly.
  3. A scripted session's digest must equal the constant the host suite
     asserts.
  4. A hot loop must run translated and installed.
- **Performance.** Claims are evidence-backed and machine-independent:
  translated against interpreted cost on one machine, host instructions per
  guest instruction class, and idle CPU at rest. A test never asserts an
  absolute time.
- **Acceptance (RO56).** A recorded corpus of real software, named with its
  hash, outcome and the session's settings.

## 18. Non-goals

- **Podules and expansion cards, and the hard-disc controllers.** No tier
  models them (§12), so a program that drives one stops with the device named.
- **An Econet interface.** Machine mode answers for a machine fitted with none
  (§12), which is what a program probing for one is then told.
- **Genuine RISC OS ROMs.** Machine mode hosts the first-party RISC OS. Running
  a ROM would need the whole machine, firmware included, which no tier aims at.
- **A RISC OS desktop of its own.** TAIRiX's file manager, pinboard and icon bar
  are the desktop, and RISC OS messages meant for them are bridged.
- **Snapshots and suspension.** A session holds grants and sockets that cannot
  be restored.
- **Printing on paper.** There is no TAIRiX print service.
- **Patching built-in modules' code, or calling their undocumented internal
  entry points.** There is no RISC OS code to patch, so such software fails
  loudly.
