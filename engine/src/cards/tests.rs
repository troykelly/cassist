use super::*;
use std::{io::Write, process::Command, process::Stdio};

fn part(kind: u16, value: &[u8]) -> Vec<u8> {
    let mut out = (4 + value.len() as u16).to_ne_bytes().to_vec();
    out.extend(kind.to_ne_bytes());
    out.extend(value);
    out.resize(out.len().next_multiple_of(4), 0);
    out
}

struct Is<'a> {
    index: u32,
    kind: &'a str,
    below: u32,
    above: u32,
    ups: u32,
}

const REAL: Is = Is {
    index: 3,
    kind: "",
    below: 0,
    above: 0,
    ups: 1,
};

fn a_link(is: &Is, is_on: bool) -> Vec<u8> {
    let mut out = vec![0, 0, 1, 0];
    out.extend(is.index.to_ne_bytes());
    out.extend(u32::from(is_on).to_ne_bytes());
    out.extend([0; 4]);
    out.extend(part(3, format!("card{}\0", is.index).as_bytes()));
    if !is.kind.is_empty() {
        out.extend(part(18, &part(1, format!("{}\0", is.kind).as_bytes())));
    }
    if is.below != 0 {
        out.extend(part(5, &is.below.to_ne_bytes()));
    }
    if is.above != 0 {
        out.extend(part(10, &is.above.to_ne_bytes()));
    }
    out.extend(part(47, &is.ups.to_ne_bytes()));
    out
}

fn bytes(address: &str) -> (u8, Vec<u8>) {
    match address.parse().unwrap() {
        IpAddr::V4(address) => (IPV4, address.octets().to_vec()),
        IpAddr::V6(address) => (IPV6, address.octets().to_vec()),
    }
}

fn an_address(index: u32, address: &str, length: u8, flags: u32) -> Vec<u8> {
    let (family, address) = bytes(address);
    let mut out = vec![family, length, flags as u8, 0];
    out.extend(index.to_ne_bytes());
    out.extend(part(1, &address));
    out.extend(part(8, &flags.to_ne_bytes()));
    out
}

fn a_route(index: u32, address: &str, length: u8) -> Vec<u8> {
    let (family, address) = bytes(address);
    let mut out = vec![family, length, 0, 0, 254, 2, 253, 1, 0, 0, 0, 0];
    out.extend(part(1, &address));
    out.extend(part(4, &index.to_ne_bytes()));
    out
}

/// A reader, and what the kernel would answer.
#[derive(Default)]
struct World {
    reader: Reader,
    links: Vec<Vec<u8>>,
    addresses: Vec<Vec<u8>>,
    routes: Vec<Vec<u8>>,
}

impl World {
    fn say(&mut self, kind: u16, flags: u16, body: &[u8]) -> io::Result<Next> {
        self.reader.take(&Message {
            kind,
            flags,
            question: self.reader.number,
            body,
        })
    }

    /// A change that nobody asked for. Its number can be that of the question by chance.
    fn change(&mut self, kind: u16, body: &[u8]) {
        assert!(matches!(self.say(kind, 0, body), Ok(Next::Nothing)));
    }

    fn answer(&mut self) -> io::Result<Vec<Card>> {
        self.reader.ask();
        for (kind, bodies) in [
            (NEW_LINK, self.links.clone()),
            (NEW_ADDRESS, self.addresses.clone()),
            (NEW_ROUTE, self.routes.clone()),
        ] {
            for body in bodies {
                self.say(kind, PART, &body)?;
            }
            if let Next::List(cards) = self.say(DONE, PART, &[0; 4])? {
                return Ok(cards);
            }
        }
        panic!("no list");
    }

    fn list(&mut self) -> Vec<Card> {
        self.answer().unwrap()
    }
}

fn home() -> World {
    World {
        links: vec![a_link(&REAL, true)],
        addresses: vec![
            an_address(3, "192.0.2.10", 24, 0x80),
            an_address(3, "fd00::10", 64, 0x80),
        ],
        routes: vec![a_route(3, "192.0.2.0", 24), a_route(3, "fd00::", 64)],
        ..World::default()
    }
}

#[test]
fn a_list_has_all_that_others_need() {
    let mut world = home();
    let cards = world.list();
    assert_eq!(cards.len(), 1);
    let card = &cards[0];
    assert_eq!((card.index, &*card.name, card.local), (3, "card3", true));
    let own = card.addresses[0];
    assert_eq!((own.address, own.length), ([192, 0, 2, 10].into(), 24));
    assert!(!own.temporary && !own.deprecated);
    assert_eq!(card.addresses.len(), 2);
    assert_eq!(card.networks.len(), 2);
    assert_eq!(card.networks[0].length, 24);
    assert_eq!(card_of(&cards, [192, 0, 2, 10].into()).unwrap().index, 3);
    assert_eq!(card_of(&cards, [192, 0, 2, 11].into()), None);
    // The same again is the same.
    assert_eq!(world.list(), cards);
}

