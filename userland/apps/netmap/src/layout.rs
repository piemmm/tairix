//! Where everything on the map stands: a page of panels, one for each link.
//!
//! This machine stands at the head of the page. Under it each of its links is
//! a panel: the interface at the leading end of its header, the networks on it
//! beside that, and the routers on it at the trailing end, with the hosts
//! below in titled groups of cards. What lies past a link's routers — the
//! networks routed through each, and everything beyond the default gateway —
//! stands over that link's panel, joined to the router that leads there.
//!
//! Every host has a card of one size and no two overlap, so a busy network
//! makes a longer page rather than a denser one. The page is as many columns
//! wide as it is asked for; given the same map and the same width it is
//! identical, ordered by the nodes' keys and never by the order they were
//! found in.
//!
//! A service has no place of its own: it is folded into the host that offers
//! it until the view opens that host.

use alloc::collections::{BTreeMap, BTreeSet};
use alloc::vec::Vec;

use tairix_geometry::{to_i32, Point, Rect};

use crate::model::{
    slot, DeviceClass, EdgeKind, InterfaceName, Map, Node, NodeId, NodeKey, NodeKind,
};

/// A card's width, in the page's units: logical pixels at its natural size.
pub const CARD_WIDTH: u32 = 212;
/// A card's height.
pub const CARD_HEIGHT: u32 = 60;
/// A network's height: three stand in the height of a card.
pub const CHIP_HEIGHT: u32 = 20;
/// The height of the line a title stands on.
pub const TITLE_HEIGHT: u32 = 24;
/// Room kept clear around the page: nothing but the lines joining a panel to
/// the head of the page is drawn in it.
pub const PAGE_MARGIN: u32 = 24;

const CHIPS_A_CELL: usize = (CARD_HEIGHT / CHIP_HEIGHT) as usize;
/// Between two cards.
const GAP: i32 = 8;
const WIDTH: i32 = CARD_WIDTH.cast_signed();
const HEIGHT: i32 = CARD_HEIGHT.cast_signed();
const CELL_WIDTH: i32 = WIDTH + GAP;
const CELL_HEIGHT: i32 = HEIGHT + GAP;
const TITLE: i32 = TITLE_HEIGHT.cast_signed();
const MARGIN: i32 = PAGE_MARGIN.cast_signed();
/// Between a panel's edge and what it holds.
const PADDING: i32 = 12;
/// Between the edge of a router's networks and what it holds.
const INSET: i32 = 10;
/// Between two bands of groups.
const BAND_GAP: i32 = 12;
/// Between a panel's header and the hosts under it.
const HEADER_GAP: i32 = 14;
/// Between one link and the next.
const LINK_GAP: i32 = 20;
/// The least room the lines leaving a panel have above it.
const CHANNEL: i32 = 22;
/// Between two lines running side by side.
const LANE: i32 = 8;
/// How near the corner of what it reaches a line may arrive.
const CORNER: i32 = 16;
/// The narrowest page: a machine beside what it leads to.
const LEAST_COLUMNS: usize = 2;
/// The widest a page is made to fit more of it in a window. One with more
/// routers side by side is as wide as they need.
const MOST_COLUMNS: usize = 64;

/// What a group of hosts is, as far as anything has told them apart.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Group {
    /// What the network runs on: switches, access points, and routers no
    /// route of this machine's goes through.
    Equipment,
    /// Servers and network storage.
    Servers,
    /// Desktop and portable computers.
    Computers,
    /// Phones and tablets.
    Phones,
    /// Printers.
    Printers,
    /// Everything else that is online.
    Devices,
    /// Hosts nothing has identified.
    Unidentified,
}

impl Group {
    /// The group `node` is listed in.
    #[must_use]
    pub fn of(node: &Node) -> Self {
        match (node.kind, node.classification.device) {
            (NodeKind::Switch | NodeKind::AccessPoint, _)
            | (_, DeviceClass::Router | DeviceClass::Switch | DeviceClass::AccessPoint) => {
                Self::Equipment
            }
            (_, DeviceClass::Server | DeviceClass::Nas) => Self::Servers,
            (_, DeviceClass::LocalHost | DeviceClass::Desktop | DeviceClass::Laptop) => {
                Self::Computers
            }
            (_, DeviceClass::Phone) => Self::Phones,
            (_, DeviceClass::Printer) => Self::Printers,
            (_, DeviceClass::Iot) => Self::Devices,
            (_, DeviceClass::Unknown) => Self::Unidentified,
        }
    }

