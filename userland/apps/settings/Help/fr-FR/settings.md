## NAME

settings — configurer le bureau et cette machine

## SYNOPSIS

`settings`

## DESCRIPTION

Ouvre une fenêtre de bureau qui répertorie chaque catégorie de réglages de ce
système : ce qu'est la machine, l'apparence du bureau, l'écran, le réseau, les
périphériques de commande, les comptes qui l'utilisent et les volumes qu'elle
contient. Choisir une catégorie dans la barre latérale affiche son panneau. Une
catégorie qui contient plusieurs panneaux ouvre et ferme plutôt leur liste sur
place, et autant de ces listes que voulu peuvent rester ouvertes à la fois.

Settings ne détient aucune autorité propre. Chaque modification est soit une
demande à la session de bureau, qui possède les réglages de l'utilisateur, soit
une exécution ré-authentifiée de la commande qui écrit déjà ce magasin : rien
ici ne peut élever un privilège.

Une catégorie que ce système ne peut pas servir le dit clairement et nomme ce
qui devrait exister pour qu'elle le puisse. Un contrôle qui ne changerait rien
n'est jamais montré.

Saisissez du texte dans le champ de recherche au-dessus de la barre latérale
pour la filtrer sur les catégories et les réglages qu'un mot atteint. `Tab` et
`Shift+Tab` déplacent le focus entre le champ de recherche, le fil de
navigation, la barre latérale et le panneau ; `Up` et `Down` parcourent la
barre latérale et `Enter` ouvre la ligne. `Right` et `Left` ouvrent et ferment
la liste de la catégorie sous le curseur. Une fenêtre trop étroite abandonne la
barre latérale, et la première miette du fil de navigation liste alors les
catégories.

Il se lance depuis la ligne *Settings…* du menu système du bureau, ou depuis
un shell par son chemin, `/System/Components/settings.app`. Il exige une
session graphique en cours : sans elle, le canal de fenêtre est inaccessible et
il signale le refus sur le flux d'erreur standard puis se termine.

Son comporte deux panneaux. *Output & Input* choisit le périphérique par lequel
le son est joué et celui depuis lequel il est enregistré, et règle le volume et
la sourdine de ce périphérique : la sourdine baisse le volume à rien jusqu'à ce
que vous la retiriez, ce qui le remet où il était. Il montre aussi ce qui
enregistre : vos propres enregistrements par leur nom, et combien en font les
autres. Ces réglages changent le périphérique sur-le-champ, et seulement tant
que votre session tient la salle qu'il dessert ; un périphérique de la salle
d'une autre session est affiché mais ne peut pas être modifié ici. Votre bureau
retient ce que vous réglez. *Sound Effects* active ou coupe les sons propres du
bureau, règle leur thème et leur volume et, pour chaque événement — une
notification, une erreur, la cloche du terminal —, indique s'il joue le son de
son thème, un fichier que vous choisissez ou rien. Les sons de démarrage,
d'ouverture et de fermeture de session appartiennent à la machine et sont
fixés par son administrateur. Changer le volume du périphérique par lequel le
son est joué, ici ou depuis la barre d'icônes, joue un son bref au nouveau
volume — là où un glissement s'arrête, à chaque pas des touches fléchées et au
retrait de la sourdine — pour que vous entendiez à quel point il est fort
désormais. Dans *Sound Effects*, *Play feedback when the volume changes* le
coupe. Il ne suit pas les autres sons du bureau : il est joué au volume propre
du périphérique, qu'ils soient activés ou non.

**Wi-Fi** allume ou éteint la radio et montre à quoi elle est connectée : le
réseau, sa sécurité, son signal et son canal, et l'adresse depuis laquelle cet
ordinateur l'a rejoint. Il liste les réseaux à portée. Un réseau mémorisé ou
ouvert est rejoint aussitôt ; un réseau qui demande une phrase secrète ouvre
une ligne pour elle en dessous — saisissez-la et appuyez sur *Join* ou `Enter`,
ou sur `Escape` pour la fermer. *Join Other Network…* rejoint un réseau qui ne
montre pas son nom. *KNOWN NETWORKS* choisit l'un des réseaux que cet
ordinateur mémorise et règle s'il est rejoint de lui-même et depuis une adresse
créée pour lui seul ; *Forget This Network…* demande avant d'en oublier un. Ces
changements valent aussitôt pour quiconque est devant cet ordinateur, sauf si
un administrateur les a réservés aux administrateurs ; une commande que vous ne
pouvez pas utiliser est affichée mais ne peut pas être modifiée.
*THIS COMPUTER* réunit les réglages de l'administrateur — qui peut changer le
Wi-Fi, le pays dont il suit les règles radio, et si un réseau nouveau pour la
machine est rejoint depuis une adresse privée —, qui attendent *Apply* et
demandent un compte autorisé à les changer. La commande `wifi` fait de même
dans un shell.

