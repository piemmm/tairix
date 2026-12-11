## NAME

smbtree — die Rechner im Netzwerk auflisten, die Freigaben anbieten, oder die Freigaben eines Rechners

## SYNOPSIS

`smbtree [-S | -D] [-t seconds]`

`smbtree [-a] [-U user] [-W domain] [-A file] [-p port] host...`

## DESCRIPTION

Ohne Operanden sucht es fünf Sekunden lang, oder so lange wie `-t` angibt,
nach den Rechnern in Ihrem Netzwerk, die Dateifreigaben anbieten —
solchen, die eine über Multicast-DNS bekannt geben, und Windows-Rechnern,
die sich über WS-Discovery melden — und listet jeden gefundenen als
`\\name` mit der Stelle, an der er erreichbar ist, seiner Adresse oder
seinem Hostnamen, unter der Arbeitsgruppe oder Domäne auf, der er nach
eigener Angabe angehört. Ein Rechner, dessen Name Schriftsysteme so
mischt, wie es eine Täuschung täte, wird mit `[Name mixes scripts]`
markiert. Die Suche nach Rechnern fragt nie nach einem Passwort und hängt
nichts ein. Mit `-D` werden nur die Arbeitsgruppen und Domänen
aufgelistet.

Mit `host`-Operanden meldet es sich bei jedem Rechner an und listet
darunter seine Datenträgerfreigaben auf, als `\\rechner\freigabe` mit der
Beschreibung, die der Server ihr gibt. Ein Rechner wird als `host` oder
`//host` geschrieben; eine IPv6-Adresse steht in eckigen Klammern, mit der
Verbindung, an der eine link-lokale Adresse liegt: `[fe80::1%eth0]`. Das
Konto ist das von `-U` genannte, sonst das einer Anmeldedatei `-A`, sonst
Ihr eigenes. Ein Passwort wird am Terminal für jeden Rechner der Reihe nach
abgefragt, mit einer Eingabeaufforderung, die ihn nennt, ohne dass beim
Tippen etwas angezeigt wird, außer die Anmeldedatei enthält das Passwort
für dieses Konto; ein Passwort wird nie auf der Befehlszeile angegeben,
und ein eingetipptes wird nur von einem Terminal gelesen.

Jede Sitzung ist verschlüsselt, mit SMB 3.0 oder neuer: ein Server, der
weniger oder nur Gastzugang anbietet, wird nicht aufgelistet, und
`smbtree` nennt den Grund. Die besonderen Freigaben, die ein Server für
seine Verwaltung hält (`C$`, `ADMIN$`), werden nur mit `-a` aufgelistet.
Namen und Beschreibungen schreibt der Server, daher wird ein Zeichen, das
unsichtbar wäre oder das Terminal verändern könnte, als Ersatzzeichen
(U+FFFD) gezeigt.

Was eine Auflistung auslässt — Rechner über das hinaus, was eine Quelle
höchstens zeigen darf, die besonderen Freigaben, eine Freigabe, deren
Namen kein Einhängen annehmen kann, Freigaben nach den ersten 256 — wird
im Standard-Informationsstrom (Deskriptor 3) gemeldet, nie stillschweigend
ausgelassen.

## OPTIONS

- `-a, --all` — auch die besonderen Freigaben (`C$`, `ADMIN$`) auflisten.
- `-S, --servers` — die Rechner unter ihren Arbeitsgruppen und Domänen
  auflisten, wie ohne Option.
- `-D, --domains` — nur die Arbeitsgruppen und Domänen auflisten, denen
  die Rechner angehören.
- `-t, --timeout <seconds>` — wie lange nach Rechnern gesucht wird, 1 bis
  60 Sekunden; ohne Angabe 5.
- `-U, --user <user>` — das Konto für die Anmeldung, `benutzer`,
  `domäne\benutzer` oder `domäne/benutzer`.
- `-W, --workgroup <domain>` — die Domäne des Kontos.
- `-A, --authentication-file <file>` — Konto, Domäne und Passwort aus
  `file` lesen: Zeilen `username=`, `domain=` und `password=`. Die Datei
  muss Ihre eigene sein und darf von niemandem sonst gelesen oder
  geschrieben werden können (Modus `0600`).
- `-p, --port <port>` — der Port, auf dem die Rechner SMB anbieten; ohne
  Angabe 445.
- `-h, -?, --help` — die eigene Kurzhilfe dieses Befehls anzeigen.

## EXAMPLES

- `smbtree` — die Rechner im Netzwerk auflisten, die Freigaben anbieten.
- `smbtree -D` — die Arbeitsgruppen und Domänen im Netzwerk auflisten.
- `smbtree office` — die Freigaben von `office` auflisten, angemeldet als
  Sie selbst.
- `smbtree -a -U ada -W OFFICE office` — alle Freigaben von `office`
  auflisten, auch die besonderen, als `ada` der Domäne `OFFICE`.
- `smbtree -A nas.credentials nas.local` — die Freigaben von `nas.local`
  auflisten, Konto und Passwort aus einer Datei gelesen.

## EXIT STATUS

- `0` — die Auflistung wurde geschrieben (oder die Kurzhilfe wurde
  geschrieben).
- `1` — die Befehlszeile wurde nicht verstanden, das Netzwerk konnte nicht
  durchsucht werden, oder die Freigaben eines Rechners konnten nicht
  aufgelistet werden.
- `2` — das Terminal konnte nicht beschrieben werden.

## ENVIRONMENT

- `LANG` — das bevorzugte Gebietsschema für die Kurzhilfe (ein BCP-47-Tag
  wie `fr-FR`).

## SEE ALSO

- `mount`
- `unmount`
- `dns-sd`
- `man`
