## NAME

daymark — goleudy TAIRiX o un hwyrnos i'r nesaf, wedi'i ddarlunio'n fyw

## SYNOPSIS

`daymark [--at SECONDS | --time]`

## DESCRIPTION

Mae'n agor ffenestr ar benrhyn papur wal y bwrdd gwaith ac yn hedfan o'i gwmpas am
ddau funud: i mewn o'r môr, heibio i'r creigiau, i fyny trwy'r glaswellt at y
goleudy wrth i'r haul fachlud y tu ôl iddo, ac yn ôl dros y cildraeth yng ngolau'r
lleuad a'r lamp yn troi. Yna mae'n dechrau eto.

Nid recordiad yw dim ohono. Mae'r prosesydd graffeg yn darlunio pob ffrâm wrth i
chi wylio, tra bo pob craidd o'r prosesydd yn cyfrifo tonnau a golau awyr y nesaf.
Mae ar Daymark angen prosesydd graffeg y mae gyrrwr yn ei wasanaethu; lle nad oes
un, mae'n dweud hynny ac yn gorffen.

Mae'r olygfa'n cymryd ychydig eiliadau i'w hadeiladu pan fydd Daymark yn cychwyn,
ac mae bar yn dangos pa mor bell y mae wedi cyrraedd.

Mae `Space` yn dal y daith ac yn gadael iddi fynd yn ei blaen. Mae'r saethau i'r
chwith ac i'r dde yn symud pum eiliad yn ôl neu ymlaen, ac mae `Home` yn mynd yn ôl
i'r dechrau. Llusgwch yn y ffenestr i edrych o gwmpas; mae'r olygfa'n dychwelyd yn
araf tuag ymlaen pan ollyngwch. Tra bo'r daith wedi'i dal, rydych yn dal i edrych
lle'r oeddech yn edrych.

Mae `F11` neu `F` yn llenwi'r sgrin ac yna'n dychwelyd y ffenestr i'r hyn oedd hi.
Mae `Escape` yn gadael y sgrin lawn.

Mae `S` yn dangos pa mor gyflym y mae'n rhedeg: y fframiau a ddarlunnir bob eiliad,
faint o amser y mae pob un yn ei gymryd i'r prosesydd graffeg ac i greiddiau'r
prosesydd, a pha mor fawr y mae'n cael ei ddarlunio. Mae `G` yn diffodd ac yn
troi'r graddio lliw ymlaen, i ddangos lliwiau'r olygfa ei hun. Mae `U` yn troi
uwchraddio ymlaen ac i ffwrdd.

Mae'r un dewisiadau ar ddewislen Daymark ar y bar eiconau. Mae cau'r ffenestr yn
gadael Daymark ar y bar eiconau, ac mae clic ar ei eicon yn ei hagor eto; mae
*Quit* ar y ddewislen yn ei orffen.

Caiff fframiau eu darlunio ar faint llawn y ffenestr, mor aml ag y gall y prosesydd
graffeg ddal i fyny. Gydag uwchraddio (*Upscaling*) ymlaen, cânt eu darlunio'n llai
lle mae angen hynny i ddangos un newydd bob tro y mae'r sgrin yn adnewyddu, a'u
chwyddo i lenwi'r ffenestr: yn llyfnach, ac ychydig yn feddalach. Caiff taith sydd
wedi'i dal ei darlunio ar faint llawn bob amser.

## OPTIONS

- `-h, -?, --help` — dangos cymorth byr y gorchymyn hwn.
- `--at SECONDS, --at=SECONDS` — agor wedi'i dal ar yr eiliad honno o'r daith, o 0
  hyd at 120, gyda hyd at chwe lle degol. Mae `Space` yn gadael iddi fynd yn ei
  blaen. Nid gyda `--time`.
- `--time` — peidio ag agor ffenestr, ac amseru chwe rhan o'r daith ar 1280×720 ac
  ar 1920×1080 ar bob prosesydd graffeg sy'n gallu ei darlunio. Ar gyfer pob un
  mae'n argraffu faint o fframiau a ddaeth bob eiliad, yna faint o amser a gymerodd
  y ffrâm ganol a'r hiraf i'r prosesydd graffeg ac i'r creiddiau, ac mae'n
  ysgrifennu'r un peth i log y system, fel y gellir copïo canlyniad oddi yno. Mae
  hefyd yn argraffu faint o amser y mae pob rhan o ffrâm yn ei gymryd i'r prosesydd
  graffeg, a faint y mae'r creiddiau'n ei gymryd i gyfrifo ffrâm, ar un ac ar bob
  un ohonynt. Nid oes yr un amser yn anghywir: maent ar gyfer cymharu un peiriant
  ag un arall.

## EXAMPLES

- `daymark` — gwylio'r daith o'i dechrau.
- `daymark --at 55` — agor ar yr haul yn machlud y tu ôl i'r goleudy.
- `daymark --time` — amseru'r peiriant hwn.

## EXIT STATUS

- `0` — gwnaethoch adael, argraffwyd yr amseru, neu dangoswyd y cymorth.
- `2` — ni ddeallwyd y llinell orchymyn.
- `85` — nid oes prosesydd graffeg yn cael ei wasanaethu, neu ni all yr un
  ddarlunio Daymark.
- `86` — ni ellid adeiladu'r olygfa.
- `87` — peidiodd y prosesydd graffeg â darlunio.
- `88` — ni ellid argraffu'r amseru.

Gwrthodiad y bwrdd gwaith i roi ffenestr yw unrhyw statws arall, ac argraffir ei
reswm.
