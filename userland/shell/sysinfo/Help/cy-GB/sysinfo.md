## NAME

sysinfo — ymholi gwybodaeth y system

## SYNOPSIS

`sysinfo <query>`

## DESCRIPTION

Mae'n cyhoeddi un ymholiad teipiedig i API Gwybodaeth y System ac yn
rendro'r ateb. Nid oes `/proc` na `/sys` gan TAIRiX: y gorchymyn hwn
yw wyneb terfynell yr un API fersiynedig, a wirir gan alluoedd, y mae
pob rhaglen yn ei ddefnyddio, ac nid oes llwybr yn osgoi gwiriad y
gallu.

Yr ymholiadau:

- `processes`, `ps` — rhestru prosesau, un rhes fesul proses.
- `memory`, `mem` — ystadegau cof y cnewyllyn (angen
  `CAP_SYSINFO_KERNEL`).
- `hardware`, `hw` — y goeden galedwedd a ganfuwyd, ac un rhes i bob
  dyfais graffeg ac i bob GPU: pa mor brysur y bu, cyflymder ei chloc a'i
  chof (angen `CAP_SYSINFO_HW`).
- `identity`, `id` — hunaniaeth y peiriant a fersiwn yr OS.
- `uptime` — yr amser ers cychwyn ac amser cloc wal y cychwyn.
- `limits`, `rlimits` — eich terfynau adnoddau effeithiol a'r defnydd
  byw.
- `seats` — rhestr y seddi: perchennog pob dangosydd a'i gonsol
  blaendir (angen `CAP_SYSINFO_HW`).
- `pressure` — y mesurydd pwysau cof byw: band, marciau dŵr a rhifwyr
  trosglwyddo (angen `CAP_SYSINFO_KERNEL`).
- `reclaim` — cofrestr y storfannau adferadwy, un rhes i bob dosbarth
  (angen `CAP_SYSINFO_KERNEL`).
- `ramzip` — rhifwyr yr haen gof gywasgedig (angen
  `CAP_SYSINFO_KERNEL`).
- `cpu` — dyfnder ciw rhedeg, newidiadau cyd-destun a rhagachubion fesul
  CPU (angen `CAP_SYSINFO_KERNEL`).
- `cpuinfo` — yr adroddiad prosesydd fesul CPU (uwchset o
  `/proc/cpuinfo`): model a gwneuthurwr, dosbarth perfformiad, baneri
  estyniadau ISA, y gofrestr hunaniaeth grai, cyflymder cloc y craidd a
  fesurwyd yn fyw (mewn MHz — neu «unknown» gonest lle nad oes cownter
  cloc craidd) a'r amledd cyfeirio neu sail amser sefydlog. Ffeithiau
  caledwedd cyhoeddus, nid oes angen unrhyw allu.
- `irq`, `irqs` — tabl IRQ y cnewyllyn: un rhes fesul llinell ymyrraeth
  rwymedig — ei rhif, y dasg gyrrwr sy'n berchen arni, nifer yr
  ymyriadau ers cychwyn, ac a yw'r llinell dan gwarantîn (angen
  `CAP_SYSINFO_HW`).
- `frames` — yr hyn a gostiodd fframiau cyfansawdd pob sesiwn bwrdd
  gwaith: un rhes fesul sesiwn sy'n cyhoeddi — y picseli a ailgyfansoddodd
  ei fframiau a'r cymedr fesul ffrâm, y lluosrif gorddarlunio (cyfraniadau
  haenau fesul picsel a ddifrodwyd), y gyfran a ddatryswyd drwy gopïo
  rhediad afloyw, y picseli a ail-niwlwyd gan gefndir gwydr barugog a
  ailgyfrifwyd, y picseli a drosiwyd ar gyfer sganio allan, y ffrâm unigol
  waethaf a'i chyfran o'r sgrin, y galwadau gyrrwr a'u cyhoeddodd, a
  thrawiadau a methiannau storfa dodrefn y ffenestri. Ffigurau'r bwrdd
  gwaith ei hun yw'r rhain — dim ond proses sy'n dal cyfansoddwr all
  gyfrif picseli — felly mae pob rhes yn enwi'r cyhoeddwr fel y'i
  hardystiwyd gan y gwasanaeth, ac nid yw sesiwn nad yw wedi cyhoeddi dim
  yn argraffu rhes (angen `CAP_SYSINFO_GLOBAL`).
