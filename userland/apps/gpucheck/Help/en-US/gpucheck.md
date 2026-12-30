## NAME

gpucheck — check each served GPU, the screen showing what one draws, and a
kernel of your own

## SYNOPSIS

`gpucheck`

`gpucheck --present`

`gpucheck --time`

`gpucheck --shader FILE [--words N]`

## DESCRIPTION

Runs the same short piece of work on every GPU a driver serves and on
the system's software device, and says for each GPU whether the two
agree.

The work writes a known pattern into memory the command can read, fills
the memory beside it, copies both through memory the GPU keeps for
itself and back again, and then asks for a fill past the end of a
buffer, which every device must refuse.
Where the GPU can write straight into a program's own memory, the work
has it put pictures there and reads back what arrived.
Where the GPU runs programs, it
then runs each of the system's own graphics programs on a known picture.
Where the GPU can hold every kind of picture the next step uses, it
copies pictures in and out of memory and between one another, clears
them, and runs a program that reads, writes and samples pictures. It
also copies through pictures of every size of texel and of many shapes,
reads back a small picture of every kind the GPU can sample, and samples
pictures between their texels, each such sample held to the software
device's as closely as the GPU says it weighs texels. Where the GPU can
draw, it draws shapes, points and a line of known colours
into pictures, hiding what lies behind, leaving out shapes facing away,
blending colours and keeping some untouched, and gathers four samples of
each pixel into one.
It draws into a picture of every kind the GPU can draw into, mixing
colours past what each can hold, and checks the other things a drawing
program may do: leave pixels out, set their depth, or cover only part of
one. It tries every kind of shape and several widths of line, every rule
by which a drawing may hide, mix or place what it draws, and every way a
drawing program may read data and pictures.
It also draws from a list in memory that names the
first copy of a shape to draw, which a GPU that cannot do that must
answer by abandoning the drawing. A GPU that runs programs is then asked
to run one over more groups of work than it allows, which it must answer
by abandoning that work. Last it runs small programs that between them
use every instruction a GPU program may, each answer held to the
software device's as closely as its instruction is defined to be exact;
a GPU that cannot run one of them is not held to it. A GPU agrees when
it leaves the same bytes as the software device, refuses that fill for
the same reason, abandons the same work, and answers each of those
programs alike. A GPU is held only to the steps it says it can run, so
one that runs no programs is checked on its copying and filling alone.

For each GPU it prints, naming its hardware node, either one line saying
that the GPU agrees, and naming any step it was not held to, or a line
for each part of the work that differs, giving the first difference
found in it — the work refused, and at which step; a byte that reads
differently; a different answer to the fill; a value a graphics program
left differently; a byte of a picture that reads differently; a value
read from a picture differently; a sample between texels further from
the software device's than the GPU says it can be; a byte of a drawing
that reads differently; a different answer to the drawing from a list; a
different answer to the work past the GPU's limits; or an instruction of
one of the small programs answered further from the software device's
answer than it is defined to be.

`sysinfo gpu` lists the GPUs the command checks.

Everything it says about a GPU, and why it stopped if it did, is also
written to the system log, so a result can be copied from there.

With `--present` it shows a known picture instead: a blue ground, a
band of colours, a row of checked tiles and one tile copied into the
far corner, in a window covering the whole screen. The first GPU a
driver serves draws it, or the software device when none is served. It
presents the picture once each frame until Escape is pressed or the
window is closed, then prints how many frames it presented, what drew
them, and whether the screen showed every one.

With `--time` it times each GPU instead: at filling and copying 8 MiB of
memory; at copying a picture of 1920 by 1080 pixels out to memory, in
from memory and to another picture, and clearing one; at laying a
translucent surface over another, as the desktop does, and drawing a
picture over another; and at the least work there is, which is what any
work costs. For each it prints how long one takes, the middle one of
five measurements, and how much that comes to in a second; it names what
a GPU does not run. No time is wrong: they are for comparing one GPU
with another, or the same one from one version of the system to the
next. Other programs drawing meanwhile share the GPU and lengthen the
times.

With `--shader` it runs a program of your own instead: the compute
kernel in FILE, written in WGSL or compiled to SPIR-V, told apart by
how the file begins. WGSL is compiled in a separate process that can
reach nothing else, and either kind is checked before any GPU is given
it. A kernel that is refused is not run: the refusal is printed, with
the line and column it lies at in WGSL. The kernel must have one
compute entry point, using one storage buffer at group 0, binding 0.
The buffer holds N words, 256 unless `--words` says otherwise, word *i*
starting as *i*, and the kernel runs once for each word. It runs on
every GPU a driver serves and on the software device; beside it, in
memory belonging to a program of its own, the GPU holds a marker the
kernel's buffer must never come to hold. For each GPU it prints either
that the two agree — the buffer reads the same, or both abandoned a
kernel that ran past its time limit and went on serving — or the first
difference: a word that reads differently, the marker found in the
buffer, the kernel refused, abandoned or never answered where the
software device ran it, or a GPU that served nothing once it had
abandoned it.

## OPTIONS

- `--present` — show the picture full screen, and check that the screen
  showed every frame presented.
- `--time` — time each served GPU at filling, copying, clearing and
  drawing.
- `--shader FILE` — run the compute kernel in FILE, WGSL source or a
  SPIR-V module, on every served GPU and on the software device.
- `--words N` — with `--shader`, how many words the kernel's buffer
  holds: from 1 to 65536, and 256 when not given.
- `-h, -?` — show this command's own short help.

## EXAMPLES

- `gpucheck` — check every served GPU.
- `gpucheck --present` — show the picture full screen; press Escape to
  stop.
- `gpucheck --time` — time every served GPU.
- `gpucheck --shader double.wgsl` — run a WGSL kernel over 256 words on
  every served GPU.
- `gpucheck --shader kernel.spv --words 4096` — run a compiled kernel
  over 4096 words.

## EXIT STATUS

- `0` — every served GPU agreed with the software device; with
  `--present`, the screen showed every frame presented; with `--time`,
  every served GPU was timed at all it runs; with `--shader`, every
  served GPU agreed with the software device on the kernel.
- `1` — a GPU differed or could not be reached, no GPU is served, the
  served GPUs could not be listed, or the software device could not run
  the work; with `--present`, a frame was not shown, none was
  presented, or the window or the device refused a step; with `--time`,
  a GPU refused some of the work; with `--shader`, the file could not be
  read, the kernel was refused, or a GPU differed. A command line that
  was not understood exits `1` too.

## ENVIRONMENT

- `LANG` — the preferred locale for the short help (a BCP-47 tag such
  as `fr-FR`).

## SEE ALSO

- `sysinfo`
- `man`
