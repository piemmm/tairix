## NAME

netmap — mapa e inventário da rede

## SYNOPSIS

`netmap`

## DESCRIPTION

Abre uma janela que faz o mapa das redes a que esta máquina está ligada: as
suas interfaces de rede, as sub-redes em que estão, os anfitriões que a sua
cache de vizinhos viu em cada uma, os routers por onde passam as suas rotas e
o gateway predefinido que leva para lá da rede local. Cada elemento é
desenhado como um ícone num disco da cor daquilo que é — computadores a azul,
routers a laranja, impressoras a roxo, armazenamento a verde-azulado,
telefones a verde — e cada linha toma a cor daquilo a que leva. Um anfitrião
cujo sistema operativo o mapa reconhece usa o respetivo emblema, e uma luz
junto a um anfitrião ou interface mostra se estava alcançável da última vez
que foi visto (verde) ou não (vermelho).

Cada ligação de rede tem o seu próprio painel: em cima, a sua interface, as
redes em que está e os seus routers; em baixo, os anfitriões agrupados pelo
que são — servidores e armazenamento, computadores, telefones, impressoras,
dispositivos ligados e os que o mapa não consegue identificar. Um dispositivo
aparece uma só vez, sejam quais forem os seus endereços. As redes a que se
chega por um router, e tudo o que está para lá do gateway predefinido, ficam
por cima do painel, unidas ao router que lá leva.

Arraste com o botão principal, rode a roda, percorra com dois dedos num painel
tátil ou use as barras de deslocamento, as teclas de seta, `Page Up` e `Page
Down` para se deslocar pelo mapa. Mantenha `Ctrl` e rode a roda, ou belisque
num painel ou ecrã tátil, para ampliar em torno do ponto sob o ponteiro; prima
`Home` para voltar ao início do mapa no seu próprio tamanho, ou escolha *Fit
Map to Window* em qualquer dos seus menus para o ver por inteiro. Clique num
nó para ver o que se sabe sobre ele — os seus endereços, o endereço de
hardware e o seu fabricante, a alcançabilidade, o tipo de dispositivo que
parece ser e o que executa, com a certeza que o mapa tem e porquê — e clique
num espaço vazio para fechar os detalhes.

Um anfitrião que anuncia serviços mostra quantos num pequeno distintivo. Deixe
o ponteiro sobre um nó para ver o seu nome completo, e sobre um anfitrião
assim para ver os seus serviços nomeados; clique no anfitrião para listar os
seus serviços ao lado dele, e clique de novo nele, clique noutro sítio ou
prima `Escape` para os recolher. Clique num nó com o botão secundário para
abrir o seu menu: mostrar ou ocultar os seus serviços, ou copiar o seu
endereço, nome ou endereço de hardware — num serviço, o seu endereço e porta,
e num serviço web, o seu URL.

O mapa é lido através da API de informação do sistema e do serviço de
descoberta, e os seus anfitriões recebem o nome dado pelos servidores DNS
configurados ou o que os próprios dispositivos se dão. É lido de novo a cada
poucos segundos enquanto a sua janela está aberta. Reúne também os serviços
que os dispositivos anunciam na ligação local — impressoras, partilhas de
ficheiros, leitores multimédia — e guarda cada um com o anfitrião que o
oferece. Os endereços das interfaces e as rotas exigem `CAP_SYSINFO_GLOBAL`;
os endereços de hardware e a cache de vizinhos exigem `CAP_SYSINFO_HW`; os
serviços anunciados exigem `CAP_NET_DISCOVER_ALL`; dar nome aos anfitriões por
DNS exige `CAP_NET`. Sem alguma delas, o mapa diz o que não pode mostrar e
desenha o resto.

Enquanto a sua janela está aberta, o mapa verifica também que anfitriões
respondem. Envia um pedido de eco a cada anfitrião que conhece e a cada
endereço de cada rede pequena a que esta máquina está ligada, e procura
serviços conhecidos — web, partilha de ficheiros, impressão, acesso remoto —
nos que respondem. Não sonda nenhum anfitrião para lá das redes a que esta
máquina está ligada, e volta a perguntar a cada um cerca de cinco em cinco
minutos. Escolha *Probe Settings…* em qualquer dos seus menus para mudar isso:
*Polite*, a predefinição, é suave; *Thorough* é mais rápido e abrange redes
maiores; *Off* não envia nada. A sondagem exige `CAP_NET_RAW`.

O netmap inicia-se a partir da Biblioteca de programas do ambiente de trabalho
ou pelo nome a partir de uma shell, e precisa de uma sessão gráfica em
execução; sem ela, comunica a recusa no fluxo de erro padrão e termina.

## EXIT STATUS

Zero após Sair; diferente de zero quando o canal da janela ou a região de
imagem partilhada foi recusado (o motivo é indicado no fluxo de erro padrão).