- `storage`, `io` — tri thabl fesul cyfrol, gydag un rhes ym mhob un
  fesul cyfrol bloc sy'n ymwybodol o namau, wedi'i hadnabod wrth
  ragddodiad o ddynodydd parhaol y gyfrol ac yn enwi'r ddyfais sy'n ei
  gwasanaethu. Yr hunaniaeth honno yw'r pen gwasanaeth blociau sy'n ei
  gwasanaethu lle mae gyrrwr yng ngofod y defnyddiwr yn gwasanaethu'r
  ddyfais, a hunaniaeth gadwedig a yrrir gan y cnewyllyn lle mae'r
  cnewyllyn ei hun yn ei gyrru — y ddisg y cychwynnodd y peiriant ohoni,
  nad oes ganddi ben gwasanaeth o gwbl. Mae **Gwasanaeth** hefyd yn enwi'r
  ddyfais: yr enw byr y mae ei gyrrwr ei hun yn ei ddatgan (`virtio-blk`,
  `emmc2`, `usb-msd`), neu `-` lle nad yw'n datgan un. Mae'n cario'r
  beitiau cronnol, y ceisiadau a gwblhawyd ac amser prysur y ddyfais y mae
  darllenydd yn eu troi, drwy wahaniaethau, yn drwybwn, IOPS, defnydd ac
  amser aros — nid oes dim wedi'i ddeillio ymlaen llaw, felly nid yw dau
  ddarllenydd byth yn etifeddu'r un ffenestr gyfartalu (nid oes angen
  gallu). Mae **Ciw** yn cario'r hyn sydd ar y gweill nawr, y cronaduron y
  mae dyfnder cymedrig yn deillio o'u gwahaniaethau, a'r dyfnder a'r
  terfyn amser y mae dosbarth y ddyfais ei hun yn eu caniatáu. Mae
  **Iechyd** yn cario argaeledd cyfredol y gyfrol
  (available/degraded/recovering/lost) a'r cownteri canlyniad cronnol
  (cwblhau, ailosodiadau, terfynau amser, gwallau cyfrwng, ailgyhoeddiadau)
  y daw disg sy'n methu neu'n ansefydlog i'r golwg arnynt. Mae angen
  `CAP_SYSINFO_KERNEL` ar y ddau olaf; argraffir y tabl gwasanaeth yn
  gyntaf, felly mae galwr hebddi'n dal i ddarllen y ffigurau defnydd cyn
  i'r gwrthodiad gael ei adrodd.
- `raid`, `arrays` — yr araeau RAID cyfansawdd a'r dyfeisiau y mae'r
  cyfansoddwr araeau yn eu dal: un rhes fesul arae — rhagddodiad ei
  hunaniaeth, ei lefel, ei iechyd (optimal/degraded/recovering/failed),
  nifer yr aelodau cydamserol a diffiniedig, ei uned stribed, ei nifer o
  flociau, ac unrhyw ailadeiladu neu wirio ar y gweill — wedyn un rhes
  fesul dyfais — ei nod yng nghoeden y caledwedd, yr arae y mae'n perthyn
  iddi (cysylltnod ar gyfer ymgeisydd heb gysylltiad), ei slot, ei rôl
  (candidate/held/in-sync/resyncing/faulted), ei maint, a'r cenhedliad
  metadata y mae'n ei gario (angen `CAP_SYSINFO_HW`).