#[test]
fn whatever_was_away_for_a_moment_gets_another_number() {
    let mut world = home();
    let first = world.list();
    let ups = |cards: &[Card]| {
        (
            cards[0].up,
            cards[0].addresses[0].up,
            cards[0].addresses[1].up,
        )
    };
    // The kernel repeats what is known, for example when an address gets more time.
    world.change(NEW_LINK, &a_link(&REAL, true));
    world.change(NEW_ADDRESS, &an_address(3, "192.0.2.10", 24, 0x80));
    assert!(!world.reader.is_old);

    world.change(DEL_ADDRESS, &an_address(3, "192.0.2.10", 24, 0x80));
    world.change(NEW_ADDRESS, &an_address(3, "192.0.2.10", 24, 0x80));
    assert!(world.reader.is_old);
    let second = world.list();
    assert_ne!(ups(&second).1, ups(&first).1);
    assert_eq!(
        (ups(&second).0, ups(&second).2),
        (ups(&first).0, ups(&first).2)
    );

    // The link came back: the kernel counts that. Or the card was off.
    world.links = vec![a_link(&Is { ups: 2, ..REAL }, true)];
    world.change(NEW_LINK, &world.links[0].clone());
    let third = world.list();
    assert_ne!(third[0].up, second[0].up);
    world.change(NEW_LINK, &a_link(&Is { ups: 2, ..REAL }, false));
    world.change(NEW_LINK, &a_link(&Is { ups: 2, ..REAL }, true));
    let fourth = world.list();
    assert_ne!(fourth[0].up, third[0].up);
    assert_eq!(fourth[0].addresses, second[0].addresses);

    // Its cable is out: news for the routes, but the card gets another number only once it is back.
    let mut out = a_link(&Is { ups: 2, ..REAL }, true);
    let flags = u32::from_ne_bytes(out[8..12].try_into().unwrap()) ^ 0x1_0000;
    out[8..12].copy_from_slice(&flags.to_ne_bytes());
    world.change(NEW_LINK, &out);
    assert!(world.reader.is_old);
    let usual = std::mem::replace(&mut world.links, vec![out]);
    assert_eq!(world.list()[0].up, fourth[0].up);
    world.links = usual;

    // Lost news can have been about anything.
    world.reader.lose();
    assert!(world.reader.is_old && !world.reader.is_asking());
    let fifth = world.list();
    assert_ne!(ups(&fifth).0, ups(&fourth).0);
    assert_ne!(ups(&fifth).1, ups(&fourth).1);
    assert_ne!(ups(&fifth).2, ups(&fourth).2);

    // Removed for good, and later back with the same number: not taken for the old one.
    let (links, addresses) = (world.links.split_off(0), world.addresses.split_off(0));
    world.change(DEL_LINK, &links[0]);
    assert_eq!(world.list(), []);
    (world.links, world.addresses) = (links, addresses);
    let sixth = world.list();
    for up in [ups(&fifth), ups(&fourth), ups(&first)] {
        assert_ne!(ups(&sixth).0, up.0);
        assert_ne!(ups(&sixth).1, up.1);
    }
}

#[test]
fn a_change_during_the_answer_is_not_lost() {
    let mut world = home();
    world.list();
    world.reader.ask();
    world.say(NEW_LINK, PART, &a_link(&REAL, true)).unwrap();
    world.change(DEL_ADDRESS, &an_address(3, "192.0.2.10", 24, 0x80));
    assert!(world.reader.is_old);
    // An answer that does not fit together is not used, and asked for again.
    world.list();
    world.reader.ask();
    world
        .say(NEW_LINK, PART | TORN, &a_link(&REAL, true))
        .unwrap();
    for _ in 0..3 {
        assert!(!matches!(world.say(DONE, PART, &[0; 4]), Ok(Next::List(_))));
    }
    assert!(world.reader.is_old && !world.reader.is_asking());
    // Nor is one to a question that was given up.
    world.reader.ask();
    let old = world.reader.number;
    world.reader.ask();
    let late = Message {
        kind: DONE,
        flags: PART,
        question: old,
        body: &[0; 4],
    };
    assert!(matches!(world.reader.take(&late), Ok(Next::Nothing)));
    assert_eq!(world.reader.asked, Some(GET_LINK));
}