    /// Its title.
    #[must_use]
    pub const fn title(self) -> &'static str {
        match self {
            Self::Equipment => "Network equipment",
            Self::Servers => "Servers and storage",
            Self::Computers => "Computers",
            Self::Phones => "Phones and tablets",
            Self::Printers => "Printers",
            Self::Devices => "Connected devices",
            Self::Unidentified => "Not identified",
        }
    }
}

/// How a node is drawn where it stands.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Form {
    /// A card: its badge, its name and what is known of it.
    Card,
    /// A line: a small badge and its name.
    Chip,
}

/// Where a node stands on the page.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Place {
    /// Its rectangle.
    pub rect: Rect,
    /// How it is drawn there.
    pub form: Form,
}

/// What a title says.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Title {
    /// A group of this many hosts.
    Group(Group, usize),
    /// The networks reached through this router.
    Through(NodeId),
    /// Nodes on no link the map holds.
    Elsewhere,
}

/// A title and the line it stands on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Heading {
    /// The line.
    pub rect: Rect,
    /// What it says.
    pub title: Title,
}

/// A plate that holds part of the network.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Panel {
    /// Its rectangle.
    pub rect: Rect,
    /// Where its header ends, when hosts stand below one.
    pub rule: Option<i32>,
}

/// A line joining two parts of the page, bending only at right angles.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Line {
    /// Its ends and corners, in order.
    pub points: Vec<Point>,
    /// The node it leads to, whose colour it wears.
    pub to: NodeId,
    /// Whether it carries traffic off the link.
    pub heavy: bool,
}

/// A page: where every node, panel, title and line stands on it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Layout {
    /// The page's size.
    pub size: (u32, u32),
    /// The panels, none overlapping another.
    pub panels: Vec<Panel>,
    /// The titles.
    pub headings: Vec<Heading>,
    /// The lines, which cards are drawn over.
    pub lines: Vec<Line>,
    /// Each node's place, at the slot its id names; none for a service.
    places: Vec<Option<Place>>,
}

impl Layout {
    /// Where node `id` stands, or `None` for a service.
    #[must_use]
    pub fn place(&self, id: NodeId) -> Option<Place> {
        self.places.get(slot(id)).copied().flatten()
    }

    /// Every node that has a place, and its place.
    pub fn places(&self) -> impl Iterator<Item = (NodeId, Place)> + '_ {
        (0u32..)
            .zip(&self.places)
            .filter_map(|(id, place)| Some((NodeId(id), (*place)?)))
    }

    fn put(&mut self, id: NodeId, rect: Rect, form: Form) {
        if let Some(place) = self.places.get_mut(slot(id)) {
            *place = Some(Place { rect, form });
        }
    }

    fn card(&mut self, id: NodeId, at: Point) {
        self.put(
            id,
            Rect::new(at.x, at.y, CARD_WIDTH, CARD_HEIGHT),
            Form::Card,
        );
    }

    fn join(&mut self, points: Vec<Point>, to: NodeId, heavy: bool) {
        self.lines.push(Line { points, to, heavy });
    }
}

/// What one link's panel holds, and what lies past its routers.
#[derive(Clone, Debug, Default)]
struct Link {
    interface: Option<NodeId>,
    networks: Vec<NodeId>,
    /// Routers, then the gateways.
    routers: Vec<NodeId>,
    groups: Vec<(Group, Vec<NodeId>)>,
    /// What lies past the routers, in their order.
    outside: Vec<Outside>,
    /// How many of the routers, the last of them, are gateways that lead
    /// beyond the map's networks.
    gateways: usize,
}

/// One thing past a router: the networks routed through it, or everything
/// beyond the default gateway.
#[derive(Clone, Debug)]
struct Outside {
    /// The router's place in its link's list.
    router: usize,
    holds: Holds,
}

#[derive(Clone, Debug)]
enum Holds {
    Networks(Vec<NodeId>),
    Beyond(NodeId),
}

impl Outside {
    /// How many cells it fills.
    fn cells(&self) -> usize {
        match &self.holds {
            Holds::Networks(networks) => networks.len().div_ceil(CHIPS_A_CELL),
            Holds::Beyond(_) => 1,
        }
    }

