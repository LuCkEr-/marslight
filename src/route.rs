//! How video packets travel to a host, which limits how large they can be.
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, ToSocketAddrs, UdpSocket};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Route {
    /// The host is on a network this computer belongs to.
    Local,
    /// The host is behind a router but has a private address, so it is most
    /// likely in the same building.
    Routed,
    /// A VPN wraps every packet in one of its own. Packets sized for a local
    /// network no longer fit and would be split in two.
    Tunnel,
    /// The host is somewhere on the internet, or its address is not known.
    Internet,
}

/// One address of a network adapter on this computer.
struct Adapter {
    name: String,
    ip: IpAddr,
    prefix: u8,
    point_to_point: bool,
}

impl From<if_addrs::Interface> for Adapter {
    fn from(interface: if_addrs::Interface) -> Self {
        let prefix = match &interface.addr {
            if_addrs::IfAddr::V4(address) => address.prefixlen,
            if_addrs::IfAddr::V6(address) => address.prefixlen,
        };
        Self {
            ip: interface.ip(),
            prefix,
            point_to_point: interface.is_p2p,
            name: interface.name,
        }
    }
}

impl Adapter {
    /// Some VPN drivers present themselves as Ethernet. Their name can give
    /// them away, and so can a network with room for one address only.
    fn is_tunnel(&self) -> bool {
        const PREFIXES: [&str; 9] = [
            "tun",
            "tap",
            "wg",
            "ppp",
            "utun",
            "ipsec",
            "zt",
            "tailscale",
            "nordlynx",
        ];
        const NAMES: [&str; 4] = ["vpn", "wireguard", "zerotier", "wintun"];
        let name = self.name.to_ascii_lowercase();
        self.point_to_point
            || (self.ip.is_ipv4() && self.prefix == 32)
            || PREFIXES.iter().any(|prefix| name.starts_with(prefix))
            || NAMES.iter().any(|part| name.contains(part))
    }

    fn contains(&self, target: IpAddr) -> bool {
        match (self.ip, target) {
            (IpAddr::V4(own), IpAddr::V4(target)) => {
                let shift = 32_u32.saturating_sub(self.prefix.into());
                let network = |ip: Ipv4Addr| u32::from(ip).checked_shr(shift);
                network(own) == network(target)
            }
            (IpAddr::V6(own), IpAddr::V6(target)) => {
                let shift = 128_u32.saturating_sub(self.prefix.into());
                let network = |ip: Ipv6Addr| u128::from(ip).checked_shr(shift);
                network(own) == network(target)
            }
            _ => false,
        }
    }
}

/// Find the route to a host. This waits for a lookup if `host` is a name.
pub(crate) fn to_host(host: &str) -> Route {
    let host = host.trim_start_matches('[').trim_end_matches(']');
    let addresses = (host, 9).to_socket_addrs().ok();
    let Some(target) = addresses.and_then(|mut found| found.next()) else {
        return Route::Internet;
    };
    let adapters: Vec<_> = if_addrs::get_if_addrs()
        .unwrap_or_default()
        .into_iter()
        .map(Adapter::from)
        .collect();
    classify(&adapters, source_address(target), target.ip())
}

/// The address of the adapter that leads to the target.
fn source_address(target: SocketAddr) -> Option<IpAddr> {
    // Connecting a datagram socket sends nothing. The system only picks
    // the adapter it would use.
    let socket = match target {
        SocketAddr::V4(_) => UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0)),
        SocketAddr::V6(_) => UdpSocket::bind((Ipv6Addr::UNSPECIFIED, 0)),
    }
    .ok()?;
    socket.connect(target).ok()?;
    Some(socket.local_addr().ok()?.ip())
}

fn classify(adapters: &[Adapter], source: Option<IpAddr>, target: IpAddr) -> Route {
    match adapters.iter().find(|adapter| Some(adapter.ip) == source) {
        Some(adapter) if adapter.is_tunnel() => Route::Tunnel,
        Some(adapter) if adapter.contains(target) => Route::Local,
        _ if is_private(target) => Route::Routed,
        _ => Route::Internet,
    }
}

fn is_private(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(ip) => ip.is_private() || ip.is_link_local(),
        IpAddr::V6(ip) => ip.is_unique_local() || ip.is_unicast_link_local(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn adapter(name: &str, ip: &str, prefix: u8, point_to_point: bool) -> Adapter {
        Adapter {
            name: name.into(),
            ip: ip.parse().unwrap(),
            prefix,
            point_to_point,
        }
    }

    #[test]
    fn a_private_address_behind_a_vpn_is_not_a_local_host() {
        let adapters = [
            adapter("Ethernet", "192.168.1.5", 24, false),
            adapter("wlan0", "2001:db8:1::5", 64, false),
            adapter("wg0", "10.8.0.2", 24, false),
            adapter("Home", "10.9.0.2", 24, true),
            adapter("Work", "10.11.0.2", 32, false),
            adapter("OpenVPN TAP-Windows6", "10.10.0.2", 24, false),
            adapter("ZeroTier One [abc]", "10.147.17.4", 24, false),
        ];
        for (source, target, expected) in [
            ("192.168.1.5", "192.168.1.9", Route::Local),
            ("192.168.1.5", "192.168.2.9", Route::Routed),
            ("192.168.1.5", "203.0.113.4", Route::Internet),
            ("2001:db8:1::5", "2001:db8:1::9", Route::Local),
            ("2001:db8:1::5", "2001:db8:2::9", Route::Internet),
            ("2001:db8:1::5", "fd00:2::9", Route::Routed),
            // An IPv4 host behind NAT64.
            ("2001:db8:1::5", "64:ff9b::203.0.113.4", Route::Internet),
            ("10.8.0.2", "10.8.0.1", Route::Tunnel),
            // The VPN also routes the network behind its other end.
            ("10.8.0.2", "192.168.7.9", Route::Tunnel),
            ("10.9.0.2", "10.9.0.1", Route::Tunnel),
            ("10.11.0.2", "192.168.7.9", Route::Tunnel),
            ("10.10.0.2", "10.10.0.1", Route::Tunnel),
            ("10.147.17.4", "10.147.17.9", Route::Tunnel),
            // Without a known adapter only the address counts.
            ("172.16.0.1", "172.16.0.2", Route::Routed),
            ("", "fe80::9", Route::Routed),
            ("", "2001:db8:1::9", Route::Internet),
        ] {
            assert_eq!(
                classify(&adapters, source.parse().ok(), target.parse().unwrap()),
                expected,
                "{source} to {target}"
            );
        }
    }

    #[test]
    fn ordinary_adapter_names_are_not_tunnels() {
        for name in [
            "Ethernet 2",
            "Wi-Fi",
            "eth0",
            "enp5s0",
            "wlp3s0",
            "br0",
            "vEthernet (WSL)",
        ] {
            assert!(
                !adapter(name, "192.168.1.5", 24, false).is_tunnel(),
                "{name}"
            );
        }
    }

    #[test]
    fn an_unusable_prefix_matches_every_address_instead_of_failing() {
        let catch_all = adapter("eth0", "192.168.1.5", 0, false);
        assert!(catch_all.contains("8.8.8.8".parse().unwrap()));
        let invalid = adapter("eth0", "192.168.1.5", 200, false);
        assert!(!invalid.contains("192.168.1.6".parse().unwrap()));
    }

    #[test]
    fn this_computer_is_always_a_local_host() {
        assert_eq!(to_host("127.0.0.1"), Route::Local);
        assert_eq!(to_host(&"a".repeat(64)), Route::Internet);
    }
}
