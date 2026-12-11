## NAME

mount — rhestru'r systemau ffeiliau wedi'u gosod, neu osod delwedd ddisg, archif neu ranniad rhwydwaith

## SYNOPSIS

`mount`

`mount [option...] image [target]`

`mount [option...] //host/share [target]`

`mount --list-held`

`mount --replay-held name`

`mount --discard-held name`

## DESCRIPTION

Heb operandau, mae'n rhestru'r systemau ffeiliau wedi'u gosod, un
llinell `source on target type fstype (options)` fesul man lle
dangosir cyfrol. Mae `-t` wedyn yn rhestru dim ond y mathau y mae ei
restr wedi'i hwahanu gan gomâu yn eu henwi; mae rhestr sy'n dechrau â
`no` yn rhestru pob math nad yw'n ei enwi.

Gydag operand `image`, mae'n gosod y gyfrol y mae'r ffeil delwedd
ddisg honno'n ei dal: disg ISO 9660 neu UDF (`.iso`), disg hyblyg
Acorn ADFS neu AmigaDOS (`.adf`, `.adl`, `.adm`, `.ads`), rhaniad
disg galed AmigaDOS (`.hdf`), neu gyfrol FAT32. Adnabyddir yr hyn y
mae'r ddelwedd yn ei ddal o'i chynnwys, byth o'i henw. Gosodir y
gyfrol ar eich cyfer chi yn unig, yn `/Storage/name`, dan enw a
gymerir o label y gyfrol neu, fel arall, o enw ffeil y ddelwedd; ni
chaiff neb arall ei hagor. Fe'i gosodir i'w darllen a'i hysgrifennu
lle cewch ysgrifennu i'r ddelwedd ac y gellir ysgrifennu ei fformat,
ac i'w darllen yn unig fel arall, rhywbeth y mae `mount` yn
rhybuddio amdano. Nid yw cyfrol a osodwyd o ddelwedd byth yn rhedeg
rhaglenni.

Mae `target` ar ffurf `/Storage/name` yn gosod y gyfrol dan yr enw
hwnnw. Mae unrhyw `target` arall, cyfeiriadur gwag sy'n eiddo i chi
dan `/Users` neu ar gyfrol yn `/Storage`, yn dangos y gyfrol yno
hefyd; ni all cyfeiriadur ar gyfrol FAT32 neu ADFS ei dangos.

Gosodir archif yn yr un modd, gyda'i haelodau'n ffeiliau a ffolderi'r
gyfrol: archif zip (`.zip`), archif tar, heb ei chywasgu neu wedi'i
chywasgu â gzip neu bzip2 (`.tar`, `.tar.gz`, `.tgz`, `.tar.bz2`), ffeil
unigol wedi'i chywasgu â gzip neu bzip2 (`.gz`, `.bz2`), archif RISC OS
ar ffurf Spark neu ArcFS (`.spk`, `.arc`), neu archif RAR (`.rar`). Mae
pob aelod yn cadw ei fath o ffeil a'i briodoleddau RISC OS. Cedwir
newidiadau drwy ddisodli ffeil yr archif, felly ni osodir archif i'w
darllen a'i hysgrifennu ond lle cewch ysgrifennu i'r ffeil ac i'r
ffolder sy'n ei dal. Gosodir archif RAR i'w darllen yn unig bob amser.
Ni osodir archif wedi'i rhannu'n sawl rhan, nac un y mae ei henwau
wedi'u hamgryptio, ac ni ellir darllen aelod wedi'i amgryptio.

Gosodir delwedd ddisg BBC Micro (`.ssd`, `.dsd`) fel cyfrol o'r ffeiliau
arni, pob un wedi'i henwi fel y mae system ffeiliau'r ddisg ei hun yn ei
henwi: ei chyfeiriadur, dot, yna ei henw (`$.ELITE`); mae delwedd `.dsd`
ddwyochrog yn dangos ei dwy ochr fel y ffolderi `Drive 0` a `Drive 2`.
Mae pob ffeil yn cadw ei chyfeiriadau llwytho a gweithredu, a chaiff
newid ei ysgrifennu i'r ddisg fel y byddai'r BBC Micro yn ei ysgrifennu,
gyda phob sector arall yn cael ei gadw fel yr oedd.

Mae'r gyfrol yn aros wedi'i gosod nes i chi ei datgysylltu gyda
`unmount`, neu nes i'ch sesiwn fewngofnodi ddod i ben. Ni osodir
delwedd sy'n dal disg wedi'i rhannu'n rhaniadau, un ddisg o arae
RAID, neu system ffeiliau y caiff ei pherchnogion a gofnodwyd eu
parchu bob amser (ext2, ext3, ext4, ARXFS), ac mae `mount` yn dweud
pam.

