# Daymark

`userland/apps/daymark` (`tairix-daymark`) is the desktop's default wallpaper as a
place: a headland with its lighthouse over a cove, flown round for two minutes
from one evening to the next, every frame drawn as it is watched. It shows what a
GPU and every core of a machine do between them, and `--time` measures a board by
it (`plans/GPU.md` GP12). Stability tier: **experimental**.

The scene, its journey, its programs and its engine are the crate's `[lib]`. The
`[[bin]]` is the on-disk `daymark.app` bundle's `Run`, which gives them a window.
It needs a GPU a driver serves (`CAP_GPU`), and says so and ends where there is
none: no second engine draws this scene in software.

## A moment and its frame

A frame is its moment's alone. `Moment::at` answers where the eye is, where it
looks, the sun, the moon, the lamp and how bright all is shown for a second of the
journey, and `Scene::work_out` a `Frame` for that, from nothing an earlier frame
left. So a moment is held, sought and timed as it stands, its picture is the same
each time, and the journey, every wave in it coming round in its hundred and twenty
seconds, ends where it began. What is passed by from one frame to the next,
`Moment::since`, is worked out of the journey too.

What a frame needs of the cores is done while the GPU is at the frame before, its
sea and its sky in bands over all of them:

- **The sea** (`sea`): waves of the sizes and ways a wind raises, by Tessendorf's
  method, in three squares repeating over 287, 47 and 9.1 metres. Each is moved on
  to the moment and summed by Fourier transforms (`lib/fourier`), eight at a time,
  into how far each place is lifted and drawn aside and how the surface tilts. A
  square's last halving is level: where a pixel covers a quarter of it or more, what
  a mean would leave of its waves is another tilt for every pixel, and would flicker.
  Waves a pixel passes over between two frames are told, as those it covers are, by
  how rough they leave the sea rather than each where it lies in one frame alone, as
  a film's shutter would have them: the fewer frames a machine draws, the smoother
  the sea it flies over, and a moment held is seen sharp.
- **The sky** (`sky`): the light of the sun and moon through the Earth's air, by
  Hillaire's method, laid out as a dome the scene is lit by and shows.
- **What is in view**: patches of land finer the nearer they lie (`mesh`), rocks cut
  by how far off they stand (`crag`), squares of turf (`turf`), and the two squares
  the light sees (`cast`). It is picked on the one thread that draws, in a small part
  of what the sea takes.

## The scene

It is made once as the program starts, on every core, in a few seconds; a bar says
how far along it is. The land is 1024 metres a side, its heights laid out after the
wallpaper's: the headland, its beach, a road a cart could take, and mounds and hills
behind. Its rocks are shapes cut from planes, each trimmed of what the ground hides
of it; how much of the sky each place sees and where its shadows fall through the
day are worked out as it is made (`lit`). Rock, turf and cloud alone are learnt from
the wallpaper, as squares of one measure that tile without a seam. `cargo xtask
surfaces` learns them again and holds the committed ones to it, in `ci`.

## Drawing it

The programs are Rust (`tairix_spirv::write`), committed as SPIR-V under `spv/` and
held to their source by `cargo xtask shaders`. The engine is built on
`tairix_gpu::kit`. A frame is:

1. its sea and sky, carried into the GPU's images;
2. the scene as the light sees it, in two squares of shadow: one close about the
   eye, one about all it looks at, each moved by whole texels so no edge crawls;
3. the scene as the sea mirrors it, three eighths as large each way, and its
   halvings, which rougher water reads;
4. the scene, in one pass at four samples a pixel: the depths of what hides the
   most, then the tower, the rocks, the blades of turf nearest the eye, the sea, the
   land, the gulls, the far coast, the sky, and the night's lights;
5. what glows, gathered smaller and smaller and spread back, and the shafts a low
   sun throws;
6. all of it graded as the hour has it, onto the window.

Depth is a surface's nearness, so the farthest is as well told apart as the nearest.
What a program leaves out — the night's lamp by day, the grain a mirror would not
show — is a switch its pipeline is made with, and costs a frame that lacks it
nothing.

## The window

