## NAME

settings — configure the desktop and this machine

## SYNOPSIS

`settings`

## DESCRIPTION

Opens a desktop window listing every category of setting this system has: what
the machine is, how the desktop looks, the screen, the network, the devices it
is driven with, the accounts that use it, and the volumes it holds. Choosing a
category from the sidebar shows its pane. A category holding several panes opens
and closes their list in place instead, and any number of those lists can be
open at once.

Settings holds no authority of its own. Every change is either a request to the
desktop session, which owns the user's own settings, or a re-authenticated run
of the command that already writes that store, so nothing here can raise a
privilege.

**Appearance** chooses whether the desktop is drawn light or dark, and the
font its text is set in and how large, in points — *Default* is the theme's
own, ten points of Inter, and a size keeps the letters the same size whichever
font draws them. **Accessibility** groups the same contrast, density, motion and interface-scale
settings the way a reader looking for them would, beside the pointer's artwork,
size and shadow; both panes show the shared ones, because a reader looks in
either place. Accessibility also offers three ways to find the pointer: shake
the mouse quickly back and forth and the pointer grows for a moment (on unless
you turn it off), press and release Ctrl on its own and rings close in on the
pointer, or leave a fading trail behind it as it moves. A row takes effect as
soon as it is chosen, so
there is no button to press afterwards; if the desktop refuses a change, the
reason is reported on the standard error stream and the row goes back to what
the desktop actually holds.

**Mouse** and **Keyboard** set the pointer's speed and how quickly a
double-click must follow the first click from *Slow* to *Fast*, and how long a
held key waits before it repeats (*Long* to *Short*) and how fast it then
repeats (*Off* to *Fast*). Drag a slider or step it with the arrow keys; the
change is kept where it comes to rest.

**Trackpad** sets whether a tap clicks — one finger for the primary button, two
for a menu, three for the middle button, and a tap followed at once by a touch
drags — whether two fingers move what is shown, as on a touchscreen, or the
view, as a wheel does, and how far a finger moves the pointer. Two fingers
moving together scroll and two spreading or closing zoom wherever the program
under the pointer zooms.

**Sound** has two panes. *Output & Input* chooses the device sound plays
through and the one it is recorded from, and sets that device's volume and
mute: muting turns the volume down to nothing until you unmute, which puts it
back where it was. It also shows what is recording — your own recordings by
name, and how many of anyone else's. These change the device at once, and only
while your session holds the room the device serves; a device another
session's room holds is shown and cannot be changed here. Your desktop
remembers what you set. *Sound Effects* turns the desktop's own sounds on or
off and sets their theme and volume, and for each event — a notification, an
error, the terminal bell — whether it plays its theme's sound, a file you
choose, or nothing. The start-up, sign-in and sign-out sounds are the
machine's, set by its administrator. Changing the volume of the device sound
plays through, here or from the icon bar, plays a short sound at the new
volume — where a drag comes to rest, at each step of the arrow keys, and on
unmuting — so you can hear how loud it now is. In *Sound Effects*,
*Play feedback when the volume changes* turns it off. It does not follow the
desktop's other sounds: it plays at the device's own volume, whether they are
on or off.

**Wi-Fi** turns the radio on or off and shows what it is joined to: the
network, how it is secured, its signal and channel, and the address this
computer joined from. It lists the networks in range. One remembered or open is
joined at once; one that asks for a passphrase opens a row for it beneath —
type it and press *Join* or `Enter`, or press `Escape` to close it.
*Join Other Network…* joins one that does not show its name. *KNOWN NETWORKS*
chooses one of the networks this computer remembers and sets whether it is
joined on its own and from an address made for it alone; *Forget This Network…*
asks before it forgets one. These change Wi-Fi at once for whoever is at this
computer, unless an administrator has kept that to administrators; a control
you may not use is shown but cannot be changed. *THIS COMPUTER* holds the
administrator's settings — who may change Wi-Fi, the country whose radio rules
it keeps to, and whether a network new to the machine is joined from a private
address — which wait for *Apply* and ask for an account that may change them.
The `wifi` command does the same at a shell.

**Raspberry Pi** is listed only when the machine is one. It sets the processor's
cooling fan, switched through one line of the 40-pin header: *Off*, *On* all the
time, or *Automatic*, which turns the fan on once the processor reaches the
temperature you set and off only after it has cooled by the margin you set, so
it does not switch back and forth around one degree. Choose the control line by
its GPIO number and header pin, and whether the fan runs when that line is high
or low; a line something else is using is named rather than offered. A header
line cannot power a fan itself, so wire the fan through a transistor. The pane
also shows the processor's temperature and whether the fan is running. When
*Automatic* cannot read the temperature, the fan runs until it can. Like the
machine's other settings, a change waits for *Apply*, which asks for an account
that may change them.

