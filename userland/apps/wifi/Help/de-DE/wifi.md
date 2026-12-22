## NAME

wifi — das WLAN dieses Computers anzeigen und ändern

## SYNOPSIS

`wifi [status] [-i <iface>]`

`wifi scan [-i <iface>]`

`wifi list [-i <iface>]`

`wifi connect <network> [-i <iface>] [--hidden] [--open] [--no-save] [--no-autojoin] [--private | --hardware-address] [--passphrase-file=<file>]`

`wifi disconnect [-i <iface>]`

`wifi known`

`wifi forget <network> [--open]`

`wifi autojoin <network> on|off [--open]`

`wifi private <network> on|off [--open]`

`wifi radio [on|off] [-i <iface>]`

## DESCRIPTION

`status`, der Befehl, wenn keiner angegeben ist, zeigt jede WLAN-Schnittstelle:
ob sie aus, untätig, beim Suchen, beim Verbinden, verbunden oder beim Trennen
ist und für das verbundene Netz seinen Namen, seine Sicherheit, das Signal in
dBm und als Qualität, Kanal und Band, den Zugangspunkt, die Adresse, von der
aus verbunden wurde — die private Adresse des Netzes oder die eigene der
Schnittstelle — und die Senderate. Eine fehlgeschlagene Verbindung wird mit
ihrem Grund gezeigt.

`scan` lässt die Schnittstelle suchen, wartet, bis die Suche fertig ist, und
listet, was sie gefunden hat; `list` listet, was die letzte Suche fand, ohne
zu suchen. Jedes Netz ist eine Zeile: `*` kennzeichnet das verbundene und `+`
ein gemerktes, dann folgen das stärkste Signal in dBm, seine Qualität, die
Sicherheit, die Bänder, auf denen es gehört wurde, und zuletzt sein Name, der
Rest der Zeile.

`connect` verbindet mit einem Netz und wartet, um zu sagen, wie die Verbindung
ausging. Das Netz dieses Namens in Reichweite wird verbunden: das gesicherte,
wenn sich ein gesichertes und ein offenes Netz den Namen teilen, außer
`--open` ist angegeben. Ein gemerktes Netz außer Reichweite wird gesucht; eines,
das weder in Reichweite noch gemerkt ist, wird einmal gesucht. Ein Netz, das
seinen Namen verbirgt, wird mit `--hidden` verbunden, als gesichertes, außer
`--open` ist angegeben.

Die Passphrase eines gesicherten Netzes wird ohne Echo erfragt oder aus der
Datei gelesen, die `--passphrase-file` nennt: einer regulären Datei von Ihnen,
die sonst niemand lesen oder schreiben darf und die die Passphrase in ihrer
einen Zeile enthält. Ein gemerktes Netz wird mit der gemerkten Passphrase
verbunden, außer eine Datei gibt eine andere. Ein WPA2-Netz nimmt 8 bis 63
ASCII-Zeichen oder 64 Hexadezimalziffern; ein WPA3-Netz nimmt ein Passwort
von bis zu 256 Oktetten.

Ein verbundenes Netz wird gemerkt und in Reichweite von selbst wieder
verbunden, außer `--no-save` oder `--no-autojoin` sagt es anders. Verbunden
wird von seiner privaten Adresse aus, einer Adresse allein für dieses Netz,
außer die Einstellungen der Maschine sagen es anders oder `--hardware-address`
verlangt die eigene der Schnittstelle.

`disconnect` trennt das verbundene Netz; von selbst wird nichts mehr
verbunden, bis eine Verbindung verlangt oder das Funkmodul aus- und wieder
eingeschaltet wird. `radio` zeigt, ob das Funkmodul jeder Schnittstelle an
ist, oder schaltet eines an oder aus; das Funkmodul bleibt über Neustarts so,
wie es gesetzt wurde.

