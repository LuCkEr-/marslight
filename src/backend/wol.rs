use std::{
    collections::BTreeSet,
    net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, SocketAddrV6, ToSocketAddrs, UdpSocket},
};

use super::{HostAddress, MoonlightPorts};

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum WakeOnLanError {
    #[error("The saved MAC address is not valid.")]
    InvalidMac,
    #[error("No network accepted the Wake-on-LAN packet: {0}.")]
    Send(String),
}

/// The standard port, and the one Moonlight's hosting tool opens on routers.
const FIXED_PORTS: [u16; 2] = [9, 47_009];
/// Ports a router may already forward for GameStream, as distances from the
/// HTTP port: 47998, 47999, 48000, 48002 and 48010 by default.
const GAMESTREAM_OFFSETS: [u16; 5] = [9, 10, 11, 13, 21];
const ALL_NODES: Ipv6Addr = Ipv6Addr::new(0xff02, 0, 0, 0, 0, 0, 0, 1);

/// One address of a local network adapter.
struct Adapter {
    ip: IpAddr,
    broadcast: Option<Ipv4Addr>,
    index: Option<u32>,
}

impl From<if_addrs::Interface> for Adapter {
    fn from(interface: if_addrs::Interface) -> Self {
        let broadcast = match &interface.addr {
            if_addrs::IfAddr::V4(address) => address.broadcast,
            if_addrs::IfAddr::V6(_) => None,
        };
        Self {
            ip: interface.ip(),
            broadcast,
            index: interface.index,
        }
    }
}

/// Builds the standard Wake-on-LAN magic packet for a six-byte MAC address.
pub fn magic_packet(mac_address: &str) -> Result<[u8; 102], WakeOnLanError> {
    let mac = parse_mac(mac_address)?;
    let mut packet = [0xff; 102];
    for repetition in 0..16 {
        let start = 6 + repetition * mac.len();
        packet[start..start + mac.len()].copy_from_slice(&mac);
    }
    Ok(packet)
}

/// Send a Wake-on-LAN packet to every local network and every saved route.
///
/// A sleeping computer sends no reply, so success means only that at least one
/// network took the packet. Resolving a host name can take seconds. Those
/// routes come last, after all the others are on their way.
pub fn wake_on_lan(mac_address: &str, routes: &[HostAddress]) -> Result<(), WakeOnLanError> {
    let packet = magic_packet(mac_address)?;
    let adapters: Vec<_> = if_addrs::get_if_addrs()
        .unwrap_or_default()
        .into_iter()
        .map(Adapter::from)
        .collect();
    let mut result = Err(WakeOnLanError::Send("no network is connected".into()));
    let mut send = |source, targets: BTreeSet<SocketAddr>| match send_all(&packet, source, &targets)
    {
        Ok(()) => result = Ok(()),
        Err(error) if result.is_err() => result = Err(WakeOnLanError::Send(error.to_string())),
        Err(_) => {}
    };
    for (source, targets) in broadcasts(&adapters, routes) {
        send(source, targets);
    }
    let (literal, named): (Vec<_>, Vec<_>) = routes
        .iter()
        .partition(|route| route.host().parse::<IpAddr>().is_ok());
    for route in literal.into_iter().chain(named) {
        let http = route.ports().http;
        let Ok(resolved) = (route.host(), http).to_socket_addrs() else {
            continue;
        };
        for ip in resolved.map(|address| address.ip()) {
            let source = match ip {
                IpAddr::V4(_) => Ipv4Addr::UNSPECIFIED.into(),
                IpAddr::V6(_) => Ipv6Addr::UNSPECIFIED.into(),
            };
            let targets = wake_ports([http]).map(|port| (ip, port).into()).collect();
            send(source, targets);
        }
    }
    result
}

/// Plan the packets for each adapter. A PC with a VPN or virtual adapters
/// sends a plain broadcast through only one of them, often the wrong one, so
/// every adapter gets its own socket.
fn broadcasts(adapters: &[Adapter], routes: &[HostAddress]) -> Vec<(IpAddr, BTreeSet<SocketAddr>)> {
    let mut bases: BTreeSet<_> = routes.iter().map(|route| route.ports().http).collect();
    if bases.is_empty() {
        bases.insert(MoonlightPorts::default().http);
    }
    let ports: Vec<_> = wake_ports(bases).collect();
    let mut plan = Vec::new();
    let mut all_nodes = BTreeSet::new();
    for adapter in adapters.iter().filter(|adapter| !adapter.ip.is_loopback()) {
        if adapter.ip.is_ipv4() {
            let targets = std::iter::once(Ipv4Addr::BROADCAST).chain(adapter.broadcast);
            let targets = targets.flat_map(|ip| ports.iter().map(move |port| (ip, *port).into()));
            plan.push((adapter.ip, targets.collect()));
        } else if let Some(index) = adapter.index {
            all_nodes.extend(
                ports
                    .iter()
                    .map(|port| SocketAddr::from(SocketAddrV6::new(ALL_NODES, *port, 0, index))),
            );
        }
    }
    if !all_nodes.is_empty() {
        plan.push((Ipv6Addr::UNSPECIFIED.into(), all_nodes));
    }
    plan
}