- `dma`, `iommu` — yr unedau cyfieithu DMA: un rhes fesul uned — ei nod yn y
  goeden caledwedd, ei theulu, a yw'n cyfieithu neu pam lai, sut mae'n codi
  ei namau, ble mae ei chyfieithiadau'n byw, y perchnogion a ffrydiau'r
  cadarnwedd y mae'n eu dal, a'i namau a gofnodwyd ac a ollyngwyd, a'r
  ffrydiau a dawelwyd gan storm, ers cychwyn — wedyn un rhes fesul grŵp
  ynysu y mae perchennog yn ei ddal — ei uned, nod a chenhedlaeth y deiliad
  a sefyllfa'r perchennog hwnnw — wedyn un rhes fesul nod y mae uned yn ei
  gyfieithu ar ran perchennog — ei uned a'i grŵp, cenhedlaeth a chyflwr ei
  berchennog, ei ffrydiau, a mapiadau ei barth a'r beitiau y maent yn eu
  mapio (angen `CAP_SYSINFO_HW`).
- `gpu` — y GPUau a wasanaethir: un rhes i bob GPU y mae gyrrwr yn ei
  wasanaethu — nod ei ddyfais yn y goeden galedwedd, a'r sianel y mae rhaglen
  yn ei agor drwyddi.
- `audio`, `sound` — y dyfeisiau sain: un rhes i bob allbwn a mewnbwn — ei
  ddynodwr, ai dyma ddewis diofyn ei gyfeiriad, ei lefel a'i fudo, cyfradd
  fesuredig ei gloc wrth chwarae, y fframiau a gollodd, ei leoliad a'i enw
  — yna un rhes i bob ffrwd sain sy'n eiddo i chi — ei dyfais, ei
  chyfeiriad, ei rôl a'i chyflwr, ei safle, ei glitshys a phwy sy'n ei
  dal.
- `show <resource-ref>` — darllen un cyfeiriad adnodd
  `info:`/`state:`/`stats:` ac argraffu ei werth. Mae'r gofodau enwau hynny
  yn gweini gwerthoedd teipiedig drwy'r API hwn, byth ffrydiau beit: ni all
  `cat` eu hagor. Mae gwrthodiad yn enwi'r gallu sydd ei angen.
- `describe <resource-ref>` — argraffu amlen yr ymateb yn lle'r gwerth: ei
  gynhyrchydd, yr awdurdodiad y'i gweinwyd dano, a metadata'r llwyth — ar
  gyfer metrig ei fath, ei uned, ei ymddygiad ailosod a'i ffenestr
  samplu; ar gyfer ffaith ei fath a'i sensitifrwydd.
- `help` — cymorth byr y gorchymyn hwn ei hun.

Heb ymholiad, dangosir y cymorth byr.

## OPTIONS

- `--all, -a` — gyda `processes`: rhestru pob proses ar y system yn
  hytrach na'ch rhai chi'n unig; dim ond i alwr sy'n dal
  `CAP_SYSINFO_GLOBAL` y mae'r gwasanaeth yn caniatáu'r olwg hon.
  Gydag `audio`, pob ffrwd sain ar y peiriant, dan yr un gallu.
- `-h, -?` — dangos cymorth byr y gorchymyn hwn ei hun.

## EXAMPLES

- `sysinfo identity` — argraffu hunaniaeth y peiriant a fersiwn yr
  OS.
- `sysinfo ps --all` — rhestru pob proses ar y system.
- `sysinfo frames` — dangos beth y mae fframiau'r bwrdd gwaith yn ei
  gostio.

## EXIT STATUS

- `0` — atebwyd yr ymholiad a'i rendro.
- `1` — gwrthododd neu fethodd y gwasanaeth, neu ni ellid cyflwyno'r
  canlyniad. Mae llinell orchymyn na ddeallwyd hefyd yn gorffen â `1`.

## ENVIRONMENT

- `LANG` — y locale a ffefrir ar gyfer y cymorth byr (tag BCP-47 fel
  `cy-GB`).

## SEE ALSO

- `man`
- `ps`
- `top`
