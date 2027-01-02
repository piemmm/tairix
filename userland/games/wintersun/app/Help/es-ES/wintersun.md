## NAME

wintersun — recorrer un mundo generado proceduralmente

## SYNOPSIS

`wintersun [--seed SEED | --reference-scene | --time]`

## DESCRIPTION

Abre una ventana de escritorio sobre un mundo generado, visto desde detrás y por
encima de usted mientras lo recorre: un terreno que la máquina sintetiza en
lugar de distribuir, cuyas colinas ocultan lo que hay tras ellas, iluminado por
un sol bajo que proyecta sombras largas por cada ladera.

El mundo va desde un casquete de hielo en el extremo norte hasta la selva
tropical más allá del ecuador. Su clima sigue a la latitud, a los vientos
dominantes y a las montañas que se les interponen, de modo que un desierto se
extiende donde no llega la lluvia y una turbera donde el agua no puede drenar.
Cada mundo es fruto de un solo número, su semilla: la misma semilla abre el
mismo mundo en todas las máquinas.

Nada de este mundo se almacena como ilustración. Cada material del que está
hecho el suelo — hielo, arena de duna, hierba seca, suelo de bosque, granito —
es un puñado de números que el cliente convierte en textura al dibujar, de modo
que el mundo se ve igual en todas las máquinas y casi no ocupa espacio en disco.
Los caminos se desgastan sobre lo que cruzan en lugar de posarse encima.

El terreno que aún no se ha generado se dibuja como el hueco que es y se
rellena a medida que llega. El cliente dibuja lo que tiene en lugar de
detenerse a esperar, así que la ventana sigue respondiendo mientras el mundo
se pone al día.

Las flechas o `W`, `A`, `S`, `D` caminan. Dos teclas mantenidas a la vez
recorren la diagonal entre ellas a la misma velocidad, y las teclas opuestas
se anulan. La vista le sigue y se detiene en el borde del mundo en lugar de
salirse de él. Las laderas demasiado empinadas y el agua demasiado profunda le
desvían.

`+` y `-` acercan y alejan la vista, en cinco pasos, cada uno el doble de lejos
que el anterior, desde seis celdas del mundo de distancia hasta noventa y seis.

`F11` pone la ventana en pantalla completa y la devuelve después a como
estaba: una ventana maximizada vuelve maximizada. `Esc` la restaura. `Q` sale.

Cada detalle se dibuja en su nivel más fino hasta que elija otra cosa. La fila
*Settings…* del menú del juego en la barra de iconos abre su ventana de ajustes,
donde la calidad es *Ultra*, cada detalle en su nivel más fino; *Basic*, cada
detalle en su nivel más sencillo al tamaño completo de la ventana; *Custom*, su
propia elección de las sombras, la textura del suelo y la escala de renderizado,
cada una en su propio control deslizante; o *Auto*. Mover un control deslizante
hace que la elección sea *Custom*. Su elección se conserva para la próxima vez
que juegue.

En *Auto* el cliente reduce el detalle cuando los fotogramas llevan un rato
llegando tarde — primero las sombras, luego la escala de renderizado — y lo
devuelve, paso a paso, a medida que se recuperan. Juzga a lo largo de segundos y
no de fotogramas sueltos, así que un momento de otro trabajo en la máquina no
cuesta nada y una ventana mayor no lo lleva a su nivel más sencillo, y nunca
dibuja las figuras demasiado pequeñas para leerlas.

Si la máquina tiene una GPU que puede dibujar el juego, lo dibuja la GPU, a la
resolución completa de la ventana. Si no, lo dibuja el procesador, y una ventana
mayor que 2560×1440 se dibuja a ese tamaño como máximo y luego se amplía.

## OPTIONS

- `-h, -?, --help` — mostrar la ayuda corta de este comando.
- `--seed SEED, --seed=SEED` — abrir el mundo que nombra SEED, un número entero
  de 0 a 18446744073709551615. Sin esta opción, el juego extrae una semilla
  nueva y la comunica en el flujo de información estándar, el descriptor 3, para
  que el mismo mundo pueda volver a abrirse. No se admite con
  `--reference-scene`, que es un único mundo fijo.
- `--reference-scene` — dibujar la escena de referencia fija y mantenerla
  quieta: un mismo mundo, los mismos personajes y el mismo instante en todas las
  máquinas, para que una imagen de la ventana pueda compararse con otra dibujada
  en otro lugar. Dos imágenes dibujadas por el procesador son idénticas; una
  dibujada por una GPU difiere levemente a lo largo de los contornos. `F11` y
  `Esc` siguen cambiando el tamaño de la ventana; nada más se mueve.
- `--time` — sin abrir ninguna ventana, medir cuánto tarda en dibujarse un
  fotograma de la escena de referencia: con cada GPU que pueda dibujarla y
  después con el procesador, a 1280×720 y a 1920×1080, tal como la muestra el
  juego al abrirse y también a ras de suelo, hasta donde alcanza la vista. De
  cada medición el juego imprime la mediana de los tiempos por fotograma y el
  más largo, y los escribe también en el registro del sistema, desde donde se
  puede copiar el resultado. Ningún tiempo es incorrecto: sirven para comparar
  una máquina con otra. No se admite con `--seed` ni con `--reference-scene`.

## EXIT STATUS

`0` al salir. Un estado distinto de cero indica su motivo en la salida de
error: el mundo no se pudo generar, la ventana no se pudo abrir, o se perdió
el canal de eventos de la sesión.

- `2` — la línea de comandos no se entendió.
- `87` — la escena de referencia no se pudo dibujar.

## SEE ALSO

`sapper`