#[test]
fn only_a_real_card_or_something_on_one_is_local() {
    let is = |index, kind, below, above| Is {
        index,
        kind,
        below,
        above,
        ups: 1,
    };
    let mut world = World {
        links: [
            is(1, "", 0, 10),
            is(2, "vlan", 1, 0),
            is(4, "bond", 0, 0),
            is(5, "", 0, 4),
            is(6, "vlan", 4, 0),
            is(7, "macvlan", 6, 0),
            is(10, "bridge", 0, 0),
            is(11, "dsa", 0, 0),
            is(12, "team", 0, 0),
            is(13, "", 0, 12),
            // From here on not.
            is(20, "bridge", 0, 0),
            is(21, "veth", 22, 20),
            is(23, "tun", 0, 20),
            is(24, "gretap", 0, 0),
            is(25, "vlan", 21, 0),
            is(26, "wireguard", 0, 0),
            is(27, "something new", 0, 0),
            is(28, "vlan", 0, 0),
            is(29, "vlan", 29, 0),
            is(30, "bridge", 0, 31),
            is(31, "bridge", 0, 30),
            is(32, "ipvlan", 1, 0),
            is(33, "vxlan", 1, 0),
            is(34, "geneve", 1, 0),
        ]
        .iter()
        .map(|is| a_link(is, true))
        .collect(),
        ..World::default()
    };
    let mut loopback = a_link(&is(40, "", 0, 0), true);
    loopback[2..4].copy_from_slice(&772_u16.to_ne_bytes());
    world.links.push(loopback);
    // On a real card by its number, but that is one in another namespace.
    let mut elsewhere = a_link(&is(41, "macvlan", 1, 0), true);
    elsewhere.extend(part(37, &[0; 4]));
    world.links.push(elsewhere);
    for card in world.list() {
        assert_eq!(card.local, card.index < 20, "{card:?}");
    }
}

#[test]
fn a_card_that_leads_elsewhere_is_not_at_home() {
    // Older kernels say so of the ports of a built-in switch.
    assert!(!is_special("DEVTYPE=dsa\nINTERFACE=lan1\n"));
    for kind in ["wwan", "l2tpeth", "bluetooth", "something new"] {
        let text = format!("DEVTYPE={kind}\nINTERFACE=net0\nIFINDEX=3\n");
        assert!(is_special(&text), "{text}");
    }
    for text in [
        "",
        "INTERFACE=eth0\nIFINDEX=3\n",
        "DEVTYPE=wlan\nINTERFACE=wlan0\n",
        "INTERFACE=DEVTYPE=wwan\n",
    ] {
        assert!(!is_special(text), "{text}");
    }
    for name in ["", ".", "..", "../lo", "lo/x", "no-such-card"] {
        assert!(!leads_elsewhere(name), "{name}");
    }
    let mut world = home();
    let first = world.list();
    // It is asked for once, and stays known until the card is another one.
    world.reader.elsewhere.insert(3, ("card3".to_owned(), true));
    let second = world.list();
    assert!(first[0].local && !second[0].local);
    assert_eq!(first[0].up, second[0].up);
    world.change(NEW_LINK, &a_link(&REAL, true));
    assert!(!world.reader.is_old);
}

#[test]
fn only_what_is_reached_without_a_router_is_a_network() {
    let mut world = home();
    let with = |kind, value: &[u8]| {
        let mut out = a_route(3, "198.51.100.0", 24);
        out.extend(part(kind, value));
        out
    };
    let set = |at: usize, value| {
        let mut out = a_route(3, "198.51.100.0", 24);
        out[at] = value;
        out
    };
    let mut default = a_route(3, "0.0.0.0", 0);
    default.drain(12..20);
    world.routes.extend([
        with(5, &[192, 0, 2, 1]),
        with(9, &[0; 8]),
        with(18, &[0; 8]),
        with(30, &[0; 4]),
        with(21, &[1, 0]),
        with(22, &[0; 8]),
        with(15, &1000_u32.to_ne_bytes()),
        set(4, 0),
        set(4, 253),
        set(4, 255),
        // Only for packets from one network, or of one type of service.
        set(2, 24),
        set(3, 0x10),
        // Its card has no link.
        set(8, 0x10),
        set(8, 0x01),
        set(7, 2),
        // Remembered for one far end.
        set(9, 2),
        default,
        a_route(3, "0.0.0.0", 0),
        // Half of all addresses, twice, in place of the default route.
        a_route(3, "0.0.0.0", 1),
        a_route(3, "128.0.0.0", 1),
        a_route(3, "2000::", 3),
        a_route(3, "224.0.0.0", 4),
        a_route(3, "fe80::", 64),
        a_route(3, "ff00::", 8),
        a_route(99, "198.51.100.0", 24),
        a_route(3, "192.0.2.0", 24),
    ]);
    let networks = &world.list()[0].networks;
    assert_eq!(networks.len(), 2, "{networks:?}");
}

