## NAME

wifi — afficher et modifier le Wi-Fi de cet ordinateur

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

`status`, la commande quand aucune n'est donnée, montre chaque interface
Wi-Fi : si elle est éteinte, inactive, en recherche, en connexion, connectée
ou en déconnexion et, pour le réseau rejoint, son nom, sa sécurité, le signal
en dBm et en qualité, le canal et la bande, le point d'accès, l'adresse
utilisée — l'adresse privée du réseau ou celle de l'interface — et le débit
d'émission. Une connexion échouée est montrée avec sa raison.

`scan` fait chercher l'interface, attend la fin de la recherche et liste ce
qu'elle a trouvé ; `list` liste ce que la dernière recherche a trouvé, sans
chercher. Chaque réseau tient sur une ligne : `*` marque celui qui est rejoint
et `+` un réseau mémorisé, puis viennent le signal le plus fort en dBm, sa
qualité, la sécurité, les bandes où il a été entendu et, en dernier, son nom,
qui occupe le reste de la ligne.

`connect` rejoint un réseau et attend pour dire comment la connexion s'est
terminée. Le réseau de ce nom à portée est rejoint : le réseau sécurisé quand
un réseau sécurisé et un réseau ouvert partagent le nom, sauf si `--open` est
donné. Un réseau mémorisé hors de portée est cherché ; un réseau ni à portée
ni mémorisé est cherché par une recherche, une fois. Un réseau qui cache son
nom est rejoint avec `--hidden`, comme réseau sécurisé sauf si `--open` est
donné.

La phrase secrète d'un réseau sécurisé est demandée sans écho, ou lue dans le
fichier que nomme `--passphrase-file` : un fichier ordinaire à vous, que
personne d'autre ne peut lire ni écrire, qui contient la phrase secrète sur
son unique ligne. Un réseau mémorisé est rejoint avec la phrase secrète
mémorisée, sauf si un fichier en donne une autre. Un réseau WPA2 accepte de 8
à 63 caractères ASCII, ou 64 chiffres hexadécimaux ; un réseau WPA3 accepte un
mot de passe d'au plus 256 octets.

Un réseau rejoint est mémorisé et rejoint de lui-même quand il est à portée,
sauf si `--no-save` ou `--no-autojoin` en dispose autrement. Il est rejoint
depuis son adresse privée, une adresse faite pour ce seul réseau, sauf si les
réglages de la machine en disposent autrement ou si `--hardware-address`
demande celle de l'interface.

`disconnect` quitte le réseau rejoint ; plus rien n'est rejoint de lui-même
jusqu'à ce qu'une connexion soit demandée ou que la radio soit éteinte puis
rallumée. `radio` montre si la radio de chaque interface est allumée, ou en
allume ou éteint une ; la radio reste comme elle a été réglée d'un démarrage à
l'autre.

`known` liste les réseaux mémorisés : la sécurité de chacun, s'il est rejoint
de lui-même, s'il l'est depuis son adresse privée et s'il cache son nom. Une
phrase secrète n'est jamais montrée. `forget` en oublie un, `autojoin` active
ou désactive sa connexion automatique et `private` sa connexion depuis son
adresse privée ; c'est le réseau sécurisé du nom donné qui est visé, sauf si
`--open` est donné.

Une commande qui agit sur une interface agit sur la seule ; sur un ordinateur
qui en a plusieurs, `-i` la nomme. Le nom d'un réseau s'écrit comme les listes
l'écrivent : en texte, mais avec la barre oblique inverse doublée et tout octet
qui n'est pas du texte, ou qui pourrait agir sur un terminal, écrit `\xHH`.

Qui peut modifier le Wi-Fi est la décision du service sans fil : la personne
devant cet ordinateur — la session qui tient son écran ou, quand aucune ne le
tient, une session sur sa console texte — et un administrateur de partout. Le
réglage `wireless.control` de la machine peut réserver les modifications aux
administrateurs ; `configure` le règle, avec `wireless.country` et
`wireless.private-address`.

Sur l'information standard (fd 3), `wifi` écrit un enregistrement `schema`
quand un nom affiché contient un octet échappé, un enregistrement
`suggestion` quand la radio est éteinte ou qu'une phrase secrète mémorisée a
été refusée, et un enregistrement `context` quand un réseau ouvert partage le
nom du réseau sécurisé rejoint.

## OPTIONS

- `-i IFACE, --interface=IFACE` — l'interface sur laquelle agir, comme `wifi status` la nomme.
- `--hidden` — avec `connect`, le réseau cache son nom : le sonder par son nom.
- `--open` — le réseau ouvert du nom donné plutôt que le réseau sécurisé.
- `--no-save` — avec `connect`, ne pas mémoriser le réseau.
- `--no-autojoin` — avec `connect`, mémoriser le réseau sans le rejoindre de lui-même.
- `--private` — avec `connect`, se connecter depuis l'adresse privée du réseau.
- `--hardware-address` — avec `connect`, se connecter depuis l'adresse de l'interface.
- `--passphrase-file=FILE` — avec `connect`, lire la phrase secrète dans `FILE`.
- `-h, -?, --help` — afficher l'aide brève de cette commande.
- `--version` — afficher la version et quitter.

## EXAMPLES

- `wifi` — montrer la connexion de chaque interface.
- `wifi scan` — chercher et lister les réseaux à portée.
- `wifi connect home` — rejoindre `home` en demandant sa phrase secrète.
- `wifi connect --hidden attic` — rejoindre un réseau qui cache son nom.
- `wifi connect --passphrase-file=home.pass home` — rejoindre avec la phrase secrète gardée dans `home.pass`.
- `wifi autojoin cafe off --open` — ne plus rejoindre de lui-même le réseau ouvert `cafe`.
- `wifi radio off` — éteindre la radio.

## EXIT STATUS

- `0` — la commande s'est accomplie ; pour `connect`, le réseau a été rejoint.
- `1` — elle a été refusée, a échoué ou n'a pas pu être accomplie, avec la
  raison sur la sortie d'erreur standard. Une ligne de commande incomprise
  sort aussi avec `1`.

## ENVIRONMENT

- `LANG` — la langue préférée pour l'aide brève (une étiquette BCP-47 comme `fr-FR`).

## SEE ALSO

- `configure`
- `sysinfo`
- `man`
