# Wi-Fi command (`wifi`)

`wifi` shows and changes the machine's Wi-Fi from a terminal or a headless
machine (`plans/WIRELESS.md` W10). Its commands and options are its own Help
document; this page is how it is built.

## The service decides

Every request goes to `wland` through `lib/wlanclient`, each call given up on
past `WLAN_ANSWER_WITHIN_NS`. The tool holds no authority over the radios:
`wland` admits the person at the machine with no capability at all, and an
administrator anywhere by `CAP_NET_ADMIN`, which the bundle requests so that
an administrator's run holds it and every other account's ceiling drops it
(`docs/src/userland/wland.md`). Whatever stops a request is a `WlanError` —
a service not running or not answering, a refusal and its reason, or an answer
out of shape — worded once by `lib/wlanclient` for the command and the desktop
alike, and printed after the interface or network it was about.

## Waiting on the notice

`scan` and `connect` wait on `NoticeTopic::Wireless` and never poll. The
wait-set member is armed when the program starts, before any starting point is
read, and is edge-triggered on the topic's generation, so a change the service
makes between a read and the wait is still seen. After each wake the radio's
status is read again:

- **A scan** is over once the radio's finished-scan count (`WlanStatus::scans`)
  passes the count read before asking. The engine counts every scan it starts
  that is no longer in hand, so a scan that ran out its deadline, or one
  dropped by the radio turning off, a disconnect or a join, ends the wait as
  surely as one that read its results. A radio found off ends it at once.
- **A join** is over once `progress_of` says its attempt connected, failed or
  was superseded. `JOIN_SETTLE_NS` bounds the wait, and the engine bounds every
  attempt by the same constant, cutting a stage's deadline short where needed
  and failing a join stuck behind a leave the radio never finishes; the longest
  run of stages a join can take is checked against it at compile time.

A wait still unsettled at its bound says so and exits 1; for a join, `wifi
status` shows how it ends.

## Choosing the network

A name typed for `connect` is the network in range of that name, the secured
one before an open one unless `--open` is given; then a remembered network,
which the service looks for itself; then whatever one scan finds. A network
of a security this system does not join (802.1X, WEP or WPA) is refused with
that reason before anything is sent. A network that hides its name takes its
family from the command line. `forget`, `autojoin` and `private` choose among
the remembered networks by the same rule.

## The passphrase

A secured network not remembered, or one joined with `--passphrase-file`,
carries a passphrase. It is asked with `tairix_rt::io::ask_secret` (echo off,
the prompt on standard error), or read with `tairix_rt::read_secret_file`,
which judges the file on the descriptor it was opened as
(`secret_file_admissible`: the caller's own regular file, no group or other
bits, no access-control list) — the same rule the share commands read a
credentials file by. A file holds the passphrase on its one line; one line
ending is dropped and a second line refuses it. The passphrase lives in a
`WipedBuf` erased once the request is sent, and the request frame is erased by
the client. Whether it suits the network is the service's decision, made per
access point by `SecurityClass::admits`, so a passphrase WPA2 cannot use is
refused at once rather than ending as a network not found.

## Names

A network's name is printed in `lib/wlanclient`'s `ssid_shown` form — text as
it is, a backslash doubled, and every octet that is not text, that the one
rule for showing untrusted text escapes, or of a space leading or trailing the
name as `\xHH` — and every operand naming a network is read back by
`ssid_parse`, so any name a radio hears can be copied from a listing and
typed. Listings put the name last, as the rest of the row, so a name with
spaces needs no quoting to be read. A name that mixes scripts as an imitation
would (`ssid_mixes_scripts`) is marked `!` in the listing's first column.

## Advisory records

On fd 3 `wifi` writes `wifi.ssid_escaped` (`schema`) when a name it printed
holds an escaped octet, `wifi.radio_off` (`suggestion`, `wifi radio on`) when
the radio being off explains a refusal or an empty listing,
`wifi.remembered_passphrase_refused` (`suggestion`, `wifi forget`) when a
remembered network's passphrase failed, and `wifi.open_namesake` (`context`,
`wifi connect --open`) when an open network shares the name of the secured one
being joined.
