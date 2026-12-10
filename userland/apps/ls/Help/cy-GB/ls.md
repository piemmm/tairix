## NAME

ls — rhestru cynnwys cyfeiriaduron

## SYNOPSIS

`ls [-aABbCcdFfGghikIlmNnopQqrRsSTtUuvXx1] [-w cols] [-I PATTERN]`
`[--block-size=SIZE] [--si] [--format=WORD] [--indicator-style=WORD]`
`[--hide=PATTERN] [--time=WORD] [--time-style=STYLE] [--sort=WORD]`
`[--quoting-style=STYLE] [--full-time] [--author] [--file-type]`
`[--group-directories-first] [--zero] [--color[=WHEN]] [--] [path...]`

## DESCRIPTION

Mae'n rhestru pob operand llwybr: darllenir a rhestrir cofnodion
operand cyfeiriadur (oni bai fod `-d` yn enwi'r cyfeiriadur ei hun),
a rhestrir unrhyw operand arall fel ef ei hun. Heb operand, rhestrir
y cyfeiriadur cyfredol (`.`).

Trefnir y cofnodion yn ôl enw (neu yn ôl maint, y mwyaf yn gyntaf,
gydag `-S`; yn ôl stamp amser, y diweddaraf yn gyntaf, gydag `-t`; yn ôl
estyniad gydag `-X`; yn nhrefn «fersiwn» naturiol gydag `-v`; dim o gwbl
— trefn y cyfeiriadur — gydag `-U`; wedi'i ddewis yn ôl enw gydag
`--sort`; wedi'i wrthdroi gydag `-r`). Mae `--group-directories-first`
yn codi cyfeiriaduron i frig y drefn. Pan fo'r allbwn yn derfynell,
gosodir hwy mewn colofnau wedi'u maintio i led y derfynell, wedi'u
llenwi o'r brig i'r gwaelod (`-C`); pan nad yw (pibell neu ffeil),
rhestrir hwy un enw fesul llinell. Mae `-x` yn llenwi'r colofnau o'r
chwith i'r dde yn lle hynny, mae `-m` yn eu rhestru wedi'u gwahanu â
choma, mae `-1` yn gorfodi un fesul llinell, ac mae `-w` yn gosod y lled
yn benodol. Cuddir cofnodion y mae eu henw'n dechrau â `.` oni roddir
`-a` neu `-A`; pan guddir cofnodion, cyhoeddir nodyn ar y ffrwd
gwybodaeth safonol (fd 3), byth yn y rhestriad ei hun.

Mae'r fformat hir (`-l`) yn dangos y didau math a chaniatâd, y
perchennog a'r grŵp, y maint, stamp amser, yna'r enw. IDau rhifol yw'r
perchennog a'r grŵp: byddai datrys enwau cyfrifon yn gofyn am y gronfa
ddata defnyddwyr a warchodir gan allu, na ddylai rhestriad ei mynnu,
felly mae'r allbwn yn cyfateb i ateb rhifol yr offeryn GNU (mae `-n` yn
rendro'n unfath). Yr amser addasu yw'r stamp amser yn ragosodedig; mae
`-c`, `-u` a `--time` yn dewis pa un o'r pedwar stamp a ddangosir (ac a
ddefnyddir i drefnu), ac mae `--time-style` (neu `--full-time`) yn gosod
ei fformat. Mae colofn cyfrif y cysylltau yn adrodd faint o gofnodion
cyfeiriadur sy'n enwi'r ffeil, fel y mae'r system ffeiliau ei hun yn ei
gofnodi; mae fformat nad yw'n cadw cyfrif yn ateb `1`.
Mae `+` ar ôl y didau caniatâd yn nodi ffeil y mae rhestr rheoli
mynediad hefyd yn penderfynu pwy a all ei chyrraedd: nid yw'r didau ar
eu pen eu hunain yn dweud hynny.

Mae cysylltiad symbolaidd yn ymddangos â'r llythyren deip `l` ac, yn y
fformat hir, fel `name -> target` — y targed yn union fel y'i cedwir, heb
ei ddatrys, sef yr hyn y mae'r cysylltiad yn ei gadw. Felly rhestrir
cysylltiad sy'n hongian fel arfer; dim ond ystum sy'n ei ddatrys (`-L`,
neu `-H` ar gyfer operand) sy'n adrodd am darged na all gyrraedd.

Dyfynnir enwau fel bod nodau lletchwith yn weladwy ac yn ddiogel i'w
gludo'n ôl i gragen: wrth derfynell y rhagosodiad yw `shell-escape`
(dyfynnir enw â bylchau neu feta-nodau, a dangosir nodau rheoli fel
dilyniannau dianc `$'…'`), a `literal` fel arall (enwau'n llythrennol).
Mae `-N`, `-Q`, `-b` a `--quoting-style` yn dewis yr arddull, ac mae
`-q` yn dangos nodau rheoli fel `?`. O dan `-F` a `--file-type`, mae
arddulliau'r gragen yn dyfynnu enw sy'n cynnwys `*`, `=`, `>`, `@` neu
`|`, ac mae `-Q` a `-b` yn dianc y nod hwnnw ynddo, felly ni ellir ei
gamgymryd am ôl-ddodiad dynodwr. Mae `-F` GNU yn gadael `*` heb ei
farcio, ac yno mae enw sy'n gorffen ag un yn edrych fel ffeil
weithredadwy.

Ar derfynell liw, lliwir enwau yn ôl math — cyfeiriaduron, ffeiliau
gweithredadwy a ffeiliau cyffredin, pob un yn ei rôl yn y cynllun
safonol — dan reolaeth `--color`. Cyflwyniad yn unig yw lliw: fe'i
ychwanegir at yr hyn a rendrir ar y derfynell a byth at allbwn wedi'i
biblinellu na'i ailgyfeirio; ar wahân i'r dilyniannau dianc, mae'r
allbwn yn unfath beit am feit â'r rhestriad plaen, felly nid yw lliw
byth yn newid colofnau, trefn, na'r hyn a wêl sgript.

Pan roddir mwy nag un operand — a bob amser o dan `-R` — rhagflaenir
rhestriad pob cyfeiriadur gan bennawd `path:`, a gwahenir y blociau â
llinell wag. Dyfynnir y llwybr mewn pennawd yn arddull y rhestriad, a
phob `:` sydd ynddo hefyd.

## OPTIONS

- `-t` — didoli yn ôl y stamp amser a ddangosir, y diweddaraf yn
  gyntaf.
- `-c` — defnyddio amser newid metadata (ctime): gydag `-l` ei
  ddangos a chydag `-t` didoli yn ôl hynny; heb `-l`, didoli yn ôl
  hynny.
- `-u` — fel `-c`, ond yr amser cyrchu (atime).
- `-i, --inode` — argraffu rhif nod pob cofnod.
- `-B, --ignore-backups` — peidio â rhestru cofnodion sy'n gorffen â
  `~`, ym mhob modd (cuddir copïau wrth gefn hyd yn oed gyda `-a`).
- `-I, --ignore=PATTERN` — peidio â rhestru cofnodion sy'n cyfateb i'r
  patrwm glob `PATTERN` (ailadroddadwy); yn berthnasol ym mhob modd. Dim
  ond `.` yn y patrwm sy'n cyfateb i `.` ar y dechrau, byth nod gwyllt.
- `--hide=PATTERN` — fel `--ignore`, ond heb effaith pan roddir `-a`
  neu `-A`.
- `--time=WORD` — pa stamp amser i'w ddangos ac i drefnu yn ôl:
  `atime` (`access`, `use`), `ctime` (`status`), `mtime`
  (`modification`) neu `birth` (`creation`).
- `--time-style=STYLE` — fformat y stamp amser: `locale` (rhagosodiad),
  `long-iso`, `full-iso`, `iso`. Ni chefnogir `+FORMAT` personol.
- `--full-time` — fel `-l --time-style=full-iso`.
- `-a, --all` — peidio â chuddio cofnodion y mae eu henw'n dechrau â
  `.`.
- `-A, --almost-all` — fel `-a`, ond peidio byth â rhestru `.` na
  `..`.
- `-d, --directory` — rhestru'r operandau cyfeiriadur eu hunain, nid
  eu cynnwys.
- `-F, --classify` — atodi `/` at gyfeiriaduron a `*` at rai
  gweithredadwy.
- `-g` — fformat hir heb golofn y perchennog; mae'n awgrymu `-l`.
- `-h, --human-readable` — argraffu meintiau fel `1.1K`, `23M` (pwerau
  1024), ar gyfer meintiau ffeiliau'r fformat hir a blociau `-s` fel ei
  gilydd.
- `-l` — fformat hir: didau caniatâd, perchennog, grŵp, maint, yna'r
  enw.
- `-m` — enwau wedi'u gwahanu â choma, wedi'u lapio i led yr allbwn.
- `-n, --numeric-uid-gid` — fformat hir gyda pherchennog a grŵp
  rhifol; mae'n awgrymu `-l`. Mae'r perchennog a'r grŵp bob amser yn
  rhifol yma (gweler uchod), felly mae'n cyfateb i `-l`.
- `-o` — fformat hir heb golofn y grŵp; mae'n awgrymu `-l`.
- `-p` — atodi `/` at gyfeiriaduron.
- `-N, --literal` — argraffu enwau'n llythrennol, heb ddyfynnu
  (`--quoting-style=literal`).
- `-Q, --quote-name` — dyfynnu arddull C: rhoi pob enw mewn dyfynodau
  dwbl, gan ddianc dyfynodau, ôl-slaesau a nodau rheoli
  (`--quoting-style=c`).
- `-b, --escape` — fel `-Q` ond heb y dyfynodau amgylchynol a chyda
  bylchau wedi'u dianc (`--quoting-style=escape`).
- `--quoting-style=WORD` — sut y dyfynnir enwau: `literal` (`-N`),
  `shell`, `shell-always`, `shell-escape`, `shell-escape-always`,
  `c` (`-Q`), neu `escape` (`-b`). Y rhagosodiad yw `shell-escape`
  wrth derfynell a `literal` fel arall; ni chefnogir yr arddulliau
  `locale` a `clocale`.
- `-q, --hide-control-chars` — dangos nodau annraffig fel `?` (y
  rhagosodiad wrth derfynell); yn effeithio ar yr arddulliau nad
  ydynt yn dianc yn unig.
- `--show-control-chars` — argraffu nodau annraffig fel y maent (y
  rhagosodiad pan nad terfynell yw'r allbwn).
- `-r, --reverse` — gwrthdroi trefn y didoli.
- `-R, --recursive` — rhestru is-gyfeiriaduron yn ailadroddus.
- `-L, --dereference` — dangos gwybodaeth am y ffeil y mae pob cysylltiad
  symbolaidd yn ei henwi, yn lle'r cysylltiad ei hun, lle bynnag y bo
  cysylltiad. Adroddir am gysylltiad na all gyrraedd ei darged ar y llif
  gwallau ac fe barha'r rhestru, gyda statws gorffen nad yw'n sero.
- `-H, --dereference-command-line` — dadgyfeirio dim ond y cysylltiadau
  symbolaidd a enwir ar y llinell orchymyn; mae cysylltiadau o fewn rhestr
  yn dangos eu hunain. Yr olaf o `-L` a `-H` sy'n ennill.
- `--dereference-command-line-symlink-to-dir` — y rhagosodiad pan nad yw
  unrhyw faner fformat yn gorfodi fel arall: dadgyfeirir cysylltiad o'r
  llinell orchymyn *at gyfeiriadur*, felly mae `ls linkdir` yn rhestru'r
  cyfeiriadur, tra bod pob cysylltiad arall yn dangos ei hun. Mae `-l`,
  `-d` ac `-F` yn hytrach yn dangos pob cysylltiad ei hun yn ragosodedig.
- `-s, --size` — argraffu maint neilltuedig pob cofnod mewn blociau
  (wedi'i raddio gan `-h` / `--si` / `--block-size` / `-k`), gyda llinell
  `total` fesul rhestriad cyfeiriadur.
- `-C` — rhestru mewn colofnau, wedi'u llenwi o'r brig i'r gwaelod
  (y rhagosodiad pan fo'r allbwn yn derfynell).
- `-S` — didoli yn ôl maint, y mwyaf yn gyntaf.
- `-U` — peidio â didoli; rhestru cofnodion yn nhrefn y cyfeiriadur.
- `-X` — didoli yn ôl estyniad enw (y testun o'r `.` olaf),
  cydraddoldeb yn ôl enw.
- `-v` — didoli «fersiwn» naturiol, fel bod `f2` o flaen `f10`;
  cydraddoldeb yn ôl enw.
- `-f` — peidio â didoli a dangos pob cofnod: yn galluogi `-a` a `-U`
  ac yn analluogi `-l` a `-s`. Cymhwysir yn ei safle, felly bydd
  `-l`/`-s`/baner ddidoli ddiweddarach yn ei ddisodli.
- `--sort=WORD` — dewis yr allwedd ddidoli yn ôl enw: `none` (`-U`),
  `size` (`-S`), `time` (`-t`), `version` (`-v`), `extension` (`-X`),
  neu `name`.
- `--group-directories-first` — rhestru cyfeiriaduron cyn cofnodion
  eraill; cyfeiriaduron yn gyntaf hyd yn oed gyda `-r`.
- `-w, --width <cols>` — gosod lled yr allbwn mewn colofnau; mae `0`
  yn golygu hyd llinell diderfyn. Hebddo defnyddir lled y derfynell, neu
  80 pan na ellir ei bennu.
- `-x` — rhestru mewn colofnau, wedi'u llenwi o'r chwith i'r dde.
- `-1` — un enw fesul llinell (y rhagosodiad pan nad terfynell yw'r
  allbwn).
- `-?` — dangos cymorth byr y gorchymyn hwn ei hun (`--help` yw'r
  ffurf hir).
- `--file-type` — atodi `/` at gyfeiriaduron, ond byth `*` at ffeiliau
  gweithredadwy (`--indicator-style=file-type`).
- `--indicator-style=WORD` — dewis yr ôl-ddodiad dynodwr yn ôl enw:
  `none`, `slash` (`-p`), `file-type` (`--file-type`) neu `classify`
  (`-F`).
- `-G, --no-group` — hepgor y golofn grŵp o'r fformat hir; yn wahanol
  i `-o`, nid yw'n dewis y fformat hir ei hun.
- `--author` — gyda `-l`, dangos y golofn awdur (y defnyddiwr piau, gan
  nad oes awdur ar wahân) ar ôl y perchennog ac o flaen y grŵp.
- `--si` — fel `-h` ond pwêrau 1000 (`1.1k`, `23M`).
- `-k, --kibibytes` — defnyddio blociau 1024-beit ar gyfer celloedd
  `-s` a'r `total`. Dyma'r rhagosodiad eisoes, felly mae'n cadarnhau'r
  allbwn yn hytrach na'i newid; mae opsiwn maint yn drech.
- `--block-size=SIZE` — graddio meintiau ffeiliau'r fformat hir a
  blociau `-s` yn ôl SIZE: cyfanrif plaen (beitiau), neu uned
  `K`/`M`/`G`/`T`/`P`/`E` (sail 1024), uned arddull `KiB` (sail 1024)
  neu uned arddull `KB` (sail 1000), gyda chyfernod cyfanrif dewisol o'i
  blaen. Mae uned ar ei phen ei hun yn argraffu ei hôl-ddodiad; mae
  cyfernod yn ei atal. Gwall yw SIZE camffurfiedig.
- `--format=WORD` — dewis y trefniant yn ôl enw: `long` (`-l`) neu
  `verbose`, `single-column` (`-1`), `vertical` (`-C`), `across` neu
  `horizontal` (`-x`), neu `commas` (`-m`).
- `-T, --tabsize <cols>` — gosod cam tab y grid colofnau (rhagosodiad
  8); mae `0` yn llenwi â bylchau'n unig.
- `--zero` — gorffen pob llinell â NUL yn lle llinell newydd; mae hefyd
  yn dewis, oni chaiff ei ddiystyru, un golofn, dyfynnu llythrennol a
  nodau rheoli gweladwy.

- `--color[=WHEN]` — lliwio enwau yn ôl math (cyfeiriaduron, ffeiliau
  gweithredadwy, ffeiliau cyffredin). `auto` yw `WHEN` (y rhagosodiad:
  lliwio dim ond pan fo'r allbwn yn derfynell ardystiedig), `always`
  (lliwio hyd yn oed pan nad yw, e.e. consol cyfresol), neu `never`;
  mae `--color` heb `WHEN` yn golygu `always`. Ni chaiff allbwn wedi'i
  biblinellu na'i ailgyfeirio ei liwio byth.

## EXAMPLES

- `ls` — rhestru'r cyfeiriadur cyfredol.
- `ls -al /System` — rhestriad fformat hir o `/System`, gan gynnwys y
  cofnodion cudd.
- `ls -lhS` — fformat hir, meintiau darllenadwy, y mwyaf yn gyntaf.
- `ls -v` — didoli naturiol, fel bod `f2` yn dod cyn `f10`.
- `ls --group-directories-first` — cyfeiriaduron yn gyntaf, yna
  ffeiliau.
- `ls -R Documents` — mynd trwy `Documents` yn ailadroddus, un pennawd
  fesul cyfeiriadur.
- `ls -F` — marcio cyfeiriaduron â `/` a rhai gweithredadwy â `*`.
- `ls -d Documents` — rhestru'r cofnod `Documents` ei hun, nid ei
  gynnwys.

## EXIT STATUS

- `0` — rhestrwyd pob operand.
- `1` — problem fach: ni ellid archwilio na darllen cofnod neu
  is-gyfeiriadur o fewn rhestr.
- `2` — trafferth ddifrifol: ni ddeallwyd y llinell orchymyn, ni ellid
  archwilio na darllen operand, cyrhaeddodd `-R` gyfeiriadur eto drwy
  gysylltiad, rhedodd y cof allan, neu ni ellid cyflwyno'r allbwn.

## ENVIRONMENT

- `LANG` — y locale a ffefrir ar gyfer y cymorth byr (tag BCP-47 fel
  `cy-GB`).

- `TERM` — y math o derfynell, sy'n penderfynu dyfnder lliw allbwn
  `--color`. Mae `TERM` heb ei osod neu heb liw yn rhoi testun plaen
  gyda `auto`.

## SEE ALSO

- `cat`
- `man`
