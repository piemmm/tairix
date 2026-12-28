# `tairix-vdu`

The Acorn VDU vocabulary the BBC Micro's MOS and RISC OS share. OpenMicro's
MOS builds its character set, control-code table, plot codes and default
palettes from it, and `lib/image` reads a sprite's numbered mode and its
256-colour palettes through it. In TAIRiX Bridge the kernel takes the system
font, the default mode and a VDU variable's number from it, FileSwitch its
mode variables, the Font Manager its mode variables and VIDC1's channel,
BASIC its plot codes, Draw its mode variables, a numbered mode's eigen
factors, control codes and plot codes, and the VDU drivers every part
(`plans/RISCOS-EMULATOR.md` RO8, RO21).

## Control codes

`code::Control` is every control code, 0 to 31 and 127, and
`Control::parameters` is how many bytes each gathers before it acts. The BBC
Micro and RISC OS define them alike: one each for VDU 1, 17 and 22, two for 18
and 31, four for 28 and 29, five for 19 and 25, eight for 24 and nine for 23.

`code::Operation` is what VDU 23 does by its first parameter. RISC OS 5
performs 0 to 18 and 27 itself. It passes the rest below 32 to the
unknown-VDU 23 vector, where the font manager takes 25 and 26. From
`code::FIRST_DEFINED`, 32, the first parameter is the character VDU 23
defines.

## Plot codes

`plot` is VDU 25's code: the shape in its top five bits (`plot::SHAPE`) —
the eight line shapes from `plot::LINE` to `plot::DOTTED_WITHOUT_ENDS`, the
point, the horizontal line fills, the triangle, rectangle and parallelogram,
the two flood fills, circles, arcs, segments and sectors, the block move and
copy, ellipses and the sprite plot (`plot::SPRITE`) — and in its low three whether the point is given
absolutely (`plot::ABSOLUTE`) and which colour plots (`plot::INK`): none, the
foreground, inverted or the background.

## Numbered modes

`mode::MODES` holds RISC OS 5's modes 0 to 53 by number. Each `Mode` holds the
variables `OS_ReadModeVariable` reads for it: its pixels and text size, eigen
factors, `Log2BPP` and `Log2BPC`, `NColour`, `LineLength`, `ScreenSize`,
`YShftFactor` and `ModeFlags`. `mode::numbered` answers a mode by number, and
`None` past 53, whose depth only the module that defined it knows.
`mode::repeated` repeats a value's low bits across a wider field, a word at
most: how a mode doubling its pixels holds each one, and how a colour fills a
word of pixels.

`mode::var` numbers the mode variables as `OS_ReadModeVariable` takes them,
and `mode::vdu_var` the text window's size as `OS_ReadVduVariables` does.
`Flags` is the whole `ModeFlags` word, the direct-colour formats' greys, red
and blue swap and alpha among its bits. `mode::DEFAULT_MODE` is RISC OS 5's
default, mode 28.

Modes 3, 6 and 7 are text modes (`Flags::NON_GRAPHIC`). RISC OS refuses a
sprite in one, so `Mode::graphic` says whether one may be in it. Mode 7 is
Teletext as RISC OS 5.30 answers for it: sixteen colours at 640 by 500. Mode
47's pixels are square, as RISC OS 5 defines them.

## Palettes

`palette::DEFAULT_2` and `palette::DEFAULT_4` are the physical colours the two-
and four-colour modes' logical colours start as. `palette::WIMP` is the RISC OS
desktop's sixteen colours, and `palette::WIMP_2` and `palette::WIMP_4` which of
them a sprite of two or four colours with no palette is shown in. `palette::default_256` is a
256-colour mode's default palette: four bits of each channel, widened to
eight, the low two shared. `palette::grouped` is the colour a 256-colour pixel
shows when the entry its low four bits select is a given base: the pixel's
top four bits give red's bit 3, green's bits 2 and 3 and blue's bit 3 in both
nibbles of each channel, the rest the base's, as RISC OS 5.30 reads its own
palette back. `palette::vidc1_channel` is a channel as VIDC1 showed it: its
top four bits (`VIDC1_CHANNEL`), repeated below them. `palette::kind` names
what `VDU 19` sets when its second byte is past the sixteen physical colours,
the number `OS_ReadPalette` reads by: both flash states, either one, the
border, or a pointer colour.

## The system character set

`font::RISC_OS` is a `Glyph` for each character from 32 to 255 in RISC OS's
arrangement:

- ISO 8859-1;
- a solid block at 127;
- RISC OS's own characters at 128 to 159: the euro, the Welsh Ŵ ŵ Ŷ ŷ, the
  ellipsis, trade mark, per mille and bullet, the single and double quotation
  marks, the dashes and minus, Œ œ, the daggers and the ligatures ﬁ ﬂ;
- the seven codes there RISC OS leaves unassigned, each showing its number in
  small hex digits.

`font::BBC` is the BBC Micro's and the Electron's arrangement of 32 to 127.
It is RISC OS's but for the pound sign at 96, where RISC OS has the grave
accent, and a hatched block at 127.

A glyph is eight rows from the top, each byte's top bit its leftmost pixel.
Strokes are two pixels wide. A capital is seven rows tall, and a small letter
five, with a row below for descenders. An accented small letter is its letter
under a two-row accent. An accented capital is a five-row capital of its own
under the same accents: O is flat at top and bottom and U at its foot, so each
stays distinct from its small letter.

`font::glyph_of` finds a character's glyph wherever it is: in RISC OS's
arrangement, or among the other characters RISC OS's alphabets hold —
Latin's other accented letters, Greek, Cyrillic and Hebrew — which TAIRiX
Bridge's International draws each alphabet from. Each accent and each
letter beneath one is drawn once and composed: an accented letter is its
accent over a letter's lower six rows, a letter with a mark below has it in
the descender row, and a Greek capital's tonos stands at its left.

The designs are TAIRiX's own: OpenMicro's for 32 to 126, and new ones in the
same style for the rest. No RISC OS font is used. Past RISC OS's arrangement,
a letter several scripts share is one picture — Latin A, Greek Alpha and
Cyrillic A — as is a mark with two code points, and a test holds that nothing
else there is drawn alike. Within it, a test holds that no two characters
share a picture except the pairs drawn alike on purpose:

- the space and the no-break space;
- `"` and `”`, and `'` and `’`;
- the hyphen, the soft hyphen and the minus sign.
