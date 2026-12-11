## NAME

smbtree — elencare gli host della rete che offrono condivisioni, o le condivisioni di un host

## SYNOPSIS

`smbtree [-S | -D] [-t seconds]`

`smbtree [-a] [-U user] [-W domain] [-A file] [-p port] host...`

## DESCRIPTION

Senza operandi, cerca per cinque secondi, o per il tempo indicato da `-t`,
i computer della rete che offrono condivisioni di file — quelli che ne
annunciano una via DNS multicast, e i computer Windows che si annunciano
via WS-Discovery — ed elenca ciascuno di quelli che trova come `\\nome`
seguito da dove lo si raggiunge, il suo indirizzo o il suo nome host,
sotto il gruppo di lavoro o il dominio a cui dice di appartenere. Un host
il cui nome mescola sistemi di scrittura come farebbe
un'impersonificazione è segnato con `[Name mixes scripts]`. Cercare host
non chiede mai una password e non monta nulla. Con `-D` sono elencati
solo i gruppi di lavoro e i domini.

Con operandi `host`, accede a ciascun host ed elenca sotto di esso le sue
condivisioni di disco, come `\\host\condivisione` seguito dalla
descrizione che gli dà il server. Un host si scrive `host` o `//host`; un
indirizzo IPv6 si scrive tra parentesi quadre, con il collegamento su cui
si trova un indirizzo link-local: `[fe80::1%eth0]`. L'account è quello
indicato da `-U`, altrimenti quello di un file di credenziali `-A`,
altrimenti il vostro. Una password è chiesta al terminale per ciascun host a turno,
con un invito che lo nomina, senza mostrare nulla durante la digitazione,
a meno che il file di credenziali non contenga la password di
quell'account; una password non si dà mai sulla riga di comando,
e quella digitata si legge solo da un terminale.

Ogni sessione è cifrata, con SMB 3.0 o successivo: un server che offre
meno, o solo l'accesso ospite, non è elencato, e `smbtree` dice perché. Le
condivisioni speciali che un server tiene per la sua amministrazione
(`C$`, `ADMIN$`) sono elencate solo con `-a`. Nomi e descrizioni li scrive
il server, quindi un carattere che sarebbe invisibile o potrebbe alterare
il terminale è mostrato come carattere sostitutivo (U+FFFD).

Ciò che un elenco tralascia — host oltre il massimo che una fonte può
mostrare, le condivisioni speciali, una condivisione il cui nome nessun
montaggio può accettare, le condivisioni oltre le prime 256 — è detto sul
flusso di informazioni standard (descrittore 3), mai tralasciato in
silenzio.

## OPTIONS

- `-a, --all` — elencare anche le condivisioni speciali (`C$`, `ADMIN$`).
- `-S, --servers` — elencare gli host sotto i loro gruppi di lavoro e
  domini, come senza opzioni.
- `-D, --domains` — elencare solo i gruppi di lavoro e i domini a cui
  appartengono gli host.
- `-t, --timeout <seconds>` — per quanto tempo cercare host, da 1 a 60
  secondi; 5 se non indicato.
- `-U, --user <user>` — l'account con cui accedere, `utente`,
  `dominio\utente` o `dominio/utente`.
- `-W, --workgroup <domain>` — il dominio dell'account.
- `-A, --authentication-file <file>` — leggere l'account, il suo dominio e
  la sua password da `file`: righe `username=`, `domain=` e `password=`.
  Il file deve essere vostro e non leggibile né scrivibile da nessun altro
  (modo `0600`).
- `-p, --port <port>` — la porta su cui gli host servono SMB; 445 se non
  indicata.
- `-h, -?, --help` — mostrare l'aiuto breve di questo comando.

## EXAMPLES

- `smbtree` — elencare gli host della rete che offrono condivisioni.
- `smbtree -D` — elencare i gruppi di lavoro e i domini della rete.
- `smbtree office` — elencare le condivisioni di `office`, accedendo con
  il vostro account.
- `smbtree -a -U ada -W OFFICE office` — elencare tutte le condivisioni di
  `office`, anche quelle speciali, come `ada` del dominio `OFFICE`.
- `smbtree -A nas.credentials nas.local` — elencare le condivisioni di
  `nas.local`, con account e password letti da un file.

## EXIT STATUS

- `0` — l'elenco è stato scritto (o è stato scritto l'aiuto breve).
- `1` — la riga di comando non è stata compresa, non è stato possibile
  esplorare la rete, o non è stato possibile elencare le condivisioni di
  un host.
- `2` — non è stato possibile scrivere sul terminale.

## ENVIRONMENT

- `LANG` — la lingua preferita per l'aiuto breve (un tag BCP-47 come
  `fr-FR`).

## SEE ALSO

- `mount`
- `unmount`
- `dns-sd`
- `man`
