## NAME

mount — listar los sistemas de archivos montados o montar una imagen de disco, un archivo comprimido o un recurso compartido de red

## SYNOPSIS

`mount`

`mount [option...] image [target]`

`mount [option...] //host/share [target]`

`mount --list-held`

`mount --replay-held name`

`mount --discard-held name`

## DESCRIPTION

Sin operandos, lista los sistemas de archivos montados, una línea
`source on target type fstype (options)` por cada lugar en el que se
muestra un volumen. `-t` lista entonces solo los tipos que nombra su
lista separada por comas; una lista que empieza por `no` lista todos
los tipos que no nombra.

Con un operando `image`, monta el volumen que contiene ese archivo de
imagen de disco: un disco ISO 9660 o UDF (`.iso`), un disquete Acorn
ADFS o AmigaDOS (`.adf`, `.adl`, `.adm`, `.ads`), una partición de
disco duro AmigaDOS (`.hdf`) o un volumen FAT32. Lo que guarda la
imagen se reconoce por su contenido, nunca por su nombre. El volumen se
monta solo para usted, en `/Storage/name`, con un nombre tomado de la
etiqueta del volumen o, en su defecto, del nombre de archivo de la
imagen; nadie más puede abrirlo. Se monta en modo de lectura y
escritura cuando usted puede escribir en la imagen y su formato admite
escritura, y en modo de solo lectura en caso contrario, en cuyo caso
`mount` lo advierte. Nunca se ejecutan programas desde un volumen
montado a partir de una imagen.

Un `target` de la forma `/Storage/name` monta el volumen bajo ese
nombre. Cualquier otro `target`, un directorio vacío de su propiedad
bajo `/Users` o en un volumen de `/Storage`, muestra también el volumen
allí; un directorio en un volumen FAT32 o ADFS no puede mostrarlo.

Un archivo comprimido se monta del mismo modo, y sus elementos pasan a
ser los archivos y las carpetas del volumen: un zip (`.zip`), un tar,
sin comprimir o comprimido con gzip o bzip2 (`.tar`, `.tar.gz`, `.tgz`,
`.tar.bz2`), un solo archivo comprimido con gzip o bzip2 (`.gz`,
`.bz2`), un archivo comprimido Spark o ArcFS de RISC OS (`.spk`, `.arc`)
o un archivo RAR (`.rar`). Los tipos de archivo y los atributos de
RISC OS acompañan a cada elemento. Los cambios se guardan sustituyendo
el archivo comprimido, así que este solo se monta en modo de lectura y
escritura cuando usted puede escribir tanto en él como en la carpeta que
lo contiene. Un archivo RAR se monta siempre en modo de solo lectura. No
se monta un archivo comprimido dividido en varias partes ni uno cuyos
nombres estén cifrados, y un elemento cifrado no se puede leer.

Una imagen de disco de BBC Micro (`.ssd`, `.dsd`) se monta como un
volumen con los archivos que contiene, cada uno con el nombre que le da
el propio sistema de archivos del disco: su directorio, un punto y luego
su nombre (`$.ELITE`); un `.dsd` de doble cara muestra sus dos caras
como las carpetas `Drive 0` y `Drive 2`. Las direcciones de carga y de
ejecución de un archivo lo acompañan, y un cambio se escribe en el disco
como lo escribiría el BBC Micro, con todos los demás sectores
conservados tal como estaban.

El volumen sigue montado hasta que usted lo desmonte con `unmount` o
termine su sesión. Una imagen que contiene un disco particionado, uno
de los discos de un conjunto RAID o un sistema de archivos cuyos
propietarios registrados se respetan siempre (ext2, ext3, ext4, ARXFS)
no se monta, y `mount` indica el motivo.

