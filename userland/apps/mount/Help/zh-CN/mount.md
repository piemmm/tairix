## NAME

mount — 列出已挂载的文件系统，或挂载磁盘映像、归档文件或网络共享

## SYNOPSIS

`mount`

`mount [option...] image [target]`

`mount [option...] //host/share [target]`

`mount --list-held`

`mount --replay-held name`

`mount --discard-held name`

## DESCRIPTION

不带操作数时，列出已挂载的文件系统：卷每显示在一处，就输出一行
`source on target type fstype (options)`。此时 `-t` 只列出其逗号分隔
列表所列的类型；以 `no` 开头的列表列出其未列出的所有类型。

带 `image` 操作数时，挂载该磁盘映像文件所含的卷：ISO 9660 或 UDF
光盘（`.iso`）、Acorn ADFS 或 AmigaDOS 软盘
（`.adf`、`.adl`、`.adm`、`.ads`）、AmigaDOS 硬盘分区（`.hdf`），或 FAT32
卷。映像中包含什么，根据其内容识别，绝不根据其名称。该卷只为你一人
挂载，位于 `/Storage/name`，名称取自卷标，没有卷标时取自映像的文件名；
其他任何人都不能打开它。若你有权写入该映像且其格式支持写入，
则以读写方式挂载；否则以只读方式挂载，`mount` 会就此发出警告。从映像
挂载的卷绝不会运行其中的程序。

`target` 为 `/Storage/name` 时，以该名称挂载卷。其他任何
`target`（即 `/Users` 下或 `/Storage` 中某个卷上你自己的一个空目录）
会让该卷也显示在那里；FAT32 或 ADFS 卷上的目录无法显示它。

归档文件也以同样的方式挂载，其中的条目成为卷中的文件和文件夹：zip 归档
（`.zip`）、未压缩或经 gzip 或 bzip2 压缩的 tar 归档
（`.tar`、`.tar.gz`、`.tgz`、`.tar.bz2`）、经 gzip 或 bzip2 压缩的单个
文件（`.gz`、`.bz2`）、RISC OS Spark 或 ArcFS 归档（`.spk`、`.arc`），
或 RAR 归档（`.rar`）。RISC OS 文件类型和属性随每个条目一同保留。
更改通过替换归档文件来保存，因此只有当你有权写入该文件及其所在文件夹时，
归档才会以读写方式挂载。RAR 归档始终以只读方式挂载。分为多卷的归档，
或条目名称经过加密的归档，不会被挂载；经过加密的条目也无法读取。

BBC Micro 磁盘映像（`.ssd`、`.dsd`）挂载为由其中文件组成的卷，每个文件都
以磁盘自身文件系统给它的名称命名，即目录、一个点，然后是文件名
（`$.ELITE`）；双面的 `.dsd` 把它的两面显示为文件夹 `Drive 0` 和
`Drive 2`。文件的加载地址和执行地址随文件一同保留，更改会按 BBC Micro 本
身的写法写入磁盘，其余每个扇区都保持原样。

该卷会一直保持挂载，直到你用 `unmount` 将其分离，或你的登录会话结束。
若映像包含的是已分区的磁盘、RAID 阵列中的一块磁盘，或其记录的所有者
始终被遵循的文件系统（ext2、ext3、ext4、ARXFS），则不会被挂载，`mount`
会说明原因。

若一块磁盘在仍保有尚未写入它的更改时被重新插回，而其设备无法证明它是
同一块磁盘而非副本，则它会以只读方式挂载，更改予以保留；列表会以
`[replay-unconfirmed]` 标记它，`--list-held` 只列出这样的卷。
`--replay-held` 会在其内容表明此后未被改动时把更改写入它；
`--discard-held` 则放弃这些更改，按磁盘现状接受它。无论哪种方式，该卷
都会重新挂载，能读写时以读写方式挂载。作出应答需要挂载权限
（`CAP_FS_MOUNT`）；对可移动磁盘，桌面也会询问坐在计算机前的用户。

操作数 `//host/share` 会挂载网络共享，无论是否给出 `-t smb`。网络共享服务
通过加密的 SMB 3 登录主机，共享显示在 `/Storage/name`，除非 `-o name=` 或 `/Storage/name` 目
标为它命名，否则以共享自身的名称命名；它也会像映像一样显示在 `target` 目
录中。主机可以是名称、地址，或放在方括号中并带上链路的 IPv6 地址，`[fe80::1%eth0]`。

使用的帐户是 `-o user=` 指定的帐户，否则是 `-o credentials=` 文件指定的帐
户，否则是您自己的帐户；除非凭据文件中含有该帐户的密码，否则会在终端上询
问密码，输入时不显示任何内容：密码从不在命令行上给出，
输入的密码也只从终端读取。无论服务器记录了什么所有者，共享都
只为您挂载：其文件夹为 `rwx------`，文件为 `rw-------`，因此别人无法借您
的登录访问它。持有挂载权限（`CAP_FS_MOUNT`）时，`-o shared` 改为把它显示
给存储组，`uid=`、`gid=`、`file_mode=` 和 `dir_mode=` 则按其所述设置；没有该权限时，`mount` 会在询问任何密码之前拒绝它们。共
享从不运行程序，并保持挂载，直到您用 `unmount` 将其分离或您的登录会话结束
；网络恢复时会重新建立连接。

