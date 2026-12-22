## NAME

wifi — 显示和更改本计算机的 Wi-Fi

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

`status` 是未给出命令时的命令,它显示每个 Wi-Fi 接口:是关闭、空闲、扫描中、
加入中、已连接还是断开中;对已加入的网络,显示其名称、安全方式、以 dBm 和
质量表示的信号、信道和频段、接入点、加入时使用的地址(网络的私有地址或接口
自身的地址)以及发送速率。失败的加入会连同原因一起显示。

`scan` 让接口扫描,等待扫描结束,并列出找到的内容;`list` 不扫描,列出上次
扫描找到的内容。每个网络占一行:`*` 标记已加入的网络,`+` 标记已记住的网络,
其后依次是最强信号(dBm)、其质量、安全方式、收到它的频段,最后是它的名称,
即该行的其余部分。

`connect` 加入一个网络,并等待说明加入的结果。加入范围内具有该名称的网络:
当一个安全网络和一个开放网络同名时,除非给出 `--open`,否则加入安全网络。
不在范围内但已记住的网络会被查找;既不在范围内也未记住的网络会扫描一次。
隐藏名称的网络用 `--hidden` 加入,除非给出 `--open`,否则视为安全网络。

安全网络的密码短语在不回显的情况下询问,或从 `--passphrase-file` 指定的文件
读取:该文件必须是你自己的普通文件,其他任何人都不能读写,并在其唯一的一行中
保存密码短语。已记住的网络使用记住的密码短语加入,除非文件给出另一个。WPA2
网络接受 8 到 63 个 ASCII 字符或 64 个十六进制数字;WPA3 网络接受最多 256
个八位字节的密码。

已加入的网络会被记住,并在范围内时自动重新加入,除非 `--no-save` 或
`--no-autojoin` 另有指示。加入时使用它的私有地址,即专为该网络生成的地址,
除非本机设置另有规定或 `--hardware-address` 要求使用接口自身的地址。

`disconnect` 离开已加入的网络;在请求加入或关闭再打开无线电之前,不会自动
加入任何网络。`radio` 显示每个接口的无线电是否打开,或打开、关闭其中一个;
无线电在重启后保持设定的状态。

`known` 列出已记住的网络:每个网络的安全方式、是否自动加入、是否从私有地址
加入,以及是否隐藏名称。密码短语从不显示。`forget` 忘记一个网络,`autojoin`
打开或关闭自动加入它,`private` 打开或关闭从私有地址加入它;除非给出
`--open`,所指的是给定名称的安全网络。

作用于接口的命令作用于唯一的接口;在有多个接口的计算机上,用 `-i` 指定。
网络名称按列表的写法书写:按文本书写,但反斜杠写两次,非文本或可能影响终端的
八位字节写成 `\xHH`。

谁可以更改 Wi-Fi 由无线服务决定:坐在本计算机前的人(持有其屏幕的登录,或在
没有登录持有屏幕时,在其文本控制台上的登录),以及任何地方的管理员。本机设置
`wireless.control` 可以把更改只留给管理员;`configure` 会设置它,以及
`wireless.country` 和 `wireless.private-address`。

在标准信息(fd 3)上,当打印的名称包含转义的八位字节时,`wifi` 写入 `schema`
记录;当无线电关闭或记住的密码短语被拒绝时,写入 `suggestion` 记录;当一个
开放网络与正在加入的安全网络同名时,写入 `context` 记录。

## OPTIONS

- `-i IFACE, --interface=IFACE` — 要作用的接口,按 `wifi status` 显示的名称指定。
- `--hidden` — 与 `connect` 一起使用,网络隐藏名称:按名称探测它。
- `--open` — 指给定名称的开放网络,而不是安全网络。
- `--no-save` — 与 `connect` 一起使用,不记住该网络。
- `--no-autojoin` — 与 `connect` 一起使用,记住该网络但不自动重新加入。
- `--private` — 与 `connect` 一起使用,从网络的私有地址加入。
- `--hardware-address` — 与 `connect` 一起使用,从接口自身的地址加入。
- `--passphrase-file=FILE` — 与 `connect` 一起使用,从 `FILE` 读取密码短语。
- `-h, -?, --help` — 显示此命令自己的简短帮助。
- `--version` — 显示版本并退出。

## EXAMPLES

- `wifi` — 显示每个接口的连接。
- `wifi scan` — 扫描并列出范围内的网络。
- `wifi connect home` — 加入 `home`,并询问其密码短语。
- `wifi connect --hidden attic` — 加入一个隐藏名称的网络。
- `wifi connect --passphrase-file=home.pass home` — 使用保存在 `home.pass` 中的密码短语加入。
- `wifi autojoin cafe off --open` — 不再自动加入开放网络 `cafe`。
- `wifi radio off` — 关闭无线电。

## EXIT STATUS

- `0` — 命令已完成;对于 `connect`,已加入该网络。
- `1` — 命令被拒绝、失败或无法执行,原因写在标准错误上。未被理解的命令行
  也以 `1` 退出。

## ENVIRONMENT

- `LANG` — 简短帮助的首选语言环境(如 `fr-FR` 这样的 BCP-47 标签)。

## SEE ALSO

- `configure`
- `sysinfo`
- `man`
