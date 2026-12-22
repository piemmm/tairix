## NAME

settings — configurar el escritorio y esta máquina

## SYNOPSIS

`settings`

## DESCRIPTION

Abre una ventana de escritorio que enumera cada categoría de ajustes de este
sistema: qué es la máquina, el aspecto del escritorio, la pantalla, la red, los
dispositivos con los que se maneja, las cuentas que lo usan y los volúmenes que
contiene. Elegir una categoría en la barra lateral muestra su panel. Una
categoría que contiene varios paneles abre y cierra en su lugar la lista de
ellos, y puede haber a la vez tantas de esas listas abiertas como se quiera.

Settings no posee autoridad propia. Cada cambio es o una petición a la sesión
de escritorio, dueña de los ajustes del usuario, o una ejecución
reautenticada del comando que ya escribe ese almacén; nada de aquí puede
elevar un privilegio.

Una categoría que este sistema no puede atender lo dice con claridad y nombra
lo que tendría que existir para poder hacerlo. Nunca se muestra un control que
no cambiaría nada.

Escriba en el campo de búsqueda sobre la barra lateral para filtrarla a las
categorías y ajustes que alcanza una palabra. `Tab` y `Shift+Tab` mueven el
foco entre el campo de búsqueda, la ruta, la barra lateral y el panel; `Up` y
`Down` recorren la barra lateral y `Enter` abre la fila. `Right` y `Left` abren
y cierran la lista de la categoría bajo el cursor. Una ventana demasiado
estrecha descarta la barra lateral, y la primera miga de la ruta enumera
entonces las categorías.

Se lanza desde la fila *Settings…* del menú de sistema del escritorio, o desde
un intérprete de órdenes por su ruta, `/System/Components/settings.app`.
Requiere una sesión gráfica en marcha: sin ella el canal de ventana es
inalcanzable y comunica el rechazo en el flujo de error estándar y termina.

Sonido tiene dos paneles. *Output & Input* elige el dispositivo por el que
suena el sonido y aquel desde el que se graba, y ajusta el volumen y el
silencio de ese dispositivo: silenciarlo baja el volumen a nada hasta que quita
el silencio, que lo devuelve a donde estaba. También muestra lo que está
grabando: sus propias grabaciones por su nombre y cuántas hacen los demás. Esto
cambia el dispositivo al instante, y solo mientras su sesión ocupa la sala a la
que sirve el dispositivo; un dispositivo de la sala de otra sesión se muestra
pero no se puede cambiar aquí. Su escritorio recuerda lo que ajusta. *Sound
Effects* activa o desactiva los sonidos propios del escritorio, fija su tema y
su volumen y, para cada evento —una notificación, un error, la campana del
terminal—, si reproduce el sonido de su tema, un archivo que usted elija o
nada. Los sonidos de arranque, inicio y cierre de sesión son del equipo y los
fija su administrador. Cambiar el volumen del dispositivo por el que suena el
sonido, aquí o desde la barra de iconos, reproduce un sonido breve con el nuevo
volumen —donde se detiene un arrastre, en cada paso de las flechas y al quitar
el silencio— para que oiga lo fuerte que suena ahora. En *Sound Effects*,
*Play feedback when the volume changes* lo desactiva. No sigue a los demás
sonidos del escritorio: suena con el volumen propio del dispositivo, estén
activados o no.

**Wi-Fi** enciende o apaga la radio y muestra a qué está unida: la red, cómo
está protegida, su señal y su canal, y la dirección desde la que se unió este
ordenador. Enumera las redes al alcance. A una recordada o abierta se une de
inmediato; una que pide una frase de contraseña abre debajo una fila para ella:
escríbala y pulse *Join* o `Enter`, o pulse `Escape` para cerrarla.
*Join Other Network…* se une a una que no muestra su nombre. *KNOWN NETWORKS*
elige una de las redes que este ordenador recuerda y establece si se une a ella
por sí solo y desde una dirección creada solo para ella; *Forget This Network…*
pregunta antes de olvidar una. Estos cambios se aplican al instante para quien
esté ante este ordenador, salvo que un administrador los haya reservado a los
administradores; un control que no puede usar se muestra, pero no se puede
cambiar. *THIS COMPUTER* reúne los ajustes del administrador —quién puede
cambiar el Wi-Fi, el país cuyas normas de radio sigue y si a una red nueva para
la máquina se une desde una dirección privada—, que esperan a *Apply* y piden
una cuenta que pueda cambiarlos. La orden `wifi` hace lo mismo en un shell.

