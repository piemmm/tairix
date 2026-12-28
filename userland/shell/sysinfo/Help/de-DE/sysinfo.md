## NAME

sysinfo — Systeminformationen abfragen

## SYNOPSIS

`sysinfo <query>`

## DESCRIPTION

Stellt eine typisierte Abfrage an die Systeminformations-API und gibt
die Antwort aus. TAIRiX hat kein `/proc` und kein `/sys`: dieser Befehl
ist das Terminal-Gesicht derselben versionierten, durch Capabilities
geprüften API, die jedes Programm benutzt, und kein Pfad umgeht die
Capability-Prüfung.

Die Abfragen:

- `processes`, `ps` — Prozesse auflisten, eine Zeile pro Prozess.
- `memory`, `mem` — Kernel-Speicherstatistiken (benötigt
  `CAP_SYSINFO_KERNEL`).
- `hardware`, `hw` — der erkannte Hardwarebaum und eine Zeile je
  Grafikgerät und je GPU: Auslastung, Takt und Speicher (benötigt
  `CAP_SYSINFO_HW`).
- `identity`, `id` — Maschinenidentität und OS-Version.
- `uptime` — Zeit seit dem Start und die Startzeit als Wanduhrzeit.
- `limits`, `rlimits` — die eigenen wirksamen Ressourcenlimits und ihre
  aktuelle Nutzung.
- `seats` — das Sitzinventar: der Besitzer jedes Displays und seine
  Vordergrundkonsole (benötigt `CAP_SYSINFO_HW`).
- `pressure` — die Live-Speicherdruckanzeige: Band, Wasserstände und
  Übergangszähler (benötigt `CAP_SYSINFO_KERNEL`).
- `reclaim` — das Register der rückgewinnbaren Caches, eine Zeile pro
  Klasse (benötigt `CAP_SYSINFO_KERNEL`).
- `ramzip` — die Zähler der komprimierten Speicherstufe (benötigt
  `CAP_SYSINFO_KERNEL`).
- `cpu` — Warteschlangentiefe, Kontextwechsel und Präemptionen je CPU
  (benötigt `CAP_SYSINFO_KERNEL`).
- `cpuinfo` — der Prozessorbericht je CPU (eine Obermenge von
  `/proc/cpuinfo`): Modell/Hersteller, Leistungsklasse, ISA-Erweiterungs-
  Flags, das rohe Identitätsregister, die live gemessene Kerntaktrate (in
  MHz — oder ein ehrliches „unknown“, wo es keinen Kerntaktzähler gibt)
  und die feste Referenz-/Zeitbasisfrequenz. Öffentliche
  Hardware-Fakten, keine Capability erforderlich.
- `irq`, `irqs` — die IRQ-Tabelle des Kernels: eine Zeile je gebundener
  Interrupt-Leitung — ihre Kennung, die besitzende Treiber-Task, die
  Anzahl der Interrupts seit dem Start und ob die Leitung unter
  Quarantäne steht (benötigt `CAP_SYSINFO_HW`).
- `frames` — was die zusammengesetzten Frames jeder Desktop-Sitzung
  gekostet haben: eine Zeile je veröffentlichender Sitzung — die Pixel,
  die ihre Frames neu zusammengesetzt haben, und der Mittelwert je Frame,
  das Überzeichnungsvielfache (Ebenenbeiträge je beschädigtem Pixel), der
  Anteil, der durch Kopieren eines deckenden Laufs erledigt wurde, die
  Pixel, die eine neu berechnete Milchglas-Hinterlegung erneut
  weichgezeichnet hat, die für den Scan-out umgewandelten Pixel, der
  teuerste einzelne Frame und sein Anteil am Bildschirm, die
  Treiberaufrufe, mit denen sie ausgegeben wurden, sowie Treffer und
  Fehlschläge des Caches der Fensterdekoration. Das sind die eigenen
  Zahlen des Desktops — nur ein Prozess, der einen Compositor hält, kann
  Pixel zählen —, daher nennt jede Zeile den vom Dienst bestätigten
  Herausgeber, und eine Sitzung, die nichts veröffentlicht hat, ergibt
  keine Zeile (benötigt `CAP_SYSINFO_GLOBAL`).
- `storage`, `io` — drei Tabellen je Datenträger, in jeder eine Zeile je
  fehlerbewusstem blockgestütztem Datenträger, gekennzeichnet durch ein
  Präfix seiner dauerhaften Kennung und mit dem Gerät, das ihn bedient.
  Diese Identität ist der bedienende Blockdienst-Endpunkt, wo ein Treiber
  im Benutzerbereich das Gerät bedient, und eine reservierte
  kernelgesteuerte Identität, wo der Kernel es selbst steuert — die
  Platte, von der die Maschine gestartet ist und die überhaupt keinen
  bedienenden Endpunkt hat. **Dienst** nennt zusätzlich das Gerät: den
  Kurznamen, den sein eigener Treiber angibt (`virtio-blk`, `emmc2`,
  `usb-msd`), oder `-`, wo er keinen angibt. Diese Tabelle enthält die
  kumulierten Bytes, abgeschlossenen Anfragen und die Belegtzeit des
  Geräts, aus deren Differenzen ein Leser Durchsatz, IOPS, Auslastung und
  Wartezeit bildet — nichts ist vorberechnet, sodass zwei Leser nie
  dasselbe Mittelungsfenster erben (keine Capability nötig).
  **Warteschlange** enthält, was gerade aussteht, die Akkumulatoren, aus
  deren Differenzen sich eine mittlere Tiefe ergibt, sowie Tiefe und
  Frist, die die eigene Klasse des Geräts erlaubt. **Gesundheit** enthält
  die aktuelle Verfügbarkeit des Datenträgers
  (available/degraded/recovering/lost) und die kumulativen
  Ergebniszähler (Abschlüsse, Resets, Zeitüberschreitungen, Medienfehler,
  Wiederholungen), an denen eine ausfallende oder flatternde Platte
  sichtbar wird. Die letzten beiden benötigen `CAP_SYSINFO_KERNEL`; die
  Dienst-Tabelle wird zuerst ausgegeben, sodass ein Aufrufer ohne diese
  Capability die Auslastungswerte noch liest, bevor die Ablehnung
  gemeldet wird.
