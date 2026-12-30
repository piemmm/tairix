## NAME

gpucheck — verificar cada GPU servida, o ecrã que mostra o que uma delas
desenha, e um kernel fornecido por si

## SYNOPSIS

`gpucheck`

`gpucheck --present`

`gpucheck --time`

`gpucheck --shader FILE [--words N]`

## DESCRIPTION

Executa o mesmo trabalho curto em cada GPU que um controlador serve e no
dispositivo de software do sistema, e indica para cada GPU se os dois
concordam.

O trabalho escreve um padrão conhecido em memória que o comando consegue
ler, preenche a memória ao lado, copia ambos através de memória que a
GPU guarda para si própria e de volta, e depois pede um preenchimento
para além do fim de um buffer, que todo o dispositivo tem de recusar.
Quando a GPU consegue escrever diretamente na memória própria de um
programa, o trabalho faz com que ela aí coloque imagens e volta a ler o
que chegou.
Quando a GPU executa programas, executa em seguida cada um dos
programas gráficos do próprio sistema sobre uma imagem conhecida.
Quando a GPU consegue guardar todos os tipos de imagem que o passo
seguinte usa, copia imagens de e para a memória e de umas para as
outras, limpa-as e executa um programa que lê, escreve e amostra
imagens. Também copia dados através de imagens com texels de todos os
tamanhos e de muitas formas, volta a ler uma pequena imagem de cada
tipo que a GPU consegue amostrar e amostra imagens entre os seus
texels; cada uma dessas amostras tem de corresponder à do dispositivo
de software com a precisão com que a GPU declara ponderar os texels.
Quando a GPU consegue desenhar, desenha em imagens formas,
pontos e uma linha de cores conhecidas, ocultando o que fica atrás,
omitindo as formas viradas para o lado oposto, misturando cores e
deixando algumas intactas, e junta quatro amostras de cada píxel
numa só.
Desenha numa imagem de cada tipo em que a GPU consegue desenhar,
misturando cores para além do que cada um consegue conter, e verifica as
outras coisas que um programa de desenho pode fazer: omitir píxeis,
definir a sua profundidade ou cobrir apenas parte de um. Experimenta cada
tipo de forma e várias espessuras de linha, cada regra pela qual um
desenho pode ocultar, misturar ou posicionar o que desenha, e cada maneira
como um programa de desenho pode ler dados e imagens.
Também desenha a partir de uma lista em memória que nomeia
a primeira cópia de uma forma a desenhar, ao que uma GPU que não
consiga fazê-lo tem de responder abandonando o desenho. A seguir,
uma GPU que execute programas recebe o pedido de executar um
deles sobre mais grupos de trabalho do que permite, ao que tem
de responder abandonando esse trabalho. Por fim, executa pequenos
programas que, no seu conjunto, usam todas as instruções admitidas
num programa de GPU, e cada resposta tem de corresponder à do
dispositivo de software com a precisão que a definição da sua
instrução garante; uma GPU que não consiga executar algum deles
não fica sujeita a ele. Uma GPU concorda quando deixa os mesmos
bytes que o dispositivo de software, recusa esse preenchimento pelo
mesmo motivo, abandona o mesmo trabalho e dá a mesma resposta a
cada um desses programas. Uma GPU só fica sujeita aos passos que declara
conseguir executar, pelo que uma GPU que não execute programas é
verificada apenas quanto à cópia e ao preenchimento.

Para cada GPU, cujo nó de hardware nomeia, o comando imprime ou uma
linha a dizer que a GPU concorda, indicando qualquer passo a que não
ficou sujeita, ou uma linha por cada parte do trabalho que difere, com a
primeira diferença encontrada nela — o trabalho recusado, e em que
passo; um byte que se lê de outra forma; uma resposta diferente ao
preenchimento; um valor que um programa gráfico deixou diferente; um
byte de uma imagem que se lê de outra forma; um valor lido de uma imagem
de outra forma; uma amostra entre texels que se afasta da do dispositivo
de software mais do que a GPU declara ser possível; um byte de um
desenho que se lê de outra forma; uma resposta diferente ao desenho a
partir de uma lista; uma resposta diferente ao trabalho para além dos
limites da GPU; ou uma instrução, num dos pequenos programas, cuja
resposta se afasta da resposta do dispositivo de software mais do que a
sua definição permite.

`sysinfo gpu` lista as GPU que o comando verifica.

Tudo o que diz sobre uma GPU, e o motivo se tiver de parar, é também
escrito no registo do sistema, de onde se pode copiar o resultado.

Com `--present`, o comando mostra em vez disso uma imagem conhecida: um
fundo azul, uma faixa de cores, uma fila de mosaicos axadrezados e um
mosaico copiado para o canto oposto, numa janela que cobre todo o ecrã.
A imagem é desenhada pela primeira GPU que um controlador serve, ou pelo
dispositivo de software quando nenhuma é servida. O comando apresenta-a
uma vez por fotograma até se premir Escape ou se fechar a janela, e
depois imprime quantos fotogramas apresentou, o que os desenhou e se o
ecrã os mostrou todos.

