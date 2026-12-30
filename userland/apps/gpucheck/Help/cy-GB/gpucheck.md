## NAME

gpucheck — gwirio pob GPU a weinyddir, y sgrin sy'n dangos yr hyn y mae
un yn ei luniadu, a chnewyllyn cyfrifo o'ch eiddo eich hun

## SYNOPSIS

`gpucheck`

`gpucheck --present`

`gpucheck --time`

`gpucheck --shader FILE [--words N]`

## DESCRIPTION

Mae'n rhedeg yr un darn byr o waith ar bob GPU y mae gyrrwr yn ei
weinyddu ac ar ddyfais feddalwedd y system, ac yn dweud ar gyfer pob GPU
a yw'r ddau'n cytuno.

Mae'r gwaith yn ysgrifennu patrwm hysbys i gof y gall y gorchymyn ei
ddarllen, yn llenwi'r cof wrth ei ochr, yn copïo'r ddau drwy gof y mae'r
GPU yn ei gadw iddo'i hun ac yn ôl, ac yna'n gofyn am lenwad heibio i
ddiwedd byffer, y mae'n rhaid i bob dyfais ei wrthod.
Os gall y GPU ysgrifennu'n syth i gof rhaglen ei hun, mae'r gwaith yn
peri iddo roi lluniau yno ac yn darllen yn ôl yr hyn a gyrhaeddodd.
Os yw'r GPU yn
rhedeg rhaglenni, yna mae'r gwaith yn rhedeg pob un o raglenni graffeg y
system ei hun ar lun hysbys. Os gall y GPU
ddal pob math o lun y mae'r cam nesaf yn ei ddefnyddio, mae'r gwaith yn
copïo lluniau i mewn i'r cof ac allan ohono ac o un llun i'r llall, yn
eu clirio, ac yn rhedeg rhaglen sy'n darllen, yn ysgrifennu ac yn samplu
lluniau. Mae hefyd yn copïo drwy luniau o bob maint tecsel ac o
lawer o siapiau, yn darllen llun bach yn ôl o bob math y gall y
GPU ei samplu, ac yn samplu lluniau rhwng eu tecseli, a rhaid i
bob sampl o'r fath gyfateb i sampl y ddyfais feddalwedd mor fanwl
ag y mae'r GPU yn dweud ei fod yn pwyso tecseli. Os gall y GPU
luniadu, mae'r gwaith yn lluniadu siapiau,
pwyntiau a llinell o liwiau hysbys i mewn i luniau, gan guddio'r hyn
sydd y tu ôl, gan hepgor siapiau sy'n wynebu i ffwrdd, gan gymysgu
lliwiau a chadw rhai heb eu cyffwrdd, ac yn casglu pedwar sampl o bob
picsel yn un.
Mae'n lluniadu i mewn i lun o bob math y gall y GPU luniadu iddo, gan
gymysgu lliwiau y tu hwnt i'r hyn y gall pob un ei ddal, ac yn gwirio'r
pethau eraill y gall rhaglen luniadu eu gwneud: hepgor picseli, gosod eu
dyfnder, neu orchuddio rhan o un yn unig. Mae'n rhoi cynnig ar bob math o
siâp a sawl lled llinell, pob rheol y gall lluniad ei defnyddio i guddio,
cymysgu neu osod yr hyn y mae'n ei luniadu, a phob ffordd y gall rhaglen
luniadu ddarllen data a lluniau.
Mae hefyd yn lluniadu o restr yn y cof sy'n enwi'r copi
cyntaf o siâp i'w luniadu, y mae'n rhaid i GPU na all wneud hynny ei
ateb drwy roi'r gorau i'r lluniadu. Wedyn, gofynnir i GPU sy'n rhedeg
rhaglenni redeg un dros fwy o grwpiau o waith nag y mae'n eu caniatáu, y
mae'n rhaid iddo ei ateb drwy roi'r gorau i'r gwaith hwnnw. Yn olaf,
mae'n rhedeg rhaglenni bach sydd rhyngddynt yn defnyddio pob cyfarwyddyd
y caiff rhaglen GPU ei ddefnyddio, a rhaid i bob ateb gyfateb i ateb y
ddyfais feddalwedd mor fanwl ag y mae diffiniad ei gyfarwyddyd yn ei
warantu; ni chaiff GPU na all redeg un ohonynt ei farnu arni. Mae GPU yn
cytuno pan fydd yn gadael yr un beitiau â'r ddyfais feddalwedd, yn
gwrthod y llenwad hwnnw am yr un rheswm, yn rhoi'r gorau i'r un gwaith,
ac yn ateb pob un o'r rhaglenni hynny yn yr un modd. Ni chaiff GPU ei
farnu ond ar y camau y mae'n dweud y gall eu rhedeg, felly caiff GPU nad
yw'n rhedeg rhaglenni ei wirio o ran copïo a llenwi yn unig.

