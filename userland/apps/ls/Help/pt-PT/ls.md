## NAME

ls — listar o conteúdo de diretórios

## SYNOPSIS

`ls [-aABbCcdFfGghikIlmNnopQqrRsSTtUuvXx1] [-w cols] [-I PATTERN]`
`[--block-size=SIZE] [--si] [--format=WORD] [--indicator-style=WORD]`
`[--hide=PATTERN] [--time=WORD] [--time-style=STYLE] [--sort=WORD]`
`[--quoting-style=STYLE] [--full-time] [--author] [--file-type]`
`[--group-directories-first] [--zero] [--color[=WHEN]] [--] [path...]`

## DESCRIPTION

Lista cada operando de caminho: as entradas de um operando de diretório
são lidas e listadas (salvo se `-d` nomear o próprio diretório);
qualquer outro operando é listado como ele próprio. Sem operando,
lista-se o diretório atual (`.`).

As entradas são ordenadas por nome (ou por tamanho, do maior para o
menor, com `-S`; por data, a mais recente primeiro, com `-t`; por
extensão com `-X`; pela ordem «versão» natural com `-v`; sem ordenação
— pela ordem do diretório — com `-U`; segundo uma chave escolhida por
nome com `--sort`; invertidas com `-r`). `--group-directories-first`
faz subir os diretórios ao topo da ordenação. Quando a saída é um
terminal, são dispostas em colunas dimensionadas à largura do terminal,
preenchidas de cima para baixo (`-C`); quando não é (um pipe ou um
ficheiro), são listadas com um nome por linha. `-x` preenche antes as
colunas da esquerda para a direita, `-m` lista-as separadas por
vírgulas, `-1` força um nome por linha, e `-w` define a largura
explicitamente. As entradas cujo nome começa por `.` são ocultadas salvo
se `-a` ou `-A` for dado; quando há entradas ocultadas, emite-se uma
nota no fluxo de informação padrão (fd 3), nunca na própria listagem.

O formato longo (`-l`) apresenta os bits de tipo e permissão, o dono e
o grupo, o tamanho, uma data e depois o nome. O dono e o grupo são ids
numéricos: resolver nomes de conta exigiria a base de dados de
utilizadores protegida por capacidade, que uma listagem não deve exigir,
pelo que a saída corresponde ao recurso numérico da ferramenta GNU (`-n`
produz o mesmo). A data é, por omissão, a hora de modificação; `-c`,
`-u` e `--time` escolhem qual das quatro datas é mostrada (e por qual se
ordena), e `--time-style` — ou `--full-time` — define o seu formato. A
coluna de contagem de ligações indica quantas entradas de diretório
nomeiam o ficheiro, tal como o próprio sistema de ficheiros o regista;
um formato que não guarda essa contagem responde `1`.
Um `+` após os bits de permissão assinala um ficheiro cujo acesso é
também decidido por uma lista de controlo de acesso: os bits, por si só,
não dizem quem lhe pode chegar.

Uma ligação simbólica aparece com a letra de tipo `l` e, no formato longo,
como `name -> target` — o alvo exatamente como está guardado, não
resolvido, que é o que a ligação contém. Uma ligação pendente lista-se
portanto normalmente; só uma postura que a resolva (`-L`, ou `-H` para um
operando) comunica um alvo inalcançável.

Os nomes são postos entre aspas para que os carateres incómodos fiquem
visíveis e possam ser colados de volta numa shell em segurança: num
terminal, a predefinição é `shell-escape` (um nome com espaços ou
metacarateres é posto entre aspas, e os carateres de controlo aparecem
como escapes `$'…'`), e nos outros casos é `literal` (os nomes tal como
são). `-N`, `-Q`, `-b` e `--quoting-style` escolhem o estilo, e `-q`
mostra os carateres de controlo como `?`. Com `-F` e `--file-type`, um
nome que contenha `*`, `=`, `>`, `@` ou `|` é posto entre aspas pelos
estilos de shell e tem esse caráter escapado por `-Q` e `-b`, pelo que
não pode passar por um sufixo indicador. O `-F` do GNU deixa um `*` sem
marca, de modo que aí um nome que termine nesse caráter parece um
executável.

Num terminal a cores, os nomes são coloridos por tipo — diretórios,
executáveis e ficheiros simples, cada um no papel do esquema padrão —
sob o controlo de `--color`. A cor é apenas apresentação: é acrescentada
ao que o terminal mostra e nunca à saída canalizada ou redirecionada;
tirando as sequências de escape, a saída é idêntica byte a byte à
listagem simples, pelo que a cor nunca altera as colunas, a ordem nem
aquilo que um script vê.

Quando é dado mais de um operando — e sempre com `-R` — a listagem de
cada diretório é precedida por um cabeçalho `path:` e os blocos são
separados por uma linha em branco. O caminho de um cabeçalho leva as
aspas no estilo da listagem, tal como qualquer `:` que contenha.

## OPTIONS

- `-t` — ordenar pela data mostrada, a mais recente primeiro.
- `-c` — usar a hora de alteração de metadados (ctime): com `-l`
  mostrá-la e com `-t` ordenar por ela; sem `-l`, ordenar por ela.
