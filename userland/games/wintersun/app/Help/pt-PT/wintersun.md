## NAME

wintersun — percorrer um mundo gerado proceduralmente

## SYNOPSIS

`wintersun [--seed SEED | --reference-scene | --time]`

## DESCRIPTION

Abre uma janela do ambiente de trabalho sobre um mundo gerado, visto de trás e
de cima de si enquanto o percorre: um terreno que a máquina sintetiza em vez de
distribuir, cujas colinas escondem o que fica para lá delas, iluminado por um
sol baixo que lança sombras compridas por cada encosta.

O mundo vai de uma calota de gelo no extremo norte até à floresta tropical para
lá do equador. O seu clima segue a latitude, os ventos dominantes e as montanhas
que se lhes atravessam, pelo que um deserto se estende onde a chuva não chega e
uma turfeira onde a água não consegue escoar. Cada mundo é fruto de um único
número, a sua semente: a mesma semente abre o mesmo mundo em todas as máquinas.

Nada deste mundo é guardado como ilustração. Cada material de que o solo é feito
— gelo, areia de duna, erva seca, chão de floresta, granito — é um punhado de
números que o cliente transforma em textura ao desenhar, pelo que o mundo tem o
mesmo aspecto em qualquer máquina e quase não ocupa espaço em disco. Os caminhos
desgastam-se no que atravessam em vez de assentarem por cima.

O terreno que ainda não foi gerado é desenhado como a falha que é e preenche-
se à medida que chega. O cliente desenha o que tem em vez de parar para
esperar, por isso a janela continua a responder enquanto o mundo recupera.

As setas ou `W`, `A`, `S`, `D` caminham. Duas teclas premidas ao mesmo tempo
percorrem a diagonal entre elas à mesma velocidade, e teclas opostas anulam-
se. A vista segue-o e pára na extremidade do mundo em vez de sair dele.
Encostas demasiado íngremes e água demasiado funda desviam-no.

`+` e `-` aproximam e afastam a vista, em cinco passos, cada um ao dobro da
distância do anterior, desde seis células do mundo de distância até noventa e
seis.

`F11` põe a janela em ecrã inteiro e devolve-a depois ao que era: uma janela
maximizada volta maximizada. `Esc` restaura-a. `Q` sai.

Cada detalhe é desenhado no nível mais fino até escolher outra coisa. A linha
*Settings…* do menu do jogo na barra de ícones abre a janela de definições, onde
a qualidade é *Ultra*, cada detalhe no nível mais fino; *Basic*, cada detalhe no
nível mais simples, no tamanho completo da janela; *Custom*, a sua própria
escolha das sombras, da textura do terreno e da escala de renderização, cada uma
no seu cursor; ou *Auto*. Mover um cursor torna a escolha *Custom*. A sua
escolha é guardada para a próxima vez que jogar.

Em *Auto*, o cliente reduz o detalhe quando os fotogramas se atrasam durante
algum tempo — primeiro as sombras, depois a escala de renderização — e
devolve-o, passo a passo, à medida que recuperam. Avalia ao longo de segundos e
não de fotogramas isolados, pelo que um momento de outro trabalho na máquina não
custa nada e uma janela maior não o leva ao nível mais simples, e nunca desenha
as figuras demasiado pequenas para se lerem.

Se a máquina tiver uma GPU capaz de desenhar o jogo, é a GPU que o desenha, à
resolução completa da janela. Caso contrário, é o processador que o faz, e uma
janela maior do que 2560×1440 é desenhada no máximo nesse tamanho e depois
ampliada.

## OPTIONS

- `-h, -?, --help` — mostrar a ajuda curta deste comando.
- `--seed SEED, --seed=SEED` — abrir o mundo que SEED designa, um número inteiro
  de 0 a 18446744073709551615. Sem esta opção, o jogo tira uma semente nova e
  comunica-a no fluxo de informação padrão, o descritor 3, para que o mesmo
  mundo possa ser aberto de novo. Não em conjunto com `--reference-scene`, que é
  um único mundo fixo.
- `--reference-scene` — desenhar a cena de referência fixa e mantê-la parada: um
  só mundo, as mesmas personagens e o mesmo instante em todas as máquinas, para
  que uma imagem da janela possa ser comparada com outra desenhada noutro lado.
  Duas imagens desenhadas pelo processador são idênticas; uma desenhada por uma
  GPU difere ligeiramente ao longo dos contornos. `F11` e `Esc` continuam a
  mudar o tamanho da janela; nada mais se mexe.
- `--time` — sem abrir nenhuma janela, medir quanto tempo demora a desenhar um
  fotograma da cena de referência: com cada GPU capaz de a desenhar e depois com
  o processador, a 1280×720 e a 1920×1080, tal como o jogo a mostra ao abrir e
  também rente ao chão, até onde a vista alcança. Para cada medição, o jogo
  imprime a mediana dos tempos por fotograma e o mais longo, e escreve-os também
  no registo do sistema, de onde se pode copiar o resultado. Nenhum tempo está
  errado: servem para comparar uma máquina com outra. Não em conjunto com
  `--seed` nem com `--reference-scene`.

## EXIT STATUS

`0` quando sai. Um estado diferente de zero indica o motivo na saída de erro:
o mundo não pôde ser gerado, a janela não pôde ser aberta, ou o canal de
eventos da sessão perdeu-se.

- `2` — a linha de comandos não foi compreendida.
- `87` — a cena de referência não pôde ser desenhada.

## SEE ALSO

`sapper`