Un disco que se vuelve a conectar mientras aún retenía cambios sin
escribir en él se monta en modo de solo lectura, con los cambios
conservados, cuando su dispositivo no puede demostrar que es el mismo
disco y no una copia; el listado lo marca con `[replay-unconfirmed]`, y
`--list-held` lista solo esos volúmenes. `--replay-held` escribe en él
los cambios, si su contenido muestra que no ha cambiado desde entonces;
`--discard-held` los descarta y toma el disco tal como está. En ambos
casos el volumen se monta de nuevo, en modo de lectura y escritura
cuando es posible. Responder requiere la autoridad de montaje
(`CAP_FS_MOUNT`); para un disco extraíble, el escritorio también
pregunta al usuario que está ante el ordenador.

Un operando `//host/share` monta un recurso compartido de red, con `-t
smb` o sin él. El servicio de recursos de red inicia sesión en el equipo
por SMB 3, cifrado, y el recurso aparece en `/Storage/name`, con el nombre
del propio recurso salvo que `-o name=` o un destino `/Storage/name` lo
nombre, y también en un directorio `target`, como una imagen. El equipo es
un nombre, una dirección o una dirección IPv6 entre corchetes con su
enlace, `[fe80::1%eth0]`.

La cuenta es la que nombra `-o user=`, si no la que nombra un archivo `-o
credentials=`, si no la suya, y la contraseña se pide en el terminal, sin
mostrar nada al escribirla, salvo que el archivo de credenciales contenga
la contraseña de esa cuenta: una contraseña nunca se da en la línea de
órdenes, y la tecleada solo se lee de un terminal. Un recurso se monta solo
para usted, sean cuales sean los propietarios que registre el servidor:
sus carpetas son `rwx------` y sus archivos `rw-------`, así que nadie más
llega a él a través de su sesión. Con la autoridad de montaje
(`CAP_FS_MOUNT`), `-o shared` lo muestra en su lugar al grupo de
almacenamiento, y `uid=`, `gid=`, `file_mode=` y `dir_mode=` como
indiquen; sin ella, `mount` los rechaza antes de pedir ninguna contraseña. Un recurso nunca ejecuta programas y sigue montado hasta que lo
separe con `unmount` o termine su sesión; su conexión se rehace cuando
vuelve la red.

## OPTIONS

- `-r, --read-only` — montar el volumen en modo de solo lectura (como
  `-o ro`).
- `-w, --rw, --read-write` — montar el volumen en modo de lectura y
  escritura o no montarlo: una imagen en la que usted no puede
  escribir, o cuyo sistema de archivos no admite escritura, no se
  monta. Un `-r` posterior anula esta opción; un `-o ro` o un `-o rw`
  posterior no la anula. De `-r`, `-w`, `-o ro` y `-o rw`, la última
  decide si el volumen queda en modo de solo lectura.
- `-t, --types <list>` — los sistemas de archivos, separados por comas,
  de los cuales la imagen debe contener uno, tal como los nombra la
  lista de montajes (`iso9660`, `udf`, `adfs`, `affs`, `fat32`, `zip`,
  `tar`, `tar.gz`, `tar.bz2`, `gzip`, `bzip2`, `spark`, `arcfs`, `rar`,
  `dfs`), o `auto` para cualquiera que contenga; una lista que empieza
  por `no` nombra los que la imagen no debe contener. Lo que guarda la
  imagen se reconoce por su contenido, así que el orden no elige nada:
  un disco que contiene a la vez UDF e ISO 9660 se monta como UDF, salvo
  que su ISO 9660 conserve registros Rock Ridge o RISC OS. Si la imagen
  no contiene ninguno de esos sistemas de archivos o si la lista no
  nombra ningún tipo que una imagen de disco contenga, no se monta.
  El tipo de un recurso compartido de red es `smb`, o `smb3`, como lo
  nombra la lista, o `cifs`, como lo nombra `mount.cifs`.
