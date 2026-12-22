## NAME

settings — configurar o ambiente de trabalho e esta máquina

## SYNOPSIS

`settings`

## DESCRIPTION

Abre uma janela do ambiente de trabalho que lista cada categoria de definições
deste sistema: o que a máquina é, o aspeto do ambiente de trabalho, o ecrã, a
rede, os dispositivos com que é conduzida, as contas que a usam e os volumes
que contém. Escolher uma categoria na barra lateral mostra o seu painel. Uma
categoria que contém vários painéis abre e fecha antes a sua lista no próprio
lugar, e qualquer número dessas listas pode ficar aberto ao mesmo tempo.

O Settings não detém autoridade própria. Cada alteração é ou um pedido à sessão
do ambiente de trabalho, dona das definições do utilizador, ou uma execução
reautenticada do comando que já escreve esse armazém; nada aqui pode elevar um
privilégio.

Uma categoria que este sistema não consegue servir di-lo claramente e nomeia o
que teria de existir para o conseguir. Um controlo que nada alteraria nunca é
mostrado.

Escreva no campo de pesquisa acima da barra lateral para a filtrar às
categorias e definições que uma palavra alcança. `Tab` e `Shift+Tab` movem o
foco entre o campo de pesquisa, o percurso, a barra lateral e o painel; `Up` e
`Down` percorrem a barra lateral e `Enter` abre a linha. `Right` e `Left` abrem
e fecham a lista da categoria sob o cursor. Uma janela demasiado estreita
abandona a barra lateral, e a primeira migalha do percurso lista então as
categorias.

É lançado a partir da linha *Settings…* do menu de sistema do ambiente de
trabalho, ou a partir de uma shell pelo seu caminho,
`/System/Components/settings.app`. Exige uma sessão gráfica em execução: sem
ela o canal de janela é inalcançável e comunica a recusa no fluxo de erro
padrão e termina.

Som mostra cada saída e entrada com a sua escolha predefinida, o seu nível e o
seu silêncio, e o que está a gravar: as suas próprias gravações pelo nome e
quantas fazem os outros. Os controlos mudam o dispositivo de imediato, e só
enquanto a sua sessão ocupa a sala que ele serve; um dispositivo da sala de
outra sessão é mostrado mas não pode ser alterado aqui. O seu ambiente de
trabalho recorda o que define. Mudar o volume do dispositivo pelo qual o som
toca, aqui ou a partir da barra de ícones, toca um som breve ao novo volume —
onde um arrastamento para, a cada passo das setas e ao retirar o silêncio —
para que oiça quão alto está agora. Em *Sound Effects*,
*Play feedback when the volume changes* desliga-o. Não segue os outros sons do
ambiente de trabalho: toca ao volume do próprio dispositivo, estejam eles
ligados ou não.

**Wi-Fi** liga ou desliga o rádio e mostra a que está ligado: a rede, como está
protegida, o seu sinal e canal, e o endereço a partir do qual este computador
se ligou. Lista as redes ao alcance. A uma rede memorizada ou aberta liga-se de
imediato; uma que pede uma frase de acesso abre por baixo uma linha para ela —
escreva-a e prima *Join* ou `Enter`, ou prima `Escape` para a fechar.
*Join Other Network…* liga-se a uma rede que não mostra o nome.
*KNOWN NETWORKS* escolhe uma das redes de que este computador se lembra e
define se se liga a ela sozinho e a partir de um endereço criado só para ela;
*Forget This Network…* pergunta antes de esquecer uma. Estas alterações valem
de imediato para quem estiver diante deste computador, a menos que um
administrador as tenha reservado aos administradores; um controlo que não pode
usar é mostrado, mas não pode ser alterado. *THIS COMPUTER* reúne as definições
do administrador — quem pode mudar o Wi-Fi, o país cujas regras de rádio segue
e se a uma rede nova para a máquina se liga a partir de um endereço privado —,
que aguardam *Apply* e pedem uma conta que as possa mudar. O comando `wifi` faz
o mesmo numa shell.

**Raspberry Pi** só aparece quando a máquina é um. Define a ventoinha do
processador, comutada através de uma linha do conector de 40 pinos: *Off*, *On*
sempre ou *Automatic*, que liga a ventoinha quando o processador atinge a
temperatura escolhida e só a desliga depois de ele arrefecer a margem escolhida,
para que não ligue e desligue em torno de um só grau. A linha de controlo
escolhe-se pelo número GPIO e pelo pino, bem como o nível, alto ou baixo, em que
a ventoinha funciona; uma linha já usada por outra coisa é indicada em vez de
oferecida. Uma linha do conector não consegue alimentar uma ventoinha sozinha,
por isso ligue-a através de um transístor. O painel mostra também a temperatura
do processador e se a ventoinha está a funcionar. Quando *Automatic* não
consegue ler a temperatura, a ventoinha funciona até conseguir. Tal como as
outras definições da máquina, uma alteração espera por *Apply*, que pede uma
conta autorizada a alterá-las.

