## NAME

mount — die eingehängten Dateisysteme auflisten oder ein Datenträgerabbild, ein Archiv oder eine Netzwerkfreigabe einhängen

## SYNOPSIS

`mount`

`mount [option...] image [target]`

`mount [option...] //host/share [target]`

`mount --list-held`

`mount --replay-held name`

`mount --discard-held name`

## DESCRIPTION

Ohne Operanden werden die eingehängten Dateisysteme aufgelistet, eine
Zeile `source on target type fstype (options)` je Ort, an dem ein
Datenträger gezeigt wird. `-t` listet dann nur die Typen auf, die seine
kommagetrennte Liste nennt; eine Liste, die mit `no` beginnt, listet
jeden Typ, den sie nicht nennt.

Mit einem `image`-Operanden wird der Datenträger eingehängt, den diese
Abbilddatei enthält: eine ISO-9660- oder UDF-Disc (`.iso`), eine
Acorn-ADFS- oder AmigaDOS-Diskette (`.adf`, `.adl`, `.adm`, `.ads`),
eine AmigaDOS-Festplattenpartition (`.hdf`) oder ein FAT32-Datenträger.
Was das Abbild enthält, wird an seinem Inhalt erkannt, nie an seinem
Namen. Der Datenträger wird allein für Sie unter `/Storage/name`
eingehängt, benannt nach seiner Datenträgerbezeichnung oder ersatzweise
nach dem Dateinamen des Abbilds; niemand sonst darf ihn öffnen. Er wird
beschreibbar eingehängt, sofern Sie in das Abbild schreiben dürfen und
sein Format das Schreiben unterstützt, andernfalls schreibgeschützt,
worauf `mount` mit einer Warnung hinweist. Ein aus einem Abbild
eingehängter Datenträger führt nie Programme aus.

Ein `target` der Form `/Storage/name` hängt den Datenträger unter
diesem Namen ein. Jedes andere `target`, ein leeres eigenes Verzeichnis
unter `/Users` oder auf einem Datenträger in `/Storage`, zeigt den
Datenträger zusätzlich dort; ein Verzeichnis auf einem FAT32- oder
ADFS-Datenträger kann ihn nicht zeigen.

Ein Archiv wird ebenso eingehängt, wobei seine Einträge die Dateien und
Ordner des Datenträgers bilden: ein zip-Archiv (`.zip`), ein tar-Archiv,
unkomprimiert oder mit gzip oder bzip2 komprimiert (`.tar`, `.tar.gz`,
`.tgz`, `.tar.bz2`), eine einzelne, mit gzip oder bzip2 komprimierte
Datei (`.gz`, `.bz2`), ein Spark- oder ArcFS-Archiv von RISC OS (`.spk`,
`.arc`) oder ein RAR-Archiv (`.rar`). RISC-OS-Dateitypen und -Attribute
werden mit jedem Eintrag mitgeführt. Änderungen werden gespeichert,
indem die Archivdatei ersetzt wird; daher wird ein Archiv nur dann
beschreibbar eingehängt, wenn Sie sowohl in die Datei als auch in den
Ordner, in dem sie liegt, schreiben dürfen. Ein RAR-Archiv wird stets
schreibgeschützt eingehängt. Ein auf mehrere Teile aufgeteiltes Archiv
oder eines mit verschlüsselten Namen wird nicht eingehängt, und ein
verschlüsselter Eintrag kann nicht gelesen werden.

Ein Diskettenabbild des BBC Micro (`.ssd`, `.dsd`) wird als Datenträger
mit den Dateien darauf eingehängt, jede so benannt, wie das eigene
Dateisystem der Diskette sie benennt: ihr Verzeichnis, ein Punkt, dann
ihr Name (`$.ELITE`); ein doppelseitiges `.dsd`-Abbild zeigt seine
beiden Seiten als die Ordner `Drive 0` und `Drive 2`. Die Lade- und die
Ausführungsadresse einer Datei werden mit ihr mitgeführt, und eine
Änderung wird so auf die Diskette geschrieben, wie der BBC Micro sie
schreiben würde, wobei alle übrigen Sektoren bleiben, wie sie waren.

Der Datenträger bleibt eingehängt, bis Sie ihn mit `unmount` aushängen
oder Ihre Anmeldesitzung endet. Ein Abbild, das eine partitionierte
Platte, eine Platte eines RAID-Verbunds oder ein Dateisystem enthält,
dessen verzeichnete Eigentümer stets gelten (ext2, ext3, ext4, ARXFS),
wird nicht eingehängt, und `mount` nennt den Grund.