**Raspberry Pi** solo aparece cuando la máquina lo es. Ajusta el ventilador del
procesador, conmutado a través de una línea del conector de 40 pines: *Off*,
*On* todo el tiempo o *Automatic*, que enciende el ventilador cuando el
procesador alcanza la temperatura elegida y no lo apaga hasta que se ha enfriado
el margen elegido, para que no se encienda y se apague en torno a un mismo
grado. La línea de control se elige por su número GPIO y su pin, junto con si el
ventilador funciona cuando la línea está a nivel alto o bajo; una línea que ya
usa otra cosa se nombra en lugar de ofrecerse. Una línea del conector no puede
alimentar un ventilador por sí sola, así que conéctelo mediante un transistor.
El panel muestra también la temperatura del procesador y si el ventilador está
en marcha. Cuando *Automatic* no puede leer la temperatura, el ventilador
funciona hasta que pueda. Como los demás ajustes de la máquina, un cambio espera
a *Apply*, que pide una cuenta que pueda cambiarlos.

**Storage** enumera cada volumen montado, salvo el que otro usuario
mantiene privado: dónde está montado, su sistema de archivos, su dispositivo y
su soporte, lo lleno que está y si está en buen estado. Es un informe, no un
control —montar y desmontar corresponden al gestor de archivos y al comando
`mount`— y un volumen cuyo formato no guarda ninguna capacidad fija lo dice en
lugar de mostrar una barra. `df` informa de las mismas cifras en un intérprete
de órdenes.

**Sharing** tiene tres paneles. *Sharing* enumera los servicios que este equipo
ofrece a otros equipos, cada uno con una casilla que lo activa o lo desactiva de
forma permanente y una palabra que indica cómo está; activar o desactivar uno
pide una cuenta que pueda hacerlo. *Options…* junto a un servicio abre su propio
panel.

*File Sharing* enumera las carpetas que comparte este equipo. Para cada una,
usted elige hasta dónde pueden llegar en ella cada cuenta y cada grupo, y todos
los demás — *Read & Write*, *Read Only* o *No Access* — y nadie llega más lejos
de lo que permiten los permisos propios de la carpeta. *Add folder…* comparte
otra carpeta dentro de /Users o /Storage, y *Remove share* deja de compartir
una. *SMB SIGN-IN* establece qué cuentas pueden iniciar sesión en estos recursos
compartidos desde otro equipo: *Show Accounts…* las lee, y una cuenta que usted
active podrá iniciar sesión en cuanto vuelva a iniciar sesión aquí, o al
instante si teclea su contraseña. El inicio de sesión solo puede activarse para
una cuenta activa en un disco del sistema cifrado. Los cambios esperan a
*Apply*, que pide una cuenta que pueda hacerlos y cada vez cambia o bien los
recursos compartidos, o bien el inicio de sesión de una sola cuenta. El panel
muestra la dirección en la que otros equipos llegan a este.

*Network Shares* enumera los recursos compartidos de red conectados que puede
ver, en el orden en que los buscaría — el nombre de cada uno, el equipo en que
está, dónde se muestra, si es de solo lectura o está
*shared by an administrator*, y si su servidor está *connected*, *reconnecting*,
*unreachable* o *degraded*, o si el recurso está *unavailable (lost)* y hay que
volver a conectarlo — y establece la versión más antigua de SMB con la que se
puede llegar a un recurso; el cambio espera a *Apply*, que pide una cuenta que
pueda hacerlo. Toda conexión va cifrada, se elija la versión que se elija.
Conecte un recurso con `mount` y desconéctelo con `unmount`.

**Files** establece cómo funciona el gestor de archivos: dónde se abre una
ventana nueva y cómo muestra y ordena lo que enumera, si muestra la columna de
lugares y la barra de herramientas, si las carpetas quedan arriba, qué sufijos
de nombre y qué elementos se ocultan, si una imagen muestra su propio contenido
y una carpeta lo que contiene, si mover elementos a la Papelera pide
confirmación antes y si una imagen de disco o un archivo comprimido que usted
abrió se desmonta una vez cerradas sus ventanas. Los sufijos de nombre que
oculta se ocultan también en el escritorio. *Show on the desktop* tiene una
casilla para cada tipo de unidad — *The system drive*, *Fixed drives*,
*Removable drives*, *Network shares* y *Disk images and archives* — y el
escritorio muestra un icono para cada unidad conectada de un tipo marcado, que
la abre como lo hace el gestor de archivos; al principio solo están marcadas
las unidades extraíbles. Una fila surte efecto en cuanto
se elige: dónde se abre una ventana nueva y si muestra la columna de lugares y
la barra de herramientas se aplican a la próxima ventana que usted abra, y todo
lo demás llega al escritorio y a todas las ventanas del gestor de archivos a la
vez, aunque una
ventana conserva una vista o un orden que usted mismo haya elegido en ella.
*Settings…* en el propio menú del gestor de archivos abre este panel.

## EXIT STATUS

Cero tras un cierre limpio; distinto de cero cuando se rechazó el canal de
ventana o la región de fotogramas compartida (el motivo se indica en el flujo
de error estándar).
