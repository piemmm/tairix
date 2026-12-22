## NAME

wifi — dangos a newid Wi-Fi y cyfrifiadur hwn

## SYNOPSIS

`wifi [status] [-i <iface>]`

`wifi scan [-i <iface>]`

`wifi list [-i <iface>]`

`wifi connect <network> [-i <iface>] [--hidden] [--open] [--no-save] [--no-autojoin] [--private | --hardware-address] [--passphrase-file=<file>]`

`wifi disconnect [-i <iface>]`

`wifi known`

`wifi forget <network> [--open]`

`wifi autojoin <network> on|off [--open]`

`wifi private <network> on|off [--open]`

`wifi radio [on|off] [-i <iface>]`

## DESCRIPTION

Mae `status`, y gorchymyn pan na roddir un, yn dangos pob rhyngwyneb Wi-Fi: a
yw i ffwrdd, yn segur, yn chwilio, yn ymuno, wedi'i gysylltu neu'n datgysylltu
ac, ar gyfer y rhwydwaith a ymunwyd, ei enw, ei ddiogelwch, y signal mewn dBm
ac fel ansawdd, y sianel a'r band, y pwynt mynediad, y cyfeiriad yr ymunwyd
ohono — cyfeiriad preifat y rhwydwaith neu un y rhyngwyneb ei hun — a'r
gyfradd drosglwyddo. Dangosir ymuno a fethodd gyda'r rheswm.

Mae `scan` yn gofyn i'r rhyngwyneb chwilio, yn aros i'r chwiliad orffen ac yn
rhestru'r hyn a gafodd; mae `list` yn rhestru'r hyn a gafodd y chwiliad olaf
heb chwilio. Mae pob rhwydwaith yn un rhes: mae `*` yn nodi'r un a ymunwyd a
`+` un a gofiwyd, yna daw'r signal cryfaf mewn dBm, ei ansawdd, y diogelwch,
y bandiau y'i clywyd arnynt ac, yn olaf, ei enw, sef gweddill y rhes.

Mae `connect` yn ymuno â rhwydwaith ac yn aros i ddweud sut y daeth yr ymuno i
ben. Ymunir â'r rhwydwaith o'r enw hwnnw sydd o fewn cyrraedd: yr un diogel
pan fo rhwydwaith diogel ac un agored yn rhannu'r enw, oni roddir `--open`.
Chwilir am rwydwaith a gofiwyd sydd y tu hwnt i gyrraedd; chwilir unwaith am
un nad yw o fewn cyrraedd nac wedi'i gofio. Ymunir â rhwydwaith sy'n cuddio
ei enw gyda `--hidden`, fel un diogel oni roddir `--open`.

Gofynnir am gyfrinair rhwydwaith diogel heb adlais, neu fe'i darllenir o'r
ffeil y mae `--passphrase-file` yn ei henwi: ffeil reolaidd o'ch eiddo na all
neb arall ei darllen na'i hysgrifennu, sy'n dal y cyfrinair ar ei hunig linell.
Ymunir â rhwydwaith a gofiwyd gyda'r cyfrinair a gofiwyd, oni bai bod ffeil yn
rhoi un arall. Mae rhwydwaith WPA2 yn derbyn 8 i 63 nod ASCII, neu 64 digid
hecsadegol; mae rhwydwaith WPA3 yn derbyn cyfrinair o hyd at 256 wythawd.

Cofir rhwydwaith a ymunwyd ac ymunir ag ef eto ohono'i hun pan fo o fewn
cyrraedd, oni bai bod `--no-save` neu `--no-autojoin` yn dweud fel arall.
Ymunir o'i gyfeiriad preifat, cyfeiriad a wnaed ar gyfer y rhwydwaith hwnnw yn
unig, oni bai bod gosodiadau'r peiriant yn dweud fel arall neu fod
`--hardware-address` yn gofyn am un y rhyngwyneb ei hun.

Mae `disconnect` yn gadael y rhwydwaith a ymunwyd; nid ymunir ag unrhyw beth
ohono'i hun eto nes gofyn am ymuno neu nes troi'r radio i ffwrdd ac ymlaen
eto. Mae `radio` yn dangos a yw radio pob rhyngwyneb ymlaen, neu'n troi un
ymlaen neu i ffwrdd; mae'r radio'n aros fel y'i gosodwyd ar draws ailgychwyn.