fn wake_ports(bases: impl IntoIterator<Item = u16>) -> impl Iterator<Item = u16> {
    let gamestream = bases.into_iter().flat_map(|base| {
        GAMESTREAM_OFFSETS
            .iter()
            .filter_map(move |offset| base.checked_add(*offset))
    });
    FIXED_PORTS.into_iter().chain(gamestream)
}

fn send_all(packet: &[u8], source: IpAddr, targets: &BTreeSet<SocketAddr>) -> std::io::Result<()> {
    let socket = UdpSocket::bind((source, 0))?;
    if source.is_ipv4() {
        socket.set_broadcast(true)?;
    }
    let mut result = Err(std::io::ErrorKind::AddrNotAvailable.into());
    for target in targets {
        match socket.send_to(packet, target) {
            Ok(_) => result = Ok(()),
            Err(error) if result.is_err() => result = Err(error),
            Err(_) => {}
        }
    }
    result
}

fn parse_mac(value: &str) -> Result<[u8; 6], WakeOnLanError> {
    let normalized = value.trim().replace([':', '-', '.'], "");
    if normalized.len() != 12 || !normalized.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return Err(WakeOnLanError::InvalidMac);
    }
    let mut mac = [0; 6];
    for (index, byte) in mac.iter_mut().enumerate() {
        let start = index * 2;
        *byte = u8::from_str_radix(&normalized[start..start + 2], 16)
            .map_err(|_| WakeOnLanError::InvalidMac)?;
    }
    Ok(mac)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn magic_packet_accepts_common_mac_formats() {
        let packet = magic_packet("01:23:45:67:89:ab").expect("valid MAC");
        assert_eq!(&packet[..6], &[0xff; 6]);
        assert_eq!(&packet[6..12], &[0x01, 0x23, 0x45, 0x67, 0x89, 0xab]);
        assert_eq!(&packet[96..102], &[0x01, 0x23, 0x45, 0x67, 0x89, 0xab]);
        assert_eq!(magic_packet("0123.4567.89AB"), Ok(packet));
    }

    fn adapter(ip: &str, broadcast: Option<&str>, index: u32) -> Adapter {
        Adapter {
            ip: ip.parse().unwrap(),
            broadcast: broadcast.map(|ip| ip.parse().unwrap()),
            index: Some(index),
        }
    }

    #[test]
    fn every_adapter_broadcasts_on_the_ports_of_each_saved_route() {
        let adapters = [
            adapter("127.0.0.1", Some("127.255.255.255"), 1),
            adapter("::1", None, 1),
            adapter("192.168.1.5", Some("192.168.1.255"), 2),
            adapter("10.8.0.2", None, 3),
            adapter("2001:db8::5", None, 2),
            adapter("2001:db8::6", None, 2),
        ];
        let routes = ["192.168.1.9:48000".parse().unwrap()];
        let plan = broadcasts(&adapters, &routes);
        let sources: Vec<_> = plan.iter().map(|(source, _)| source.to_string()).collect();
        assert_eq!(sources, ["192.168.1.5", "10.8.0.2", "::"]);
        let ports = [9, 47_009, 48_009, 48_010, 48_011, 48_013, 48_021];
        let expected = |hosts: &[&str]| -> BTreeSet<SocketAddr> {
            hosts
                .iter()
                .flat_map(|host| ports.map(|port| format!("{host}:{port}").parse().unwrap()))
                .collect()
        };
        assert_eq!(plan[0].1, expected(&["255.255.255.255", "192.168.1.255"]));
        assert_eq!(plan[1].1, expected(&["255.255.255.255"]));
        assert_eq!(plan[2].1, expected(&["[ff02::1%2]"]));
    }

    #[test]
    fn wake_ports_follow_moonlight_for_default_and_custom_hosts() {
        assert_eq!(
            wake_ports([47_989]).collect::<Vec<_>>(),
            [9, 47_009, 47_998, 47_999, 48_000, 48_002, 48_010]
        );
        assert_eq!(wake_ports([65_530]).collect::<Vec<_>>(), [9, 47_009]);
        assert!(broadcasts(&[], &[]).is_empty());
    }

    #[test]
    fn one_unreachable_target_does_not_stop_the_others() {
        let receiver = UdpSocket::bind("127.0.0.1:0").unwrap();
        receiver
            .set_read_timeout(Some(std::time::Duration::from_secs(5)))
            .unwrap();
        let packet = magic_packet("02:01:02:03:04:05").unwrap();
        // An IPv4 socket cannot reach the IPv6 target.
        let targets = BTreeSet::from([
            receiver.local_addr().unwrap(),
            (Ipv6Addr::LOCALHOST, 9).into(),
        ]);
        send_all(&packet, Ipv4Addr::LOCALHOST.into(), &targets).unwrap();
        let mut received = [0; 128];
        let size = receiver.recv(&mut received).unwrap();
        assert_eq!(received[..size], packet);
    }

    #[test]
    fn magic_packet_rejects_invalid_mac() {
        assert_eq!(
            magic_packet("01:23:45:67:89"),
            Err(WakeOnLanError::InvalidMac)
        );
        assert_eq!(
            magic_packet("01:23:45:67:89:zz"),
            Err(WakeOnLanError::InvalidMac)
        );
    }
}