    /// How tall it stands `span` columns wide.
    fn height(&self, span: usize) -> i32 {
        match self.holds {
            Holds::Networks(_) => TITLE + 2 * INSET + rows_height(self.cells(), span),
            Holds::Beyond(_) => rows_height(1, 1),
        }
    }
}

/// How the parts of one link stack, at some width.
struct Stack {
    /// What stands over the panel.
    head: i32,
    /// The room its lines have between the two.
    channel: i32,
    /// The header's cells.
    header: i32,
    /// The hosts.
    body: i32,
}

impl Stack {
    fn panel(&self) -> i32 {
        let body = if self.body == 0 {
            0
        } else {
            HEADER_GAP + self.body
        };
        2 * PADDING + self.header + body
    }

    fn height(&self) -> i32 {
        self.head + self.channel + self.panel()
    }
}

/// The map sorted into links, ready to be laid out at any width.
#[derive(Clone, Debug, Default)]
pub struct Arrangement {
    nodes: usize,
    local: Option<NodeId>,
    links: Vec<Link>,
    /// Where everything beyond the default gateway stands: its link, and
    /// itself.
    beyond: Option<(usize, NodeId)>,
    elsewhere: Vec<NodeId>,
}

impl Arrangement {
    /// Sort `map` into its links.
    #[must_use]
    pub fn of(map: &Map) -> Self {
        let Relations {
            attached,
            behind,
            leading,
        } = Relations::of(map);
        let mut sorted = Self {
            nodes: map.nodes().len(),
            ..Self::default()
        };
        let mut links: BTreeMap<InterfaceName, Link> = BTreeMap::new();
        let mut networks_behind: BTreeMap<NodeId, Vec<NodeId>> = BTreeMap::new();
        let mut beyond = None;

        let mut nodes: Vec<&Node> = map.nodes().iter().collect();
        nodes.sort_unstable_by(|a, b| a.key.cmp(&b.key));
        for node in nodes {
            let link = node.key.link().map(|iface| links.entry(iface).or_default());
            match (node.kind, link) {
                (NodeKind::Service, _) => {}
                (NodeKind::LocalHost, _) => sorted.local = Some(node.id),
                (NodeKind::Beyond, _) => beyond = Some(node.id),
                (NodeKind::Interface, Some(link)) => link.interface = Some(node.id),
                (NodeKind::Subnet, Some(link)) => match behind.get(&node.id) {
                    Some(&router) if !attached.contains(&node.id) => {
                        networks_behind.entry(router).or_default().push(node.id);
                    }
                    _ => link.networks.push(node.id),
                },
                (NodeKind::Router | NodeKind::Gateway, Some(link)) => link.routers.push(node.id),
                (_, Some(link)) => {
                    let group = Group::of(node);
                    let at = link.groups.partition_point(|(held, _)| *held < group);
                    match link.groups.get_mut(at) {
                        Some((held, members)) if *held == group => members.push(node.id),
                        _ => link.groups.insert(at, (group, Vec::from([node.id]))),
                    }
                }
                (_, None) => sorted.elsewhere.push(node.id),
            }
        }

        for (index, mut link) in links.into_values().enumerate() {
            // Stable, so each half keeps its order.
            link.routers.sort_by_key(|router| leading.contains(router));
            link.gateways = link
                .routers
                .iter()
                .filter(|router| leading.contains(router))
                .count();
            for (router, id) in link.routers.iter().enumerate() {
                if let Some(networks) = networks_behind.remove(id) {
                    link.outside.push(Outside {
                        router,
                        holds: Holds::Networks(networks),
                    });
                }
            }
            if let Some(beyond) = beyond.take_if(|_| link.gateways > 0) {
                link.outside.push(Outside {
                    router: link.routers.len() - 1,
                    holds: Holds::Beyond(beyond),
                });
                sorted.beyond = Some((index, beyond));
            }
            sorted.links.push(link);
        }
        sorted.elsewhere.extend(beyond);
        sorted
            .elsewhere
            .extend(networks_behind.into_values().flatten());
        sorted
    }

    /// The most columns that show whole across `width`, never fewer than the
    /// page needs.
    #[must_use]
    pub fn columns_across(&self, width: u32) -> usize {
        let inside = to_i32(width) - 2 * (MARGIN + PADDING) + GAP;
        usize::try_from(inside / CELL_WIDTH)
            .unwrap_or(0)
            .max(self.least_columns())
    }

