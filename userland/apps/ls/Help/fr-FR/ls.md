## NAME

ls — lister le contenu des répertoires

## SYNOPSIS

`ls [-aABbCcdFfGghikIlmNnopQqrRsSTtUuvXx1] [-w cols] [-I PATTERN]`
`[--block-size=SIZE] [--si] [--format=WORD] [--indicator-style=WORD]`
`[--hide=PATTERN] [--time=WORD] [--time-style=STYLE] [--sort=WORD]`
`[--quoting-style=STYLE] [--full-time] [--author] [--file-type]`
`[--group-directories-first] [--zero] [--color[=WHEN]] [--] [path...]`

## DESCRIPTION

Liste chaque opérande de chemin : les entrées d'un opérande répertoire
sont lues et listées (sauf si `-d` désigne le répertoire lui-même),
tout autre opérande est listé tel quel. Sans opérande, le répertoire
courant (`.`) est listé.

Les entrées sont triées par nom (ou par taille, la plus grande en
premier, avec `-S` ; par horodatage, la plus récente en premier, avec
`-t` ; par extension avec `-X` ; dans l'ordre « version » naturel avec
`-v` ; pas du tout — ordre du répertoire — avec `-U` ; selon une clé
choisie par nom avec `--sort` ; inversées avec `-r`).
`--group-directories-first` fait remonter les répertoires en tête du
tri. Quand la sortie est un terminal, elles sont disposées en colonnes
dimensionnées à la largeur du terminal, remplies de haut en bas (`-C`) ;
sinon (un tube ou un fichier), elles sont listées à raison d'un nom par
ligne. `-x` remplit plutôt les colonnes de gauche à droite, `-m` les
liste séparées par des virgules, `-1` impose un nom par ligne, et `-w`
fixe la largeur explicitement. Les entrées dont le nom commence par `.`
sont masquées sauf si `-a` ou `-A` est donné ; quand des entrées sont
masquées, une note est émise sur le flux d'information standard (fd 3),
jamais dans la liste elle-même.

Le format long (`-l`) affiche le type et les bits de permission, le
propriétaire et le groupe, la taille, un horodatage, puis le nom. Le
propriétaire et le groupe sont des identifiants numériques : résoudre
les noms de comptes exige la base d'utilisateurs protégée par capacité,
qu'une liste ne doit pas exiger ; la sortie correspond donc au repli
numérique de l'outil GNU (`-n` produit la même chose). L'horodatage est
par défaut l'heure de modification ; `-c`, `-u` et `--time` choisissent
laquelle des quatre marques est affichée (et sert au tri), et
`--time-style` — ou `--full-time` — fixe son format. La colonne du
nombre de liens indique combien d'entrées de répertoire nomment le
fichier, telle que le système de fichiers lui-même l'enregistre ; un
format qui n'en tient pas le compte répond `1`.
Un `+` après les bits de permission signale un fichier dont l'accès est
aussi décidé par une liste de contrôle d'accès : les bits seuls ne disent
pas qui peut l'atteindre.

Un lien symbolique s'affiche avec la lettre de type `l` et, au format
long, sous la forme `name -> target` — la cible exactement telle qu'elle
est stockée, non résolue, c'est-à-dire ce que le lien contient. Un lien
qui pend se liste donc normalement ; seule une posture qui le résout
(`-L`, ou `-H` pour un opérande) signale une cible inatteignable.

Les noms sont mis entre guillemets afin que les caractères gênants
soient visibles et puissent être recollés sans risque dans un shell :
sur un terminal, la valeur par défaut est `shell-escape` (un nom
contenant des espaces ou des métacaractères est mis entre guillemets,
les caractères de contrôle sont affichés sous forme d'échappements
`$'…'`), et ailleurs c'est `literal` (les noms tels quels). `-N`, `-Q`,
`-b` et `--quoting-style` choisissent le style, et `-q` affiche les
caractères de contrôle comme `?`. Sous `-F` et `--file-type`, un nom
contenant `*`, `=`, `>`, `@` ou `|` est mis entre guillemets par les
styles shell et ce caractère y est échappé par `-Q` et `-b`, si bien
qu'il ne peut pas passer pour un suffixe indicateur. Le `-F` de GNU
laisse un `*` non marqué, de sorte que, là, un nom qui se termine par ce
caractère passe pour un exécutable.

