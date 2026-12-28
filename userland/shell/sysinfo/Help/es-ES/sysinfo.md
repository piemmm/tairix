## NAME

sysinfo — consultar información del sistema

## SYNOPSIS

`sysinfo <query>`

## DESCRIPTION

Emite una consulta tipada a la API de información del sistema y muestra
la respuesta. TAIRiX no tiene `/proc` ni `/sys`: este comando es la
cara de terminal de la misma API versionada y controlada por
capacidades que usa todo programa, y ningún camino elude el control de
capacidad.

Las consultas:

- `processes`, `ps` — listar procesos, una fila por proceso.
- `memory`, `mem` — estadísticas de memoria del núcleo (necesita
  `CAP_SYSINFO_KERNEL`).
- `hardware`, `hw` — el árbol de hardware detectado, y una fila por
  dispositivo gráfico y por GPU: su ocupación, su frecuencia de reloj y su
  memoria (necesita `CAP_SYSINFO_HW`).
- `identity`, `id` — identidad de la máquina y versión del SO.
- `uptime` — tiempo desde el arranque y la hora de arranque.
- `limits`, `rlimits` — sus límites de recursos efectivos y su uso en
  vivo.
- `seats` — el inventario de asientos: el propietario de cada pantalla
  y su consola en primer plano (necesita `CAP_SYSINFO_HW`).
- `pressure` — el indicador de presión de memoria en vivo: banda,
  umbrales y contadores de transición (necesita `CAP_SYSINFO_KERNEL`).
- `reclaim` — el libro de cachés recuperables, una fila por clase
  (necesita `CAP_SYSINFO_KERNEL`).
- `ramzip` — los contadores del nivel de memoria comprimida (necesita
  `CAP_SYSINFO_KERNEL`).
- `cpu` — profundidad de cola, cambios de contexto y expropiaciones por
  CPU (necesita `CAP_SYSINFO_KERNEL`).
- `cpuinfo` — el informe del procesador por CPU (un superconjunto de
  `/proc/cpuinfo`): modelo/fabricante, clase de rendimiento, indicadores
  de extensiones ISA, el registro de identidad en bruto, la frecuencia de
  reloj de núcleo medida en vivo (en MHz — o un honesto «unknown» donde
  no existe contador de reloj de núcleo) y la frecuencia fija de
  referencia o base de tiempo. Datos públicos del hardware, no requiere
  ninguna capacidad.
- `irq`, `irqs` — la tabla de IRQ del núcleo: una fila por cada línea de
  interrupción vinculada — su identificador, la tarea del controlador
  propietaria, el número de interrupciones desde el arranque y si la
  línea está en cuarentena (necesita `CAP_SYSINFO_HW`).
- `frames` — lo que han costado los fotogramas compuestos de cada sesión
  de escritorio: una fila por cada sesión que publica — los píxeles que
  sus fotogramas recompusieron y la media por fotograma, el múltiplo de
  sobredibujado (aportaciones de capas por píxel dañado), la parte
  resuelta copiando un tramo opaco, los píxeles que un fondo de cristal
  esmerilado recalculado volvió a desenfocar, los píxeles convertidos al
  formato de barrido de pantalla, el peor fotograma individual y su parte
  de la pantalla, las llamadas al controlador que los presentaron, y los
  aciertos y fallos de la caché de la decoración de ventanas. Son las
  cifras propias del escritorio — solo un proceso que posea un compositor
  puede contar píxeles —, así que cada fila nombra al publicador tal como
  lo certificó el servicio, y una sesión que no ha publicado nada no
  imprime ninguna fila (necesita `CAP_SYSINFO_GLOBAL`).
- `storage`, `io` — tres tablas por volumen, con una fila en cada una por
  cada volumen respaldado por bloques y consciente de fallos, identificada
  por un prefijo del identificador duradero del volumen y con el nombre
  del dispositivo que lo sirve. Esa identidad es el punto final del
  servicio de bloques que lo sirve cuando un controlador en espacio de
  usuario sirve el dispositivo, y una identidad reservada gestionada por
  el núcleo cuando es el núcleo quien lo gestiona — el disco desde el que
  arrancó la máquina, que no tiene ningún punto final de servicio.
  **Servicio** nombra además el dispositivo: el nombre corto que declara
  su propio controlador (`virtio-blk`, `emmc2`, `usb-msd`), o `-` si no
  declara ninguno. Lleva los bytes acumulados, las peticiones completadas
  y el tiempo de ocupación del dispositivo que un lector convierte, por
  diferencias, en rendimiento, IOPS, utilización y espera — nada viene
  precalculado, así que dos lectores nunca heredan una misma ventana de
  promediado (no necesita ninguna capacidad). **Cola** lleva lo que está
  pendiente ahora, los acumuladores de cuyas diferencias sale una
  profundidad media, y la profundidad y el plazo que permite la propia
  clase del dispositivo. **Salud** lleva la disponibilidad actual del
  volumen (available/degraded/recovering/lost) y los contadores
  acumulados de resultados (finalizaciones, reinicios, expiraciones,
  errores de medio, reintentos) en los que se hace visible un disco
  defectuoso o inestable. Las dos últimas necesitan `CAP_SYSINFO_KERNEL`;
  la tabla de servicio se imprime primero, así que un llamante sin esa
  capacidad sigue leyendo las cifras de utilización antes de que se
  notifique la negativa.
