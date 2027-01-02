## NAME

daymark — el faro de TAIRiX de un atardecer al siguiente, dibujado en vivo

## SYNOPSIS

`daymark [--at SECONDS | --time]`

## DESCRIPTION

Abre una ventana al promontorio del fondo de escritorio y lo recorre en vuelo
durante dos minutos: llega desde el mar, pasa junto a las rocas, sube entre la
hierba hasta el faro mientras el sol se pone tras él y vuelve sobre la cala a la
luz de la luna, con la lámpara girando. Después empieza de nuevo.

Nada de lo que se ve es una grabación. El procesador gráfico dibuja cada imagen
mientras usted mira, y entretanto todos los núcleos del procesador calculan las
olas y la luz del cielo de la siguiente. Daymark necesita un procesador gráfico
que sirva un controlador; si no lo hay, lo dice y termina.

La escena tarda unos segundos en construirse al arrancar Daymark, y una barra
muestra cuánto lleva hecho.

`Space` detiene el viaje y lo deja seguir. Las flechas izquierda y derecha
retroceden o avanzan cinco segundos, e `Home` vuelve al principio. Arrastre
dentro de la ventana para mirar alrededor; al soltar, la vista vuelve poco a poco
hacia delante. Mientras el viaje está detenido, sigue mirando hacia donde miraba.

`F11` o `F` llena la pantalla y devuelve después la ventana a como estaba.
`Escape` sale de la pantalla completa.

`S` muestra a qué velocidad funciona: las imágenes dibujadas por segundo, cuánto
ocupa cada una al procesador gráfico y a los núcleos, y a qué tamaño se dibuja.
`G` quita y pone la corrección de color, para mostrar los colores propios de la
escena. `U` activa y desactiva el escalado.

Las mismas opciones están en el menú de Daymark en la barra de iconos. Al cerrar
la ventana, Daymark sigue en la barra de iconos, y un clic en su icono la abre de
nuevo; *Quit*, en el menú, lo termina.

Las imágenes se dibujan al tamaño de la ventana, tan a menudo como pueda el
procesador gráfico. Con el escalado (*Upscaling*) activado, se dibujan más
pequeñas cuando hace falta para mostrar una nueva en cada refresco de la
pantalla, y se amplían hasta llenar la ventana: más fluido y algo más suave. Un
viaje detenido se dibuja siempre a tamaño completo.

## OPTIONS

- `-h, -?, --help` — mostrar la ayuda breve de esta orden.
- `--at SECONDS, --at=SECONDS` — abrir detenido en ese momento del viaje, de 0 a
  120, con hasta seis decimales. `Space` lo deja seguir. No se puede usar con
  `--time`.
- `--time` — no abrir ninguna ventana y cronometrar seis tramos del viaje a
  1280×720 y a 1920×1080 en cada procesador gráfico que pueda dibujarlo. De cada
  uno muestra cuántas imágenes llegaron por segundo y cuánto ocuparon la mediana y
  la más larga al procesador gráfico y a los núcleos, y escribe lo mismo en el
  registro del sistema, de donde se puede copiar. También muestra cuánto ocupa
  cada parte de una imagen al procesador gráfico, y cuánto tardan los núcleos en
  calcular una imagen, con uno y con todos. Ningún tiempo es incorrecto: sirven
  para comparar una máquina con otra.

## EXAMPLES

- `daymark` — ver el viaje desde el principio.
- `daymark --at 55` — abrir con el sol poniéndose tras el faro.
- `daymark --time` — cronometrar esta máquina.

## EXIT STATUS

- `0` — usted salió, se mostraron los tiempos o se mostró la ayuda.
- `2` — no se entendió la línea de órdenes.
- `85` — no se sirve ningún procesador gráfico, o ninguno puede dibujar Daymark.
- `86` — no se pudo construir la escena.
- `87` — el procesador gráfico dejó de dibujar.
- `88` — no se pudieron mostrar los tiempos.

Cualquier otro valor es la negativa del escritorio a abrir una ventana, cuyo
motivo se muestra.