Sur un terminal couleur, les noms sont colorés selon leur type —
répertoires, exécutables et fichiers simples, chacun dans le rôle du
schéma standard — sous le contrôle de `--color`. La couleur n'est que
présentation : elle s'ajoute au rendu sur le terminal et jamais à une
sortie redirigée ou dans un tube ; hormis les séquences d'échappement,
la sortie est identique octet pour octet à la liste simple, si bien que
la couleur ne change jamais les colonnes, l'ordre ni ce que voit un
script.

Quand plusieurs opérandes sont donnés — et toujours sous `-R` — la liste
de chaque répertoire est précédée d'un en-tête `path:`, et les blocs
sont séparés par une ligne vide. Le chemin d'un en-tête est mis entre
guillemets dans le style de la liste, tout `:` qu'il contient compris.

## OPTIONS

- `-t` — trier par l'horodatage affiché, le plus récent en premier.
- `-c` — utiliser l'heure de changement de métadonnées (ctime) : avec
  `-l` l'afficher et avec `-t` trier par elle ; sans `-l`, trier par
  elle.
- `-u` — comme `-c`, mais l'heure d'accès (atime).
- `-i, --inode` — afficher le numéro de nœud de chaque entrée.
- `-B, --ignore-backups` — ne pas lister les entrées dont le nom se
  termine par `~`, dans tous les modes (les sauvegardes sont masquées
  même avec `-a`).
- `-I, --ignore=PATTERN` — ne pas lister les entrées correspondant au
  motif glob `PATTERN` (répétable) ; s'applique dans tous les modes. Un
  `.` initial n'est reconnu que par un `.` du motif, jamais par un
  caractère générique.
- `--hide=PATTERN` — comme `--ignore`, mais sans effet lorsque `-a` ou
  `-A` est fourni.
- `--time=WORD` — quel horodatage afficher et selon lequel trier :
  `atime` (`access`, `use`), `ctime` (`status`), `mtime`
  (`modification`) ou `birth` (`creation`).
- `--time-style=STYLE` — format de l'horodatage : `locale` (par
  défaut), `long-iso`, `full-iso` ou `iso`. Un `+FORMAT` personnalisé
  n'est pas pris en charge.
- `--full-time` — comme `-l --time-style=full-iso`.
- `-a, --all` — ne pas masquer les entrées dont le nom commence par
  `.`.
- `-A, --almost-all` — comme `-a`, mais sans jamais lister `.` ni
  `..`.
- `-d, --directory` — lister les opérandes répertoires eux-mêmes, pas
  leur contenu.
- `-F, --classify` — ajouter `/` aux répertoires et `*` aux
  exécutables.
- `-g` — format long sans la colonne propriétaire ; implique `-l`.
- `-h, --human-readable` — afficher les tailles comme `1.1K`, `23M`
  (puissances de 1024), pour les tailles de fichiers du format long comme
  pour les blocs `-s`.
- `-l` — format long : bits de permission, propriétaire, groupe,
  taille, puis nom.
- `-m` — noms séparés par des virgules, répartis sur la largeur de
  sortie.
- `-n, --numeric-uid-gid` — format long avec propriétaire et groupe
  numériques ; implique `-l`. Le propriétaire et le groupe sont
  toujours numériques ici (voir ci-dessus), donc identique à `-l`.
- `-o` — format long sans la colonne groupe ; implique `-l`.
- `-p` — ajouter `/` aux répertoires.
- `-N, --literal` — afficher les noms tels quels, sans guillemets
  (`--quoting-style=literal`).