    /// The columns at which the most of the page's own size fits `width` by
    /// `height`: the fewest of those that do as well.
    #[must_use]
    pub fn columns_within(&self, width: u32, height: u32) -> usize {
        let least = self.least_columns();
        let most = self.most_columns().clamp(least, MOST_COLUMNS.max(least));
        let shown = |columns: usize| {
            let (wide, tall) = self.size(columns);
            let part =
                |room: u32, whole: u32| u64::from(room) * 1_000_000 / u64::from(whole.max(1));
            part(width, wide).min(part(height, tall))
        };
        (least..=most)
            .rev()
            .max_by_key(|&columns| shown(columns))
            .unwrap_or(least)
    }

    /// The page's size, `columns` wide.
    #[must_use]
    pub fn size(&self, columns: usize) -> (u32, u32) {
        let columns = columns.max(self.least_columns());
        let links: i32 = (0..self.links.len())
            .map(|index| self.stack(index, columns).height() + LINK_GAP)
            .sum();
        let alone = if self.links.is_empty() && self.local.is_some() {
            HEIGHT + LINK_GAP
        } else {
            0
        };
        let elsewhere = if self.elsewhere.is_empty() {
            0
        } else {
            elsewhere_height(self.elsewhere.len(), columns) + LINK_GAP
        };
        let inside = links + alone + elsewhere;
        if inside == 0 {
            return (0, 0);
        }
        let height = 2 * MARGIN + inside - LINK_GAP;
        (
            u32::try_from(page_width(columns)).unwrap_or(0),
            u32::try_from(height).unwrap_or(0),
        )
    }

    /// Lay the page out `columns` wide, or as wide as it needs to be.
    #[must_use]
    pub fn lay(&self, columns: usize) -> Layout {
        let columns = columns.max(self.least_columns());
        let mut layout = Layout {
            size: self.size(columns),
            places: alloc::vec![None; self.nodes],
            ..Layout::default()
        };
        let mut top = MARGIN;
        for index in 0..self.links.len() {
            let stack = self.stack(index, columns);
            self.lay_link(&mut layout, index, (columns, top), &stack);
            top += stack.height() + LINK_GAP;
        }
        if self.links.is_empty() {
            if let Some(local) = self.local {
                layout.card(local, Point::new(column_left(0), top));
                top += HEIGHT + LINK_GAP;
            }
        }
        if !self.elsewhere.is_empty() {
            lay_elsewhere(&mut layout, &self.elsewhere, columns, top);
        }
        layout
    }

    /// The columns the widest header or head needs.
    fn least_columns(&self) -> usize {
        self.links
            .iter()
            .enumerate()
            .map(|(index, link)| {
                let header = 1 + link.routers.len();
                let head = usize::from(index == 0) + link.outside.len();
                header.max(head)
            })
            .max()
            .unwrap_or(0)
            .max(LEAST_COLUMNS)
    }

    /// The columns past which no more hosts stand side by side.
    fn most_columns(&self) -> usize {
        self.links
            .iter()
            .map(|link| link.groups.iter().map(|(_, members)| members.len()).sum())
            .chain([self.elsewhere.len()])
            .max()
            .unwrap_or(0)
    }

    fn stack(&self, index: usize, columns: usize) -> Stack {
        let link = &self.links[index];
        let machine = index == 0 && self.local.is_some();
        let head = link
            .outside
            .iter()
            .zip(link.spans(columns, index))
            .map(|(outside, span)| outside.height(span))
            .chain(machine.then(|| rows_height(1, 1)))
            .max()
            .unwrap_or(0);
        let lanes = link.outside.len() + usize::from(link.gateways > 0);
        let channel = if head > 0 || lanes > 0 {
            CHANNEL + LANE * count(lanes)
        } else {
            0
        };
        Stack {
            head,
            channel,
            header: rows_height(link.header_cells(columns), columns),
            body: link.pack(columns, |_, _, _| {}),
        }
    }