#[test]
fn an_address_says_what_it_is_good_for() {
    let mut world = home();
    world.addresses = vec![
        an_address(3, "fd00::1", 64, 0x01),
        an_address(3, "fd00::2", 64, 0x20),
        an_address(3, "fd00::3", 64, 0x40),
        an_address(3, "fd00::4", 64, 0x08),
        an_address(3, "fe80::5", 64, 0x80),
        an_address(3, "192.0.2.6", 24, 0x01),
        an_address(9, "192.0.2.7", 24, 0),
    ];
    let cards = world.list();
    let own: Vec<_> = cards[0]
        .addresses
        .iter()
        .map(|own| (own.address.to_string(), own.temporary, own.deprecated))
        .collect();
    let want = |address: &str, temporary, deprecated| (address.to_owned(), temporary, deprecated);
    assert_eq!(
        own,
        [
            want("192.0.2.6", false, false),
            want("fd00::1", true, false),
            want("fd00::2", false, true),
            want("fe80::5", false, false),
        ]
    );
    // Once the kernel has checked it, it is one more.
    world.change(NEW_ADDRESS, &an_address(3, "fd00::3", 64, 0));
    assert!(world.reader.is_old);
}

#[test]
fn too_much_is_left_out_and_what_we_live_in_stays() {
    let mut world = home();
    for index in 100..300 {
        let is = Is {
            index,
            kind: "veth",
            ..REAL
        };
        world.links.push(a_link(&is, true));
    }
    let cards = world.list();
    assert_eq!(cards.len(), MOST_CARDS);
    assert!(cards[0].local && cards[0].index == 3);

    // Many that come and go for privacy, and many old ones. The lasting ones stay.
    let mut world = home();
    for last in 0..2 * MOST_ADDRESSES {
        let flags = if last % 2 == 0 { 0x01 } else { 0x20 };
        let address = an_address(3, &format!("fd00::1:{last:x}"), 64, flags);
        world.addresses.insert(0, address);
    }
    for third in 0..2 * MOST_NETWORKS {
        world
            .routes
            .insert(0, a_route(3, &format!("10.0.{third}.0"), 24));
    }
    let cards = world.list();
    assert_eq!(cards[0].addresses.len(), MOST_ADDRESSES);
    assert_eq!(cards[0].networks.len(), MOST_NETWORKS);
    for ours in ["192.0.2.10", "fd00::10"] {
        let ours = ours.parse().unwrap();
        assert!(card_of(&cards, ours).is_some());
        assert!(cards[0].networks.iter().any(|network| network.has(ours)));
    }
}

#[test]
fn a_network_has_only_its_own_addresses() {
    for (network, length, address, has) in [
        ("192.0.2.0", 24, "192.0.2.255", true),
        ("192.0.2.0", 24, "192.0.3.0", false),
        ("192.0.2.4", 32, "192.0.2.4", true),
        ("192.0.2.4", 32, "192.0.2.5", false),
        ("0.0.0.0", 0, "203.0.113.1", true),
        ("fd00::", 64, "fd00::1", true),
        ("fd00::", 64, "fd00:0:0:1::1", false),
        ("::", 0, "fd00::1", true),
        ("0.0.0.0", 0, "::1", false),
    ] {
        let address: IpAddr = address.parse().unwrap();
        let network = network.parse().unwrap();
        let network = Network {
            address: network,
            length,
        };
        assert_eq!(network.has(address), has, "{network:?} {address}");
    }
}

#[test]
fn a_route_that_takes_the_place_of_another_is_news() {
    let mut world = home();
    world.list();
    // The default route goes last of all, so it takes nothing away.
    world.change(NEW_ROUTE, &a_route(3, "0.0.0.0", 0));
    assert!(!world.reader.is_old);
    let mut over_a_router = a_route(3, "0.0.0.0", 0);
    over_a_router.extend(part(5, &[192, 0, 2, 1]));
    // Nor does one over a router. But it can have taken the place of another.
    world.change(NEW_ROUTE, &over_a_router);
    assert!(!world.reader.is_old);
    world.say(NEW_ROUTE, 0x100, &over_a_router).unwrap();
    assert!(world.reader.is_old);
    for kind in [NEW_ROUTE, DEL_ROUTE] {
        world.list();
        assert!(!world.reader.is_old);
        world.change(kind, &a_route(3, "198.51.100.0", 24));
        assert!(world.reader.is_old);
    }
}