**Storage** lists every mounted volume but another user's private one: where
it is mounted, its filesystem, its device and medium, how full it is, and
whether it is healthy. It is a report, not a control — mounting and
unmounting are the file manager's and the `mount` command's — and a volume
whose format keeps no fixed capacity says so rather than showing a bar. `df`
reports the same figures at a shell.

**Sharing** has three panes. *Sharing* lists the services this computer
offers other computers, each with a box that turns it on or off for good and
a word for how it stands; turning one on or off asks for an account that may.
*Options…* beside a service opens its own pane.

*File Sharing* lists the folders this computer shares. For each one you choose
how far each account and group, and everyone else, may reach it — *Read &
Write*, *Read Only* or *No Access* — and no one reaches further than the
folder's own permissions allow. *Add folder…* shares another folder inside
/Users or /Storage, and *Remove share* stops sharing one. *SMB SIGN-IN* sets
which accounts may sign in to these shares from another computer: *Show
Accounts…* reads them, and an account you turn on can sign in once it next
signs in here, or at once if you type its password. Sign-in can be turned on
only for an active account on an encrypted system disk. Changes wait for
*Apply*, which asks for an account that may make them and changes either the
shares or one account's sign-in at a time. The pane shows the address other
computers reach this one at.

*Network Shares* lists the network shares you can see connected, in the order
you would look them up — each one's name, the computer it is on, where it is
shown, whether it is read only or *shared by an administrator*, and whether
its server is *connected*, *reconnecting*, *unreachable* or *degraded*, or the
share is *unavailable (lost)* and must be connected again — and sets the
oldest SMB version any share may be reached with, which waits for *Apply* and
asks for an account that may change it. Every connection is encrypted
whichever version is chosen. Connect a share with `mount` and disconnect it
with `unmount`.

**Files** sets how the file manager works: where a new window opens and how
it shows and orders what it lists, whether it shows the places rail and the
toolbar, whether folders stay on top, which name endings and which items are
hidden, whether a picture shows its own content and a folder what it holds,
whether moving items to the Trash asks first, and whether a disk image or
archive you opened is unmounted once its windows close. The name endings it
hides are hidden on the desktop too. *Show on the desktop* has a box for each
kind of drive — *The system drive*, *Fixed drives*, *Removable drives*,
*Network shares* and *Disk images and archives* — and the desktop shows an
icon for each attached drive of a ticked kind, which opens it as the file
manager does; only removable drives are ticked at first. A row takes effect as
soon as it is chosen: where a new window opens and whether it shows the places
rail and the toolbar apply to the next window you open, and everything else
reaches the desktop and every file manager window at once, though a window
keeps a display or an order you chose in it yourself. *Settings…* on the file
manager's own menu opens this pane.

**Users & Groups** shows your own account, every account's name and user id,
and the machine's groups without asking for anything: a principal may read its
own record and the public name-to-number directories. Everything else — another
account's details, whether an account may log in, and what it is allowed to do
— is not public, so *Show Accounts…* asks for an account that may administer
users and reads the listing under it. That listing is forgotten as soon as you
leave the pane. Editing an account then applies as one command, so a change
spanning two accounts, or a password alongside other fields, is refused with
the reason before any password is typed. A new password is hashed in the window
and never leaves it as a password; setting one still needs an account that may
administer users, and the system refuses anything it must — the pane says so
rather than pretending otherwise.

A category this system cannot serve says so plainly and names what would have
to exist before it could. A control that would change nothing is never shown —
which is why Theme, for which the desktop has no themes to choose among,
points to where the appearance and the picture are set instead.

The window is titled with the pane it is showing.

Type in the search field above the sidebar to filter it to the categories and
settings a word reaches. `Tab` and `Shift+Tab` move between the search field,
the location trail, the sidebar and the pane; `Up` and `Down` walk the sidebar
and `Enter` opens the row. `Right` and `Left` open and close the list of the
category under the cursor. A window too narrow for the sidebar sheds it, and the
leading crumb of the location trail then lists the categories.

It is launched from the *Settings…* row of the desktop's system menu, or from
a shell by its path, `/System/Components/settings.app`. It requires a running
graphical session: without one the window channel is unreachable and it
reports the refusal on the standard error stream and exits.

## EXIT STATUS

Zero after a clean close; non-zero when the window channel or the shared frame
region was refused (the reason is stated on the standard error stream).
