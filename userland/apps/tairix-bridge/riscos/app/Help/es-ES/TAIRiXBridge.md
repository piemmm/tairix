## NAME

TAIRiXBridge — TAIRiX Bridge, programas de RISC OS en el escritorio de TAIRiX

## SYNOPSIS

`TAIRiXBridge`

## DESCRIPTION

Ejecuta programas de RISC OS —programas BASIC, herramientas de línea de
órdenes y juegos de una sola tarea— en el escritorio de TAIRiX, cada uno con
su pantalla en una ventana propia. El RISC OS en el que se ejecutan es el de
TAIRiX Bridge, escrito a partir de documentación publicada; no contiene código
de RISC OS.

Los programas se ejecutan en sesiones. La sesión compartida es la máquina
RISC OS que muestra la ventana TAIRiX Bridge: su disco propio es la carpeta
RISC OS de sus Documentos, su secuencia de arranque se ejecuta al iniciarse y
un programa de su propio almacenamiento se ejecuta en ella. Un programa de
cualquier otro lugar —soportes extraíbles, una imagen de disco, un recurso
compartido de red— o de origen desconocido se ejecuta en una sesión aislada
propia, que nunca ve su carpeta RISC OS y termina con su último programa.
Ejecutar en la sesión compartida ejecuta un archivo en la sesión compartida,
venga de donde venga.

Al ejecutar un programa solo se ve el programa. La ventana de la máquina en la
que se ejecuta aparece por sí sola únicamente cuando algo va mal, o cuando el
programa termina sin haber mostrado nada. Para abrirla, elija la máquina
—Máquina 1, Máquina 2, etc., cada una con lo que ejecuta— en Máquinas, en el
menú de TAIRiX Bridge en la barra de iconos. Cerrar la ventana deja la máquina
y sus programas en marcha.

Algunos juegos manejan directamente el hardware del Archimedes de Acorn.
TAIRiX Bridge ejecuta un juego así en modo máquina: en una máquina propia, un
Archimedes. Lo pasa a ella por sí solo en cuanto el juego recurre a ese
hardware, y un aviso lo indica; si el juego ya ha mostrado algo, ha modificado
un archivo o se ha unido al escritorio de RISC OS, pregunta antes. La elección
se recuerda. Para cambiarla, abra el menú de la carpeta del juego y elija
Automático, Activado o Desactivado en Modo máquina.

Los programas anteriores a RISC OS 3.5, que salió en abril de 1994, ven el
escritorio de RISC OS en 16 colores, como entonces, y los posteriores en todos
los colores; el que tiene más colores que mostrar los recibe. Para elegir usted
mismo, abra el menú de la carpeta del programa y elija Automático, 16, 256 o
Millones en Colores.

La ventana de una sesión enumera sus tareas, cada una con su memoria y si está
en pausa u ocupada, y lo que ocupan las áreas compartidas de la sesión. Ejecutar elige
un archivo para ejecutar; un archivo soltado en la ventana, o abierto con
TAIRiX Bridge, también se ejecuta. Elegir una tarea y luego Pausa o Salir la
detiene o la termina.

La pantalla de cada programa es una ventana propia, con su imagen escalada a la
ventana en las proporciones de su modo. El botón Pantalla abre el menú de la
ventana: Pantalla completa, escalado nítido o suave, Pausa, Reiniciar, que
termina el programa y lo vuelve a ejecutar en la misma ventana, y Depurador,
que abre un depurador para su máquina. La pantalla toma todo el teclado, cada
tecla con el número que le da RISC OS. Select, Menu y Adjust son los botones
principal, secundario y central. En cuanto un programa mueve el ratón por sí
mismo, un clic captura el ratón para él, y una sola pulsación de la tecla Meta
lo libera.

Cerrar todas las ventanas deja TAIRiX Bridge en la barra de iconos: un clic en
él vuelve a abrir la ventana de una máquina, y Salir en su menú
termina todas las sesiones y la aplicación.

Ajustes elige el orden de los botones, la memoria que puede tomar cada sesión,
si cada programa se aísla y cómo se escalan las pantallas. El proceso de
trabajo de una sesión no tiene ninguna autoridad: los archivos que lee y
escribe se le transmiten, y un proceso que falla termina su sesión, con el
motivo mostrado en la ventana de la sesión.

## OPTIONS

`-h`, `-?`, `--help`
: Escribir esta ayuda en la salida estándar y salir.

## EXIT STATUS

Cero una vez elegido Salir en su menú de la barra de iconos. Distinto de cero
cuando se rechazó el canal de ventanas, el buzón de eventos o la sesión de
escritorio; el motivo se indica en el flujo de error estándar.