#[test]
fn a_part_of_a_network_that_leads_elsewhere_is_not_in_it() {
    let over_a_router = |address, length| {
        let mut out = a_route(3, address, length);
        out.extend(part(5, &[192, 0, 2, 1]));
        out
    };
    let with_metric = |index, address, length, metric: u32| {
        let mut out = a_route(index, address, length);
        out.extend(part(6, &metric.to_ne_bytes()));
        out
    };
    let mut blackhole = a_route(1, "10.9.0.0", 24);
    blackhole[7] = 6;
    let mut partial = with_metric(4, "203.0.113.128", 25, 200);
    partial[3] = 0x10;
    let mut no_link = a_route(4, "10.4.1.0", 24);
    no_link[8] = 0x10;
    let mut world = home();
    let cards = [(4, "veth"), (5, "")].map(|(index, kind)| {
        let is = Is {
            index,
            kind,
            ..REAL
        };
        a_link(&is, true)
    });
    world.links.extend(cards);
    world.routes = vec![
        a_route(3, "10.0.0.0", 8),
        // To containers, over a router, nowhere. And to another card at home.
        a_route(4, "10.7.0.0", 24),
        over_a_router("10.8.0.0", 16),
        blackhole,
        a_route(5, "10.6.0.0", 24),
        // The same network twice: the lower number wins.
        with_metric(3, "192.0.2.0", 24, 100),
        with_metric(4, "192.0.2.0", 24, 50),
        with_metric(3, "198.51.100.0", 24, 100),
        with_metric(4, "198.51.100.0", 24, 200),
        // Only for some packets, but for those it goes first.
        with_metric(3, "203.0.113.128", 25, 100),
        partial,
        // On a card without a link, and all the same the way that packets take.
        a_route(3, "10.4.0.0", 16),
        no_link,
        // Nobody knows which of two equal ones it is.
        with_metric(3, "203.0.113.0", 24, 100),
        with_metric(4, "203.0.113.0", 24, 100),
        // A wider one takes nothing away.
        over_a_router("172.16.0.0", 12),
        a_route(3, "172.20.1.0", 24),
        a_route(3, "0.0.0.0", 0),
    ];
    let cards = world.list();
    let is_in = |address: &str| cards[0].network_of(address.parse().unwrap()).is_some();
    for address in [
        "10.1.2.3",
        "10.6.0.9",
        "10.7.1.1",
        "198.51.100.9",
        "172.20.1.4",
    ] {
        assert!(is_in(address), "{address}");
    }
    for address in [
        "10.7.0.9",
        "10.8.200.1",
        "10.9.0.1",
        "203.0.113.9",
        "203.0.113.200",
        "10.4.1.7",
        "192.0.2.77",
        "172.20.2.1",
    ] {
        assert!(!is_in(address), "{address}");
    }

    // Another table, which a rule can ask first: a part, all, and more than all of a network. But
    // not if it only says "go on", nor its default route, nor if it is another card at home.
    let aside = |index: u32, address: &str, length, kind| {
        let mut out = a_route(index, address, length);
        out[7] = kind;
        out.extend(part(15, &52_u32.to_ne_bytes()));
        out
    };
    let in_table = |index: u32, address: &str, length, table| {
        let mut out = a_route(index, address, length);
        out[4] = table;
        out
    };
    let before = world.routes.clone();
    for (route, inside, outside) in [
        (aside(4, "10.5.0.0", 16, 1), Some("10.4.0.1"), "10.5.0.9"),
        (aside(4, "172.20.1.0", 24, 1), None, "172.20.1.4"),
        (aside(4, "172.16.0.0", 12, 1), None, "172.20.1.4"),
    ] {
        world.routes.push(route);
        let cards = world.list();
        let is_in = |address: &str| cards[0].network_of(address.parse().unwrap()).is_some();
        assert!(!is_in(outside), "{outside}");
        assert!(inside.is_none_or(is_in));
        world.routes = before.clone();
    }
    world.routes.extend([
        aside(3, "10.0.0.0", 8, 9),
        aside(4, "0.0.0.0", 0, 1),
        aside(5, "10.0.0.0", 8, 1),
        // Asked after the usual table, or our own addresses.
        in_table(4, "10.0.0.0", 8, 253),
        in_table(4, "10.0.0.0", 8, 255),
        aside(3, "203.0.113.0", 24, 1),
    ]);
    let cards = world.list();
    assert!(cards[0].network_of([10, 1, 2, 3].into()).is_some());
    assert!(cards[0].network_of([203, 0, 113, 3].into()).is_none());
    world.routes = before;

    // More than can be kept: then the whole network counts no longer.
    let some = (0..=MOST_NETWORKS).map(over_a_router_at);
    world.routes.extend(some);
    let cards = world.list();
    assert!(cards[0].elsewhere.len() <= MOST_NETWORKS);
    assert!(cards[0].network_of([10, 1, 2, 3].into()).is_none());
    assert!(cards[0].network_of([198, 51, 100, 9].into()).is_some());

    // The same if what does not fit is wider than the network.
    let mut wide = home();
    wide.routes = vec![a_route(3, "10.0.0.0", 9), a_route(3, "192.0.2.0", 24)];
    wide.routes.extend((0..MOST_NETWORKS).map(over_a_router_at));
    for route in &mut wide.routes[2..] {
        // Below 10.128.0.0, so that they stand before the wide one.
        route[17] = 100;
    }
    wide.routes.push(aside(4, "192.0.0.0", 16, 1));
    let cards = wide.list();
    assert_eq!(cards[0].elsewhere.len(), MOST_NETWORKS);
    assert!(cards[0].network_of([192, 0, 2, 9].into()).is_none());

    // A router of the Internet is no home.
    world.routes = vec![a_route(3, "10.0.0.0", 24); MOST_ROUTES + 1];
    assert!(world.answer().is_err());
}

