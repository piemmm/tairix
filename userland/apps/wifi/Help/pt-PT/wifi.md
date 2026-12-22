## NAME

wifi — mostrar e alterar o Wi-Fi deste computador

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

`status`, o comando quando não é dado nenhum, mostra cada interface Wi-Fi: se
está desligada, inativa, a procurar, a ligar, ligada ou a desligar e, da rede
a que está ligada, o nome, a segurança, o sinal em dBm e como qualidade, o
canal e a banda, o ponto de acesso, o endereço a partir do qual se ligou — o
endereço privado da rede ou o próprio da interface — e a velocidade de
transmissão. Uma ligação falhada é mostrada com o motivo.

`scan` pede à interface que procure, espera que a procura termine e lista o
que encontrou; `list` lista o que a última procura encontrou, sem procurar.
Cada rede ocupa uma linha: `*` marca a rede ligada e `+` uma memorizada; depois
vêm o sinal mais forte em dBm, a sua qualidade, a segurança, as bandas em que
foi ouvida e, no fim, o nome, que é o resto da linha.

`connect` liga-se a uma rede e espera para dizer como a ligação terminou. É
ligada a rede desse nome ao alcance: a protegida quando uma rede protegida e
uma aberta partilham o nome, a não ser que seja dado `--open`. Uma rede
memorizada fora de alcance é procurada; uma que nem está ao alcance nem é
memorizada é procurada uma vez. Uma rede que esconde o nome é ligada com
`--hidden`, como protegida a não ser que seja dado `--open`.

A frase-passe de uma rede protegida é pedida sem eco, ou lida do ficheiro que
`--passphrase-file` nomeia: um ficheiro normal seu que mais ninguém pode ler
nem escrever e que contém a frase-passe na sua única linha. Uma rede
memorizada é ligada com a frase-passe memorizada, a não ser que um ficheiro dê
outra. Uma rede WPA2 aceita de 8 a 63 caracteres ASCII, ou 64 dígitos
hexadecimais; uma rede WPA3 aceita uma palavra-passe até 256 octetos.

Uma rede ligada é memorizada e ligada de novo por si quando está ao alcance, a
não ser que `--no-save` ou `--no-autojoin` digam o contrário. É ligada a
partir do seu endereço privado, um endereço feito só para essa rede, a não ser
que as definições da máquina digam o contrário ou `--hardware-address` peça o
próprio da interface.

`disconnect` deixa a rede ligada; nada é ligado por si até ser pedida uma
ligação ou o rádio ser desligado e ligado de novo. `radio` mostra se o rádio
de cada interface está ligado, ou liga ou desliga um; o rádio fica como foi
definido de um arranque para o outro.

`known` lista as redes memorizadas: a segurança de cada uma, se é ligada por
si, se a partir do seu endereço privado e se esconde o nome. Uma frase-passe
nunca é mostrada. `forget` esquece uma, `autojoin` ativa ou desativa a sua
ligação automática e `private` a ligação a partir do seu endereço privado; é a
rede protegida do nome dado que se entende, a não ser que seja dado `--open`.

Um comando que atua sobre uma interface atua sobre a única; num computador com
mais de uma, `-i` nomeia-a. O nome de uma rede escreve-se como as listas o
escrevem: como texto, mas com a barra invertida duplicada e cada octeto que
não é texto, ou que poderia atuar sobre um terminal, como `\xHH`.

Quem pode alterar o Wi-Fi é decisão do serviço sem fios: a pessoa diante deste
computador — a sessão que tem o seu ecrã ou, enquanto nenhuma o tiver, uma na
sua consola de texto — e um administrador a partir de qualquer lugar. A
definição `wireless.control` da máquina pode deixar as alterações só aos
administradores; `configure` define-a, com `wireless.country` e
`wireless.private-address`.

Na informação padrão (fd 3), `wifi` escreve um registo `schema` quando um nome
mostrado contém um octeto escapado, um registo `suggestion` quando o rádio está
desligado ou uma frase-passe memorizada foi recusada, e um registo `context`
quando uma rede aberta partilha o nome da rede protegida a que se liga.

## OPTIONS

- `-i IFACE, --interface=IFACE` — a interface sobre a qual atuar, como `wifi status` a nomeia.
- `--hidden` — com `connect`, a rede esconde o nome: sondá-la pelo nome.
- `--open` — a rede aberta do nome dado em vez da protegida.
- `--no-save` — com `connect`, não memorizar a rede.
- `--no-autojoin` — com `connect`, memorizar a rede sem a ligar de novo por si.
- `--private` — com `connect`, ligar a partir do endereço privado da rede.
- `--hardware-address` — com `connect`, ligar a partir do endereço próprio da interface.
- `--passphrase-file=FILE` — com `connect`, ler a frase-passe de `FILE`.
- `-h, -?, --help` — mostrar a ajuda breve deste comando.
- `--version` — mostrar a versão e sair.

## EXAMPLES

- `wifi` — mostrar a ligação de cada interface.
- `wifi scan` — procurar e listar as redes ao alcance.
- `wifi connect home` — ligar a `home`, pedindo a sua frase-passe.
- `wifi connect --hidden attic` — ligar a uma rede que esconde o nome.
- `wifi connect --passphrase-file=home.pass home` — ligar com a frase-passe guardada em `home.pass`.
- `wifi autojoin cafe off --open` — deixar de ligar por si à rede aberta `cafe`.
- `wifi radio off` — desligar o rádio.

## EXIT STATUS

- `0` — o comando foi concluído; com `connect`, a rede foi ligada.
- `1` — foi recusado, falhou ou não pôde ser executado, com o motivo na saída
  de erro padrão. Uma linha de comando não compreendida também sai com `1`.

## ENVIRONMENT

- `LANG` — a língua preferida para a ajuda breve (uma etiqueta BCP-47 como `fr-FR`).

## SEE ALSO

- `configure`
- `sysinfo`
- `man`
