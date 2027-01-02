## NAME

daymark — le phare de TAIRiX d'un soir au suivant, dessiné en direct

## SYNOPSIS

`daymark [--at SECONDS | --time]`

## DESCRIPTION

Ouvre une fenêtre sur le promontoire du fond d'écran du bureau et en fait le
tour en deux minutes : l'arrivée par la mer, le passage devant les rochers, la
montée dans l'herbe jusqu'au phare tandis que le soleil se couche derrière lui,
puis le retour au-dessus de la crique au clair de lune, la lampe allumée qui
tourne. Ensuite, tout recommence.

Rien n'y est enregistré d'avance. Le processeur graphique dessine chaque image
sous vos yeux, pendant que tous les cœurs du processeur calculent les vagues et
la lumière du ciel de la suivante. Daymark a besoin d'un processeur graphique
servi par un pilote ; s'il n'y en a pas, il le dit et s'arrête.

La scène se construit en quelques secondes au démarrage de Daymark, et une barre
montre où elle en est.

`Space` suspend le voyage et le laisse repartir. Les flèches gauche et droite
reculent ou avancent de cinq secondes, et `Home` ramène au début. Faites glisser
la souris dans la fenêtre pour regarder autour de vous ; la vue revient
doucement vers l'avant quand vous lâchez. Tant que le voyage est suspendu, vous
continuez de regarder là où vous regardiez.

`F11` ou `F` remplit l'écran, puis rend à la fenêtre l'état qu'elle avait.
`Escape` quitte le plein écran.

`S` montre à quelle vitesse il tourne : les images dessinées par seconde, le
temps que chacune demande au processeur graphique et aux cœurs, et la taille à
laquelle elle est dessinée. `G` désactive et réactive l'étalonnage des couleurs,
pour montrer celles de la scène elle-même. `U` active et désactive
l'agrandissement.

Les mêmes choix figurent au menu de Daymark dans la barre d'icônes. Fermer la
fenêtre laisse Daymark dans la barre d'icônes, et un clic sur son icône la
rouvre ; *Quit*, dans le menu, l'arrête.

Les images sont dessinées à la taille de la fenêtre, aussi souvent que le
processeur graphique peut suivre. Avec l'agrandissement (*Upscaling*), elles sont
dessinées plus petites quand c'est ce qu'il faut pour en montrer une nouvelle à
chaque rafraîchissement de l'écran, puis agrandies pour remplir la fenêtre :
c'est plus fluide, et un peu plus doux. Un voyage suspendu est toujours dessiné
en pleine taille.

## OPTIONS

- `-h, -?, --help` — afficher l'aide courte de cette commande.
- `--at SECONDS, --at=SECONDS` — ouvrir, suspendu, à cet instant du voyage, de 0
  à 120, avec six décimales au plus. `Space` le laisse repartir. Incompatible
  avec `--time`.
- `--time` — n'ouvrir aucune fenêtre, et chronométrer six passages du voyage en
  1280×720 et en 1920×1080 sur chaque processeur graphique capable de le
  dessiner. Pour chacun, la commande affiche le nombre d'images par seconde, puis
  le temps que l'image médiane et la plus longue ont demandé au processeur
  graphique et aux cœurs, et elle écrit les mêmes chiffres dans le journal
  système, d'où l'on peut les copier. Elle affiche aussi le temps que chaque
  partie d'une image demande au processeur graphique, et celui qu'il faut aux
  cœurs pour calculer une image, avec un seul et avec tous. Aucune durée n'est
  fausse : elles servent à comparer une machine à une autre.

## EXAMPLES

- `daymark` — regarder le voyage depuis son début.
- `daymark --at 55` — ouvrir sur le soleil qui se couche derrière le phare.
- `daymark --time` — chronométrer cette machine.

## EXIT STATUS

- `0` — vous avez quitté, le chronométrage a été affiché, ou l'aide a été montrée.
- `2` — la ligne de commande n'a pas été comprise.
- `85` — aucun processeur graphique n'est servi, ou aucun ne peut dessiner Daymark.
- `86` — la scène n'a pas pu être construite.
- `87` — le processeur graphique a cessé de dessiner.
- `88` — le chronométrage n'a pas pu être affiché.

Tout autre code est le refus d'une fenêtre par le bureau, dont la raison est
affichée.
