## NAME

wifi — 이 컴퓨터의 Wi-Fi를 표시하고 바꾸기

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

명령을 주지 않을 때의 명령인 `status`는 각 Wi-Fi 인터페이스를 보여 줍니다.
꺼짐, 대기, 검색 중, 연결 중, 연결됨, 연결 끊는 중 가운데 어느 상태인지와,
연결된 네트워크의 이름, 보안, dBm과 품질로 나타낸 신호, 채널과 대역, 액세스
포인트, 연결에 쓴 주소(네트워크의 개인 주소 또는 인터페이스 자체의 주소),
전송 속도를 보여 줍니다. 실패한 연결은 이유와 함께 보여 줍니다.

`scan`은 인터페이스에 검색을 요청하고, 검색이 끝나기를 기다린 뒤 찾은 것을
나열합니다. `list`는 검색하지 않고 마지막 검색에서 찾은 것을 나열합니다. 각
네트워크는 한 줄이며, `*`는 연결된 네트워크를, `+`는 기억된 네트워크를
표시하고, 그 뒤로 가장 강한 신호(dBm), 그 품질, 보안, 들린 대역이 오며, 마지막
나머지 전체가 이름입니다.

`connect`는 네트워크에 연결하고 연결이 어떻게 끝났는지 알릴 때까지
기다립니다. 범위 안에 있는 그 이름의 네트워크에 연결합니다. 보안 네트워크와
개방 네트워크가 이름을 함께 쓰면 `--open`이 없는 한 보안 네트워크입니다.
범위 밖이지만 기억된 네트워크는 찾아보고, 범위 안에도 없고 기억되지도 않은
네트워크는 한 번 검색합니다. 이름을 숨기는 네트워크는 `--hidden`으로
연결하며, `--open`이 없으면 보안 네트워크로 다룹니다.

보안 네트워크의 암호 문구는 에코 없이 묻거나 `--passphrase-file`이 가리키는
파일에서 읽습니다. 이 파일은 다른 누구도 읽거나 쓸 수 없는 본인의 일반
파일이어야 하며, 암호 문구를 유일한 줄에 담고 있어야 합니다. 기억된
네트워크는 파일이 다른 것을 주지 않는 한 기억된 암호 문구로 연결합니다. WPA2
네트워크는 ASCII 문자 8~63자 또는 16진수 64자리를, WPA3 네트워크는 256
옥텟까지의 비밀번호를 받습니다.

연결한 네트워크는 기억되고, `--no-save`나 `--no-autojoin`이 달리 말하지 않는 한
범위 안에 있으면 저절로 다시 연결됩니다. 연결에는 그 네트워크만을 위해 만든
개인 주소를 씁니다. 기기 설정이 달리 정하거나 `--hardware-address`가
인터페이스 자체의 주소를 요청하면 그렇지 않습니다.

`disconnect`는 연결된 네트워크에서 떠납니다. 연결을 요청하거나 무선을 껐다가
다시 켤 때까지 아무것도 저절로 연결되지 않습니다. `radio`는 각 인터페이스의
무선이 켜져 있는지 보여 주거나 하나를 켜거나 끕니다. 무선은 다시 시작해도
설정된 대로 유지됩니다.

`known`은 기억된 네트워크를 나열합니다. 각각의 보안, 저절로 연결하는지, 개인
주소에서 연결하는지, 이름을 숨기는지입니다. 암호 문구는 절대 보여 주지
않습니다. `forget`은 하나를 잊고, `autojoin`은 자동 연결을, `private`는 개인
주소에서의 연결을 켜거나 끕니다. `--open`이 없으면 주어진 이름의 보안
네트워크가 대상입니다.

인터페이스에 작용하는 명령은 유일한 인터페이스에 작용합니다. 둘 이상 있는
컴퓨터에서는 `-i`로 지정합니다. 네트워크 이름은 목록이 쓰는 대로 씁니다.
텍스트로 쓰되, 백슬래시는 두 번 쓰고, 텍스트가 아니거나 터미널에 작용할 수
있는 옥텟은 `\xHH`로 씁니다.

누가 Wi-Fi를 바꿀 수 있는지는 무선 서비스가 정합니다. 이 컴퓨터 앞에 있는
사람(화면을 가진 로그인, 또는 아무도 화면을 갖지 않을 때는 텍스트 콘솔의
로그인)과 어디서나 관리자입니다. 기기 설정 `wireless.control`은 변경을
관리자에게만 맡길 수 있습니다. `configure`가 `wireless.country`,
`wireless.private-address`와 함께 이를 설정합니다.

표준 정보(fd 3)에 `wifi`는 출력한 이름에 이스케이프한 옥텟이 있을 때
`schema` 레코드를, 무선이 꺼져 있거나 기억된 암호 문구가 거부되었을 때
`suggestion` 레코드를, 연결하려는 보안 네트워크와 같은 이름의 개방 네트워크가
있을 때 `context` 레코드를 씁니다.

## OPTIONS

- `-i IFACE, --interface=IFACE` — 작용할 인터페이스. `wifi status`가 보여 주는 이름으로 지정합니다.
- `--hidden` — `connect`와 함께, 이름을 숨기는 네트워크를 이름으로 찾습니다.
- `--open` — 보안 네트워크 대신 주어진 이름의 개방 네트워크.
- `--no-save` — `connect`와 함께, 네트워크를 기억하지 않습니다.
- `--no-autojoin` — `connect`와 함께, 네트워크를 기억하되 저절로 다시 연결하지 않습니다.
- `--private` — `connect`와 함께, 네트워크의 개인 주소에서 연결합니다.
- `--hardware-address` — `connect`와 함께, 인터페이스 자체의 주소에서 연결합니다.
- `--passphrase-file=FILE` — `connect`와 함께, 암호 문구를 `FILE`에서 읽습니다.
- `-h, -?, --help` — 이 명령의 짧은 도움말을 보여 줍니다.
- `--version` — 버전을 보여 주고 끝냅니다.

## EXAMPLES

- `wifi` — 각 인터페이스의 연결을 보여 줍니다.
- `wifi scan` — 검색하고 범위 안의 네트워크를 나열합니다.
- `wifi connect home` — 암호 문구를 물어 `home`에 연결합니다.
- `wifi connect --hidden attic` — 이름을 숨기는 네트워크에 연결합니다.
- `wifi connect --passphrase-file=home.pass home` — `home.pass`에 보관한 암호 문구로 연결합니다.
- `wifi autojoin cafe off --open` — 개방 네트워크 `cafe`에 저절로 연결하지 않게 합니다.
- `wifi radio off` — 무선을 끕니다.

## EXIT STATUS

- `0` — 명령이 완료되었습니다. `connect`에서는 네트워크에 연결되었습니다.
- `1` — 거부되었거나, 실패했거나, 수행할 수 없었으며, 이유는 표준 오류에
  나옵니다. 이해하지 못한 명령줄도 `1`로 끝납니다.

## ENVIRONMENT

- `LANG` — 짧은 도움말에 쓸 로캘(`fr-FR` 같은 BCP-47 태그).

## SEE ALSO

- `configure`
- `sysinfo`
- `man`