    fn lay_link(
        &self,
        layout: &mut Layout,
        index: usize,
        (columns, top): (usize, i32),
        stack: &Stack,
    ) {
        let link = &self.links[index];
        let panel_top = top + stack.head + stack.channel;
        let header_top = panel_top + PADDING;
        let body_top = header_top + stack.header + HEADER_GAP;
        layout.panels.push(Panel {
            rect: rect(
                MARGIN,
                panel_top,
                page_width(columns) - 2 * MARGIN,
                stack.panel(),
            ),
            rule: (stack.body > 0).then_some(body_top - HEADER_GAP / 2),
        });
        link.lay_header(layout, columns, header_top);
        link.pack(columns, |(group, members), column, down| {
            lay_group(
                layout,
                (Title::Group(*group, members.len()), members),
                (column, columns),
                body_top + down,
            );
        });
        if index == 0 {
            if let Some(local) = self.local {
                let at = Point::new(column_left(0), top + stack.head - HEIGHT);
                layout.card(local, at);
            }
        }
        link.lay_outside(layout, (columns, index), top + stack.head, panel_top);
        self.join_interface(layout, index);
        self.join_beyond(layout, index, columns, panel_top);
    }

    /// The line from this machine to link `index`'s interface: straight down to
    /// the first, and down the page's leading margin to every other.
    fn join_interface(&self, layout: &mut Layout, index: usize) {
        let (Some(local), Some(interface)) = (self.local, self.links[index].interface) else {
            return;
        };
        let (Some(from), Some(to)) = (layout.place(local), layout.place(interface)) else {
            return;
        };
        let (from, to) = (from.rect, to.rect);
        let points = if index == 0 {
            Vec::from([
                Point::new(from.center().x, from.bottom()),
                Point::new(from.center().x, to.top()),
            ])
        } else {
            let lane = MARGIN / 2;
            Vec::from([
                Point::new(from.left(), from.center().y),
                Point::new(lane, from.center().y),
                Point::new(lane, to.center().y),
                Point::new(to.left(), to.center().y),
            ])
        };
        layout.join(points, interface, false);
    }

    /// The line that joins every gateway of link `index` but the one everything
    /// beyond them stands over: along the panel to that one, or up the page's
    /// trailing margin from another link.
    fn join_beyond(&self, layout: &mut Layout, index: usize, columns: usize, panel_top: i32) {
        let link = &self.links[index];
        let Some((home, beyond)) = self.beyond else {
            return;
        };
        let gateways = &link.routers[link.routers.len() - link.gateways..];
        let mut tops = gateways
            .iter()
            .filter_map(|id| layout.place(*id))
            .map(|place| Point::new(place.rect.center().x, place.rect.top()))
            .collect::<Vec<_>>();
        let bus = panel_top - CHANNEL / 2;
        if index == home {
            let Some(last) = tops.pop() else {
                return;
            };
            for from in tops {
                let points = Vec::from([from, Point::new(from.x, bus), Point::new(last.x, bus)]);
                layout.join(points, beyond, true);
            }
            return;
        }
        let Some(to) = layout.place(beyond).map(|place| place.rect) else {
            return;
        };
        let lane = page_width(columns) - MARGIN / 2;
        for from in tops {
            let points = Vec::from([
                from,
                Point::new(from.x, bus),
                Point::new(lane, bus),
                Point::new(lane, to.center().y),
                Point::new(to.right(), to.center().y),
            ]);
            layout.join(points, beyond, true);
        }
    }
}

impl Link {
    /// How many columns each thing past the routers stands across, over a
    /// page `columns` wide: one each, and the rest to whichever is tallest.
    fn spans(&self, columns: usize, index: usize) -> Vec<usize> {
        let mut spans = alloc::vec![1; self.outside.len()];
        let taken = usize::from(index == 0) + spans.len();
        for _ in taken..columns {
            let tallest = self
                .outside
                .iter()
                .zip(&mut spans)
                .map(|(outside, span)| (outside.cells().div_ceil(*span), span))
                .max_by_key(|(rows, _)| *rows);
            match tallest {
                Some((rows, span)) if rows > 1 => *span += 1,
                _ => break,
            }
        }
        spans
    }

    /// How many cells the header fills: the interface, the routers at the far
    /// end of its first row, and the networks in what is left.
    fn header_cells(&self, columns: usize) -> usize {
        let networks = self.networks.len().div_ceil(CHIPS_A_CELL);
        let beside = columns.saturating_sub(1 + self.routers.len());
        columns + networks.saturating_sub(beside)
    }