- `raid`, `arrays` — los conjuntos RAID compuestos y los dispositivos que
  mantiene el compositor de conjuntos: una fila por conjunto — un prefijo
  de su identidad, su nivel, su salud
  (optimal/degraded/recovering/failed), el número de miembros
  sincronizados y definidos, su unidad de franja, su número de bloques y
  cualquier reconstrucción o verificación en curso — luego una fila por
  dispositivo — su nodo del árbol de hardware, el conjunto al que
  pertenece (un guion para un candidato no afiliado), su ranura, su papel
  (candidate/held/in-sync/resyncing/faulted), su tamaño y la generación
  de metadatos que porta (necesita `CAP_SYSINFO_HW`).
- `dma`, `iommu` — las unidades de traducción DMA: una fila por unidad — su
  nodo en el árbol de hardware, su familia, si traduce o por qué no, cómo
  señala sus fallos, dónde residen sus traducciones, los propietarios y
  flujos del firmware que mantiene, y sus fallos registrados y descartados,
  y los flujos que una tormenta silenció, desde el arranque — después una
  fila por grupo de aislamiento que tiene un propietario — su unidad, el
  nodo y la generación del titular y en qué estado está ese propietario —
  después una fila por nodo que una unidad traduce para un propietario — su
  unidad y su grupo, la generación y el estado de su propietario, sus
  flujos, y las correspondencias de su dominio y los bytes que abarcan
  (requiere `CAP_SYSINFO_HW`).
- `gpu` — las GPU servidas: una fila por GPU que sirve un controlador — el
  nodo de su dispositivo en el árbol de hardware y el canal por el que un
  programa la abre.
- `audio`, `sound` — los dispositivos de sonido: una fila por salida y por
  entrada — su identificador, si es la predeterminada de su sentido, su
  nivel y su silencio, la frecuencia medida de su reloj mientras suena, los
  fotogramas perdidos, su ubicación y su nombre — y después una fila por
  cada flujo de sonido propio — su dispositivo, sentido, función y estado,
  su posición, sus fallos y quién lo tiene.
- `show <resource-ref>` — lee una referencia de recurso
  `info:`/`state:`/`stats:` e imprime su valor. Esos espacios de nombres
  sirven valores con tipo a través de esta API, nunca flujos de bytes: `cat`
  no puede abrirlos. Una negativa nombra la capacidad necesaria.
- `describe <resource-ref>` — imprime el sobre de la respuesta en lugar del
  valor: su productor, la autorización con la que se sirvió y los metadatos
  de la carga — para una métrica su clase, unidad, comportamiento de
  reinicio y ventana de muestreo; para un hecho su tipo y sensibilidad.
- `help` — la ayuda corta de este comando.

Sin consulta, se muestra la ayuda corta.

## OPTIONS

- `--all, -a` — con `processes`: listar todos los procesos del sistema
  en lugar de solo los suyos; el servicio concede esta vista únicamente
  a un llamante que posea `CAP_SYSINFO_GLOBAL`.
  Con `audio`, todos los flujos de sonido de la máquina, con la misma
  capacidad.
- `-h, -?` — mostrar la ayuda corta de este comando.

## EXAMPLES

- `sysinfo identity` — imprimir la identidad de la máquina y la versión
  del SO.
- `sysinfo ps --all` — listar todos los procesos del sistema.
- `sysinfo frames` — mostrar lo que cuestan los fotogramas del
  escritorio.

## EXIT STATUS

- `0` — la consulta fue respondida y mostrada.
- `1` — el servicio rechazó o falló, o el resultado no pudo entregarse.
  Una línea de comandos no comprendida también termina con `1`.

## ENVIRONMENT

- `LANG` — la configuración regional preferida para la ayuda corta (una
  etiqueta BCP-47 como `es-ES`).

## SEE ALSO

- `man`
- `ps`
- `top`
