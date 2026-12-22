# wifi

Stability tier: **experimental**.

The machine's Wi-Fi from a terminal or a headless machine
(`plans/WIRELESS.md` W10). `wifi` shows each radio's connection, scans for
networks and lists those in range, joins one and says how the join ended,
leaves it, turns a radio on or off, and lists, forgets and changes the
networks the machine remembers.

The tool holds no authority of its own over the radios: the wireless service
admits each request from the person at the machine, or from an administrator
anywhere, and a refusal is reported with its reason. A passphrase is never an
argument: it is asked with echo off, or read from a file only its owner may
read, and erased once the join is sent.

| Module | What it is |
|---|---|
| `lib` | The command line and the engine; the wireless service, its notice, the terminal and the help tree are seams, so it is host-tested. |
| `run` | The `Run` binary and the live seams. |

Capabilities, and why each, are in `AppInfo.toml`; the page is
`docs/src/userland/wifi.md`.