- `-o, --options <list>` — una lista separada por comas de `ro`, `rw`
  (lectura y escritura cuando sea posible, el valor predeterminado),
  `noexec`, `loop` y `name=name`, el nombre que ha de tomar el volumen.
  Una imagen se monta como `noexec` y `loop` en cualquier caso; un
  recurso no admite `loop`.
  Para un recurso, además `user=usuario` (o `dominio\usuario` o `dominio/usuario`),
  `domain=dominio`, `credentials=archivo` — líneas `username=`, `domain=`
  y `password=`, en un archivo suyo que nadie más pueda leer ni escribir
  (modo `0600`) —, `port=puerto` (445 si no se indica) y
  `vers=3.0`, `3.0.2` o `3.1.1` (también `3`, `3.02` y `3.11`), la versión
  de SMB más antigua que se acepta, que solo puede elevar la más antigua
  que acepta este equipo; con la autoridad de montaje,
  también `shared`, `uid=` y `gid=` (un nombre o un número), y
  `file_mode=` y `dir_mode=` (en octal), siendo toda parte no indicada la
  de la presentación privada.
  Las grafías de `mount.cifs` — `username=`, `dom=`, `workgroup=` y `cred=` — equivalen a `user=`, `domain=` y `credentials=`, y `seal` y `vers=default` dicen lo que todo montaje de un recurso ya es.
- `-v, --verbose` — indicar dónde se montó el volumen.
- `-l, --show-labels` — se acepta para el listado, que no tiene
  etiquetas que añadir.
- `--list-held` — listar solo los volúmenes cuyos cambios esperan
  `--replay-held` o `--discard-held`.
- `--replay-held <name>` — escribir en su disco los cambios que retiene
  un volumen, si su contenido aún muestra que no ha cambiado; `name` es
  el nombre del volumen en `/Storage`, un directorio donde se muestra o
  su raíz `id::`.
- `--discard-held <name>` — descartar los cambios que retiene un
  volumen y tomar su disco tal como está.
- `-h, -?, --help` — mostrar la ayuda breve de esta orden.

## EXAMPLES

- `mount` — listar los sistemas de archivos montados.
- `mount Workbench.adf` — montar una imagen de disquete de Amiga, en
  `/Storage/workbench` si esa es su etiqueta.
- `mount -r disc.iso /Storage/disc` — montar una imagen de disco en
  modo de solo lectura como `disc`.
- `mount -v -t adfs Elite.adl` — montar una imagen de disquete de
  Acorn, indicando dónde.
- `mount Photos.zip` — montar un archivo zip, en modo de lectura y
  escritura cuando usted puede escribir en él y en su carpeta.
- `mount -r backup.tar.gz /Storage/backup` — montar un tar comprimido en
  modo de solo lectura como `backup`.
- `mount --list-held` — listar los volúmenes cuyos cambios esperan una
  respuesta.
- `mount --replay-held backup` — escribir en su disco los cambios que
  retiene `/Storage/backup`.
- `mount //office/photos` — montar el recurso `photos` de `office` en
  `/Storage/photos`, iniciando sesión con su cuenta.
- `mount -o user=ada,domain=OFFICE //office/photos /Storage/work` —
  montarlo como `ada` del dominio `OFFICE`, con el nombre `work`.

## EXIT STATUS

- `0` — se escribió la lista, se montó el volumen o se escribieron o
  descartaron sus cambios retenidos (o se escribió la ayuda breve).
- `1` — no se entendió la línea de órdenes, se rechazó un archivo de
  credenciales, o usted no puede hacer lo que se pidió.
- `2` — no se pudo leer la lista de montajes o su propia cuenta, o no
  se pudo escribir en el terminal.
- `32` — la imagen o el recurso no se montó, o los cambios del volumen no
  se escribieron ni se descartaron.

## ENVIRONMENT

- `LANG` — la configuración regional preferida para la ayuda breve
  (una etiqueta BCP-47 como `fr-FR`).

## SEE ALSO

- `unmount`
- `smbtree`
- `df`
- `man`
