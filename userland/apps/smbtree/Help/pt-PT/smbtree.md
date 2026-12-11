## NAME

smbtree — listar os anfitriões da rede que oferecem partilhas, ou as partilhas de um anfitrião

## SYNOPSIS

`smbtree [-S | -D] [-t seconds]`

`smbtree [-a] [-U user] [-W domain] [-A file] [-p port] host...`

## DESCRIPTION

Sem operandos, procura durante cinco segundos, ou durante o tempo que `-t`
indicar, os computadores da sua rede que oferecem partilhas de ficheiros —
os que anunciam uma por DNS multicast, e os computadores Windows que se
anunciam por WS-Discovery — e lista cada um que encontra como `\\nome`
seguido de onde é alcançado, o seu endereço ou o seu nome de anfitrião,
sob o grupo de trabalho ou o domínio a que diz pertencer. Um anfitrião
cujo nome mistura sistemas de escrita como o faria uma usurpação é marcado
com `[Name mixes scripts]`. Procurar anfitriões nunca pede uma
palavra-passe nem monta nada. Com `-D`, só são listados os grupos de
trabalho e os domínios.

Com operandos `host`, inicia sessão em cada anfitrião e lista por baixo as
suas partilhas de disco, como `\\anfitrião\partilha` seguido da descrição
que o servidor lhe dá. Um anfitrião escreve-se `host` ou `//host`; um
endereço IPv6 escreve-se entre parênteses retos, com a ligação em que está
um endereço local à ligação: `[fe80::1%eth0]`. A conta é a que `-U`
indica, senão a de um ficheiro de credenciais `-A`, senão a sua. É
pedida uma palavra-passe no terminal para cada anfitrião à vez, num pedido
que o nomeia, sem mostrar nada ao ser escrita, a menos que o ficheiro de
credenciais contenha a palavra-passe dessa conta; uma palavra-passe nunca
é dada na linha de comandos, e a que for escrita só é lida de um terminal.

Cada sessão é cifrada, com SMB 3.0 ou mais recente: um servidor que
ofereça menos, ou apenas acesso de convidado, não é listado, e `smbtree`
diz porquê. As partilhas especiais que um servidor mantém para a sua
administração (`C$`, `ADMIN$`) só são listadas com `-a`. Os nomes e as
descrições são escritos pelo servidor, por isso um carácter que seria
invisível ou poderia alterar o terminal é mostrado como o carácter de
substituição (U+FFFD).

O que uma lista deixa de fora — anfitriões além do máximo que uma fonte
pode mostrar, as partilhas especiais, uma partilha cujo nome nenhuma
montagem pode aceitar, as partilhas além das primeiras 256 — é dito no
fluxo de informação padrão (descritor 3), nunca omitido em silêncio.

## OPTIONS

- `-a, --all` — listar também as partilhas especiais (`C$`, `ADMIN$`).
- `-S, --servers` — listar os anfitriões sob os seus grupos de trabalho
  e domínios, como sem opção.
- `-D, --domains` — listar só os grupos de trabalho e os domínios a que
  os anfitriões pertencem.
- `-t, --timeout <seconds>` — durante quanto tempo procurar anfitriões, de
  1 a 60 segundos; 5 se não for indicado.
- `-U, --user <user>` — a conta com que iniciar sessão, `utilizador`,
  `domínio\utilizador` ou `domínio/utilizador`.
- `-W, --workgroup <domain>` — o domínio da conta.
- `-A, --authentication-file <file>` — ler a conta, o seu domínio e a sua
  palavra-passe de `file`: linhas `username=`, `domain=` e `password=`. O
  ficheiro tem de ser seu e não poder ser lido nem escrito por mais
  ninguém (modo `0600`).
- `-p, --port <port>` — a porta em que os anfitriões servem SMB; 445 se
  não for indicada.
- `-h, -?, --help` — mostrar a ajuda breve deste comando.

## EXAMPLES

- `smbtree` — listar os anfitriões da rede que oferecem partilhas.
- `smbtree -D` — listar os grupos de trabalho e os domínios da rede.
- `smbtree office` — listar as partilhas de `office`, iniciando sessão com
  a sua conta.
- `smbtree -a -U ada -W OFFICE office` — listar todas as partilhas de
  `office`, também as especiais, como `ada` do domínio `OFFICE`.
- `smbtree -A nas.credentials nas.local` — listar as partilhas de
  `nas.local`, com a conta e a palavra-passe lidas de um ficheiro.

## EXIT STATUS

- `0` — a lista foi escrita (ou a ajuda breve foi escrita).
- `1` — a linha de comandos não foi compreendida, não foi possível
  explorar a rede, ou não foi possível listar as partilhas de um
  anfitrião.
- `2` — não foi possível escrever no terminal.

## ENVIRONMENT

- `LANG` — a região preferida para a ajuda breve (uma etiqueta BCP-47 como
  `fr-FR`).

## SEE ALSO

- `mount`
- `unmount`
- `dns-sd`
- `man`
