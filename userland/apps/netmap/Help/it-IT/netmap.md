## NAME

netmap — mappa e inventario della rete

## SYNOPSIS

`netmap`

## DESCRIPTION

Apre una finestra che mappa le reti a cui questa macchina è collegata: le sue
interfacce di rete, le sottoreti in cui si trovano, gli host che la sua cache
dei vicini ha visto su ciascuna, i router attraverso cui passano le sue rotte
e il gateway predefinito che porta oltre la rete locale. Ogni elemento è
disegnato come un'icona su un disco del colore di ciò che è — computer in blu,
router in arancione, stampanti in viola, archiviazione in verde acqua,
telefoni in verde — e ogni linea prende il colore di ciò a cui porta. Un host
di cui la mappa riconosce il sistema operativo ne porta l'emblema, e una spia
accanto a un host o a un'interfaccia mostra se era raggiungibile l'ultima
volta che è stato visto (verde) o no (rosso).

Ogni connessione di rete ha un proprio riquadro: in alto la sua interfaccia,
le reti in cui si trova e i suoi router; sotto, gli host raggruppati per ciò
che sono — server e archiviazione, computer, telefoni, stampanti, dispositivi
connessi e quelli che la mappa non sa identificare. Un dispositivo compare una
volta sola, quali che siano i suoi indirizzi. Le reti raggiunte attraverso un
router, e tutto ciò che sta oltre il gateway predefinito, stanno sopra il
riquadro, collegate al router che vi conduce.

Trascinate con il pulsante principale, girate la rotella, scorrete con due
dita su un touchpad o usate le barre di scorrimento, i tasti freccia, `Page
Up` e `Page Down` per muovervi sulla mappa. Tenete premuto `Ctrl` e girate la
rotella, oppure pizzicate su un touchpad o uno schermo tattile, per ingrandire
attorno al punto sotto il puntatore; premete `Home` per tornare all'inizio
della mappa alle sue dimensioni reali, o scegliete *Fit Map to Window* in uno
dei suoi menu per vederla tutta insieme. Fate clic su un nodo per vedere che
cosa si sa di esso — i suoi indirizzi, l'indirizzo hardware e il suo
produttore, la raggiungibilità, il tipo di dispositivo che sembra essere e che
cosa esegue, con quanto la mappa ne è sicura e perché — e fate clic su uno
spazio vuoto per chiudere i dettagli.

Un host che annuncia servizi ne mostra il numero su un piccolo distintivo.
Lasciate il puntatore su un nodo per vederne il nome completo, e su un host di
questo tipo per vederne nominati i servizi; fate clic sull'host per elencare i
suoi servizi accanto a esso, e fate di nuovo clic su di esso, fate clic
altrove o premete `Escape` per richiuderli. Fate clic su un nodo con il
pulsante secondario per il suo menu: mostrare o nascondere i suoi servizi,
oppure copiarne l'indirizzo, il nome o l'indirizzo hardware — per un servizio,
il suo indirizzo e la porta, e per un servizio web, il suo URL.

La mappa viene letta tramite l'API di informazioni di sistema e il servizio di
rilevamento, e i suoi host ricevono il nome dai server DNS configurati o
quello che i dispositivi si danno da sé. Viene riletta ogni pochi secondi
finché la sua finestra è aperta. Raccoglie anche i servizi che i dispositivi
annunciano sul collegamento locale — stampanti, condivisioni di file, lettori
multimediali — e tiene ciascuno con l'host che lo offre. Gli indirizzi delle
interfacce e le rotte richiedono `CAP_SYSINFO_GLOBAL`; gli indirizzi hardware
e la cache dei vicini richiedono `CAP_SYSINFO_HW`; i servizi annunciati
richiedono `CAP_NET_DISCOVER_ALL`; dare un nome agli host tramite DNS richiede
`CAP_NET`. Senza una di esse, la mappa dice cosa non può mostrare e disegna il
resto.

Finché la sua finestra è aperta, la mappa controlla anche quali host
rispondono. Invia una richiesta di eco a ogni host che conosce e a ogni
indirizzo di ogni piccola rete a cui questa macchina è collegata, e cerca
servizi noti — web, condivisione di file, stampa, accesso remoto — su quelli
che rispondono. Non sonda alcun host al di fuori delle reti a cui questa
macchina è collegata, e interroga di nuovo ciascuno circa ogni cinque minuti.
Scegliete *Probe Settings…* in uno dei suoi menu per cambiare: *Polite*,
l'impostazione predefinita, è discreta; *Thorough* è più veloce e copre reti
più grandi; *Off* non invia nulla. Il sondaggio richiede `CAP_NET_RAW`.

Netmap si avvia dalla Libreria dei programmi del desktop o per nome da una
shell, e richiede una sessione grafica attiva; senza di essa segnala il rifiuto
sul flusso di errore standard ed esce.

## EXIT STATUS

Zero dopo Esci; diverso da zero quando il canale della finestra o la regione
d'immagine condivisa è stato rifiutato (il motivo è indicato sul flusso di
errore standard).
