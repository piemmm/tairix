## NAME

daymark — der TAIRiX-Leuchtturm von einem Abend bis zum nächsten, live gezeichnet

## SYNOPSIS

`daymark [--at SECONDS | --time]`

## DESCRIPTION

Öffnet ein Fenster auf die Landzunge des Schreibtischhintergrunds und fliegt sie
in zwei Minuten ab: vom Meer herein, an den Felsen vorbei, durch das Gras hinauf
zum Leuchtturm, während hinter ihm die Sonne untergeht, und im Mondlicht über die
Bucht zurück, wenn sich das Licht dreht. Dann beginnt alles von vorn.

Nichts davon ist eine Aufnahme. Der Grafikprozessor zeichnet jedes Bild, während
Sie zusehen, und alle Prozessorkerne berechnen unterdessen die Wellen und das
Himmelslicht des nächsten. Daymark braucht einen Grafikprozessor, den ein Treiber
bereitstellt; gibt es keinen, sagt es das und endet.

Beim Start braucht Daymark einige Sekunden, um die Szene aufzubauen; ein Balken
zeigt, wie weit sie ist.

`Space` hält die Reise an und lässt sie weitergehen. Die Pfeiltasten links
und rechts gehen fünf Sekunden zurück oder vor, und `Home` führt an den Anfang.
Ziehen Sie im Fenster, um sich umzusehen; sobald Sie loslassen, wendet sich der
Blick langsam wieder nach vorn. Solange die Reise angehalten ist, bleibt er, wo
er war.

`F11` oder `F` füllt den Bildschirm und gibt dem Fenster danach seinen früheren
Zustand zurück. `Escape` verlässt den Vollbildmodus.

`S` zeigt, wie schnell es läuft: die Bilder pro Sekunde, wie lange jedes den
Grafikprozessor und die Prozessorkerne beschäftigt und wie groß es gezeichnet
wird. `G` schaltet die Farbkorrektur aus und ein und zeigt so die eigenen Farben
der Szene. `U` schaltet die Hochskalierung ein und aus.

Dieselben Punkte stehen im Menü von Daymark in der Symbolleiste. Wird das Fenster
geschlossen, bleibt Daymark in der Symbolleiste, und ein Klick auf sein Symbol
öffnet es wieder; *Quit* im Menü beendet es.

Die Bilder werden in voller Fenstergröße gezeichnet, so oft der Grafikprozessor
mitkommt. Mit Hochskalierung (*Upscaling*) werden sie kleiner gezeichnet, wo das
nötig ist, um bei jeder Aktualisierung des Bildschirms ein neues zu zeigen, und
auf die Fenstergröße vergrößert: flüssiger und etwas weicher. Eine angehaltene
Reise wird immer in voller Größe gezeichnet.

## OPTIONS

- `-h, -?, --help` — die Kurzhilfe dieses Befehls anzeigen.
- `--at SECONDS, --at=SECONDS` — angehalten an diesem Moment der Reise öffnen, von
  0 bis 120, mit bis zu sechs Nachkommastellen. `Space` lässt sie weitergehen.
  Nicht zusammen mit `--time`.
- `--time` — kein Fenster öffnen und sechs Abschnitte der Reise in 1280×720 und in
  1920×1080 auf jedem Grafikprozessor messen, der sie zeichnen kann. Zu jedem wird
  ausgegeben, wie viele Bilder pro Sekunde kamen und wie lange das mittlere und
  das längste den Grafikprozessor und die Prozessorkerne beschäftigten; dasselbe
  steht im Systemprotokoll, woraus es sich kopieren lässt. Außerdem wird
  ausgegeben, wie lange jeder Teil eines Bildes den Grafikprozessor beschäftigt
  und wie lange die Kerne brauchen, um ein Bild zu berechnen, einer allein und
  alle zusammen. Keine Zeit ist falsch: Sie dienen dazu, einen Rechner mit einem
  anderen zu vergleichen.

## EXAMPLES

- `daymark` — die Reise von Anfang an ansehen.
- `daymark --at 55` — bei dem Sonnenuntergang hinter dem Leuchtturm öffnen.
- `daymark --time` — diesen Rechner messen.

## EXIT STATUS

- `0` — Sie haben es beendet, die Messung wurde ausgegeben oder die Hilfe angezeigt.
- `2` — die Befehlszeile wurde nicht verstanden.
- `85` — kein Grafikprozessor wird bereitgestellt, oder keiner kann Daymark zeichnen.
- `86` — die Szene konnte nicht aufgebaut werden.
- `87` — der Grafikprozessor hat aufgehört zu zeichnen.
- `88` — die Messung konnte nicht ausgegeben werden.

Jeder andere Wert ist die Ablehnung eines Fensters durch den Schreibtisch, deren
Grund ausgegeben wird.