`known` listet die gemerkten Netze: die Sicherheit jedes, ob es von selbst
verbunden wird, ob von seiner privaten Adresse aus und ob es seinen Namen
verbirgt. Eine Passphrase wird nie gezeigt. `forget` vergisst eines,
`autojoin` schaltet sein selbsttätiges Verbinden an oder aus und `private`
das Verbinden von seiner privaten Adresse aus; gemeint ist das gesicherte Netz
des angegebenen Namens, außer `--open` ist angegeben.

Ein Befehl, der auf eine Schnittstelle wirkt, wirkt auf die einzige; auf einem
Computer mit mehreren nennt `-i` sie. Der Name eines Netzes wird geschrieben,
wie die Listen ihn schreiben: als Text, aber mit verdoppeltem Backslash und
jedem Oktett, das kein Text ist oder auf ein Terminal wirken könnte, als
`\xHH`.

Wer das WLAN ändern darf, entscheidet der Drahtlosdienst: die Person an diesem
Computer — die Anmeldung, die seinen Bildschirm hält, oder, solange keine ihn
hält, eine an seiner Textkonsole — und ein Administrator von überall. Die
Einstellung `wireless.control` der Maschine kann Änderungen allein
Administratoren überlassen; `configure` setzt sie, mit `wireless.country` und
`wireless.private-address`.

Auf der Standardinformation (fd 3) schreibt `wifi` einen `schema`-Datensatz,
wenn ein ausgegebener Name ein maskiertes Oktett enthält, einen
`suggestion`-Datensatz, wenn das Funkmodul aus ist oder eine gemerkte
Passphrase abgelehnt wurde, und einen `context`-Datensatz, wenn ein offenes
Netz den Namen des gesicherten teilt, mit dem verbunden wird.

## OPTIONS

- `-i IFACE, --interface=IFACE` — die Schnittstelle, auf die gewirkt wird, wie `wifi status` sie nennt.
- `--hidden` — mit `connect`: das Netz verbirgt seinen Namen; nach ihm wird mit Namen gefragt.
- `--open` — das offene Netz des angegebenen Namens statt des gesicherten.
- `--no-save` — mit `connect`: das Netz nicht merken.
- `--no-autojoin` — mit `connect`: das Netz merken, aber nicht von selbst wieder verbinden.
- `--private` — mit `connect`: von der privaten Adresse des Netzes aus verbinden.
- `--hardware-address` — mit `connect`: von der eigenen Adresse der Schnittstelle aus verbinden.
- `--passphrase-file=FILE` — mit `connect`: die Passphrase aus `FILE` lesen.
- `-h, -?, --help` — die eigene Kurzhilfe dieses Befehls zeigen.
- `--version` — die Version zeigen und beenden.

## EXAMPLES

- `wifi` — die Verbindung jeder Schnittstelle zeigen.
- `wifi scan` — suchen und die Netze in Reichweite listen.
- `wifi connect home` — mit `home` verbinden und nach seiner Passphrase fragen.
- `wifi connect --hidden attic` — mit einem Netz verbinden, das seinen Namen verbirgt.
- `wifi connect --passphrase-file=home.pass home` — mit der in `home.pass` aufbewahrten Passphrase verbinden.
- `wifi autojoin cafe off --open` — das offene Netz `cafe` nicht mehr von selbst verbinden.
- `wifi radio off` — das Funkmodul ausschalten.

## EXIT STATUS

- `0` — der Befehl wurde ausgeführt; bei `connect` wurde das Netz verbunden.
- `1` — er wurde abgelehnt, ist fehlgeschlagen oder konnte nicht ausgeführt
  werden, mit dem Grund auf der Standardfehlerausgabe. Eine nicht verstandene
  Befehlszeile endet ebenfalls mit `1`.

## ENVIRONMENT

- `LANG` — die bevorzugte Sprache der Kurzhilfe (ein BCP-47-Tag wie `fr-FR`).

## SEE ALSO

- `configure`
- `sysinfo`
- `man`
