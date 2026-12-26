## NAME

netmap — network map and inventory

## SYNOPSIS

`netmap`

## DESCRIPTION

Opens a window that maps the networks this machine is attached to: its network
interfaces, the subnets they are on, the hosts its neighbour cache has seen on
each, the routers its routes go through, and the default gateway that leads
beyond the local network. Each is drawn as an icon on a disc coloured for what
it is — computers blue, routers orange, printers purple, storage teal, phones
green — and each line takes the colour of what it leads to. A host whose
operating system the map recognises wears its emblem, and a light beside a
host or interface shows whether it was last seen reachable (green) or not
(red).

Each network connection has a panel of its own: its interface, the networks on
it and its routers along the top, and the hosts below in groups of what they
are — servers and storage, computers, phones, printers, connected devices, and
those the map cannot identify. A device appears once, whatever addresses it
holds. The networks reached through a router, and everything beyond the
default gateway, stand above the panel, joined to the router that leads there.

Drag with the primary button, turn the wheel, scroll with two fingers on a
touchpad, or use the scroll bars, the arrow keys, `Page Up` and `Page Down` to
move around the map. Hold `Ctrl` and turn the wheel, or pinch on a touchpad or
touchscreen, to zoom about the point under the pointer; press `Home` to return
to the top of the map at its own size, or choose *Fit Map to Window* in any of
its menus to see all of it at once. Click a node to see what is known about it
— its addresses, hardware address and maker, reachability, and what kind of
device it appears to be and what it runs, with how sure the map is and why —
and click empty space to put the details away.

A host that advertises services wears how many on a small badge. Rest the
pointer on any node to see its full name, and on such a host to see its
services named; click the host to list its services beside it, and click it
again, click elsewhere, or press `Escape` to fold them away. Click a node with
the secondary button for its menu: show or hide its services, or copy its
address, name, or hardware address — for a service, its address and port, and
for a web service, its URL.

The map is read through the System Information API and the discovery service,
and the hosts on it are named by the configured DNS servers or by what the
devices call themselves. It is read again every few seconds while its window
is open. It also gathers the services devices advertise on the local link —
printers, file shares, media players — and keeps each with the host that
offers it. Interface addresses and routes need `CAP_SYSINFO_GLOBAL`; hardware
addresses and the neighbour cache need `CAP_SYSINFO_HW`; advertised services
need `CAP_NET_DISCOVER_ALL`; naming hosts by DNS needs `CAP_NET`. Without one,
the map says what it cannot show and draws the rest.

While its window is open the map also checks which hosts answer. It sends an
echo request to each host it knows of and to every address of each small
network this machine is attached to, and looks for well-known services — web,
file sharing, printing, remote login — on those that answer. It probes no host
beyond the networks this machine is attached to, and asks each one again about
every five minutes. Choose *Probe Settings…* in any of its menus to change
that: *Polite*, the default, is gentle; *Thorough* is faster and sweeps larger
networks; *Off* sends nothing. Probing needs `CAP_NET_RAW`.

Netmap is launched from the desktop's Program Library or by name from a shell,
and needs a running graphical session; without one it reports the refusal on
the standard error stream and exits.

## EXIT STATUS

Zero after Quit; non-zero when the window channel or the shared frame region
was refused (the reason is stated on the standard error stream).