- `raid`, `arrays` — die zusammengesetzten RAID-Verbünde und die Geräte,
  die der Verbund-Komponist hält: eine Zeile je Verbund — ein Präfix
  seiner Identität, sein Level, seine Gesundheit
  (optimal/degraded/recovering/failed), die Anzahl synchroner und
  definierter Mitglieder, seine Stripe-Einheit, seine Blockzahl und ein
  laufender Wiederaufbau oder Prüflauf — dann eine Zeile je Gerät —
  sein Hardwarebaum-Knoten, der Verbund, zu dem es gehört (ein
  Bindestrich für einen ungebundenen Kandidaten), sein Steckplatz, seine
  Rolle (candidate/held/in-sync/resyncing/faulted), seine Größe und die
  Metadaten-Generation, die es trägt (benötigt `CAP_SYSINFO_HW`).
- `dma`, `iommu` — die DMA-Übersetzungseinheiten: eine Zeile je Einheit —
  ihr Knoten im Hardwarebaum, ihre Familie, ob sie übersetzt oder warum
  nicht, wie sie ihre Fehler meldet, wo ihre Übersetzungen liegen, die
  Eigentümer und Firmware-Streams, die sie hält, und ihre seit dem Start
  aufgezeichneten und verworfenen Fehler sowie die Streams, die ein
  Fehlersturm stummgeschaltet hat — dann eine Zeile je Isolationsgruppe, die
  ein Eigentümer hält — ihre Einheit, Knoten und Generation des Halters und
  dessen Stand — dann eine Zeile je Knoten, den eine Einheit für einen
  Eigentümer übersetzt — Einheit und Gruppe, Generation und Stand des
  Eigentümers, seine Streams sowie die Zuordnungen seiner Domäne und deren
  Bytes (benötigt `CAP_SYSINFO_HW`).
- `gpu` — die bereitgestellten GPUs: eine Zeile je GPU, die ein Treiber
  bereitstellt — der Knoten ihres Geräts im Hardwarebaum und der Kanal, über
  den ein Programm sie öffnet.
- `audio`, `sound` — die Audiogeräte: eine Zeile je Ausgabe und Eingabe —
  ihre Kennung, ob sie der Standard ihrer Richtung ist, ihr Pegel und ihre
  Stummschaltung, die gemessene Rate ihres Takts während der Wiedergabe, die
  verlorenen Frames, ihr Ort und ihr Name — dann eine Zeile je eigenem
  Audiostrom — sein Gerät, seine Richtung, Rolle und sein Zustand, seine
  Position, seine Aussetzer und wer ihn hält.
- `show <resource-ref>` — liest eine `info:`/`state:`/`stats:`-Ressourcenreferenz
  und gibt ihren Wert aus. Diese Namensräume liefern typisierte Werte über
  diese API, niemals Byteströme — `cat` kann sie nicht öffnen. Eine
  Ablehnung nennt die benötigte Capability.
- `describe <resource-ref>` — gibt statt des Werts die Antwort-Hülle aus:
  Produzent, Autorisierung und die Metadaten der Nutzlast — bei einer
  Metrik Art, Einheit, Rücksetzverhalten und Messfenster; bei einer
  Tatsache Typ und Vertraulichkeit.
- `help` — die Kurzhilfe dieses Befehls.

Ohne Abfrage wird die Kurzhilfe angezeigt.

## OPTIONS

- `--all, -a` — mit `processes`: alle Prozesse des Systems auflisten
  statt nur die eigenen; der Dienst gewährt diese Sicht nur einem
  Aufrufer mit `CAP_SYSINFO_GLOBAL`.
  Mit `audio` jeden Audiostrom der Maschine, mit derselben Fähigkeit.
- `-h, -?` — die Kurzhilfe dieses Befehls anzeigen.

## EXAMPLES

- `sysinfo identity` — die Maschinenidentität und OS-Version ausgeben.
- `sysinfo ps --all` — alle Prozesse des Systems auflisten.
- `sysinfo frames` — zeigen, was die Frames des Desktops kosten.

## EXIT STATUS

- `0` — die Abfrage wurde beantwortet und ausgegeben.
- `1` — der Dienst hat abgelehnt oder versagt, oder das Ergebnis konnte
  nicht ausgegeben werden. Eine nicht verstandene Befehlszeile endet
  ebenfalls mit `1`.

## ENVIRONMENT

- `LANG` — die bevorzugte Locale für die Kurzhilfe (ein BCP-47-Tag wie
  `de-DE`).

## SEE ALSO

- `man`
- `ps`
- `top`