fn over_a_router_at(third: usize) -> Vec<u8> {
    let mut out = a_route(3, &format!("10.200.{third}.0"), 24);
    out.extend(part(5, &[192, 0, 2, 1]));
    out
}

#[tokio::test]
async fn an_old_list_does_not_stay_for_ever() {
    let (tell, cards) = watch::channel(None);
    say(&tell, home().list());
    // It is told as old, but still counts for a moment.
    let mut old_since = None;
    take_back(&tell, &mut old_since);
    assert!(old_since.is_some() && cards.borrow().is_some());
    // Reading fails from now on.
    let fails = || Err(io::ErrorKind::PermissionDenied.into());
    let begin = Instant::now();
    let work = follow(&tell, fails(), fails);
    let gone = async {
        let mut cards = cards.clone();
        cards.wait_for(Option::is_none).await.unwrap();
    };
    tokio::select! {
        () = work => unreachable!(),
        gone = timeout(TRUST * 5, gone) => gone.unwrap(),
    }
    assert!(begin.elapsed() > TRUST);

    // The same if reading never fails, but no list is ever whole.
    say(&tell, home().list());
    let mut news = News::open().unwrap();
    news.old_since = Instant::now().checked_sub(TRUST * 2);
    news.reader.is_old = true;
    // So it waits before it asks, and no new list comes.
    news.is_lost = true;
    let _ = timeout(Duration::ZERO, news.follow(&tell)).await;
    assert!(cards.borrow().is_none());
}

#[test]
fn a_search_for_wifi_networks_is_no_change() {
    let mut world = home();
    let first = world.list();
    // Name and the part for Wi-Fi, but nothing of the link.
    let mut found = a_link(&REAL, true);
    found.truncate(16);
    found.extend(part(3, b"card3\0"));
    found.extend(part(11, &[0; 16]));
    world.change(NEW_LINK, &found);
    assert!(!world.reader.is_old);
    assert_eq!(world.list(), first);
}

#[test]
fn one_address_with_two_lengths_is_two() {
    let mut world = home();
    let other = an_address(3, "192.0.2.10", 16, 0x80);
    world.addresses.push(other.clone());
    let first = world.list();
    world.addresses.pop();
    world.change(DEL_ADDRESS, &other);
    assert!(world.reader.is_old);
    let second = world.list();
    let up = |cards: &[Card]| {
        let mut all = cards[0].addresses.iter();
        all.find(|own| own.length == 24).unwrap().up
    };
    assert_eq!(first[0].addresses.len(), second[0].addresses.len() + 1);
    assert_eq!(up(&first), up(&second));
}

#[test]
fn sleep_is_noticed_by_the_two_clocks() {
    let at = |seconds| Some(Duration::from_secs_f64(seconds));
    assert!(has_slept(at(5.0), at(6.0)));
    for (before, now) in [
        (at(5.0), at(5.05)),
        (at(5.0), at(5.0)),
        (at(5.0), at(4.0)),
        (at(5.0), None),
        (None, at(5.0)),
    ] {
        assert!(!has_slept(before, now), "{before:?} {now:?}");
    }
    assert!(asleep().is_some());
}

#[test]
fn wrong_messages_neither_panic_nor_go_on_for_ever() {
    let bodies = [
        a_link(
            &Is {
                kind: "vlan",
                ..REAL
            },
            true,
        ),
        an_address(3, "fd00::1", 64, 0),
        a_route(3, "192.0.2.0", 24),
    ];
    for body in &bodies {
        for length in 0..body.len() {
            let cut = &body[..length];
            let _ = (link(cut), own(cut), route(cut));
        }
        // Each byte once with the values that lengths go wrong with.
        for at in 0..body.len() {
            for value in [0, 1, 3, 4, 0x7f, 0xff] {
                let mut bad = body.clone();
                bad[at] = value;
                let _ = (link(&bad), own(&bad), route(&bad));
            }
        }
    }
    assert_eq!(parts(&[0; 64]).count(), 0);
    assert_eq!(parts(&[0xff; 64]).count(), 0);
    // A bridge tells of its ports in its own family.
    let mut port = a_link(&REAL, true);
    port[0] = 7;
    assert_eq!(link(&port), None);
    let mut world = home();
    world.reader.ask();
    assert!(world.say(ERROR, 0, &[0xff; 20]).is_err());
    // An answer that broke off is no list.
    world.reader.ask();
    assert!(world.say(DONE, PART, &(-90_i32).to_ne_bytes()).is_err());
}

