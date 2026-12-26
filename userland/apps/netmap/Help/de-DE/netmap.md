## NAME

netmap — Netzwerkkarte und Bestandsaufnahme

## SYNOPSIS

`netmap`

## DESCRIPTION

Öffnet ein Fenster, das die Netzwerke kartiert, mit denen dieser Rechner
verbunden ist: seine Netzwerkschnittstellen, die Subnetze, in denen sie
liegen, die Hosts, die sein Nachbarcache auf jedem gesehen hat, die Router,
über die seine Routen führen, und das Standard-Gateway, das über das lokale
Netz hinausführt. Jedes Element wird als Symbol auf einer Scheibe in der Farbe
seiner Art gezeichnet — Rechner blau, Router orange, Drucker violett, Speicher
türkis, Telefone grün —, und jede Linie trägt die Farbe dessen, wohin sie
führt. Ein Host, dessen Betriebssystem die Karte erkennt, trägt dessen Emblem,
und eine Leuchte neben einem Host oder einer Schnittstelle zeigt, ob er
zuletzt erreichbar war (grün) oder nicht (rot).

Jede Netzwerkverbindung hat ein eigenes Feld: oben ihre Schnittstelle, die
Netze daran und ihre Router, darunter die Hosts in Gruppen nach dem, was sie
sind — Server und Speicher, Rechner, Telefone, Drucker, vernetzte Geräte und
solche, die die Karte nicht erkennt. Ein Gerät erscheint einmal, gleich welche
Adressen es hat. Die Netze, die über einen Router erreicht werden, und alles
jenseits des Standard-Gateways stehen über dem Feld, verbunden mit dem Router,
der dorthin führt.

Ziehen Sie mit der Haupttaste, drehen Sie das Mausrad, scrollen Sie mit zwei
Fingern auf einem Touchpad oder benutzen Sie die Bildlaufleisten, die
Pfeiltasten, `Page Up` und `Page Down`, um sich auf der Karte zu bewegen.
Halten Sie `Ctrl` und drehen Sie das Rad, oder ziehen Sie auf einem Touchpad
oder Touchscreen die Finger zusammen und auseinander, um um den Punkt unter
dem Zeiger zu zoomen; mit `Home` kehren Sie zum Anfang der Karte in ihrer
eigenen Größe zurück, und mit *Fit Map to Window* in einem ihrer Menüs sehen
Sie sie ganz auf einmal. Klicken Sie auf einen Knoten, um zu sehen, was über
ihn bekannt ist — seine Adressen, seine Hardwareadresse und seinen Hersteller,
seine Erreichbarkeit und welche Art Gerät er zu sein scheint und was darauf
läuft, samt wie sicher sich die Karte ist und warum —, und klicken Sie auf
eine leere Stelle, um die Details wieder zu schließen.

Ein Host, der Dienste anbietet, trägt ihre Anzahl auf einem kleinen Abzeichen.
Lassen Sie den Zeiger auf einem Knoten ruhen, um seinen vollen Namen zu sehen,
und auf einem solchen Host, um seine Dienste genannt zu bekommen; klicken Sie
auf den Host, um seine Dienste neben ihm aufzulisten, und klicken Sie erneut
darauf, klicken Sie anderswohin oder drücken Sie `Escape`, um sie wieder
einzuklappen. Klicken Sie mit der Nebentaste auf einen Knoten, um sein Menü zu
öffnen: seine Dienste zeigen oder ausblenden oder seine Adresse, seinen Namen
oder seine Hardwareadresse kopieren — bei einem Dienst seine Adresse mit Port,
bei einem Webdienst seine URL.

Die Karte wird über die Systeminformations-API und den Erkennungsdienst
gelesen, und ihre Hosts werden von den eingestellten DNS-Servern benannt oder
mit dem Namen, den sich die Geräte selbst geben. Sie wird alle paar Sekunden
neu gelesen, solange ihr Fenster offen ist. Außerdem sammelt sie die Dienste,
die Geräte im lokalen Netz anbieten — Drucker, Dateifreigaben, Mediaplayer —,
und ordnet jeden dem Host zu, der ihn anbietet. Schnittstellenadressen und
Routen erfordern `CAP_SYSINFO_GLOBAL`; Hardwareadressen und der Nachbarcache
erfordern `CAP_SYSINFO_HW`; angebotene Dienste erfordern
`CAP_NET_DISCOVER_ALL`; das Benennen von Hosts per DNS erfordert `CAP_NET`.
Fehlt eine davon, sagt die Karte, was sie nicht zeigen kann, und zeichnet den
Rest.

Solange ihr Fenster offen ist, prüft die Karte auch, welche Hosts antworten.
Sie sendet eine Echo-Anfrage an jeden ihr bekannten Host und an jede Adresse
jedes kleinen Netzes, mit dem dieser Rechner verbunden ist, und sucht auf den
antwortenden Hosts nach bekannten Diensten — Web, Dateifreigabe, Drucken,
Fernanmeldung. Sie prüft keinen Host außerhalb der Netze, mit denen dieser
Rechner verbunden ist, und fragt jeden etwa alle fünf Minuten erneut. Wählen
Sie *Probe Settings…* in einem ihrer Menüs, um das zu ändern: *Polite*, die
Voreinstellung, ist zurückhaltend; *Thorough* ist schneller und erfasst
größere Netze; *Off* sendet nichts. Das Prüfen erfordert `CAP_NET_RAW`.

Netmap wird aus der Programmbibliothek des Desktops oder per Name aus einer
Shell gestartet und benötigt eine laufende grafische Sitzung; ohne sie meldet es
die Ablehnung auf dem Standardfehlerstrom und beendet sich.

## EXIT STATUS

Null nach Beenden; ungleich null, wenn der Fensterkanal oder der gemeinsame
Bildbereich verweigert wurde (der Grund steht auf dem Standardfehlerstrom).
