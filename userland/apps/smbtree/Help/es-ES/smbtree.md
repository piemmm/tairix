## NAME

smbtree — listar los equipos de la red que ofrecen recursos compartidos, o los recursos de un equipo

## SYNOPSIS

`smbtree [-S | -D] [-t seconds]`

`smbtree [-a] [-U user] [-W domain] [-A file] [-p port] host...`

## DESCRIPTION

Sin operandos, busca durante cinco segundos, o tanto tiempo como diga
`-t`, los equipos de su red que ofrecen recursos compartidos de archivos —
los que anuncian uno por DNS multicast, y los equipos Windows que se
anuncian por WS-Discovery — y lista cada uno que encuentra como `\\nombre`
seguido de dónde se le alcanza, su dirección o su nombre de host, bajo el
grupo de trabajo o el dominio al que dice pertenecer. Un equipo cuyo
nombre mezcla sistemas de escritura como lo haría una suplantación se
marca con `[Name mixes scripts]`. Buscar equipos nunca pide una contraseña
ni monta nada. Con `-D`, solo se listan los grupos de trabajo y los
dominios.

Con operandos `host`, inicia sesión en cada equipo y lista debajo sus
recursos de disco, como `\\equipo\recurso` seguido de la descripción que
le da el servidor. Un equipo se escribe `host` o `//host`; una dirección
IPv6 se escribe entre corchetes, con el enlace en que está una dirección
de enlace local: `[fe80::1%eth0]`. La cuenta es la que nombra `-U`, si no
la que nombra un archivo de credenciales `-A`, si no la suya. Se pide
una contraseña en el terminal para cada equipo por turno, con un aviso que
lo nombra, sin mostrar nada al escribirla, salvo que el archivo de
credenciales contenga la contraseña de esa cuenta; una contraseña nunca se
da en la línea de órdenes, y la tecleada solo se lee de un terminal.

Cada sesión va cifrada, con SMB 3.0 o posterior: un servidor que ofrezca
menos, o solo acceso de invitado, no se lista, y `smbtree` dice por qué.
Los recursos especiales que un servidor reserva para su administración
(`C$`, `ADMIN$`) solo se listan con `-a`. Los nombres y las descripciones
los escribe el servidor, así que un carácter que sería invisible o podría
alterar el terminal se muestra como el carácter de sustitución (U+FFFD).

Lo que una lista omite — equipos más allá del máximo que puede mostrar una
fuente, los recursos especiales, un recurso cuyo nombre ningún montaje
puede tomar, los recursos más allá de los 256 primeros — se dice en el
flujo de información estándar (descriptor 3), nunca se omite en silencio.

## OPTIONS

- `-a, --all` — listar también los recursos especiales (`C$`, `ADMIN$`).
- `-S, --servers` — listar los equipos bajo sus grupos de trabajo y
  dominios, como sin opción.
- `-D, --domains` — listar solo los grupos de trabajo y los dominios a
  los que pertenecen los equipos.
- `-t, --timeout <seconds>` — cuánto tiempo buscar equipos, de 1 a 60
  segundos; 5 si no se indica.
- `-U, --user <user>` — la cuenta con la que iniciar sesión, `usuario`,
  `dominio\usuario` o `dominio/usuario`.
- `-W, --workgroup <domain>` — el dominio de la cuenta.
- `-A, --authentication-file <file>` — leer la cuenta, su dominio y su
  contraseña de `file`: líneas `username=`, `domain=` y `password=`. El
  archivo debe ser suyo y no poder leerlo ni escribirlo nadie más (modo
  `0600`).
- `-p, --port <port>` — el puerto en que los equipos sirven SMB; 445 si no
  se indica.
- `-h, -?, --help` — mostrar la ayuda breve de esta orden.

## EXAMPLES

- `smbtree` — listar los equipos de la red que ofrecen recursos
  compartidos.
- `smbtree -D` — listar los grupos de trabajo y los dominios de la red.
- `smbtree office` — listar los recursos de `office`, iniciando sesión con
  su cuenta.
- `smbtree -a -U ada -W OFFICE office` — listar todos los recursos de
  `office`, también los especiales, como `ada` del dominio `OFFICE`.
- `smbtree -A nas.credentials nas.local` — listar los recursos de
  `nas.local`, con la cuenta y la contraseña leídas de un archivo.

## EXIT STATUS

- `0` — se escribió la lista (o la ayuda breve).
- `1` — no se entendió la línea de órdenes, no se pudo explorar la red, o
  no se pudieron listar los recursos de un equipo.
- `2` — no se pudo escribir en el terminal.

## ENVIRONMENT

- `LANG` — la configuración regional preferida para la ayuda breve (una
  etiqueta BCP-47 como `fr-FR`).

## SEE ALSO

- `mount`
- `unmount`
- `dns-sd`
- `man`
