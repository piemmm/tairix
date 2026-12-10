## NAME

smbtree — rhestru'r gwesteiwyr ar y rhwydwaith sy'n cynnig rhanniadau, neu ranniadau gwesteiwr

## SYNOPSIS

`smbtree [-S | -D] [-t seconds]`

`smbtree [-a] [-U user] [-W domain] [-A file] [-p port] host...`

## DESCRIPTION

Heb operandau, mae'n chwilio am bum eiliad, neu cyhyd ag y dywed `-t`, am
y cyfrifiaduron ar eich rhwydwaith sy'n cynnig rhanniadau ffeiliau — y
rhai sy'n hysbysebu un dros DNS aml-ddarlledu, a chyfrifiaduron Windows
sy'n cyhoeddi eu hunain dros WS-Discovery — ac yn rhestru pob un a gaiff
fel `\\enw` a'r lle y'i cyrhaeddir, ei gyfeiriad neu ei enw gwesteiwr, o
dan y grŵp gwaith neu'r parth y dywed ei fod yn perthyn iddo. Caiff
gwesteiwr y mae ei enw'n cymysgu systemau ysgrifennu fel y gwnâi
dynwarediad ei farcio `[Name mixes scripts]`. Nid yw chwilio am westeiwyr
byth yn gofyn am gyfrinair, ac nid yw'n gosod dim. Gyda `-D`, dim ond y
grwpiau gwaith a'r parthau a restrir.

Gydag operandau `host`, mae'n mewngofnodi i bob gwesteiwr ac yn rhestru ei
ranniadau disg oddi tano, fel `\\gwesteiwr\rhanniad` a'r disgrifiad a rydd
y gweinydd iddo. Ysgrifennir gwesteiwr fel `host` neu `//host`;
ysgrifennir cyfeiriad IPv6 rhwng bachau sgwâr, gyda'r cyswllt y mae
cyfeiriad cyswllt-lleol arno: `[fe80::1%eth0]`. Y cyfrif yw'r un a enwir
gan `-U`, fel arall yr un a enwir gan ffeil manylion mewngofnodi `-A`, fel
arall eich un chi. Gofynnir am gyfrinair wrth y derfynell ar gyfer pob gwesteiwr yn
ei dro, mewn anogwr sy'n ei enwi, heb ddangos dim wrth ei deipio, oni bai
fod y ffeil manylion yn dal y cyfrinair ar gyfer y cyfrif hwnnw; ni roddir
cyfrinair byth ar y llinell orchymyn, ac ni chaiff ei ddarllen o ddim ond
terfynell.

Mae pob sesiwn wedi'i hamgryptio, gydag SMB 3.0 neu'n fwy diweddar: ni
restrir gweinydd sy'n cynnig llai, neu fynediad gwestai yn unig, ac mae
`smbtree` yn dweud pam. Dim ond gyda `-a` y rhestrir y rhanniadau arbennig
y mae gweinydd yn eu cadw ar gyfer ei weinyddu (`C$`, `ADMIN$`). Y
gweinydd sy'n ysgrifennu'r enwau a'r disgrifiadau, felly dangosir nod a
fyddai'n anweledig neu a allai newid y derfynell fel y nod amnewid
(U+FFFD).

Mae'r hyn y mae rhestr yn ei hepgor — gwesteiwyr y tu hwnt i'r mwyaf y
gall un ffynhonnell eu dangos, y rhanniadau arbennig, rhanniad na all
unrhyw osod gymryd ei enw, rhanniadau y tu hwnt i'r 256 cyntaf — yn cael
ei ddweud ar y ffrwd wybodaeth safonol (disgrifydd 3), heb ei hepgor yn
dawel byth.

## OPTIONS

- `-a, --all` — rhestru'r rhanniadau arbennig (`C$`, `ADMIN$`) hefyd.
- `-S, --servers` — rhestru'r gwesteiwyr o dan eu grwpiau gwaith a'u
  parthau, fel heb opsiwn.
- `-D, --domains` — rhestru dim ond y grwpiau gwaith a'r parthau y mae'r
  gwesteiwyr yn perthyn iddynt.
- `-t, --timeout <seconds>` — pa mor hir i chwilio am westeiwyr, o 1 i 60
  eiliad; 5 os na roddir.
- `-U, --user <user>` — y cyfrif i fewngofnodi ag ef, `defnyddiwr`,
  `parth\defnyddiwr` neu `parth/defnyddiwr`.
- `-W, --workgroup <domain>` — parth y cyfrif.
- `-A, --authentication-file <file>` — darllen y cyfrif, ei barth a'i
  gyfrinair o `file`: llinellau `username=`, `domain=` a `password=`.
  Rhaid i'r ffeil fod yn eiddo i chi, ac ni chaiff neb arall ei darllen
  na'i hysgrifennu (modd `0600`).
- `-p, --port <port>` — y porth y mae'r gwesteiwyr yn gweini SMB arno; 445
  os na roddir.
- `-h, -?, --help` — dangos cymorth byr y gorchymyn hwn.

## EXAMPLES

- `smbtree` — rhestru'r gwesteiwyr ar y rhwydwaith sy'n cynnig rhanniadau.
- `smbtree -D` — rhestru'r grwpiau gwaith a'r parthau ar y rhwydwaith.
- `smbtree office` — rhestru rhanniadau `office`, gan fewngofnodi fel chi.
- `smbtree -a -U ada -W OFFICE office` — rhestru pob rhanniad gan
  `office`, y rhai arbennig hefyd, fel `ada` o'r parth `OFFICE`.
- `smbtree -A nas.credentials nas.local` — rhestru rhanniadau `nas.local`,
  gyda'r cyfrif a'r cyfrinair wedi'u darllen o ffeil.

## EXIT STATUS

- `0` — ysgrifennwyd y rhestr (neu ysgrifennwyd y cymorth byr).
- `1` — ni ddeallwyd y llinell orchymyn, ni ellid chwilio'r rhwydwaith,
  neu ni ellid rhestru rhanniadau gwesteiwr.
- `2` — ni ellid ysgrifennu i'r derfynell.

## ENVIRONMENT

- `LANG` — y locale a ffefrir ar gyfer y cymorth byr (tag BCP-47 fel
  `fr-FR`).

## SEE ALSO

- `mount`
- `unmount`
- `dns-sd`
- `man`