Mae disg a roddwyd yn ôl tra oedd yn dal i gadw newidiadau nad oeddent
wedi'u hysgrifennu iddi eto yn cael ei gosod i'w darllen yn unig, a'r
newidiadau'n cael eu cadw, pan na all ei dyfais ddangos mai'r un ddisg
ydyw ac nid copi; mae'r rhestr yn ei marcio â `[replay-unconfirmed]`,
ac mae `--list-held` yn rhestru cyfrolau o'r fath yn unig. Mae
`--replay-held` yn ysgrifennu'r newidiadau iddi, os yw ei chynnwys yn
dangos nad yw wedi newid ers hynny; mae `--discard-held` yn eu hepgor
ac yn cymryd y ddisg fel y mae. Y naill ffordd neu'r llall, caiff y
gyfrol ei gosod eto, i'w darllen a'i hysgrifennu lle bo modd. Mae ateb
yn gofyn am yr awdurdod gosod (`CAP_FS_MOUNT`); ar gyfer disg
symudadwy, mae'r bwrdd gwaith hefyd yn gofyn i'r defnyddiwr wrth y
cyfrifiadur.

Mae operand `//host/share` yn gosod rhanniad rhwydwaith, gyda `-t smb` neu
hebddo. Mae'r gwasanaeth rhanniadau rhwydwaith yn mewngofnodi i'r
gwesteiwr dros SMB 3, wedi'i amgryptio, a dangosir y rhanniad yn
`/Storage/name`, wedi'i enwi o enw'r rhanniad ei hun oni bai fod `-o
name=` neu darged `/Storage/name` yn ei enwi, ac mewn cyfeiriadur `target`
hefyd, fel delwedd. Enw, cyfeiriad, neu gyfeiriad IPv6 rhwng bachau sgwâr
gyda'i gyswllt, `[fe80::1%eth0]`, yw'r gwesteiwr.

Y cyfrif yw'r un a enwir gan `-o user=`, fel arall yr un a enwir gan ffeil
`-o credentials=`, fel arall eich un chi, a gofynnir am y cyfrinair wrth y
derfynell, heb ddangos dim wrth ei deipio, oni bai fod y ffeil manylion yn
dal y cyfrinair ar gyfer y cyfrif hwnnw: ni roddir cyfrinair byth ar y
llinell orchymyn, a dim ond o derfynell y darllenir un a deipir. Gosodir
rhanniad ar eich
cyfer chi yn unig, pa berchnogion bynnag a gofnodir gan y gweinydd:
`rwx------` yw ei ffolderi a `rw-------` ei ffeiliau, fel na all neb arall
ei gyrraedd drwy eich mewngofnodi chi. Gydag awdurdod gosod
(`CAP_FS_MOUNT`), mae `-o shared` yn ei ddangos i'r grŵp storio yn lle
hynny, a `uid=`, `gid=`, `file_mode=` a `dir_mode=` fel y dywedant; hebddo, mae `mount` yn eu
nacáu cyn gofyn am unrhyw gyfrinair. Nid yw
rhanniad byth yn rhedeg rhaglenni, ac erys wedi'i osod nes i chi ei
ddatgysylltu ag `unmount` neu i'ch sesiwn ddod i ben; ail-wneir ei
gysylltiad pan ddaw'r rhwydwaith yn ôl.

## OPTIONS

- `-r, --read-only` — gosod y gyfrol i'w darllen yn unig (fel `-o ro`).
- `-w, --rw, --read-write` — gosod y gyfrol i'w darllen a'i
  hysgrifennu, neu ddim o gwbl: ni osodir delwedd na chewch ysgrifennu
  iddi, neu na ellir ysgrifennu i'w system ffeiliau. Mae `-r`
  diweddarach yn tynnu hyn yn ôl; nid yw `-o ro` nac `-o rw`
  diweddarach yn gwneud hynny. Yr olaf o `-r`, `-w`, `-o ro` ac
  `-o rw` sy'n penderfynu a yw'r gyfrol i'w darllen yn unig.
- `-t, --types <list>` — y systemau ffeiliau, wedi'u gwahanu â chomâu,
  y mae'n rhaid i'r ddelwedd ddal un ohonynt, fel y mae'r rhestr
  osodiadau'n eu henwi (`iso9660`, `udf`, `adfs`, `affs`, `fat32`,
  `zip`, `tar`, `tar.gz`, `tar.bz2`, `gzip`, `bzip2`, `spark`, `arcfs`,
  `rar`, `dfs`), neu `auto` ar gyfer beth bynnag y mae'n ei ddal; mae
  rhestr sy'n dechrau â `no` yn enwi'r rhai na chaiff y ddelwedd eu dal.
  Adnabyddir yr hyn y mae'r ddelwedd yn ei ddal o'i chynnwys, felly nid
  yw'r drefn yn dewis dim: fel UDF y gosodir disg sy'n dal UDF yn
  ogystal ag ISO 9660, oni bai bod yr ISO 9660 arni yn cadw cofnodion
  Rock Ridge neu RISC OS. Ni osodir delwedd nad yw'n dal yr un ohonynt,
  na rhestr nad yw'n enwi'r un math y mae delwedd ddisg yn ei ddal.
  Math rhanniad rhwydwaith yw `smb`, neu `smb3` fel y'i henwir gan y
  rhestr, neu `cifs` fel y'i henwir gan `mount.cifs`.