Ar gyfer pob GPU, gan enwi ei nod caledwedd, mae'r gorchymyn yn argraffu
naill ai un llinell yn dweud bod y GPU yn cytuno, gan enwi unrhyw gam na
chafodd ei farnu arno, neu linell ar gyfer pob rhan o'r gwaith sy'n
wahanol, gan roi'r gwahaniaeth cyntaf a ganfuwyd ynddi — y gwaith wedi'i
wrthod, ac ar ba gam; beit sy'n darllen yn wahanol; ateb gwahanol i'r
llenwad; gwerth a adawodd rhaglen graffeg yn wahanol; beit o lun sy'n
darllen yn wahanol; gwerth a ddarllenwyd o lun yn wahanol; sampl rhwng
tecseli ymhellach oddi wrth sampl y ddyfais feddalwedd nag y mae'r GPU
yn dweud y gall fod; beit o luniad sy'n darllen yn wahanol; ateb
gwahanol i'r lluniadu o restr; ateb gwahanol i'r gwaith heibio i
derfynau'r GPU; neu gyfarwyddyd a roddodd, yn un o'r rhaglenni bach,
ateb ymhellach oddi wrth ateb y ddyfais feddalwedd nag y mae ei
ddiffiniad yn ei ganiatáu.

Mae `sysinfo gpu` yn rhestru'r GPUau y mae'r gorchymyn yn eu gwirio.

Mae popeth a ddywed am GPU, a pham y stopiodd os gwnaeth, hefyd yn cael
ei ysgrifennu i log y system, felly gellir copïo canlyniad oddi yno.

Gyda `--present` mae'r gorchymyn yn dangos llun hysbys yn lle hynny:
cefndir glas, stribed o liwiau, rhes o deils sgwarog ac un deilsen
wedi'i chopïo i'r gornel bellaf, mewn ffenestr sy'n gorchuddio'r sgrin
gyfan. Y GPU cyntaf y mae gyrrwr yn ei weinyddu sy'n ei luniadu, neu'r
ddyfais feddalwedd pan na weinyddir yr un. Mae'r gorchymyn yn cyflwyno'r
llun unwaith bob ffrâm nes pwyso Escape neu gau'r ffenestr, ac yna'n
argraffu sawl ffrâm a gyflwynodd, beth a'u lluniadodd, ac a ddangosodd y
sgrin bob un.

Gyda `--time` mae'r gorchymyn yn amseru pob GPU yn lle hynny: wrth lenwi
a chopïo 8 MiB o gof; wrth gopïo llun 1920 wrth 1080 picsel allan i'r
cof, i mewn o'r cof ac i lun arall, a chlirio un; wrth osod arwyneb
tryleu dros un arall, fel y gwna'r bwrdd gwaith, a lluniadu llun dros un
arall; ac wrth wneud y gwaith lleiaf posibl, sef cost unrhyw waith. Ar
gyfer pob peth mae'n argraffu faint o amser y mae un yn ei gymryd,
canolrif pum mesuriad, a faint yw hynny mewn eiliad; mae'n enwi'r hyn
nad yw GPU yn ei redeg. Nid oes amser anghywir: diben yr amserau yw
cymharu un GPU ag un arall, neu'r un GPU o un fersiwn o'r system i'r
nesaf. Mae rhaglenni eraill sy'n lluniadu yn y cyfamser yn rhannu'r GPU
ac yn hwyhau'r amserau.

