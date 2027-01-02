## NAME

wintersun — cerdded byd a gynhyrchir yn weithdrefnol

## SYNOPSIS

`wintersun [--seed SEED | --reference-scene | --time]`

## DESCRIPTION

Yn agor ffenestr bwrdd gwaith ar fyd a gynhyrchwyd: golwg o'r awyr ar dir y
mae'r peiriant yn ei syntheseiddio yn hytrach na'i gludo, wedi'i oleuo gan
haul isel sy'n taflu cysgodion hir i lawr pob llethr.

Mae'r byd yn ymestyn o len iâ yn y gogledd pell i'r fforest law y tu hwnt i'r
cyhydedd. Mae ei hinsawdd yn dilyn y lledred, y prifwyntoedd a'r mynyddoedd sydd
yn eu ffordd, felly mae anialwch lle nad yw'r glaw yn cyrraedd a chors lle na
all y dŵr ddraenio. Mae pob byd yn deillio o un rhif, ei hedyn: mae'r un hedyn
yn agor yr un byd ar bob peiriant.

Nid oes dim o'r byd hwn wedi'i storio fel gwaith celf. Mae pob defnydd y mae'r
tir wedi'i wneud ohono — iâ, tywod twyni, glaswellt sych, llawr coedwig,
gwenithfaen — yn llond dwrn o rifau y mae'r cleient yn eu troi'n wead wrth
ddarlunio, felly mae'r byd yr un fath ar bob peiriant ac nid yw'n cymryd fawr
ddim lle ar ddisg. Mae ffyrdd yn treulio i mewn i'r hyn y maent yn ei groesi yn
hytrach nag eistedd ar ei ben.

Mae tir nad yw wedi'i gynhyrchu eto yn cael ei ddarlunio fel y bwlch ydyw, ac
yn llenwi wrth iddo gyrraedd. Mae'r cleient yn darlunio'r hyn sydd ganddo yn
hytrach na stopio i aros, felly mae'r ffenestr yn dal i ateb tra bo'r byd yn
dal i fyny.

Mae'r bysellau saeth neu `W`, `A`, `S`, `D` yn cerdded. Mae dwy wedi'u dal
gyda'i gilydd yn cerdded y groeslin rhyngddynt ar yr un cyflymder, ac mae
bysellau gwrthgyferbyniol yn canslo. Mae'r olygfa'n eich dilyn ac yn stopio ar
ymyl y byd yn hytrach na llithro oddi arno. Mae llethrau rhy serth i'w dringo
a dŵr rhy ddwfn i'w rydio yn eich troi o'r neilltu.

Mae `+` a `-` yn symud yr olygfa'n nes ac ymhellach, trwy bum cam rhwng un
gell byd ar draws wyth picsel ac un ar draws cant dau ddeg wyth.

Mae `F11` yn rhoi'r ffenestr yn sgrin lawn ac yn ei dychwelyd i beth bynnag
oedd hi o'r blaen, felly mae ffenestr a chwyddwyd yn dod yn ôl wedi'i chwyddo.
Mae `Esc` yn ei hadfer. Mae `Q` yn gadael.

Caiff pob manylyn ei ddarlunio ar ei orau nes i chi ddewis fel arall. Mae'r
rhes *Settings…* yn newislen y gêm ar y bar eiconau yn agor ei ffenestr
gosodiadau, lle mae'r ansawdd yn *Ultra*, pob manylyn ar ei orau; *Basic*, pob
manylyn ar ei symlaf ar faint llawn y ffenestr; *Custom*, eich dewis eich hun
o'r golau, y cysgodion, gwead y tir a'r raddfa y mae'r gêm yn rendro arni, pob
un ar ei lithrydd ei hun; neu *Auto*. Mae symud llithrydd yn gwneud y dewis yn
*Custom*. Cedwir eich dewis ar gyfer y tro nesaf y byddwch yn chwarae.

Ar *Auto* mae'r cleient yn lleihau manylder pan fydd fframiau wedi bod yn hwyr
am gyfnod — y golau yn gyntaf, yna'r cysgodion, yna'r raddfa y mae'n rendro
arni — ac yn ei roi'n ôl, gam wrth gam, wrth iddynt adfer. Mae'n barnu dros
eiliadau yn hytrach na fframiau unigol, felly nid yw eiliad o waith arall ar y
peiriant yn costio dim ac nid yw ffenestr fwy yn ei yrru i'w symlaf, ac nid yw
byth yn darlunio ffigurau'n rhy fach i'w darllen.

Os oes gan y peiriant GPU a all ddarlunio'r gêm, y GPU sy'n ei darlunio, ar
gydraniad llawn y ffenestr. Fel arall, y prosesydd sy'n gwneud hynny, a chaiff
ffenestr sy'n fwy na 2560×1440 ei darlunio ar hyd at y maint hwnnw a'i graddio i
fyny.

## OPTIONS

- `-h, -?, --help` — dangos cymorth byr y gorchymyn hwn.
- `--seed SEED, --seed=SEED` — agor y byd y mae SEED yn ei enwi, rhif cyfan o 0
  i 18446744073709551615. Hebddo mae'r gêm yn tynnu hedyn newydd ac yn ei adrodd
  ar y ffrwd wybodaeth safonol, disgrifydd 3, fel y gellir agor yr un byd eto.
  Nid gyda `--reference-scene`, sy'n un byd sefydlog.
- `--reference-scene` — lluniadu'r olygfa gyfeirio sefydlog a'i chadw'n llonydd:
  un byd, yr un cymeriadau a'r un eiliad, yr un fath ar bob peiriant, fel y
  gellir cymharu llun o'r ffenestr ag un a luniadwyd yn rhywle arall. Mae dau
  lun a luniadodd y prosesydd yn union yr un fath; mae un a luniadodd GPU fymryn
  yn wahanol ar hyd ymylon siapiau. Mae `F11` ac `Esc` yn dal i newid maint y
  ffenestr; nid oes dim arall yn symud.
- `--time` — heb agor ffenestr, mesur faint o amser y mae'n ei gymryd i luniadu
  ffrâm o'r olygfa gyfeirio: gyda phob GPU a all ei lluniadu, yna gyda'r
  prosesydd, ar 1280×720 ac ar 1920×1080, fel y mae'r gêm yn ei dangos wrth
  agor, a hefyd ar hyd y tir cyn belled ag y gellir ei weld. Ar gyfer pob
  mesuriad mae'r gêm yn argraffu canolrif amserau'r fframiau a'r amser hiraf, ac
  yn ysgrifennu'r un peth i log y system, felly gellir copïo canlyniad oddi yno.
  Nid oes amser anghywir: diben yr amserau yw cymharu un peiriant ag un arall.
  Nid gyda `--seed` na `--reference-scene`.

## EXIT STATUS

`0` pan fyddwch yn gadael. Mae statws nad yw'n sero yn enwi ei reswm ar yr
allbwn gwall safonol: ni ellid cynhyrchu'r byd, ni ellid agor y ffenestr, neu
collwyd sianel digwyddiadau'r sesiwn.

- `2` — ni ddeallwyd y llinell orchymyn.
- `87` — ni ellid lluniadu'r olygfa gyfeirio.

## SEE ALSO

`sapper`