- `-o, --options <list>` — rhestr wedi'i gwahanu â choma o `ro`, `rw`
  (i'w darllen a'i hysgrifennu lle bo modd, y rhagosodiad), `noexec`,
  `loop` a `name=name`, yr enw y mae'r gyfrol i'w gymryd. Fel `noexec`
  a `loop` y gosodir delwedd beth bynnag; nid yw rhanniad yn cymryd
  `loop`.
  Ar gyfer rhanniad hefyd `user=defnyddiwr` (neu `parth\defnyddiwr` neu
  `parth/defnyddiwr`),
  `domain=parth`, `credentials=ffeil` — llinellau `username=`, `domain=` a
  `password=`, mewn ffeil sy'n eiddo i chi na chaiff neb arall ei darllen
  na'i hysgrifennu (modd `0600`) —, `port=porth` (445 os na roddir), a
  `vers=3.0`, `3.0.2` neu `3.1.1` (hefyd `3`, `3.02` a `3.11`), y fersiwn
  SMB hynaf a dderbynnir, na all ond codi'r hynaf a dderbynia'r cyfrifiadur
  hwn; gydag awdurdod gosod
  hefyd `shared`, `uid=` a `gid=` (enw neu rif), a `file_mode=` a
  `dir_mode=` (wythol), a phob rhan na roddir yn un y cyflwyniad preifat.
  Mae sillafiadau `mount.cifs` — `username=`, `dom=`, `workgroup=` a `cred=` — yn golygu'r un peth ag `user=`, `domain=` a `credentials=`, ac mae `seal` a `vers=default` yn dweud yr hyn yw pob gosodiad cyfran beth bynnag.
- `-v, --verbose` — dweud ble y gosodwyd y gyfrol.
- `-l, --show-labels` — derbynnir ar gyfer y rhestr, nad oes ganddi
  labeli i'w hychwanegu.
- `--list-held` — rhestru dim ond y cyfrolau sy'n dal newidiadau sy'n
  aros am `--replay-held` neu `--discard-held`.
- `--replay-held <name>` — ysgrifennu'r newidiadau y mae cyfrol yn eu
  dal i'w disg, os yw ei chynnwys yn dal i'w dangos heb newid; `name`
  yw enw'r gyfrol yn `/Storage`, cyfeiriadur y'i dangosir ynddo, neu ei
  gwreiddyn `id::`.
- `--discard-held <name>` — hepgor y newidiadau y mae cyfrol yn eu dal,
  gan gymryd ei disg fel y mae.
- `-h, -?, --help` — dangos cymorth byr y gorchymyn hwn ei hun.

## EXAMPLES

- `mount` — rhestru'r systemau ffeiliau wedi'u gosod.
- `mount Workbench.adf` — gosod delwedd ddisg hyblyg Amiga, yn
  `/Storage/workbench` os mai dyna'i label.
- `mount -r disc.iso /Storage/disc` — gosod delwedd ddisg i'w darllen
  yn unig fel `disc`.
- `mount -v -t adfs Elite.adl` — gosod delwedd ddisg hyblyg Acorn, gan
  ddweud ble.
- `mount Photos.zip` — gosod archif zip, i'w darllen a'i hysgrifennu lle
  cewch ysgrifennu iddi ac i'w ffolder.
- `mount -r backup.tar.gz /Storage/backup` — gosod archif tar wedi'i
  chywasgu i'w darllen yn unig fel `backup`.
- `mount --list-held` — rhestru'r cyfrolau y mae eu newidiadau'n aros
  am ateb.
- `mount --replay-held backup` — ysgrifennu'r newidiadau y mae
  `/Storage/backup` yn eu dal i'w disg.
- `mount //office/photos` — gosod y rhanniad `photos` gan `office` yn
  `/Storage/photos`, gan fewngofnodi fel chi.
- `mount -o user=ada,domain=OFFICE //office/photos /Storage/work` — ei
  osod fel `ada` o'r parth `OFFICE`, gyda'r enw `work`.

## EXIT STATUS

- `0` — ysgrifennwyd y rhestr, gosodwyd y gyfrol, neu ysgrifennwyd neu
  hepgorwyd ei newidiadau a ddaliwyd (neu ysgrifennwyd y cymorth byr).
- `1` — ni ddeallwyd y llinell orchymyn, gwrthodwyd ffeil manylion
  mewngofnodi, neu ni chewch wneud yr hyn a ofynnwyd.
- `2` — ni ellid darllen y rhestr osodiadau na'ch cyfrif eich hun, neu
  ni ellid ysgrifennu i'r derfynell.
- `32` — ni osodwyd y ddelwedd na'r rhanniad, neu ni ysgrifennwyd ac ni
  hepgorwyd newidiadau'r gyfrol.

## ENVIRONMENT

- `LANG` — y locale a ffefrir ar gyfer y cymorth byr (tag BCP-47 fel
  `fr-FR`).

## SEE ALSO

- `unmount`
- `smbtree`
- `df`
- `man`