    fn lay_header(&self, layout: &mut Layout, columns: usize, top: i32) {
        let routers_from = columns.saturating_sub(self.routers.len());
        let middle = top + HEIGHT / 2;
        if let (Some(interface), Some(&last)) = (self.interface, self.routers.last()) {
            // Behind the networks between them, which are drawn over it.
            layout.join(
                Vec::from([
                    Point::new(column_left(0) + WIDTH, middle),
                    Point::new(column_left(columns - 1), middle),
                ]),
                last,
                self.gateways > 0,
            );
            layout.card(interface, Point::new(column_left(0), top));
        } else if let Some(interface) = self.interface {
            layout.card(interface, Point::new(column_left(0), top));
        }
        for (column, router) in (routers_from..).zip(&self.routers) {
            layout.card(*router, Point::new(column_left(column), top));
        }
        let free = (1..routers_from)
            .map(|column| (column, 0))
            .chain((1..).flat_map(|row| (0..columns).map(move |column| (column, row))));
        for (networks, (column, row)) in self.networks.chunks(CHIPS_A_CELL).zip(free) {
            let at = Point::new(column_left(column), top + row * CELL_HEIGHT);
            lay_chips(layout, networks, at, CARD_WIDTH);
        }
    }

    /// What lies past the routers, standing on `foot` over the panel at
    /// `panel_top`, each joined to its router.
    fn lay_outside(
        &self,
        layout: &mut Layout,
        (columns, index): (usize, usize),
        foot: i32,
        panel_top: i32,
    ) {
        let spans = self.spans(columns, index);
        let mut column = columns - spans.iter().sum::<usize>();
        for (lane, (outside, span)) in self.outside.iter().zip(spans).enumerate() {
            let height = outside.height(span);
            let at = Point::new(column_left(column), foot - height);
            let bounds = rect(at.x, at.y, count(span) * CELL_WIDTH - GAP, height);
            let router = self.routers[outside.router];
            let (to, heavy) = match &outside.holds {
                Holds::Beyond(beyond) => {
                    layout.card(*beyond, at);
                    (*beyond, true)
                }
                Holds::Networks(networks) => {
                    lay_networks(layout, router, networks, (bounds, span));
                    (networks[0], true)
                }
            };
            column += span;
            let Some(from) = layout.place(router).map(|place| place.rect) else {
                continue;
            };
            // The nearest straight way up, the leftmost router turning
            // lowest, so no two of these lines cross.
            let from = Point::new(from.center().x, from.top());
            let onto = from
                .x
                .clamp(bounds.left() + CORNER, bounds.right() - CORNER);
            let turn = panel_top - CHANNEL / 2 - LANE * (count(lane) + 1);
            let points = if onto == from.x {
                Vec::from([from, Point::new(onto, foot)])
            } else {
                Vec::from([
                    from,
                    Point::new(from.x, turn),
                    Point::new(onto, turn),
                    Point::new(onto, foot),
                ])
            };
            layout.join(points, to, heavy);
        }
    }

    /// Pack the groups into bands `columns` wide, handing `place` each with
    /// the column and the distance down it starts at, and answer how tall
    /// they stand: a group that fits beside the last one joins its band.
    fn pack(
        &self,
        columns: usize,
        mut place: impl FnMut(&(Group, Vec<NodeId>), usize, i32),
    ) -> i32 {
        let mut top = 0;
        let mut foot = 0;
        let mut used = columns;
        for group in &self.groups {
            let members = group.1.len();
            let span = members.min(columns);
            if used + span > columns {
                top = if foot == 0 { 0 } else { foot + BAND_GAP };
                used = 0;
            }
            place(group, used, top);
            foot = top + TITLE + rows_height(members, columns);
            used += span;
        }
        foot
    }
}

/// How a map's edges relate its networks and routers.
#[derive(Default)]
struct Relations {
    /// Networks an interface is on.
    attached: BTreeSet<NodeId>,
    /// The router each routed network is reached through, the first by key.
    behind: BTreeMap<NodeId, NodeId>,
    /// Gateways that lead beyond the map's networks.
    leading: BTreeSet<NodeId>,
}

impl Relations {
    fn of(map: &Map) -> Self {
        let mut relations = Self::default();
        let key = |id: NodeId| map.node(id).map(|node| &node.key);
        for edge in map.edges() {
            let (Some(from), Some(to)) = (map.node(edge.from), map.node(edge.to)) else {
                continue;
            };
            match (edge.kind, to.kind) {
                (EdgeKind::OnLink, NodeKind::Subnet) => {
                    relations.attached.insert(to.id);
                }
                (EdgeKind::Routes, NodeKind::Subnet) => {
                    let router = relations.behind.entry(to.id).or_insert(from.id);
                    if key(from.id) < key(*router) {
                        *router = from.id;
                    }
                }
                (EdgeKind::Default, NodeKind::Beyond)
                    if matches!(from.key, NodeKey::Gateway { .. }) =>
                {
                    relations.leading.insert(from.id);
                }
                _ => {}
            }
        }
        relations
    }
}

