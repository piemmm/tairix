## NAME

daymark — il faro di TAIRiX da una sera alla successiva, disegnato dal vivo

## SYNOPSIS

`daymark [--at SECONDS | --time]`

## DESCRIPTION

Apre una finestra sul promontorio dello sfondo della scrivania e lo sorvola per
due minuti: arriva dal mare, passa accanto agli scogli, sale nell'erba fino al
faro mentre il sole gli tramonta alle spalle e torna sopra la cala al chiaro di
luna, con la lampada che gira. Poi ricomincia.

Nulla di ciò che si vede è una registrazione. Il processore grafico disegna ogni
immagine mentre la guardate, e intanto tutti i core del processore calcolano le
onde e la luce del cielo della successiva. Daymark ha bisogno di un processore
grafico servito da un driver; se non c'è, lo dice e termina.

All'avvio la scena richiede qualche secondo per essere costruita, e una barra
mostra a che punto è.

`Space` ferma il viaggio e lo lascia ripartire. Le frecce sinistra e destra
tornano indietro o vanno avanti di cinque secondi, e `Home` riporta all'inizio.
Trascinate nella finestra per guardarvi intorno; quando lasciate, la vista torna
piano in avanti. Finché il viaggio è fermo continuate a guardare dove guardavate.

`F11` o `F` riempie lo schermo e poi riporta la finestra com'era. `Escape` lascia lo
schermo intero.

`S` mostra quanto va veloce: le immagini disegnate al secondo, quanto ciascuna
impegna il processore grafico e i core, e a che dimensione è disegnata. `G` toglie
e rimette la correzione del colore, per mostrare i colori propri della scena. `U`
attiva e disattiva l'ingrandimento.

Le stesse scelte sono nel menu di Daymark sulla barra delle icone. Chiudendo la
finestra Daymark resta sulla barra delle icone, e un clic sulla sua icona la
riapre; *Quit*, nel menu, lo termina.

Le immagini sono disegnate alla dimensione della finestra, tanto spesso quanto il
processore grafico riesce. Con l'ingrandimento (*Upscaling*) attivo sono disegnate
più piccole quando serve per mostrarne una nuova a ogni aggiornamento dello
schermo, e ingrandite fino a riempire la finestra: più fluide e un po' più
morbide. Un viaggio fermo è sempre disegnato a dimensione piena.

## OPTIONS

- `-h, -?, --help` — mostrare la guida breve di questo comando.
- `--at SECONDS, --at=SECONDS` — aprire fermo a quel momento del viaggio, da 0 a
  120, con al più sei cifre decimali. `Space` lo lascia ripartire. Non si usa con
  `--time`.
- `--time` — non aprire alcuna finestra e cronometrare sei tratti del viaggio a
  1280×720 e a 1920×1080 su ogni processore grafico che può disegnarlo. Di
  ciascuno mostra quante immagini sono arrivate al secondo e quanto la mediana e
  la più lunga hanno impegnato il processore grafico e i core, e scrive lo stesso
  nel registro di sistema, da cui si può copiare. Mostra anche quanto ogni parte
  di un'immagine impegna il processore grafico e quanto impiegano i core a
  calcolare un'immagine, uno solo e tutti insieme. Nessun tempo è sbagliato:
  servono a confrontare una macchina con un'altra.

## EXAMPLES

- `daymark` — guardare il viaggio dall'inizio.
- `daymark --at 55` — aprire sul sole che tramonta dietro il faro.
- `daymark --time` — cronometrare questa macchina.

## EXIT STATUS

- `0` — siete usciti, i tempi sono stati mostrati o è stata mostrata la guida.
- `2` — la riga di comando non è stata capita.
- `85` — nessun processore grafico è servito, o nessuno può disegnare Daymark.
- `86` — non è stato possibile costruire la scena.
- `87` — il processore grafico ha smesso di disegnare.
- `88` — non è stato possibile mostrare i tempi.

Ogni altro valore è il rifiuto di una finestra da parte della scrivania, di cui
viene mostrato il motivo.
