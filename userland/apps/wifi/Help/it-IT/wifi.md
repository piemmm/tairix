## NAME

wifi — mostrare e modificare il Wi-Fi di questo computer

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

`status`, il comando quando non ne è dato nessuno, mostra ogni interfaccia
Wi-Fi: se è spenta, inattiva, in ricerca, in connessione, connessa o in
disconnessione e, per la rete raggiunta, il suo nome, la sua sicurezza, il
segnale in dBm e come qualità, il canale e la banda, il punto di accesso,
l'indirizzo usato — l'indirizzo privato della rete o quello proprio
dell'interfaccia — e la velocità di trasmissione. Una connessione fallita è
mostrata con il suo motivo.

`scan` fa cercare l'interfaccia, attende la fine della ricerca ed elenca ciò
che ha trovato; `list` elenca ciò che ha trovato l'ultima ricerca senza
cercare. Ogni rete è una riga: `*` segna quella raggiunta e `+` una
memorizzata, poi vengono il segnale più forte in dBm, la sua qualità, la
sicurezza, le bande in cui è stata sentita e, per ultimo, il suo nome, che
occupa il resto della riga.

`connect` si connette a una rete e attende per dire come è finita la
connessione. Si connette alla rete di quel nome nel raggio: quella protetta
quando una rete protetta e una aperta condividono il nome, a meno che non sia
dato `--open`. Una rete memorizzata fuori portata viene cercata; una né nel
raggio né memorizzata viene cercata con una ricerca, una volta. Una rete che
nasconde il suo nome si raggiunge con `--hidden`, come protetta a meno che non
sia dato `--open`.

La passphrase di una rete protetta è chiesta senza eco, o letta dal file che
`--passphrase-file` nomina: un file normale tuo che nessun altro può leggere
o scrivere e che contiene la passphrase sulla sua unica riga. Una rete
memorizzata si raggiunge con la passphrase memorizzata, a meno che un file non
ne dia un'altra. Una rete WPA2 accetta da 8 a 63 caratteri ASCII, o 64 cifre
esadecimali; una rete WPA3 accetta una password fino a 256 ottetti.

Una rete raggiunta viene memorizzata e raggiunta di nuovo da sola quando è
nel raggio, a meno che `--no-save` o `--no-autojoin` non dicano altrimenti. Si
raggiunge dal suo indirizzo privato, un indirizzo fatto solo per quella rete,
a meno che le impostazioni della macchina non dicano altrimenti o
`--hardware-address` non chieda quello dell'interfaccia.

`disconnect` lascia la rete raggiunta; nulla viene raggiunto da solo finché
non si chiede una connessione o la radio non viene spenta e riaccesa. `radio`
mostra se la radio di ogni interfaccia è accesa, o ne accende o spegne una; la
radio resta come è stata impostata da un avvio all'altro.

`known` elenca le reti memorizzate: la sicurezza di ciascuna, se viene
raggiunta da sola, se dal suo indirizzo privato e se nasconde il suo nome. Una
passphrase non è mai mostrata. `forget` ne dimentica una, `autojoin` attiva o
disattiva la connessione automatica e `private` la connessione dal suo
indirizzo privato; si intende la rete protetta del nome dato, a meno che non
sia dato `--open`.

Un comando che agisce su un'interfaccia agisce sull'unica; su un computer che
ne ha più di una, `-i` la nomina. Il nome di una rete si scrive come lo
scrivono gli elenchi: come testo, ma con la barra rovesciata raddoppiata e
ogni ottetto che non è testo, o che potrebbe agire su un terminale, come
`\xHH`.

Chi può modificare il Wi-Fi lo decide il servizio senza fili: la persona
davanti a questo computer — la sessione che ne tiene lo schermo o, finché
nessuna lo tiene, una sulla sua console di testo — e un amministratore da
ovunque. L'impostazione `wireless.control` della macchina può lasciare le
modifiche ai soli amministratori; `configure` la imposta, con
`wireless.country` e `wireless.private-address`.

Sull'informazione standard (fd 3) `wifi` scrive un record `schema` quando un
nome stampato contiene un ottetto con escape, un record `suggestion` quando la
radio è spenta o una passphrase memorizzata è stata rifiutata, e un record
`context` quando una rete aperta condivide il nome della rete protetta da
raggiungere.

## OPTIONS

- `-i IFACE, --interface=IFACE` — l'interfaccia su cui agire, come la nomina `wifi status`.
- `--hidden` — con `connect`, la rete nasconde il suo nome: sondarla per nome.
- `--open` — la rete aperta del nome dato invece di quella protetta.
- `--no-save` — con `connect`, non memorizzare la rete.
- `--no-autojoin` — con `connect`, memorizzare la rete senza raggiungerla di nuovo da sola.
- `--private` — con `connect`, connettersi dall'indirizzo privato della rete.
- `--hardware-address` — con `connect`, connettersi dall'indirizzo proprio dell'interfaccia.
- `--passphrase-file=FILE` — con `connect`, leggere la passphrase da `FILE`.
- `-h, -?, --help` — mostrare l'aiuto breve di questo comando.
- `--version` — mostrare la versione e uscire.

## EXAMPLES

- `wifi` — mostrare la connessione di ogni interfaccia.
- `wifi scan` — cercare ed elencare le reti nel raggio.
- `wifi connect home` — connettersi a `home` chiedendo la sua passphrase.
- `wifi connect --hidden attic` — connettersi a una rete che nasconde il suo nome.
- `wifi connect --passphrase-file=home.pass home` — connettersi con la passphrase tenuta in `home.pass`.
- `wifi autojoin cafe off --open` — non raggiungere più da sola la rete aperta `cafe`.
- `wifi radio off` — spegnere la radio.

## EXIT STATUS

- `0` — il comando è stato eseguito; con `connect`, la rete è stata raggiunta.
- `1` — è stato rifiutato, è fallito o non è stato possibile eseguirlo, con il
  motivo sullo standard error. Anche una riga di comando non compresa esce con
  `1`.

## ENVIRONMENT

- `LANG` — la lingua preferita per l'aiuto breve (un tag BCP-47 come `fr-FR`).

## SEE ALSO

- `configure`
- `sysinfo`
- `man`
