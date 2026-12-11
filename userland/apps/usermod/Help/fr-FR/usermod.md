## NAME

usermod — modifier un compte d'utilisateur

## SYNOPSIS

`usermod [-c COMMENT] [-d HOME] [-s SHELL] [-g GID] [-G LIST] [-L | -U]
[--grants LIST] [--smb-sign-in on|off] [--] NAME`

## DESCRIPTION

Modifie les champs d'identité d'un compte, son état de verrouillage, son
plafond de capacités ou son autorisation de se connecter aux dossiers
partagés de cet ordinateur. Modifier un compte est une opération
d'administration : la base refuse un appelant dépourvu de la capacité
d'administration des utilisateurs.

Une modification d'identité remplace l'ensemble des champs non liés à la
sécurité, aussi l'outil lit d'abord l'enregistrement actuel et renvoie
inchangé chaque champ que personne n'a nommé. Un compte que la base ne liste
pas est refusé avant tout envoi.

Chaque commutateur est une opération distincte de la base, appliquée une à
la fois et entièrement ou pas du tout. Une ligne qui en demande plusieurs en
émet plusieurs, dans un ordre fixe — champs, capacités, verrouillage, puis
connexion SMB — et s'arrête au premier refus, en nommant l'étape et en
avertissant qu'une modification antérieure peut déjà être en vigueur.

`-G` remplace tout l'ensemble supplémentaire au lieu d'y ajouter : la base
prend des ensembles entiers, et un ajout fondé sur une lecture périmée
serait pire qu'un remplacement explicite. `--grants` est une notion propre à
TAIRiX, écrite en forme longue uniquement ; la base refuse toute capacité
que le compte appelant ne détient pas lui-même.

`--smb-sign-in on` permet au compte de se connecter aux dossiers partagés
de cet ordinateur. Il faut pour cela un compte actif sur un disque système
chiffré. Le compte pourra se connecter une fois son mot de passe saisi à
nouveau — lors d'une ouverture de session, d'un déverrouillage ou d'une
élévation de privilèges. `--smb-sign-in off` y met fin.

`--` termine l'analyse des options : tout argument ultérieur est un opérande.

## OPTIONS

- `-c, --comment COMMENT` — le commentaire / nom complet du compte.
- `-d, --home HOME` — le répertoire personnel.
- `-s, --shell SHELL` — l'interpréteur de connexion.
- `-g, --gid GID` — l'identifiant numérique du groupe principal.
- `-G, --groups LIST` — les identifiants numériques des groupes
  supplémentaires, séparés par des virgules, remplaçant l'ensemble actuel.
  Une liste vide l'efface.
- `-L, --lock` — interdire la connexion au compte.
- `-U, --unlock` — l'autoriser de nouveau.
- `--grants LIST` — les noms de capacités, séparés par des virgules, formant
  tout le plafond du compte. Une liste vide l'efface.
- `--smb-sign-in on|off` — si le compte peut se connecter aux dossiers
  partagés de cet ordinateur.
- `-h, -?, --help` — afficher l'aide courte propre à cette commande.

## EXAMPLES

- `usermod -c 'Ada Lovelace' ada` — définir le nom complet du compte.
- `usermod -L ada` — verrouiller le compte.
- `usermod --grants LIST` — remplacer le plafond de capacités.
- `usermod --smb-sign-in on ada` — permettre au compte de se connecter aux
  dossiers partagés.

## EXIT STATUS

- `0` — toutes les modifications demandées ont été faites.
- `1` — la base a refusé ou échoué une modification ; l'étape et la raison
  sont écrites sur la sortie d'erreur. Une ligne de commande non comprise
  sort aussi avec `1`.

## ENVIRONMENT

- `LANG` — la locale préférée pour l'aide courte (une étiquette BCP-47 telle que `fr-FR`).

## SEE ALSO

- `useradd`
- `userdel`
- `passwd`
- `groupadd`
- `users`