- `-u` — como `-c`, mas a hora de acesso (atime).
- `-i, --inode` — imprimir o número de nó de cada entrada.
- `-B, --ignore-backups` — não listar as entradas cujo nome termina em
  `~`, em todos os modos (as cópias são ocultadas mesmo com `-a`).
- `-I, --ignore=PATTERN` — não listar as entradas que correspondam ao
  glob `PATTERN` (repetível); aplica-se em todos os modos. Um `.`
  inicial só corresponde a um `.` no padrão, nunca a um caráter
  genérico.
- `--hide=PATTERN` — como `--ignore`, mas sem efeito quando `-a` ou `-A`
  é indicado.
- `--time=WORD` — que data mostrar e por qual ordenar: `atime`
  (`access`, `use`), `ctime` (`status`), `mtime` (`modification`) ou
  `birth` (`creation`).
- `--time-style=STYLE` — formato da data: `locale` (predefinição),
  `long-iso`, `full-iso` ou `iso`. Um `+FORMAT` próprio não é
  suportado.
- `--full-time` — como `-l --time-style=full-iso`.
- `-a, --all` — não ocultar as entradas cujo nome começa por `.`.
- `-A, --almost-all` — como `-a`, mas nunca listar `.` nem `..`.
- `-d, --directory` — listar os próprios operandos de diretório, não o
  seu conteúdo.
- `-F, --classify` — acrescentar `/` aos diretórios e `*` aos
  executáveis.
- `-g` — formato longo sem a coluna do dono; implica `-l`.
- `-h, --human-readable` — imprimir tamanhos como `1.1K`, `23M`
  (potências de 1024), tanto para os tamanhos de ficheiro do formato
  longo como para os blocos de `-s`.
- `-l` — formato longo: bits de permissão, dono, grupo, tamanho e
  depois o nome.
- `-m` — nomes separados por vírgulas, ajustados à largura de saída.
- `-n, --numeric-uid-gid` — formato longo com dono e grupo numéricos;
  implica `-l`. Aqui o dono e o grupo são sempre numéricos (ver
  acima), pelo que corresponde a `-l`.
- `-o` — formato longo sem a coluna do grupo; implica `-l`.
- `-p` — acrescentar `/` aos diretórios.
- `-N, --literal` — imprimir os nomes tal como são, sem aspas
  (`--quoting-style=literal`).
- `-Q, --quote-name` — aspas ao estilo C: pôr cada nome entre aspas
  duplas, escapando aspas, barras invertidas e carateres de controlo
  (`--quoting-style=c`).
- `-b, --escape` — como `-Q` mas sem as aspas envolventes e com os
  espaços escapados (`--quoting-style=escape`).
- `--quoting-style=WORD` — como os nomes são citados: `literal` (`-N`),
  `shell`, `shell-always`, `shell-escape`, `shell-escape-always`,
  `c` (`-Q`) ou `escape` (`-b`). A predefinição é `shell-escape` num
  terminal e `literal` caso contrário; os estilos `locale` e `clocale`
  não são suportados.
- `-q, --hide-control-chars` — mostrar os carateres não gráficos como
  `?` (a predefinição num terminal); afeta apenas os estilos sem
  escape.
- `--show-control-chars` — imprimir os carateres não gráficos tal como
  são (a predefinição quando a saída não é um terminal).
- `-r, --reverse` — inverter a ordem de ordenação.
- `-R, --recursive` — listar os subdiretórios recursivamente.
- `-L, --dereference` — mostrar a informação do ficheiro que cada ligação
  simbólica nomeia, em vez da ligação, onde quer que apareça uma. Uma
  ligação cujo alvo não se consegue alcançar é comunicada na saída de erro e
  a listagem continua, com estado de saída diferente de zero.
- `-H, --dereference-command-line` — desreferenciar apenas as ligações
  simbólicas nomeadas na linha de comandos; as ligações dentro de uma
  listagem mantêm-se ligações. Ganha a última de `-L` e `-H`.
- `--dereference-command-line-symlink-to-dir` — o comportamento por omissão
  quando nenhuma opção de formato impõe outro: uma ligação da linha de
  comandos *para um diretório* é desreferenciada, pelo que `ls linkdir`
  lista o diretório, enquanto qualquer outra ligação se mostra como
  ligação. `-l`, `-d` e `-F` passam, em vez disso, a mostrar por omissão
  cada ligação como tal.
- `-s, --size` — imprimir o tamanho alocado de cada entrada em blocos
  (escalado por `-h` / `--si` / `--block-size` / `-k`), com uma linha
  `total` por listagem de diretório.
- `-C` — listar em colunas, preenchidas de cima para baixo
  (predefinição quando a saída é um terminal).
- `-S` — ordenar por tamanho, do maior para o menor.
- `-U` — não ordenar; listar as entradas na ordem do diretório.
- `-X` — ordenar por extensão do nome (o texto a partir do último
  `.`), empates por nome.
- `-v` — ordenação «versão» natural, de modo que `f2` precede `f10`;
  empates por nome.