/// A titled group: its title, then its cards in rows from `column` on.
fn lay_group(
    layout: &mut Layout,
    (title, members): (Title, &[NodeId]),
    (column, columns): (usize, usize),
    top: i32,
) {
    let span = members.len().min(columns);
    layout.headings.push(Heading {
        rect: rect(
            column_left(column),
            top,
            count(span) * CELL_WIDTH - GAP,
            TITLE,
        ),
        title,
    });
    for (row, cards) in (0..).zip(members.chunks(columns)) {
        for (along, member) in (column..).zip(cards) {
            layout.card(
                *member,
                Point::new(column_left(along), top + TITLE + row * CELL_HEIGHT),
            );
        }
    }
}

/// The networks routed through `router`, in a panel of their own.
fn lay_networks(
    layout: &mut Layout,
    router: NodeId,
    networks: &[NodeId],
    (bounds, span): (Rect, usize),
) {
    layout.panels.push(Panel {
        rect: bounds,
        rule: None,
    });
    let inner = CARD_WIDTH - 2 * INSET.unsigned_abs();
    let left = bounds.left() + INSET;
    let top = bounds.top() + INSET;
    layout.headings.push(Heading {
        rect: Rect::new(
            left,
            top,
            bounds.width.saturating_sub(2 * INSET.unsigned_abs()),
            TITLE_HEIGHT,
        ),
        title: Title::Through(router),
    });
    let cells = (0..).flat_map(|row| (0..count(span)).map(move |column| (column, row)));
    for (chips, (column, row)) in networks.chunks(CHIPS_A_CELL).zip(cells) {
        let at = Point::new(left + column * CELL_WIDTH, top + TITLE + row * CELL_HEIGHT);
        lay_chips(layout, chips, at, inner);
    }
}

/// The networks of one cell at `at`, centred in its height.
fn lay_chips(layout: &mut Layout, networks: &[NodeId], at: Point, width: u32) {
    let pitch = CHIP_HEIGHT.cast_signed();
    let spare = count(CHIPS_A_CELL - networks.len()) * pitch / 2;
    for (place, network) in (0..).zip(networks) {
        let top = at.y + spare + place * pitch;
        layout.put(
            *network,
            Rect::new(at.x, top, width, CHIP_HEIGHT),
            Form::Chip,
        );
    }
}

/// The panel of nodes on no link.
fn lay_elsewhere(layout: &mut Layout, nodes: &[NodeId], columns: usize, top: i32) {
    layout.panels.push(Panel {
        rect: rect(
            MARGIN,
            top,
            page_width(columns) - 2 * MARGIN,
            elsewhere_height(nodes.len(), columns),
        ),
        rule: None,
    });
    lay_group(
        layout,
        (Title::Elsewhere, nodes),
        (0, columns),
        top + PADDING,
    );
}

fn elsewhere_height(nodes: usize, columns: usize) -> i32 {
    2 * PADDING + TITLE + rows_height(nodes, columns)
}

/// How tall `cells` cells stand in rows of `columns`.
fn rows_height(cells: usize, columns: usize) -> i32 {
    count(cells.div_ceil(columns.max(1))) * CELL_HEIGHT - GAP
}

/// The leading edge of a panel's column.
fn column_left(column: usize) -> i32 {
    MARGIN + PADDING + count(column) * CELL_WIDTH
}

fn page_width(columns: usize) -> i32 {
    2 * (MARGIN + PADDING) + count(columns) * CELL_WIDTH - GAP
}

/// A count of nodes, which the map's own bound keeps far inside `i32`.
fn count(nodes: usize) -> i32 {
    i32::try_from(nodes).unwrap_or(i32::MAX)
}

fn rect(x: i32, y: i32, width: i32, height: i32) -> Rect {
    Rect::new(
        x,
        y,
        u32::try_from(width).unwrap_or(0),
        u32::try_from(height).unwrap_or(0),
    )
}

#[cfg(test)]
#[path = "layout_tests.rs"]
mod tests;