The program's one thread serves the window and draws. A worker makes the scene, the
engine and the images frames are drawn in, and lets them go; until a size's are made
the window keeps what it has. The GPU's driver compiles the engine's programs while
the scene is made, a thread of its own waiting for them; where it turns out not to
draw the demo after all, the next GPU there is is tried. The window is a swapchain
(`tairix_window::swapchain`), and the program an icon-bar application: closing the
window leaves it there, and *Quit* ends it. Closed, or minimised where memory is
short, it lets go of the images of that window's size, and keeps the scene and its
engine to show it again at once. Its menu holds what its keys do but for those that
seek, and its Help lists them all.

`pace` decides how often frames come and how large they are. As it opens they are
the window's own size, as often as the GPU keeps up with. With *Upscaling* on they
are laid over the window enlarged, drawn as large as gives the display a new one at
every turn, or failing that at every other or every third, and at no less than five
eighths of each side; where even that is too much they are drawn at half. It is
judged by what the middle of a dozen frames took the GPU and the cores, so one slow
frame changes nothing, and frames drawn before a change say nothing of it. A moment
held is drawn at full size.

Nobody sees a window the desktop is not showing, so it is not drawn and the journey
waits: behind the lock screen, a screensaver or another session's desktop as when it
is minimised, and until it is shown again, whatever size it is given meanwhile. Asked
from the icon bar to fill the screen it comes back first.

What is refused for want of memory is said once and asked for again. Where there is
none for a larger size, or the GPU has no image so large, the demo draws at the one it
has (`fitting`), asking again as the window, what is asked of it or how short of memory
the machine is changes; left with none at all, it goes back to the size it last drew
at, and failing that asks again a second later. So it is with a frame there is no
memory for, and with the window's own frames where the desktop will not take them. A
picture held still is drawn again where the last of it went to nobody. The demo ends,
saying why, where there is nothing to open its first window with; refused one by the
desktop, or a later one at all, it stays on the icon bar, where a click asks for
another.

Dragging turns the view from the way ahead, which drifts back once let go.

## Timing a machine

`daymark --time` opens no window. First it times working a frame out alone, on one
core and on all. Then for each served GPU it draws six stretches of the journey — by
day, past the rocks, through the turf, at sunset, under the lamp and by moonlight —
at 1280×720 and 1920×1080, each for a second with every frame alone and for another
with frames one behind the other, as a window's come. It prints how many of those came
a second, the middle lone one's and the longest's milliseconds on the GPU, what the
cores took to work each out and to hand it over, and its triangles. Of three of them it
tells each part of a frame apart, by drawing it as far as that part and no further. A
size a GPU will not draw is said and passed over, and what cannot be printed ends it.
Each is recorded in the system log too, so it can be copied from there:

| Event | What |
|---|---|
| 46 001 | a GPU draws it: its hardware node |
| 46 002 | it is not drawn, or is no more, and why: for want of a GPU, a scene or a window |
| 46 003 | the moment `--at` held is on screen |
| 46 004 | a stretch's times at a size |
| 46 005 | what one part of a frame takes the GPU, by day, past the rocks and under the lamp |
| 46 006 | what working a frame out takes so many cores |

## Tests

The library's tests hold each part to what it is to be: the sea comes round, its
halvings are its means and from far off it is level; the sky is blue by day and red where the sun sets, and its
light is what the air leaves; the land lies as its plan has it; what is trimmed of a
rock was hidden, and every way round it has all that shows; blades are laid once,
where they grow; nothing in the journey leaps; a frame is its moment's alone; and the
pace settles whatever frames cost. Its engine is held by pictures on the software
device: one drawn small covers its window with words over it as they are, the far sea
does not change from one frame to the next, the journey's end joins its beginning,
and a device with no more than the scene says it asks of one draws it.
`tests/integration/v3d_check` draws three moments
on the V3D's model with the driver's own compiler and holds them to the software
device's: two pixels in three to the bit and all but one in fifty within two codes.
The Daymark vertical opens it from a terminal on a Venus GPU, photographs the bar
while the scene is made, then a held moment in its window and filling the screen, and
holds both to the library drawing that moment on the host.
