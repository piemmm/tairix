## NAME

daymark — the TAIRiX lighthouse from one evening to the next, drawn live

## SYNOPSIS

`daymark [--at SECONDS | --time]`

## DESCRIPTION

Opens a window onto the headland of the desktop's own wallpaper and flies round
it for two minutes: in from the sea, past the rocks, up through the grass to the
lighthouse as the sun goes down behind it, and back over the cove by moonlight
with the lamp turning. Then it begins again.

Nothing in it is a recording. The graphics processor draws every frame as you
watch, while every processor core works out the waves and the light of the sky
for the next one. Daymark needs a graphics processor that a driver serves, and
says so and ends where there is none.

The scene takes a few seconds to build when Daymark starts, and a bar shows how
far along it is.

`Space` holds the journey and lets it go on. The left and right arrow keys move
five seconds back or on, and `Home` goes back to the start. Drag in the window
to look around; the view drifts back to the way ahead when you let go. While the
journey is held you go on looking where you were.

`F11` or `F` fills the screen and returns the window to what it was before.
`Escape` leaves the full screen.

`S` shows how fast it is running: the frames drawn each second, how long each
takes the graphics processor and the processor cores, and how large it is drawn.
`G` turns the colour grading off and on, to show the scene's own colours. `U`
turns upscaling on and off.

The same choices are on the menu of Daymark's icon-bar slot. Closing the window
leaves Daymark on the icon bar, and a click on the slot opens it again; *Quit*
on the menu ends it.

Frames are drawn at the window's full size, as often as the graphics processor
can keep up. With upscaling on, they are drawn smaller where that is what it
takes to show a new one every time the display refreshes, and enlarged to fill
the window: smoother, and a little softer. A journey that is held is always
drawn at full size.

## OPTIONS

- `-h, -?, --help` — show this command's own short help.
- `--at SECONDS, --at=SECONDS` — open held at that moment of the journey, from 0
  up to 120, with up to six decimal places. `Space` lets it go on. Not with
  `--time`.
- `--time` — open no window, and time six stretches of the journey at 1280×720
  and at 1920×1080 on each graphics processor that can draw it. For each it
  prints how many frames came each second, then how long the middle frame and
  the longest took the graphics processor and the processor cores, and writes
  the same to the system log, so a result can be copied from there. It also
  prints how long each part of a frame takes the graphics processor, and how long
  the cores take to work a frame out, on one and on all of them. No time is
  wrong: they are for comparing one machine with another.

## EXAMPLES

- `daymark` — watch the journey from its start.
- `daymark --at 55` — open on the sun setting behind the lighthouse.
- `daymark --time` — time this machine.

## EXIT STATUS

- `0` — you quit, the timing was printed, or help was shown.
- `2` — the command line was not understood.
- `85` — no graphics processor is served, or none can draw Daymark.
- `86` — the scene could not be built.
- `87` — the graphics processor stopped drawing.
- `88` — the timing could not be printed.

Any other status is the desktop's refusal of a window, with its reason printed.
