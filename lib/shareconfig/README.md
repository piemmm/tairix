# tairix-shareconfig

Stability tier: **experimental**.

The shares document engine (`plans/SHARING.md` §4): the one definition of
`/System/Settings/Sharing/shares.conf`, which folders this computer shares over
SMB, under what names, and how far each account, each group and everyone else
reaches each.

```text
share.<id>.name          Family Photos
share.<id>.path          /Users/alice/Pictures
share.<id>.user.<uid>    rw | ro | none
share.<id>.group.<gid>   rw | ro | none
share.<id>.others        rw | ro | none
```

A share is keyed by a short `<id>`, so its name — which may hold spaces — is a
value. Access is by uid and gid, never by name, so a reused name inherits
nothing; an account's access is its own entry, else the most permissive entry
among its groups, else `others`, else none.

The settings service writes the document through `SharesConfig::edit()` and a
`SharesDraft` committed whole; `smbd` and Settings read it through the same
engine, from the kernel (`system_config_read`). The text is untrusted input:
the parser is bounded and fails closed on anything it does not fully
understand.