## OPTIONS

- `-r, --read-only` — 以只读方式挂载卷（同 `-o ro`）。
- `-w, --rw, --read-write` — 以读写方式挂载卷，否则不予挂载：你无权写入的
  映像，或其文件系统不支持写入的映像，都不会被挂载。之后给出的 `-r`
  会撤销此选项；之后给出的 `-o ro` 或 `-o rw` 则不会。卷是否为只读，由
  `-r`、`-w`、`-o ro` 和 `-o rw` 中最后给出的那个决定。
- `-t, --types <list>` — 以逗号分隔的文件系统，映像必须包含其中之一，以
  挂载列表所用的名称表示（`iso9660`、`udf`、`adfs`、`affs`、`fat32`、
  `zip`、`tar`、`tar.gz`、`tar.bz2`、`gzip`、`bzip2`、`spark`、`arcfs`、
  `rar`、`dfs`），或以 `auto` 表示接受映像所含的任何文件系统；以 `no` 开
  头的列表列出映像不得包含的文件系统。映像中包含什么，根据其内容识别，因
  此列表中的顺序不起任何选择作用：同时包含 UDF 和 ISO 9660 的光盘作为
  UDF 挂载，除非其 ISO 9660 保留了 Rock Ridge 或 RISC OS 记录。映像若不
  包含其中任何一种，或列表未列出任何磁盘映像会包含的类型，则不会被挂载。
  网络共享的类型是 `smb`，或列表中所称的 `smb3`，或 `mount.cifs` 所称的 `cifs`。
- `-o, --options <list>` — 以逗号分隔的列表，可包含 `ro`、`rw`（在可行时
  以读写方式挂载，为默认值）、`noexec`、`loop` 和 `name=name`（卷要采用
  的名称）。`noexec` 和 `loop` 本来就是映像的挂载方式；共享不接受 `loop`。
  对于共享，还可用 `user=用户`（或 `域\用户`、`域/用户`）、`domain=域`、`credentials=文件`——在
  一个属于您、其他任何人都不能读写的文件（模式 `0600`）中写入 `username=`、`domain=` 和 `password=` 各
  行——、`port=端口`（未指定时为 445），以及 `vers=3.0`、`3.0.2` 或 `3.1.1`（也可写作 `3`、`3.02`、`3.11`），即可接受的最旧 SMB 版
  本，只能提高这台计算机所接受的最旧版本；持有挂载权限时，还可用 `shared`、`uid=` 和 `gid=`（名称或数字），以
  及 `file_mode=` 和 `dir_mode=`（八进制），未给出的部分取私有呈现方式的
  值。
  `mount.cifs` 的写法 `username=`、`dom=`、`workgroup=` 和 `cred=` 与 `user=`、`domain=` 和 `credentials=` 同义，`seal` 与 `vers=default` 只说明每个共享挂载本来如此。
- `-v, --verbose` — 说明卷挂载在何处。
- `-l, --show-labels` — 为列表而接受；列表没有可添加的标签。
- `--list-held` — 只列出保有等待 `--replay-held` 或 `--discard-held`
  的更改的卷。
- `--replay-held <name>` — 若卷的内容仍表明它未被改动，则把卷保有的
  更改写入其磁盘；`name` 是卷在 `/Storage` 中的名称、显示它的目录，
  或其 `id::` 根。
- `--discard-held <name>` — 放弃卷保有的更改，按其磁盘现状接受它。
- `-h, -?, --help` — 显示本命令自身的简短帮助。

## EXAMPLES

- `mount` — 列出已挂载的文件系统。
- `mount Workbench.adf` — 挂载一个 Amiga 软盘映像；若其卷标为
  workbench，则位于 `/Storage/workbench`。
- `mount -r disc.iso /Storage/disc` — 以只读方式将光盘映像挂载为 `disc`。
- `mount -v -t adfs Elite.adl` — 挂载一个 Acorn 软盘映像，并说明
  挂载在何处。
- `mount Photos.zip` — 挂载一个 zip 归档；若你有权写入它及其所在文件夹，
  则以读写方式挂载。
- `mount -r backup.tar.gz /Storage/backup` — 以只读方式将压缩的 tar 归档
  挂载为 `backup`。
- `mount --list-held` — 列出其更改正等待应答的卷。
- `mount --replay-held backup` — 把 `/Storage/backup` 保有的更改写入
  其磁盘。
- `mount //office/photos` — 以您自己的身份登录，把 `office` 的共享 `photos` 挂
  载到 `/Storage/photos`。
- `mount -o user=ada,domain=OFFICE //office/photos /Storage/work` — 以 `OFFICE` 域
  的 `ada` 身份挂载它，命名为 `work`。

## EXIT STATUS

- `0` — 已输出列表、卷已挂载，或其保有的更改已写入或已放弃（或已输出
  简短帮助）。
- `1` — 无法理解命令行、凭据文件被拒绝，或你无权执行所要求的操作。
- `2` — 无法读取挂载列表或您自己的帐户，或无法写入终端。
- `32` — 映像或共享未被挂载，或卷的更改既未写入也未放弃。

## ENVIRONMENT

- `LANG` — 简短帮助的首选区域设置（BCP-47 标签，如 `fr-FR`）。

## SEE ALSO

- `unmount`
- `smbtree`
- `df`
- `man`