Eine Platte, die zurückgesteckt wurde, während sie noch Änderungen
hielt, die noch nicht auf sie geschrieben waren, wird schreibgeschützt
eingehängt und die Änderungen bleiben erhalten, wenn ihr Gerät nicht
zeigen kann, dass es dieselbe Platte und keine Kopie ist; die
Auflistung kennzeichnet sie mit `[replay-unconfirmed]`, und
`--list-held` listet nur solche Datenträger auf. `--replay-held`
schreibt die Änderungen auf sie, sofern ihr Inhalt zeigt, dass sie
seither unverändert ist; `--discard-held` verwirft sie und nimmt die
Platte, wie sie ist. In beiden Fällen wird der Datenträger erneut
eingehängt, beschreibbar, wo das möglich ist. Antworten erfordert die
Einhängebefugnis (`CAP_FS_MOUNT`); bei einer Wechselplatte fragt der
Desktop zudem den Benutzer am Computer.

Ein Operand `//host/share` hängt eine Netzwerkfreigabe ein, mit oder ohne
`-t smb`. Der Netzwerkfreigabedienst meldet sich verschlüsselt über SMB 3
beim Rechner an, und die Freigabe erscheint unter `/Storage/name`, benannt
nach dem Namen der Freigabe, sofern `-o name=` oder ein Ziel
`/Storage/name` sie nicht benennt, und wie ein Abbild auch in einem
Verzeichnis `target`. Der Rechner ist ein Name, eine Adresse oder eine
IPv6-Adresse in eckigen Klammern mit ihrer Verbindung, `[fe80::1%eth0]`.

Das Konto ist das von `-o user=` genannte, sonst das einer Datei `-o
credentials=`, sonst Ihr eigenes, und das Passwort wird am Terminal
abgefragt, ohne dass beim Tippen etwas angezeigt wird, außer die
Anmeldedatei enthält das Passwort für dieses Konto: ein Passwort wird nie
auf der Befehlszeile angegeben, und ein eingetipptes wird nur von einem
Terminal gelesen. Eine Freigabe wird
nur für Sie eingehängt, welche Eigentümer der Server auch verzeichnet:
ihre Ordner sind `rwx------` und ihre Dateien `rw-------`, sodass niemand
sonst sie über Ihre Anmeldung erreicht. Mit der Einhängebefugnis
(`CAP_FS_MOUNT`) zeigt `-o shared` sie stattdessen der Speichergruppe, und
`uid=`, `gid=`, `file_mode=` und `dir_mode=` wie angegeben; ohne sie
weist `mount` diese ab, bevor es nach einem Passwort fragt. Eine Freigabe
führt nie Programme aus und bleibt eingehängt, bis Sie sie mit `unmount`
lösen oder Ihre Sitzung endet; ihre Verbindung wird neu aufgebaut, wenn
das Netzwerk zurückkehrt.

## OPTIONS

- `-r, --read-only` — den Datenträger schreibgeschützt einhängen (wie
  `-o ro`).
- `-w, --rw, --read-write` — den Datenträger beschreibbar oder gar
  nicht einhängen: Ein Abbild, in das Sie nicht schreiben dürfen oder
  dessen Dateisystem das Schreiben nicht unterstützt, wird nicht
  eingehängt. Ein späteres `-r` nimmt dies zurück; ein späteres `-o ro`
  oder `-o rw` tut dies nicht. Von `-r`, `-w`, `-o ro` und `-o rw`
  entscheidet die letzte Angabe, ob er schreibgeschützt ist.
- `-t, --types <list>` — die Dateisysteme, kommagetrennt, von denen das
  Abbild eines enthalten muss, benannt wie in der Einhängeliste
  (`iso9660`, `udf`, `adfs`, `affs`, `fat32`, `zip`, `tar`, `tar.gz`,
  `tar.bz2`, `gzip`, `bzip2`, `spark`, `arcfs`, `rar`, `dfs`), oder
  `auto` für das, was es enthält; eine Liste, die mit `no` beginnt,
  nennt diejenigen, die es nicht enthalten darf. Was das Abbild enthält,
  wird an seinem Inhalt erkannt, daher wählt die Reihenfolge nichts aus:
  Eine Disc, die sowohl UDF als auch ISO 9660 enthält, wird als UDF
  eingehängt, es sei denn, ihr ISO-9660-Dateisystem enthält
  Rock-Ridge- oder RISC-OS-Datensätze. Enthält das Abbild keines dieser
  Dateisysteme oder nennt die Liste keinen Typ, den ein
  Datenträgerabbild enthält, wird es nicht eingehängt.
  Der Typ einer Netzwerkfreigabe ist `smb`, oder `smb3`, wie die
  Auflistung ihn nennt, oder `cifs`, wie `mount.cifs` ihn nennt.
