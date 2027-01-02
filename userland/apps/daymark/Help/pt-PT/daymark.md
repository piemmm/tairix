## NAME

daymark — o farol do TAIRiX de um entardecer ao seguinte, desenhado ao vivo

## SYNOPSIS

`daymark [--at SECONDS | --time]`

## DESCRIPTION

Abre uma janela para o promontório do fundo do ambiente de trabalho e sobrevoa-o
durante dois minutos: chega do mar, passa junto às rochas, sobe pela erva até ao
farol enquanto o sol se põe atrás dele e regressa sobre a enseada ao luar, com a
lâmpada a rodar. Depois recomeça.

Nada do que se vê é uma gravação. O processador gráfico desenha cada imagem à sua
frente, enquanto todos os núcleos do processador calculam as ondas e a luz do céu
da seguinte. O Daymark precisa de um processador gráfico servido por um
controlador; se não houver nenhum, di-lo e termina.

A cena demora alguns segundos a ser construída quando o Daymark arranca, e uma
barra mostra até onde já vai.

`Space` detém a viagem e deixa-a prosseguir. As setas para a esquerda e para a
direita recuam ou avançam cinco segundos, e `Home` volta ao início. Arraste na
janela para olhar em redor; quando larga, a vista volta devagar para a frente.
Enquanto a viagem está detida, continua a olhar para onde olhava.

`F11` ou `F` enche o ecrã e devolve depois a janela ao que era. `Escape` sai do
ecrã inteiro.

`S` mostra a que velocidade corre: as imagens desenhadas por segundo, quanto cada
uma ocupa o processador gráfico e os núcleos, e com que tamanho é desenhada. `G`
tira e repõe a correção de cor, para mostrar as cores próprias da cena. `U` liga e
desliga a ampliação.

As mesmas escolhas estão no menu do Daymark na barra de ícones. Ao fechar a
janela, o Daymark fica na barra de ícones, e um clique no seu ícone volta a
abri-la; *Quit*, no menu, termina-o.

As imagens são desenhadas com o tamanho da janela, tantas vezes quantas o
processador gráfico conseguir. Com a ampliação (*Upscaling*) ligada, são
desenhadas mais pequenas quando é preciso para mostrar uma nova a cada
atualização do ecrã, e ampliadas até encher a janela: mais fluido e um pouco mais
suave. Uma viagem detida é sempre desenhada em tamanho completo.

## OPTIONS

- `-h, -?, --help` — mostrar a ajuda breve deste comando.
- `--at SECONDS, --at=SECONDS` — abrir detido nesse momento da viagem, de 0 a 120,
  com até seis casas decimais. `Space` deixa-a prosseguir. Não se usa com
  `--time`.
- `--time` — não abrir nenhuma janela e cronometrar seis troços da viagem a
  1280×720 e a 1920×1080 em cada processador gráfico que a consiga desenhar. De
  cada um mostra quantas imagens chegaram por segundo e quanto a mediana e a mais
  longa ocuparam o processador gráfico e os núcleos, e escreve o mesmo no registo
  do sistema, de onde pode ser copiado. Mostra também quanto cada parte de uma
  imagem ocupa o processador gráfico, e quanto os núcleos demoram a calcular uma
  imagem, com um e com todos. Nenhum tempo está errado: servem para comparar uma
  máquina com outra.

## EXAMPLES

- `daymark` — ver a viagem desde o início.
- `daymark --at 55` — abrir com o sol a pôr-se atrás do farol.
- `daymark --time` — cronometrar esta máquina.

## EXIT STATUS

- `0` — saiu, os tempos foram mostrados ou a ajuda foi mostrada.
- `2` — a linha de comando não foi compreendida.
- `85` — nenhum processador gráfico é servido, ou nenhum consegue desenhar o
  Daymark.
- `86` — não foi possível construir a cena.
- `87` — o processador gráfico deixou de desenhar.
- `88` — não foi possível mostrar os tempos.

Qualquer outro valor é a recusa de uma janela pelo ambiente de trabalho, cujo
motivo é mostrado.
