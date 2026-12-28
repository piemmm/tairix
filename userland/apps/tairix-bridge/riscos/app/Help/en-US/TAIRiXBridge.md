## NAME

TAIRiXBridge — TAIRiX Bridge, RISC OS programs on the TAIRiX desktop

## SYNOPSIS

`TAIRiXBridge`

## DESCRIPTION

Runs RISC OS programs — BASIC programs, command-line tools and
single-tasking games — on the TAIRiX desktop, each showing its screen in a
window of its own. The RISC OS they run on is TAIRiX Bridge's own, written
from published documentation; it holds no RISC OS code.

Programs run in sessions. The shared session is the RISC OS machine the
TAIRiX Bridge window shows: its own disc is the RISC OS folder in your
Documents, its boot sequence runs as it starts, and a program from your own
storage runs in it. A program from anywhere else — removable media, a disc
image, a network share — or from nowhere known runs in an isolated session
of its own, which never sees your RISC OS folder and ends with its last
program. Run in Shared Session runs a file in the shared session wherever it
came from.

Running a program shows the program alone. The window of the machine it runs in
comes up by itself only when something goes wrong, or when the program ends
having shown nothing. To open it, choose the machine — Machine 1, Machine 2 and
so on, each with what it runs — from Machines on TAIRiX Bridge's icon-bar menu.
Closing the window leaves the machine and its programs running.

Some games drive the hardware of Acorn's Archimedes themselves. TAIRiX Bridge
runs such a game in machine mode: on a machine of its own, an Archimedes. It
moves the game there by itself as soon as the game reaches for that hardware,
and a notice says so; where the game has already shown something, changed a
file or joined the RISC OS desktop, it asks first. The choice is remembered.
To change it, open the menu of the game's folder and choose Automatic, On or
Off under Machine Mode.

Programs made before RISC OS 3.5, which came out in April 1994, see the RISC OS
desktop in 16 colours, as they did then, and later ones in every colour; one
with more colours to show is given them. To choose for yourself, open the menu
of the program's folder and choose Automatic, 16, 256 or Millions under
Colours.

A session's window lists its tasks, each with its memory and whether it is
paused or busy, and what the session's shared areas hold. Run picks a file to run; a
file dropped on the window, or opened with TAIRiX Bridge, runs too. Choosing
a task and then Pause or Quit holds or ends it.

Each program's screen is a window of its own, its picture scaled to the window
in its mode's own proportions. The Screen button opens the window's menu: Full
Screen, Sharp or Smooth scaling, Pause, Reset, which ends the program and runs
it again in the same window, and Debugger, which opens a debugger for its
machine. The screen takes the whole keyboard, each key as RISC OS numbers it.
Select, Menu and Adjust are the primary, secondary and middle buttons. Once a
program moves the mouse itself, a click captures the mouse for it, and a lone
tap of the Meta key releases it.

Closing every window leaves TAIRiX Bridge on the icon bar: a click on it
opens a machine's window again, and Quit on its menu ends every
session and the application.

Settings chooses the order of the buttons, the memory each session may
take, whether every program is isolated, and how screens are scaled. A
session's worker holds no authority: the files it reads and writes are
carried for it, and a worker that fails ends its session, the reason shown in
the session's window.

## OPTIONS

`-h`, `-?`, `--help`
: Write this help to the standard output and exit.

## EXIT STATUS

Zero once Quit is chosen from its icon-bar menu. Non-zero when the window
channel, the event mailbox, or the desktop session was refused; the reason is
stated on the standard error stream.