- `-f` — não ordenar e mostrar todas as entradas: ativa `-a` e `-U` e
  desativa `-l` e `-s`. Aplicado na sua posição, pelo que um
  `-l`/`-s`/indicador de ordenação posterior o substitui.
- `--sort=WORD` — escolher a chave de ordenação por nome: `none`
  (`-U`), `size` (`-S`), `time` (`-t`), `version` (`-v`), `extension`
  (`-X`) ou `name`.
- `--group-directories-first` — listar os diretórios antes das outras
  entradas; os diretórios primeiro mesmo com `-r`.
- `-w, --width <cols>` — definir a largura de saída em colunas; `0`
  significa um comprimento de linha ilimitado. Sem esta opção usa-se a
  largura do terminal, ou 80 quando não pode ser determinada.
- `-x` — listar em colunas, preenchidas da esquerda para a direita.
- `-1` — um nome por linha (a predefinição quando a saída não é um
  terminal).
- `-?` — mostrar a ajuda curta deste próprio comando (`--help` é a
  forma longa).
- `--file-type` — acrescentar `/` aos diretórios, mas nunca `*` aos
  executáveis (`--indicator-style=file-type`).
- `--indicator-style=WORD` — escolher o sufixo indicador por nome:
  `none`, `slash` (`-p`), `file-type` (`--file-type`) ou `classify`
  (`-F`).
- `-G, --no-group` — omitir a coluna de grupo do formato longo; ao
  contrário de `-o`, não seleciona o formato longo por si só.
- `--author` — com `-l`, mostrar a coluna de autor (o utilizador
  proprietário, já que não há um autor separado) depois do proprietário
  e antes do grupo.
- `--si` — como `-h` mas em potências de 1000 (`1.1k`, `23M`).
- `-k, --kibibytes` — usar blocos de 1024 bytes para as células `-s`
  e o `total`. Já é a predefinição, pelo que confirma a saída em vez de
  a alterar; uma opção de tamanho sobrepõe-se-lhe.
- `--block-size=SIZE` — escalar os tamanhos de ficheiro do formato longo
  e os blocos `-s` por SIZE: um inteiro simples (bytes), ou uma unidade
  `K`/`M`/`G`/`T`/`P`/`E` (base 1024), uma unidade ao estilo `KiB` (base
  1024) ou uma unidade ao estilo `KB` (base 1000), opcionalmente
  precedida de um coeficiente inteiro. Uma unidade sozinha imprime o seu
  sufixo; um coeficiente suprime-o. Um SIZE mal formado é um erro.
- `--format=WORD` — escolher a disposição por nome: `long` (`-l`) ou
  `verbose`, `single-column` (`-1`), `vertical` (`-C`), `across` ou
  `horizontal` (`-x`), ou `commas` (`-m`).
- `-T, --tabsize <cols>` — definir o passo de tabulação da grelha de
  colunas (predefinição 8); `0` preenche apenas com espaços.
- `--zero` — terminar cada linha com NUL em vez de nova linha;
  seleciona também, salvo indicação em contrário, a coluna única, o
  estilo literal de aspas e os carateres de controlo visíveis.

- `--color[=WHEN]` — colorir os nomes por tipo (diretórios,
  executáveis, ficheiros simples). `WHEN` é `auto` (a predefinição:
  colorir apenas quando a saída é um terminal atestado), `always`
  (colorir mesmo quando não é, p. ex. uma consola série) ou `never`;
  `--color` sem `WHEN` significa `always`. A saída canalizada ou
  redirecionada nunca é colorida.

## EXAMPLES

- `ls` — listar o diretório atual.
- `ls -al /System` — listagem em formato longo de `/System`, incluindo
  as entradas ocultas.
- `ls -lhS` — formato longo, tamanhos legíveis, o maior primeiro.
- `ls -v` — ordenação natural, pelo que `f2` vem antes de `f10`.
- `ls --group-directories-first` — os diretórios primeiro, depois os
  ficheiros.
- `ls -R Documents` — percorrer `Documents` recursivamente, um
  cabeçalho por diretório.
- `ls -F` — marcar os diretórios com `/` e os executáveis com `*`.
- `ls -d Documents` — listar a própria entrada `Documents`, não o seu
  conteúdo.

## EXIT STATUS

- `0` — todos os operandos foram listados.
- `1` — um problema menor: uma entrada ou um subdiretório dentro de uma
  listagem não pôde ser inspecionado ou lido.
- `2` — um problema grave: a linha de comandos não foi compreendida, um
  operando não pôde ser inspecionado ou lido, `-R` voltou a alcançar um
  diretório através de uma ligação, a memória esgotou-se, ou a saída não
  pôde ser entregue.

## ENVIRONMENT

- `LANG` — a região preferida para a ajuda curta (uma etiqueta BCP-47
  como `pt-PT`).

- `TERM` — o tipo de terminal, que decide a profundidade de cor da
  saída `--color`. Um `TERM` não definido ou sem cor produz texto
  simples com `auto`.

## SEE ALSO

- `cat`
- `man`