Gyda `--shader` mae'r gorchymyn yn rhedeg rhaglen o'ch eiddo eich hun yn
lle hynny: y cnewyllyn cyfrifo yn FILE, wedi'i ysgrifennu yn WGSL neu
wedi'i grynhoi i SPIR-V, a dechrau'r ffeil sy'n dangos pa un ydyw. Caiff
WGSL ei grynhoi mewn proses ar wahân na all gyrraedd dim byd arall, a
chaiff y naill fath neu'r llall ei wirio cyn ei roi i unrhyw GPU. Ni
chaiff cnewyllyn a wrthodir ei redeg: caiff y gwrthodiad ei argraffu,
gyda'r llinell a'r golofn lle mae'n gorwedd yn achos WGSL. Rhaid i'r
cnewyllyn fod ag un pwynt mynediad cyfrifo, sy'n defnyddio un byffer
storio yng ngrŵp 0, rhwymiad 0. Mae'r byffer yn dal N gair, 256 oni bai
bod `--words` yn dweud fel arall, gyda gair *i* yn dechrau â'r gwerth
*i*, ac mae'r cnewyllyn yn rhedeg unwaith ar gyfer pob gair. Mae'n
rhedeg ar bob GPU y mae gyrrwr yn ei weinyddu ac ar y ddyfais
feddalwedd; wrth ei ochr, mewn cof sy'n perthyn i raglen ar wahân, mae'r
GPU yn cadw marciwr na ddylai byffer y cnewyllyn byth ddod i'w ddal. Ar
gyfer pob GPU mae'r gorchymyn yn argraffu naill ai bod y ddau'n cytuno —
mae'r byffer yn darllen yr un fath, neu fe roddodd y ddau'r gorau i
gnewyllyn a redodd heibio i'w derfyn amser, gan barhau i weinyddu wedyn
— neu'r gwahaniaeth cyntaf: gair sy'n darllen yn wahanol, y marciwr
wedi'i ganfod yn y byffer, y GPU yn gwrthod y cnewyllyn, yn rhoi'r gorau
iddo neu'n ei adael heb ei ateb lle y rhedodd y ddyfais feddalwedd ef,
neu GPU na weinyddodd ddim byd ar ôl rhoi'r gorau iddo.

## OPTIONS

- `--present` — dangos y llun ar sgrin lawn, a gwirio bod y sgrin wedi
  dangos pob ffrâm a gyflwynwyd.
- `--time` — amseru pob GPU a weinyddir wrth lenwi, copïo, clirio a
  lluniadu.
- `--shader FILE` — rhedeg y cnewyllyn cyfrifo yn FILE, cod ffynhonnell
  WGSL neu fodiwl SPIR-V, ar bob GPU a weinyddir ac ar y ddyfais
  feddalwedd.
- `--words N` — gyda `--shader`, sawl gair y mae byffer y cnewyllyn yn
  eu dal: o 1 i 65536, a 256 pan na roddir gwerth.
- `-h, -?` — dangos cymorth byr y gorchymyn hwn ei hun.

## EXAMPLES

- `gpucheck` — gwirio pob GPU a weinyddir.
- `gpucheck --present` — dangos y llun ar sgrin lawn; pwyso Escape i
  stopio.
- `gpucheck --time` — amseru pob GPU a weinyddir.
- `gpucheck --shader double.wgsl` — rhedeg cnewyllyn WGSL dros 256 gair
  ar bob GPU a weinyddir.
- `gpucheck --shader kernel.spv --words 4096` — rhedeg cnewyllyn wedi'i
  grynhoi dros 4096 gair.

## EXIT STATUS

- `0` — cytunodd pob GPU a weinyddir â'r ddyfais feddalwedd; gyda
  `--present`, dangosodd y sgrin bob ffrâm a gyflwynwyd; gyda `--time`,
  amserwyd pob GPU a weinyddir; gyda `--shader`, cytunodd pob GPU a
  weinyddir â'r ddyfais feddalwedd ar y cnewyllyn.
- `1` — roedd GPU yn wahanol neu ni ellid ei gyrraedd, ni weinyddir
  unrhyw GPU, ni ellid rhestru'r GPUau a weinyddir, neu ni allai'r
  ddyfais feddalwedd redeg y gwaith; gyda `--present`, roedd ffrâm na
  ddangoswyd, ni chyflwynwyd yr un, neu fe wrthododd y ffenestr neu'r
  ddyfais gam; gyda `--time`, gwrthododd GPU ran o'r gwaith; gyda
  `--shader`, ni ellid darllen y ffeil, gwrthodwyd y cnewyllyn, neu
  roedd GPU yn wahanol. Mae llinell orchymyn na ddeallwyd hefyd yn
  gorffen â `1`.

## ENVIRONMENT

- `LANG` — y locale a ffefrir ar gyfer y cymorth byr (tag BCP-47 fel
  `fr-FR`).

## SEE ALSO

- `sysinfo`
- `man`