- `-Q, --quote-name` — mise entre guillemets de style C : entourer
  chaque nom de guillemets doubles, en échappant guillemets, barres
  obliques inverses et caractères de contrôle (`--quoting-style=c`).
- `-b, --escape` — comme `-Q` mais sans les guillemets englobants et
  avec les espaces échappés (`--quoting-style=escape`).
- `--quoting-style=WORD` — comment les noms sont mis entre guillemets :
  `literal` (`-N`), `shell`, `shell-always`, `shell-escape`,
  `shell-escape-always`, `c` (`-Q`) ou `escape` (`-b`). La valeur par
  défaut est `shell-escape` sur un terminal et `literal` sinon ; les
  styles `locale` et `clocale` ne sont pas pris en charge.
- `-q, --hide-control-chars` — afficher les caractères non graphiques
  comme `?` (la valeur par défaut sur un terminal) ; n'affecte que les
  styles sans échappement.
- `--show-control-chars` — afficher les caractères non graphiques tels
  quels (la valeur par défaut lorsque la sortie n'est pas un
  terminal).
- `-r, --reverse` — inverser l'ordre de tri.
- `-R, --recursive` — lister les sous-répertoires récursivement.
- `-L, --dereference` — afficher les informations du fichier que chaque
  lien symbolique nomme, plutôt que celles du lien, partout où un lien
  apparaît. Un lien dont la cible est inatteignable est signalé sur la
  sortie d'erreur et le listage continue, avec un code de sortie non nul.
- `-H, --dereference-command-line` — ne déréférencer que les liens
  symboliques nommés sur la ligne de commande ; les liens à l'intérieur d'un
  listage restent des liens. Le dernier de `-L` et `-H` l'emporte.
- `--dereference-command-line-symlink-to-dir` — le comportement par défaut
  quand aucune option de format n'en impose un autre : un lien de la ligne
  de commande *vers un répertoire* est déréférencé, donc `ls linkdir` liste
  le répertoire, tandis que tout autre lien reste un lien. `-l`, `-d` et
  `-F` affichent au contraire par défaut chaque lien lui-même.