Com `--time`, o comando mede em vez disso quanto tempo demora cada GPU:
a preencher e a copiar 8 MiB de memória; a copiar uma imagem de 1920 por
1080 píxeis para a memória, a partir da memória e para outra imagem, e a
limpar uma; a pousar uma superfície translúcida sobre outra, como faz o
ambiente de trabalho, e a desenhar uma imagem sobre outra; e a fazer o
menor trabalho que existe, que é o que custa qualquer trabalho. De cada
coisa imprime quanto tempo demora uma, a mediana de cinco medições, e
quanto isso dá por segundo; indica pelo nome o que uma GPU não executa.
Nenhum tempo está errado: servem para comparar uma GPU com outra, ou a
mesma de uma versão do sistema para a seguinte. Os outros programas que
desenhem entretanto partilham a GPU e prolongam os tempos.

Com `--shader`, o comando executa em vez disso um programa fornecido por
si: o kernel de computação contido em FILE, escrito em WGSL ou compilado
para SPIR-V, duas formas que se distinguem pelo início do ficheiro. O
código WGSL é compilado num processo separado que não consegue alcançar
mais nada, e em ambos os casos o kernel é verificado antes de ser
entregue a qualquer GPU. Um kernel recusado não é executado: a recusa é
impressa com a linha e a coluna a que se refere no código WGSL. O kernel
tem de ter um único ponto de entrada de computação, que usa um único
buffer de armazenamento no grupo 0, binding 0. O buffer contém
N palavras, 256 a menos que `--words` indique outro valor; a palavra *i*
tem inicialmente o valor *i*, e o kernel é executado uma vez por cada
palavra. O comando executa-o em cada GPU que um controlador serve e no
dispositivo de software; ao lado dele, em memória que pertence a um
programa à parte, a GPU guarda um marcador que o buffer do kernel nunca
pode vir a conter. Para cada GPU, o comando imprime ou que os dois
concordam — o buffer lê-se da mesma forma, ou ambos abandonaram um
kernel que ultrapassou o seu limite de tempo e continuaram a servir — ou
a primeira diferença: uma palavra que se lê de outra forma, o marcador
encontrado no buffer, o kernel recusado, abandonado ou deixado sem
resposta ao passo que o dispositivo de software o executou, ou uma GPU
que nada mais serviu depois de o ter abandonado.

## OPTIONS

- `--present` — mostrar a imagem em ecrã inteiro e verificar que o ecrã
  mostrou cada fotograma apresentado.
- `--time` — medir quanto tempo demora cada GPU servida a preencher,
  copiar, limpar e desenhar.
- `--shader FILE` — executar o kernel de computação contido em FILE,
  código WGSL ou módulo SPIR-V, em cada GPU servida e no dispositivo de
  software.
- `--words N` — com `--shader`, quantas palavras contém o buffer do
  kernel: de 1 a 65536, e 256 quando não é indicado.
- `-h, -?` — mostrar a ajuda curta deste próprio comando.

## EXAMPLES

- `gpucheck` — verificar cada GPU servida.
- `gpucheck --present` — mostrar a imagem em ecrã inteiro; premir Escape
  para parar.
- `gpucheck --time` — medir os tempos de cada GPU servida.
- `gpucheck --shader double.wgsl` — executar um kernel WGSL sobre
  256 palavras em cada GPU servida.
- `gpucheck --shader kernel.spv --words 4096` — executar um kernel
  compilado sobre 4096 palavras.

## EXIT STATUS

- `0` — cada GPU servida concordou com o dispositivo de software; com
  `--present`, o ecrã mostrou cada fotograma apresentado; com `--time`,
  foram medidos os tempos de cada GPU servida; com `--shader`, cada GPU
  servida concordou com o dispositivo de software quanto ao kernel.
- `1` — uma GPU diferiu ou não pôde ser contactada, nenhuma GPU é
  servida, as GPU servidas não puderam ser listadas, ou o dispositivo de
  software não pôde executar o trabalho; com `--present`, um fotograma
  não foi mostrado, nenhum foi apresentado, ou a janela ou o dispositivo
  recusou um passo; com `--time`, uma GPU recusou parte do trabalho; com
  `--shader`, o ficheiro não pôde ser lido, o kernel foi recusado, ou
  uma GPU diferiu. Uma linha de comandos não compreendida também termina
  com `1`.

## ENVIRONMENT

- `LANG` — a região preferida para a ajuda curta (uma etiqueta BCP-47
  como `fr-FR`).

## SEE ALSO

- `sysinfo`
- `man`
