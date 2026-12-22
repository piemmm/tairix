## NAME

wifi — mostrar y cambiar el wifi de este ordenador

## SYNOPSIS

`wifi [status] [-i <iface>]`

`wifi scan [-i <iface>]`

`wifi list [-i <iface>]`

`wifi connect <network> [-i <iface>] [--hidden] [--open] [--no-save] [--no-autojoin] [--private | --hardware-address] [--passphrase-file=<file>]`

`wifi disconnect [-i <iface>]`

`wifi known`

`wifi forget <network> [--open]`

`wifi autojoin <network> on|off [--open]`

`wifi private <network> on|off [--open]`

`wifi radio [on|off] [-i <iface>]`

## DESCRIPTION

`status`, la orden cuando no se da ninguna, muestra cada interfaz wifi: si
está apagada, inactiva, buscando, conectándose, conectada o desconectándose
y, de la red a la que está unida, su nombre, su seguridad, la señal en dBm y
como calidad, el canal y la banda, el punto de acceso, la dirección desde la
que se unió —la dirección privada de la red o la propia de la interfaz— y la
velocidad de transmisión. Una conexión fallida se muestra con su motivo.

`scan` pide a la interfaz que busque, espera a que termine la búsqueda y
lista lo que encontró; `list` lista lo que encontró la última búsqueda sin
buscar. Cada red ocupa una fila: `*` marca la red unida y `+` una recordada;
después vienen la señal más fuerte en dBm, su calidad, la seguridad, las
bandas en que se oyó y, al final, su nombre, que es el resto de la fila.

`connect` se une a una red y espera para decir cómo terminó la conexión. Se
une a la red de ese nombre que está al alcance: la segura cuando una red
segura y una abierta comparten el nombre, salvo que se dé `--open`. Una red
recordada fuera de alcance se busca; una que ni está al alcance ni se recuerda
se busca una vez. Una red que oculta su nombre se une con `--hidden`, como
segura salvo que se dé `--open`.

La frase de acceso de una red segura se pide sin eco, o se lee del archivo
que nombra `--passphrase-file`: un archivo normal suyo que nadie más puede
leer ni escribir y que guarda la frase de acceso en su única línea. Una red
recordada se une con la frase de acceso recordada, salvo que un archivo dé
otra. Una red WPA2 admite de 8 a 63 caracteres ASCII, o 64 dígitos
hexadecimales; una red WPA3 admite una contraseña de hasta 256 octetos.

Una red a la que se une se recuerda y se vuelve a unir por sí sola cuando
está al alcance, salvo que `--no-save` o `--no-autojoin` digan otra cosa. Se
une desde su dirección privada, una dirección hecha solo para esa red, salvo
que los ajustes de la máquina digan otra cosa o `--hardware-address` pida la
propia de la interfaz.

`disconnect` deja la red unida; no se une nada por sí solo hasta que se pida
una conexión o se apague y se vuelva a encender la radio. `radio` muestra si
la radio de cada interfaz está encendida, o enciende o apaga una; la radio
sigue como se dejó entre arranques.

`known` lista las redes recordadas: la seguridad de cada una, si se une por
sí sola, si desde su dirección privada y si oculta su nombre. Nunca se muestra
una frase de acceso. `forget` olvida una, `autojoin` activa o desactiva que se
una por sí sola y `private` que se una desde su dirección privada; se refiere
a la red segura del nombre dado, salvo que se dé `--open`.

Una orden que actúa sobre una interfaz actúa sobre la única; en un ordenador
con más de una, `-i` la nombra. El nombre de una red se escribe como lo
escriben las listas: como texto, pero con la barra invertida duplicada y cada
octeto que no es texto, o que podría actuar sobre un terminal, como `\xHH`.

Quién puede cambiar el wifi lo decide el servicio inalámbrico: la persona
ante este ordenador —la sesión que tiene su pantalla o, mientras ninguna la
tenga, una en su consola de texto— y un administrador desde cualquier lugar.
El ajuste `wireless.control` de la máquina puede dejar los cambios solo a los
administradores; `configure` lo fija, junto con `wireless.country` y
`wireless.private-address`.

En la información estándar (fd 3), `wifi` escribe un registro `schema` cuando
un nombre mostrado contiene un octeto escapado, un registro `suggestion`
cuando la radio está apagada o se rechazó una frase de acceso recordada, y un
registro `context` cuando una red abierta comparte el nombre de la red segura
a la que se une.

## OPTIONS

- `-i IFACE, --interface=IFACE` — la interfaz sobre la que actuar, como la nombra `wifi status`.
- `--hidden` — con `connect`, la red oculta su nombre: sondearla por su nombre.
- `--open` — la red abierta del nombre dado en lugar de la segura.
- `--no-save` — con `connect`, no recordar la red.
- `--no-autojoin` — con `connect`, recordar la red sin volver a unirla por sí sola.
- `--private` — con `connect`, unirse desde la dirección privada de la red.
- `--hardware-address` — con `connect`, unirse desde la dirección propia de la interfaz.
- `--passphrase-file=FILE` — con `connect`, leer la frase de acceso de `FILE`.
- `-h, -?, --help` — mostrar la ayuda breve de esta orden.
- `--version` — mostrar la versión y salir.

## EXAMPLES

- `wifi` — mostrar la conexión de cada interfaz.
- `wifi scan` — buscar y listar las redes al alcance.
- `wifi connect home` — unirse a `home` pidiendo su frase de acceso.
- `wifi connect --hidden attic` — unirse a una red que oculta su nombre.
- `wifi connect --passphrase-file=home.pass home` — unirse con la frase de acceso guardada en `home.pass`.
- `wifi autojoin cafe off --open` — dejar de unirse por sí sola a la red abierta `cafe`.
- `wifi radio off` — apagar la radio.

## EXIT STATUS

- `0` — la orden se completó; con `connect`, se unió a la red.
- `1` — se rechazó, falló o no pudo llevarse a cabo, con el motivo en la
  salida de error estándar. Una línea de órdenes que no se entendió también
  termina con `1`.

## ENVIRONMENT

- `LANG` — el idioma preferido para la ayuda breve (una etiqueta BCP-47 como `fr-FR`).

## SEE ALSO

- `configure`
- `sysinfo`
- `man`