fn ip_tool(lines: &str) {
    let mut child = Command::new("ip")
        .args(["-batch", "-"])
        .stdin(Stdio::piped())
        .spawn()
        .unwrap();
    let mut input = child.stdin.take().unwrap();
    input.write_all(lines.as_bytes()).unwrap();
    drop(input);
    assert!(child.wait().unwrap().success());
}

/// Waits until the list is as wanted.
async fn until(cards: &mut watch::Receiver<Cards>, is: impl Fn(&[Card]) -> bool) -> Arc<[Card]> {
    let wait = cards.wait_for(|cards| cards.as_deref().is_some_and(&is));
    let found = timeout(Duration::from_secs(8), wait).await;
    found.expect("no such list").unwrap().clone().unwrap()
}

fn named<'a>(cards: &'a [Card], name: &str) -> Option<&'a Card> {
    cards.iter().find(|card| card.name == name)
}

#[tokio::test]
async fn the_first_list_is_there_at_once() {
    let cards = watch(&tokio::runtime::Handle::current());
    let list = cards.borrow().clone().unwrap();
    let loopback = named(&list, "lo").unwrap();
    assert!(!loopback.local && loopback.index == 1);
}

#[tokio::test]
#[ignore = "needs a network namespace, and the right to change it"]
async fn the_kernel_tells_every_change() {
    let mut cards = watch(&tokio::runtime::Handle::current());
    let first = cards.borrow_and_update().clone().unwrap();
    // Made by bin/check-network-cards. So this never changes a computer itself.
    assert!(named(&first, "cards-here").is_some());
    assert_eq!(named(&first, "cards-a"), None);
    let own: IpAddr = [198, 51, 100, 1].into();
    ip_tool(
        "link add name cards-a type veth peer name cards-b\n\
         link set cards-b up\nlink set cards-a up\naddr add 198.51.100.1/24 dev cards-a\n",
    );
    let there = |cards: &[Card]| {
        card_of(cards, own).is_some_and(|card| !card.networks.is_empty() && card.up > 0)
    };
    until(&mut cards, there).await;
    // Let the addresses that IPv6 makes by itself come to rest.
    sleep(Duration::from_secs(3)).await;
    let before = cards.borrow_and_update().clone().unwrap();
    let card = card_of(&before, own).unwrap();
    assert_eq!((&*card.name, card.local), ("cards-a", false));
    let up = card_of(&before, own).unwrap().addresses[0].up;

    // Nothing happens, nothing is told.
    let quiet = timeout(Duration::from_millis(1500), cards.changed()).await;
    assert!(quiet.is_err(), "{:?}", cards.borrow());

    // As when the address moves to a new bridge: something else changes first, then the address
    // is gone for a moment (up to 35 ms were measured), then it is back. No list lacks it. One
    // program does all, so that starting others takes no time; a slow moment does not count.
    let mut fair = 0;
    for round in 0..20 {
        sleep(PAUSE).await;
        let mut child = Command::new("ip")
            .args(["-batch", "-"])
            .stdin(Stdio::piped())
            .spawn()
            .unwrap();
        let mut input = child.stdin.take().unwrap();
        let first = [("addr add 203.0.113.50/24 dev cards-a\n", 80), ("", 0)];
        let begin = Instant::now();
        for (line, wait) in [
            // Every other time the address itself is the first to change.
            first[round % 2],
            ("addr del 198.51.100.1/24 dev cards-a\n", 40),
            ("addr add 198.51.100.1/24 dev cards-a\n", 0),
        ] {
            input.write_all(line.as_bytes()).unwrap();
            sleep(Duration::from_millis(wait)).await;
        }
        drop(input);
        assert!(child.wait().unwrap().success());
        let is_fair = begin.elapsed() < Duration::from_millis(160);
        let told = timeout(Duration::from_secs(5), cards.changed()).await;
        told.unwrap().unwrap();
        let list = cards.borrow_and_update().clone().unwrap();
        if is_fair {
            fair += 1;
            assert!(card_of(&list, own).is_some(), "it looked gone");
        }
        if round % 2 == 0 {
            sleep(PAUSE).await;
            ip_tool("addr del 203.0.113.50/24 dev cards-a\n");
            sleep(PAUSE).await;
            cards.borrow_and_update();
        }
        if fair == 4 {
            break;
        }
    }
    assert_eq!(fair, 4, "this computer is too busy to tell");
    sleep(PAUSE * 2).await;
    let after = cards.borrow_and_update().clone().unwrap();
    let again = card_of(&after, own).unwrap();
    assert_ne!(again.addresses[0].up, up);
    assert_eq!(again.up, card.up);

    // Routes alone, one after another.
    let networks = |cards: &[Card]| {
        let mut all: Vec<_> = card_of(cards, own).map_or(vec![], |card| card.networks.clone());
        all.retain(|network| {
            !network.has(own) && network.address != IpAddr::from([0xfd01u16, 0, 0, 0, 0, 0, 0, 0])
        });
        all.len()
    };
    ip_tool("addr add fd01::1/64 dev cards-a nodad\n");
    ip_tool(
        "route add 10.8.0.0/24 dev cards-a\nroute add 10.7.0.0/24 dev cards-a\n\
         route add fd08::/64 dev cards-a\n",
    );
    until(&mut cards, |cards| networks(cards) == 3).await;
    ip_tool("route replace 10.8.0.0/24 via 198.51.100.7\n");
    until(&mut cards, |cards| networks(cards) == 2).await;
    ip_tool("route replace fd08::/64 via fd01::7\n");
    until(&mut cards, |cards| networks(cards) == 1).await;
    ip_tool("route replace blackhole 10.7.0.0/24\n");
    until(&mut cards, |cards| networks(cards) == 0).await;
    ip_tool("route add 10.6.0.0/24 dev cards-a\n");
    until(&mut cards, |cards| networks(cards) == 1).await;
    ip_tool("route del 10.6.0.0/24\n");
    until(&mut cards, |cards| networks(cards) == 0).await;

    let again = cards.borrow_and_update().clone().unwrap();
    let again = card_of(&again, own).unwrap();
    ip_tool("link set cards-b down\nlink set cards-b up\n");
    let old = again.up;
    until(&mut cards, |cards| {
        card_of(cards, own).is_some_and(|card| card.up != old)
    })
    .await;

    let index = again.index;
    ip_tool("link del cards-a\n");
    until(&mut cards, |cards| named(cards, "cards-a").is_none()).await;
    ip_tool(
        "link add name cards-a type veth peer name cards-b\n\
         link set cards-b up\nlink set cards-a up\naddr add 198.51.100.1/24 dev cards-a\n",
    );
    let back = until(&mut cards, there).await;
    assert_ne!(card_of(&back, own).unwrap().index, index);

    // More than is taken at once, and then nothing new comes. The rest is taken all the same.
    let mut news = News::open().unwrap();
    let some = (0..AT_ONCE)
        .map(|n| format!("addr add 10.78.0.{n}/32 dev lo\naddr del 10.78.0.{n}/32 dev lo\n"));
    ip_tool(&some.collect::<String>());
    news.ready().await.unwrap();
    news.take().unwrap();
    assert!(news.has_more);
    while timeout(Duration::from_secs(1), news.ready()).await.is_ok() {
        news.take().unwrap();
    }
    let rest = news.socket.get_ref().0.receive(&mut news.buffer);
    assert_eq!(rest.unwrap_err().kind(), io::ErrorKind::WouldBlock);

    // After a loss, all that is there is taken before asking: until then the kernel drops more
    // without a word.
    let many = (0..3000).map(|n| {
        let address = format!("10.79.{}.{}/32", n / 250, n % 250);
        format!("addr add {address} dev lo\naddr del {address} dev lo\n")
    });
    ip_tool(&many.collect::<String>());
    while !news.is_lost {
        news.ready().await.unwrap();
        news.take().unwrap();
    }
    news.has_more = true;
    let (tell, _) = watch::channel(None);
    news.ask_anew(&tell).await.unwrap();
    assert!(!news.is_lost);
    ip_tool("link set cards-b down\n");
    while timeout(Duration::from_secs(1), news.ready()).await.is_ok() {
        news.take().unwrap();
    }
    assert!(news.reader.is_old, "a change was missed");
    ip_tool("link set cards-b up\n");
    drop(news);

    // More than the socket can hold. What is lost is read again.
    let many = (0..3000).map(|n| {
        let address = format!("10.77.{}.{}/32", n / 250, n % 250);
        format!("addr add {address} dev lo\naddr del {address} dev lo\n")
    });
    ip_tool(&many.collect::<String>());
    ip_tool("addr add 198.51.100.9/24 dev cards-a\n");
    let last = [198, 51, 100, 9].into();
    until(&mut cards, |cards| card_of(cards, last).is_some()).await;
    ip_tool("link del cards-a\n");
}

#[tokio::test]
async fn it_ends_with_the_last_receiver() {
    let runtime = tokio::runtime::Handle::current();
    let before = runtime.metrics().num_alive_tasks();
    let cards = watch(&runtime);
    let other = cards.clone();
    drop(cards);
    sleep(Duration::from_millis(20)).await;
    assert_eq!(runtime.metrics().num_alive_tasks(), before + 1);
    drop(other);
    sleep(Duration::from_millis(20)).await;
    assert_eq!(runtime.metrics().num_alive_tasks(), before);
}
