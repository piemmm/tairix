## NAME

smbtree — lister les hôtes du réseau qui offrent des partages, ou les partages d'un hôte

## SYNOPSIS

`smbtree [-S | -D] [-t seconds]`

`smbtree [-a] [-U user] [-W domain] [-A file] [-p port] host...`

## DESCRIPTION

Sans opérande, cherche pendant cinq secondes, ou aussi longtemps que le
dit `-t`, les ordinateurs de votre réseau qui offrent des partages de
fichiers — ceux qui en annoncent un par DNS multicast, et les ordinateurs
Windows qui s'annoncent par WS-Discovery — et liste chacun de ceux qu'il
trouve sous la forme `\\nom` suivi de l'endroit où on le joint, son
adresse ou son nom d'hôte, sous le groupe de travail ou le domaine auquel
il dit appartenir. Un hôte dont le nom mêle des écritures comme le ferait
une usurpation est marqué `[Name mixes scripts]`. Chercher des hôtes ne
demande jamais de mot de passe et ne monte rien. Avec `-D`, seuls les
groupes de travail et les domaines sont listés.

Avec des opérandes `host`, se connecte à chaque hôte et liste en dessous
ses partages de disque, sous la forme `\\hôte\partage` suivi de la
description que lui donne le serveur. Un hôte s'écrit `host` ou `//host` ;
une adresse IPv6 s'écrit entre crochets, avec le lien d'une adresse locale
au lien : `[fe80::1%eth0]`. Le compte est celui que nomme `-U`, sinon
celui que nomme un fichier d'identifiants `-A`, sinon le vôtre. Un mot de
passe est demandé au terminal pour chaque hôte tour à tour, par une invite
qui le nomme, sans rien afficher pendant la saisie, sauf si le fichier
d'identifiants contient le mot de passe de ce compte ; un mot de passe
n'est jamais donné sur la ligne de commande, et celui qui est saisi
n'est lu que sur un terminal.

Chaque session est chiffrée, en SMB 3.0 ou plus récent : un serveur qui
offre moins, ou seulement un accès invité, n'est pas listé, et `smbtree`
dit pourquoi. Les partages spéciaux qu'un serveur garde pour son
administration (`C$`, `ADMIN$`) ne sont listés qu'avec `-a`. Les noms et
les descriptions sont écrits par le serveur : un caractère qui serait
invisible ou pourrait modifier le terminal est affiché comme le caractère
de remplacement (U+FFFD).

Ce qu'une liste laisse de côté — des hôtes au-delà du maximum qu'une
source peut montrer, les partages spéciaux, un partage dont aucun montage
ne peut prendre le nom, les partages au-delà des 256 premiers — est dit
sur le flux d'informations standard (descripteur 3), jamais omis en
silence.

## OPTIONS

- `-a, --all` — lister aussi les partages spéciaux (`C$`, `ADMIN$`).
- `-S, --servers` — lister les hôtes sous leurs groupes de travail et
  domaines, comme sans option.
- `-D, --domains` — lister seulement les groupes de travail et les
  domaines auxquels les hôtes appartiennent.
- `-t, --timeout <seconds>` — combien de temps chercher des hôtes, de 1 à
  60 secondes ; 5 par défaut.
- `-U, --user <user>` — le compte avec lequel se connecter, `utilisateur`,
  `domaine\utilisateur` ou `domaine/utilisateur`.
- `-W, --workgroup <domain>` — le domaine du compte.
- `-A, --authentication-file <file>` — lire le compte, son domaine et son
  mot de passe dans `file` : des lignes `username=`, `domain=` et
  `password=`. Le fichier doit être le vôtre, lisible et modifiable par
  personne d'autre (mode `0600`).
- `-p, --port <port>` — le port sur lequel les hôtes servent SMB ; 445 par
  défaut.
- `-h, -?, --help` — afficher l'aide courte de cette commande.

## EXAMPLES

- `smbtree` — lister les hôtes du réseau qui offrent des partages.
- `smbtree -D` — lister les groupes de travail et les domaines du réseau.
- `smbtree office` — lister les partages de `office`, en vous connectant
  sous votre compte.
- `smbtree -a -U ada -W OFFICE office` — lister tous les partages de
  `office`, les spéciaux aussi, en tant que `ada` du domaine `OFFICE`.
- `smbtree -A nas.credentials nas.local` — lister les partages de
  `nas.local`, le compte et le mot de passe lus dans un fichier.

## EXIT STATUS

- `0` — la liste a été écrite (ou l'aide courte a été écrite).
- `1` — la ligne de commande n'a pas été comprise, le réseau n'a pas pu
  être exploré, ou les partages d'un hôte n'ont pas pu être listés.
- `2` — l'écriture sur le terminal a échoué.

## ENVIRONMENT

- `LANG` — la locale préférée pour l'aide courte (une étiquette BCP-47
  comme `fr-FR`).

## SEE ALSO

- `mount`
- `unmount`
- `dns-sd`
- `man`