**Raspberry Pi** n'apparaît que si la machine en est un. On y règle le
ventilateur du processeur, commuté par une ligne du connecteur à 40 broches :
*Off*, *On* en permanence ou *Automatic*, qui met le ventilateur en marche dès
que le processeur atteint la température choisie et ne l'arrête qu'une fois
qu'il s'est refroidi de l'écart choisi, pour qu'il ne bascule pas sans cesse
autour d'un même degré. Vous choisissez la ligne de commande par son numéro GPIO
et sa broche, ainsi que le niveau, haut ou bas, auquel le ventilateur tourne ;
une ligne déjà utilisée par autre chose est nommée plutôt que proposée. Une
ligne du connecteur ne peut pas alimenter un ventilateur à elle seule :
branchez-le par l'intermédiaire d'un transistor. Le panneau indique aussi la
température du processeur et si le ventilateur tourne. Quand *Automatic* ne peut
pas lire la température, le ventilateur tourne jusqu'à ce qu'il le puisse. Comme
les autres réglages de la machine, une modification attend *Apply*, qui demande
un compte autorisé à les modifier.

**Storage** répertorie chaque volume monté, sauf celui qu'un autre utilisateur
garde privé : où il est monté, son système de fichiers, son périphérique et son
support, son taux de remplissage et s'il est en bon état. C'est un rapport, pas
un contrôle — le montage et le démontage relèvent du gestionnaire de fichiers et
de la commande `mount` — et un volume dont le format ne prévoit aucune capacité
fixe le dit plutôt que d'afficher une barre. `df` rapporte les mêmes chiffres
dans un shell.

**Sharing** comporte trois panneaux. *Sharing* répertorie les services que cet
ordinateur offre à d'autres ordinateurs, chacun avec une case qui l'active ou le
désactive durablement et un mot qui dit où il en est ; activer ou désactiver un
service demande un compte autorisé à le faire. *Options…* à côté d'un service
ouvre son propre panneau.

*File Sharing* répertorie les dossiers que cet ordinateur partage. Pour chacun,
vous choisissez dans quelle mesure chaque compte et chaque groupe, ainsi que
tous les autres, peuvent y accéder — *Read & Write*, *Read Only* ou *No Access*
— et personne ne va plus loin que ne le permettent les permissions propres du
dossier. *Add folder…* partage un autre dossier situé dans /Users ou /Storage,
et *Remove share* cesse d'en partager un. *SMB SIGN-IN* définit quels comptes
peuvent se connecter à ces partages depuis un autre ordinateur :
*Show Accounts…* les lit, et un compte que vous activez peut se connecter dès sa
prochaine ouverture de session ici, ou aussitôt si vous saisissez son mot de
passe. La connexion ne peut être activée que pour un compte actif sur un disque
système chiffré. Les modifications attendent *Apply*, qui demande un compte
autorisé à les faire et modifie à chaque fois soit les partages, soit la
connexion d'un seul compte. Le panneau indique l'adresse à laquelle les autres
ordinateurs joignent celui-ci.

*Network Shares* répertorie les partages réseau connectés que vous pouvez voir,
dans l'ordre où vous les chercheriez — le nom de chacun, l'ordinateur sur lequel
il se trouve, l'endroit où il est montré, s'il est en lecture seule ou
*shared by an administrator*, et si son serveur est *connected*, *reconnecting*,
*unreachable* ou *degraded*, ou si le partage est *unavailable (lost)* et doit
être connecté à nouveau — et fixe la version de SMB la plus ancienne avec
laquelle un partage peut être atteint ; la modification attend *Apply*, qui
demande un compte autorisé à la faire. Toute connexion est chiffrée, quelle que
soit la version choisie. Connectez un partage avec `mount` et déconnectez-le
avec `unmount`.

**Files** définit la manière dont fonctionne le gestionnaire de fichiers :
où s'ouvre une nouvelle fenêtre et comment elle affiche et trie ce qu'elle
répertorie, si elle montre la colonne des lieux et la barre d'outils, si les
dossiers restent en tête, quels suffixes de nom et quelles entrées sont
masqués, si une image montre son propre contenu et un dossier ce qu'il
contient, si le déplacement d'entrées vers la Corbeille demande d'abord
confirmation et si une image disque ou une archive que vous avez ouverte est
démontée une fois ses fenêtres fermées. Les suffixes de nom qu'il masque le
sont aussi sur le bureau. *Show on the desktop* a une case pour chaque sorte de
lecteur — *The system drive*, *Fixed drives*, *Removable drives*,
*Network shares* et *Disk images and archives* — et le bureau montre une icône
pour chaque lecteur branché d'une sorte cochée, qui l'ouvre comme le fait le
gestionnaire de fichiers ; seuls les lecteurs amovibles sont cochés au départ.
Une ligne prend effet dès qu'elle est
choisie : l'endroit où s'ouvre une nouvelle fenêtre et le fait qu'elle montre ou
non la colonne des lieux et la barre d'outils s'appliquent à la prochaine
fenêtre que vous ouvrirez, et tout le reste atteint le bureau et toutes les
fenêtres du gestionnaire de fichiers à la fois, même si une fenêtre garde un
affichage ou un
ordre que vous y avez choisi vous-même. *Settings…* dans le menu du gestionnaire
de fichiers lui-même ouvre ce panneau.

## EXIT STATUS

Zéro après une fermeture propre ; non nul lorsque le canal de fenêtre ou la
région de trames partagée a été refusé (la raison est indiquée sur le flux
d'erreur standard).