**Storage** lista cada volume montado, exceto os que outro utilizador mantém
privados: onde está montado, o seu sistema de ficheiros, o seu dispositivo e o
seu suporte, quão cheio está e se está em bom estado. É um relatório, não um
controlo — montar e desmontar cabem ao gestor de ficheiros e ao comando
`mount` — e um volume cujo formato não tem uma capacidade fixa di-lo em vez de
mostrar uma barra. O `df` reporta os mesmos números numa shell.

**Sharing** tem três painéis. *Sharing* lista os serviços que este computador
oferece a outros computadores, cada um com uma caixa que o ativa ou desativa de
forma permanente e uma palavra que indica o seu estado; ativar ou desativar um
deles pede uma conta autorizada a fazê-lo. *Options…* ao lado de um serviço abre
o respetivo painel.

*File Sharing* lista as pastas que este computador partilha. Para cada uma,
escolhe até onde podem chegar cada conta e grupo, e todos os outros —
*Read & Write*, *Read Only* ou *No Access* — e ninguém vai além do que as
permissões da própria pasta permitem. *Add folder…* partilha outra pasta dentro
de /Users ou /Storage, e *Remove share* deixa de partilhar uma. *SMB SIGN-IN*
define que contas podem iniciar sessão nestas partilhas a partir de outro
computador: *Show Accounts…* lê-as, e uma conta que ative pode fazê-lo assim que
voltar a iniciar sessão aqui, ou de imediato se escrever a palavra-passe dela. O
início de sessão só pode ser ativado para uma conta ativa num disco de sistema
cifrado. As alterações esperam por *Apply*, que pede uma conta autorizada a
fazê-las e altera, de cada vez, ou as partilhas ou o início de sessão de uma só
conta. O painel mostra o endereço pelo qual os outros computadores chegam a
este.

*Network Shares* lista as partilhas de rede ligadas que consegue ver, pela ordem
em que as procuraria — o nome de cada uma, o computador em que está, onde é
mostrada, se é só de leitura ou *shared by an administrator*, e se o seu
servidor está *connected*, *reconnecting*, *unreachable* ou *degraded*, ou se a
partilha está *unavailable (lost)* e tem de ser ligada de novo — e define a
versão mais antiga do SMB com que se pode chegar a uma partilha; a alteração
espera por *Apply*, que pede uma conta autorizada a fazê-la. Todas as ligações
são cifradas, seja qual for a versão escolhida. Ligue uma partilha com `mount` e
desligue-a com `unmount`.

**Files** define como funciona o gestor de ficheiros: onde se abre uma
janela nova e como mostra e ordena o que lista, se mostra a coluna de locais e
a barra de ferramentas, se as pastas ficam no topo, que extensões de nomes e
que itens ficam ocultos, se uma imagem mostra o seu próprio conteúdo e uma
pasta o que contém, se mover itens para o Lixo pergunta primeiro e se uma
imagem de disco ou um arquivo que abriu é desmontado depois de fechadas as suas
janelas. As extensões de nomes que oculta ficam ocultas também no ambiente de
trabalho. *Show on the desktop* tem uma caixa para cada tipo de unidade —
*The system drive*, *Fixed drives*, *Removable drives*, *Network shares* e
*Disk images and archives* — e o ambiente de trabalho mostra um ícone para cada
unidade ligada de um tipo assinalado, que a abre como o gestor de ficheiros faz;
de início só as unidades amovíveis estão assinaladas. Uma linha surte efeito
assim que é escolhida: onde se abre uma janela
nova e se mostra a coluna de locais e a barra de ferramentas aplicam-se à
próxima janela que abrir, e tudo o resto chega ao ambiente de trabalho e a todas
as janelas do gestor de
ficheiros de uma vez, embora uma janela mantenha uma visualização ou uma ordem
que tenha escolhido nela pessoalmente. *Settings…* no menu do próprio gestor de
ficheiros abre este painel.

## EXIT STATUS

Zero após um fecho limpo; diferente de zero quando o canal de janela ou a
região de fotogramas partilhada foi recusada (o motivo é indicado no fluxo de
erro padrão).
