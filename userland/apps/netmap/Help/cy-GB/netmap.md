## NAME

netmap — map a rhestr o'r rhwydwaith

## SYNOPSIS

`netmap`

## DESCRIPTION

Yn agor ffenestr sy'n mapio'r rhwydweithiau y mae'r peiriant hwn wedi'i
gysylltu â nhw: ei ryngwynebau rhwydwaith, yr is-rwydweithiau y maen nhw arnyn
nhw, y gwesteiwyr a welodd ei storfa cymdogion ar bob un, y llwybryddion y mae
ei lwybrau'n mynd drwyddynt, a'r porth rhagosodedig sy'n arwain y tu hwnt i'r
rhwydwaith lleol. Mae pob un wedi'i dynnu fel eicon ar ddisg o liw'r hyn ydyw
— cyfrifiaduron yn las, llwybryddion yn oren, argraffwyr yn borffor, storfa yn
wyrddlas, ffonau yn wyrdd — ac mae pob llinell yn cymryd lliw'r hyn y mae'n
arwain ato. Mae gwesteiwr y mae'r map yn adnabod ei system weithredu yn
gwisgo'i harwyddlun, ac mae golau wrth ymyl gwesteiwr neu ryngwyneb yn dangos
a oedd modd ei gyrraedd y tro diwethaf y'i gwelwyd (gwyrdd) ai peidio (coch).

Mae gan bob cysylltiad rhwydwaith ei banel ei hun: ei ryngwyneb, y
rhwydweithiau sydd arno a'i lwybryddion ar hyd y brig, a'r gwesteiwyr oddi
tano mewn grwpiau yn ôl yr hyn ydyn nhw — gweinyddion a storfa, cyfrifiaduron,
ffonau, argraffwyr, dyfeisiau cysylltiedig, a'r rhai na all y map eu hadnabod.
Mae dyfais yn ymddangos unwaith, pa gyfeiriadau bynnag sydd ganddi. Mae'r
rhwydweithiau a gyrhaeddir drwy lwybrydd, a phopeth y tu hwnt i'r porth
rhagosodedig, yn sefyll uwchben y panel, wedi'u cysylltu â'r llwybrydd sy'n
arwain yno.

Llusgwch â'r prif fotwm, trowch yr olwyn, sgroliwch â dau fys ar bad cyffwrdd,
neu defnyddiwch y barrau sgrolio, y bysellau saeth, `Page Up` a `Page Down` i
symud o amgylch y map. Daliwch `Ctrl` a throi'r olwyn, neu binsio ar bad neu
sgrin gyffwrdd, i chwyddo o amgylch y pwynt o dan y pwyntydd; pwyswch `Home` i
ddychwelyd i frig y map ar ei faint ei hun, neu dewiswch *Fit Map to Window*
yn unrhyw un o'i ddewislenni i weld y cyfan ar unwaith. Cliciwch nod i weld yr
hyn sy'n hysbys amdano — ei gyfeiriadau, ei gyfeiriad caledwedd a'i
wneuthurwr, a oes modd ei gyrraedd, pa fath o ddyfais y mae'n ymddangos ei fod
a beth sy'n rhedeg arno, gyda pha mor sicr yw'r map a pham — a chliciwch le
gwag i gau'r manylion.

Mae gwesteiwr sy'n hysbysebu gwasanaethau yn dangos faint ar fathodyn bach.
Gadewch i'r pwyntydd orffwys ar nod i weld ei enw llawn, ac ar westeiwr o'r
fath i weld ei wasanaethau wedi'u henwi; cliciwch y gwesteiwr i restru ei
wasanaethau wrth ei ymyl, a chliciwch ef eto, cliciwch rywle arall, neu
pwyswch `Escape` i'w plygu'n ôl. Cliciwch nod â'r botwm eilaidd i agor ei
ddewislen: dangos neu guddio ei wasanaethau, neu gopïo ei gyfeiriad, ei enw
neu ei gyfeiriad caledwedd — ar gyfer gwasanaeth, ei gyfeiriad a'i borth, ac
ar gyfer gwasanaeth gwe, ei URL.

Darllenir y map drwy'r API Gwybodaeth System a'r gwasanaeth darganfod, a
rhoddir enwau i'w westeiwyr gan y gweinyddion DNS sydd wedi'u gosod neu gan yr
enw y mae'r dyfeisiau'n ei roi arnynt eu hunain. Fe'i darllenir eto bob
ychydig eiliadau tra bo'i ffenestr ar agor. Mae hefyd yn casglu'r gwasanaethau
y mae dyfeisiau'n eu hysbysebu ar y cyswllt lleol — argraffwyr, ffolderi a
rennir, chwaraewyr cyfryngau — ac yn cadw pob un gyda'r gwesteiwr sy'n ei
gynnig. Mae cyfeiriadau rhyngwyneb a llwybrau angen `CAP_SYSINFO_GLOBAL`; mae
cyfeiriadau caledwedd a storfa'r cymdogion angen `CAP_SYSINFO_HW`; mae
gwasanaethau a hysbysebir angen `CAP_NET_DISCOVER_ALL`; mae enwi gwesteiwyr
drwy DNS angen `CAP_NET`. Heb un ohonynt, mae'r map yn dweud beth na all ei
ddangos ac yn llunio'r gweddill.

Tra bo'i ffenestr ar agor mae'r map hefyd yn gwirio pa westeiwyr sy'n ateb.
Mae'n anfon cais adlais at bob gwesteiwr y mae'n gwybod amdano ac at bob
cyfeiriad ar bob rhwydwaith bach y mae'r peiriant hwn wedi'i gysylltu ag ef,
ac yn chwilio am wasanaethau adnabyddus — y we, rhannu ffeiliau, argraffu,
mewngofnodi o bell — ar y rhai sy'n ateb. Nid yw'n chwilio unrhyw westeiwr y
tu hwnt i'r rhwydweithiau y mae'r peiriant hwn wedi'i gysylltu â nhw, ac mae'n
gofyn i bob un eto tua phob pum munud. Dewiswch *Probe Settings…* yn unrhyw un
o'i ddewislenni i newid hynny: mae *Polite*, y rhagosodiad, yn ysgafn; mae
*Thorough* yn gyflymach ac yn cwmpasu rhwydweithiau mwy; nid yw *Off* yn anfon
dim. Mae angen `CAP_NET_RAW` ar gyfer hyn.

Lansir netmap o Lyfrgell Rhaglenni'r bwrdd gwaith neu wrth ei enw o gragen, ac
mae angen sesiwn graffigol yn rhedeg arno; hebddi, mae'n adrodd y gwrthodiad
ar y ffrwd gwallau safonol ac yn gadael.

## EXIT STATUS

Sero ar ôl Gadael; nid sero pan wrthodwyd sianel y ffenestr neu'r rhanbarth
ffrâm a rennir (nodir y rheswm ar y ffrwd gwallau safonol).