Mae `known` yn rhestru'r rhwydweithiau a gofiwyd: diogelwch pob un, a ymunir
ag ef ohono'i hun, ai o'i gyfeiriad preifat, ac a yw'n cuddio ei enw. Ni
ddangosir cyfrinair byth. Mae `forget` yn anghofio un, mae `autojoin` yn troi
ymuno ag ef ohono'i hun ymlaen neu i ffwrdd, ac mae `private` yn troi ymuno o'i
gyfeiriad preifat ymlaen neu i ffwrdd; golygir y rhwydwaith diogel o'r enw a
roddir, oni roddir `--open`.

Mae gorchymyn sy'n gweithredu ar ryngwyneb yn gweithredu ar yr unig un; ar
gyfrifiadur gyda mwy nag un, mae `-i` yn ei enwi. Ysgrifennir enw rhwydwaith fel
y mae'r rhestrau'n ei ysgrifennu: fel testun, ond gyda'r slaes ôl wedi'i dyblu
a phob wythawd nad yw'n destun, neu a allai weithredu ar derfynell, fel `\xHH`.

Penderfyniad y gwasanaeth diwifr yw pwy all newid Wi-Fi: y person wrth y
cyfrifiadur hwn — y mewngofnodiad sy'n dal ei sgrin neu, tra nad oes un yn ei
dal, un wrth ei gonsol testun — a gweinyddwr o unrhyw le. Gall gosodiad
`wireless.control` y peiriant adael newidiadau i weinyddwyr yn unig; mae
`configure` yn ei osod, gyda `wireless.country` a `wireless.private-address`.

Ar wybodaeth safonol (fd 3) mae `wifi` yn ysgrifennu cofnod `schema` pan fo enw
a argraffodd yn dal wythawd wedi'i ddianc, cofnod `suggestion` pan fo'r radio
i ffwrdd neu pan wrthodwyd cyfrinair a gofiwyd, a chofnod `context` pan fo
rhwydwaith agored yn rhannu enw'r un diogel yr ymunir ag ef.

## OPTIONS

- `-i IFACE, --interface=IFACE` — y rhyngwyneb i weithredu arno, fel y mae `wifi status` yn ei enwi.
- `--hidden` — gyda `connect`, mae'r rhwydwaith yn cuddio ei enw: chwilio amdano wrth ei enw.
- `--open` — y rhwydwaith agored o'r enw a roddir, yn hytrach na'r un diogel.
- `--no-save` — gyda `connect`, peidio â chofio'r rhwydwaith.
- `--no-autojoin` — gyda `connect`, cofio'r rhwydwaith ond peidio ag ymuno ag ef eto ohono'i hun.
- `--private` — gyda `connect`, ymuno o gyfeiriad preifat y rhwydwaith.
- `--hardware-address` — gyda `connect`, ymuno o gyfeiriad y rhyngwyneb ei hun.
- `--passphrase-file=FILE` — gyda `connect`, darllen y cyfrinair o `FILE`.
- `-h, -?, --help` — dangos cymorth byr y gorchymyn hwn.
- `--version` — dangos y fersiwn, a gadael.

## EXAMPLES

- `wifi` — dangos cysylltiad pob rhyngwyneb.
- `wifi scan` — chwilio, a rhestru'r rhwydweithiau o fewn cyrraedd.
- `wifi connect home` — ymuno â `home`, gan ofyn am ei gyfrinair.
- `wifi connect --hidden attic` — ymuno â rhwydwaith sy'n cuddio ei enw.
- `wifi connect --passphrase-file=home.pass home` — ymuno gyda'r cyfrinair a gedwir yn `home.pass`.
- `wifi autojoin cafe off --open` — peidio ag ymuno â'r rhwydwaith agored `cafe` ohono'i hun.
- `wifi radio off` — troi'r radio i ffwrdd.

## EXIT STATUS

- `0` — cwblhawyd y gorchymyn; ar gyfer `connect`, ymunwyd â'r rhwydwaith.
- `1` — fe'i gwrthodwyd, methodd, neu ni ellid ei gyflawni, gyda'r rheswm ar
  y gwall safonol. Mae llinell orchymyn na ddeallwyd hefyd yn gadael gyda `1`.

## ENVIRONMENT

- `LANG` — yr iaith a ffefrir ar gyfer y cymorth byr (tag BCP-47 megis `fr-FR`).

## SEE ALSO

- `configure`
- `sysinfo`
- `man`