- `-o, --options <list>` — eine kommagetrennte Liste aus `ro`, `rw`
  (beschreibbar, sofern das möglich ist; die Voreinstellung), `noexec`,
  `loop` und `name=name`, dem Namen, den der Datenträger erhalten soll.
  Als `noexec` und `loop` wird ein Abbild ohnehin eingehängt; eine
  Freigabe nimmt kein `loop`.
  Für eine Freigabe außerdem `user=benutzer` (oder `domäne\benutzer` oder `domäne/benutzer`),
  `domain=domäne`, `credentials=datei` — Zeilen `username=`, `domain=` und
  `password=` in einer eigenen Datei, die niemand sonst lesen oder
  schreiben darf (Modus `0600`) —, `port=port` (ohne Angabe 445) und
  `vers=3.0`, `3.0.2` oder `3.1.1` (auch `3`, `3.02` und `3.11`), die
  älteste angenommene SMB-Version, die die älteste von diesem Rechner
  angenommene nur anheben kann; mit der
  Einhängebefugnis auch `shared`, `uid=` und `gid=` (ein Name oder eine
  Zahl) sowie `file_mode=` und `dir_mode=` (oktal), wobei jeder nicht
  angegebene Teil der der privaten Darstellung ist.
  Die Schreibweisen von `mount.cifs` — `username=`, `dom=`, `workgroup=` und `cred=` — bedeuten dasselbe wie `user=`, `domain=` und `credentials=`, und `seal` und `vers=default` sagen, was jede Freigabe ohnehin ist.
- `-v, --verbose` — melden, wo der Datenträger eingehängt wurde.
- `-l, --show-labels` — für die Auflistung angenommen, die keine
  Bezeichnungen hinzuzufügen hat.
- `--list-held` — nur die Datenträger auflisten, deren Änderungen auf
  `--replay-held` oder `--discard-held` warten.
- `--replay-held <name>` — die Änderungen, die ein Datenträger hält,
  auf seine Platte schreiben, sofern ihr Inhalt sie noch als
  unverändert zeigt; `name` ist der Name des Datenträgers in
  `/Storage`, ein Verzeichnis, an dem er gezeigt wird, oder seine
  `id::`-Wurzel.
- `--discard-held <name>` — die Änderungen, die ein Datenträger hält,
  verwerfen und seine Platte nehmen, wie sie ist.
- `-h, -?, --help` — die Kurzhilfe dieses Befehls anzeigen.

## EXAMPLES

- `mount` — die eingehängten Dateisysteme auflisten.
- `mount Workbench.adf` — ein Amiga-Diskettenabbild unter
  `/Storage/workbench` einhängen, sofern das seine
  Datenträgerbezeichnung ist.
- `mount -r disc.iso /Storage/disc` — ein Disc-Abbild schreibgeschützt
  als `disc` einhängen.
- `mount -v -t adfs Elite.adl` — ein Acorn-Diskettenabbild einhängen
  und melden, wo.
- `mount Photos.zip` — ein zip-Archiv einhängen, beschreibbar, sofern
  Sie in das Archiv und seinen Ordner schreiben dürfen.
- `mount -r backup.tar.gz /Storage/backup` — ein komprimiertes
  tar-Archiv schreibgeschützt als `backup` einhängen.
- `mount --list-held` — die Datenträger auflisten, deren Änderungen
  auf eine Antwort warten.
- `mount --replay-held backup` — die Änderungen, die
  `/Storage/backup` hält, auf seine Platte schreiben.
- `mount //office/photos` — die Freigabe `photos` von `office` unter
  `/Storage/photos` einhängen, angemeldet als Sie selbst.
- `mount -o user=ada,domain=OFFICE //office/photos /Storage/work` — sie
  als `ada` der Domäne `OFFICE` unter dem Namen `work` einhängen.

## EXIT STATUS

- `0` — die Auflistung wurde ausgegeben, der Datenträger eingehängt
  oder seine gehaltenen Änderungen geschrieben oder verworfen (oder
  die Kurzhilfe wurde ausgegeben).
- `1` — die Befehlszeile wurde nicht verstanden, eine Anmeldedatei wurde
  abgelehnt, oder Sie dürfen nicht tun, worum gebeten wurde.
- `2` — die Einhängeliste oder Ihr eigenes Konto konnte nicht gelesen
  werden, oder die Ausgabe auf das Terminal schlug fehl.
- `32` — das Abbild oder die Freigabe wurde nicht eingehängt, oder die
  Änderungen des Datenträgers wurden weder geschrieben noch verworfen.

## ENVIRONMENT

- `LANG` — das bevorzugte Gebietsschema für die Kurzhilfe (ein
  BCP-47-Kennzeichen wie `fr-FR`).

## SEE ALSO

- `unmount`
- `smbtree`
- `df`
- `man`