- `-s, --size` — afficher la taille allouée de chaque entrée en blocs
  (mise à l'échelle par `-h` / `--si` / `--block-size` / `-k`), avec une
  ligne `total` par répertoire listé.
- `-C` — lister en colonnes, remplies de haut en bas (par défaut quand
  la sortie est un terminal).
- `-S` — trier par taille, la plus grande en premier.
- `-U` — ne pas trier ; lister les entrées dans l'ordre du répertoire.
- `-X` — trier par extension de nom (le texte à partir du dernier
  `.`), à égalité par nom.
- `-v` — tri « version » naturel, de sorte que `f2` précède `f10` ;
  à égalité par nom.
- `-f` — ne pas trier et afficher toutes les entrées : active `-a` et
  `-U` et désactive `-l` et `-s`. Appliqué à sa position, donc un
  `-l`/`-s`/indicateur de tri ultérieur le remplace.
- `--sort=WORD` — choisir la clé de tri par nom : `none` (`-U`),
  `size` (`-S`), `time` (`-t`), `version` (`-v`), `extension` (`-X`)
  ou `name`.
- `--group-directories-first` — lister les répertoires avant les
  autres entrées ; les répertoires en premier même avec `-r`.
- `-w, --width <cols>` — définir la largeur de sortie en colonnes ; `0`
  signifie une longueur de ligne illimitée. Sans cette option, la largeur
  du terminal est utilisée, ou 80 quand elle ne peut être déterminée.
- `-x` — lister en colonnes, remplies de gauche à droite.
- `-1` — un nom par ligne (le comportement par défaut quand la sortie
  n'est pas un terminal).
- `-?` — afficher l'aide courte de cette commande (`--help` est la
  forme longue).
- `--file-type` — ajouter `/` aux répertoires, mais jamais `*` aux
  exécutables (`--indicator-style=file-type`).
- `--indicator-style=WORD` — choisir le suffixe indicateur par nom :
  `none`, `slash` (`-p`), `file-type` (`--file-type`) ou `classify`
  (`-F`).
- `-G, --no-group` — omettre la colonne de groupe du format long ;
  contrairement à `-o`, ne sélectionne pas le format long à lui seul.
- `--author` — avec `-l`, afficher la colonne auteur (l'utilisateur
  propriétaire, puisqu'il n'y a pas d'auteur distinct) après le
  propriétaire et avant le groupe.
- `--si` — comme `-h` mais en puissances de 1000 (`1.1k`, `23M`).
- `-k, --kibibytes` — utiliser des blocs de 1024 octets pour les
  cellules `-s` et le `total`. C'est déjà la valeur par défaut, donc
  cela confirme la sortie plutôt que de la changer ; une option de
  taille l'emporte.
- `--block-size=SIZE` — mettre à l'échelle les tailles de fichiers du
  format long et les blocs `-s` par SIZE : un entier simple (octets), ou
  une unité `K`/`M`/`G`/`T`/`P`/`E` (base 1024), une unité de style
  `KiB` (base 1024) ou une unité de style `KB` (base 1000),
  éventuellement précédée d'un coefficient entier. Une unité seule
  affiche son suffixe ; un coefficient le supprime. Un SIZE mal formé
  est une erreur.
- `--format=WORD` — choisir la disposition par nom : `long` (`-l`) ou
  `verbose`, `single-column` (`-1`), `vertical` (`-C`), `across` ou
  `horizontal` (`-x`), ou `commas` (`-m`).
- `-T, --tabsize <cols>` — définir le pas de tabulation de la grille de
  colonnes (8 par défaut) ; `0` remplit uniquement avec des espaces.
- `--zero` — terminer chaque ligne par NUL au lieu d'un saut de ligne ;
  sélectionne aussi, sauf indication contraire, la colonne unique, le
  style de guillemets littéral et l'affichage des caractères de
  contrôle.

- `--color[=WHEN]` — colorer les noms selon leur type (répertoires,
  exécutables, fichiers simples). `WHEN` vaut `auto` (par défaut :
  colorer seulement quand la sortie est un terminal attesté), `always`
  (colorer même sinon, p. ex. une console série) ou `never` ; `--color`
  sans `WHEN` équivaut à `always`. La sortie redirigée ou dans un tube
  n'est jamais colorée.

## EXAMPLES

- `ls` — lister le répertoire courant.
- `ls -al /System` — liste au format long de `/System`, entrées
  masquées comprises.
- `ls -lhS` — format long, tailles lisibles, la plus grande en
  premier.
- `ls -v` — tri naturel, de sorte que `f2` vient avant `f10`.
- `ls --group-directories-first` — les répertoires d'abord, puis les
  fichiers.
- `ls -R Documents` — parcourir `Documents` récursivement, un en-tête
  par répertoire.
- `ls -F` — marquer les répertoires avec `/` et les exécutables avec
  `*`.
- `ls -d Documents` — lister l'entrée `Documents` elle-même, pas son
  contenu.

## EXIT STATUS

- `0` — chaque opérande a été listé.
- `1` — un problème mineur : une entrée ou un sous-répertoire au sein
  d'un listage n'a pas pu être inspecté ou lu.
- `2` — un problème grave : la ligne de commande n'a pas été comprise,
  un opérande n'a pas pu être inspecté ou lu, `-R` a de nouveau atteint
  un répertoire par un lien, la mémoire a manqué, ou la sortie n'a pas
  pu être délivrée.

## ENVIRONMENT

- `LANG` — la locale préférée pour l'aide courte (une étiquette BCP-47
  telle que `fr-FR`).

- `TERM` — le type de terminal, qui détermine la profondeur de couleur
  de la sortie `--color`. Un `TERM` absent ou sans couleur produit du
  texte simple avec `auto`.

## SEE ALSO

- `cat`
- `man`
