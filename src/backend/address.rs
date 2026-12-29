use std::{
    fmt,
    net::{IpAddr, Ipv6Addr},
    str::FromStr,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MoonlightPorts {
    pub http: u16,
    pub https: u16,
    pub rtsp: u16,
}

impl Default for MoonlightPorts {
    fn default() -> Self {
        Self {
            http: 47_989,
            https: 47_984,
            rtsp: 48_010,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HostAddress {
    host: String,
    ports: MoonlightPorts,
}

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum AddressError {
    #[error("Enter a computer name or IP address.")]
    Empty,
    #[error("An address cannot contain spaces.")]
    Whitespace,
    #[error("An address cannot contain '{0}'. Enter a computer name or IP address.")]
    InvalidCharacter(char),
    #[error("The port must be a number between 1 and 65535.")]
    InvalidPort,
    #[error("An IPv6 address with a port needs brackets, such as [2001:db8::1]:47989.")]
    InvalidIpv6Port,
}

impl HostAddress {
    pub fn new(host: impl Into<String>) -> Result<Self, AddressError> {
        Self::with_ports(host, MoonlightPorts::default())
    }

    pub fn with_ports(
        host: impl Into<String>,
        ports: MoonlightPorts,
    ) -> Result<Self, AddressError> {
        let host = host.into();
        let host = host.trim();
        if host.is_empty() {
            return Err(AddressError::Empty);
        }
        if host.chars().any(char::is_whitespace) {
            return Err(AddressError::Whitespace);
        }
        // These end up in a URL, where a stray '?' or '@' would name a
        // different computer. Letters include international names.
        if let Some(invalid) = host
            .chars()
            .find(|c| !c.is_alphanumeric() && !matches!(c, '.' | '-' | '_' | ':'))
        {
            return Err(AddressError::InvalidCharacter(invalid));
        }
        if host.contains(':') && host.parse::<Ipv6Addr>().is_err() {
            return Err(AddressError::InvalidIpv6Port);
        }

        Ok(Self {
            host: host.to_string(),
            ports,
        })
    }

    pub fn host(&self) -> &str {
        &self.host
    }

    pub fn ports(&self) -> MoonlightPorts {
        self.ports
    }

    pub fn http_url(&self, path: &str) -> String {
        self.url("http", self.ports.http, path)
    }

    pub fn https_url(&self, path: &str) -> String {
        self.url("https", self.ports.https, path)
    }

    /// Sunshine's settings page answers one port above its GameStream port.
    /// People know that address best and tend to enter it here.
    pub fn is_settings_page(&self) -> bool {
        self.ports.http == MoonlightPorts::default().http + 1
    }

    fn with_http_port(host: &str, port: &str) -> Result<Self, AddressError> {
        let mut address = Self::new(host)?;
        address.ports.http = port
            .parse()
            .ok()
            .filter(|port| *port != 0)
            .ok_or(AddressError::InvalidPort)?;
        address.ports.https = address.ports.http.saturating_sub(5);
        Ok(address)
    }

    /// Accept an address copied from a browser. An https link is the settings
    /// page, so its port says where GameStream listens, one port below.
    fn from_link(secure: bool, link: &str) -> Result<Self, AddressError> {
        let end = link.find(['/', '?', '#']).unwrap_or(link.len());
        let mut address: Self = link[..end].parse()?;
        if secure && address.ports != MoonlightPorts::default() {
            address.ports.http = address.ports.http.saturating_sub(1).max(1);
            address.ports.https = address.ports.http.saturating_sub(5);
        }
        Ok(address)
    }

    fn url(&self, scheme: &str, port: u16, path: &str) -> String {
        let path = if path.starts_with('/') {
            path.to_string()
        } else {
            format!("/{path}")
        };
        let host = if self
            .host
            .parse::<IpAddr>()
            .is_ok_and(|address| address.is_ipv6())
        {
            format!("[{}]", self.host)
        } else {
            self.host.clone()
        };
        format!("{scheme}://{host}:{port}{path}")
    }
}

impl FromStr for HostAddress {
    type Err = AddressError;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        let value = value.trim();
        if let Some((scheme, link)) = value.split_once("://") {
            return Self::from_link(scheme.eq_ignore_ascii_case("https"), link);
        }
        let value = value.trim_end_matches('/');
        if value.starts_with('[') {
            let Some(end) = value.find(']') else {
                return Err(AddressError::InvalidIpv6Port);
            };
            let host = &value[1..end];
            return match &value[end + 1..] {
                "" => Self::new(host),
                suffix => Self::with_http_port(
                    host,
                    suffix
                        .strip_prefix(':')
                        .ok_or(AddressError::InvalidIpv6Port)?,
                ),
            };
        }

        if value.matches(':').count() > 1 {
            return Self::new(value);
        }

        if let Some((host, port)) = value.rsplit_once(':') {
            if host.is_empty() {
                return Err(AddressError::Empty);
            }
            return Self::with_http_port(host, port);
        }

        Self::new(value)
    }
}

impl fmt::Display for HostAddress {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self
            .host
            .parse::<IpAddr>()
            .is_ok_and(|address| address.is_ipv6())
        {
            write!(formatter, "[{}]", self.host)
        } else {
            formatter.write_str(&self.host)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urls_use_moonlight_default_ports() {
        let address: HostAddress = "sunshine.local".parse().expect("valid address");
        assert_eq!(
            address.http_url("serverinfo"),
            "http://sunshine.local:47989/serverinfo"
        );
        assert_eq!(
            address.https_url("/applist"),
            "https://sunshine.local:47984/applist"
        );
    }

    #[test]
    fn bracketed_ipv6_is_rendered_correctly() {
        let address: HostAddress = "[2001:db8::42]:47989".parse().expect("valid address");
        assert_eq!(address.host(), "2001:db8::42");
        assert_eq!(
            address.http_url("serverinfo"),
            "http://[2001:db8::42]:47989/serverinfo"
        );
    }

    #[test]
    fn unbracketed_ipv6_is_accepted_without_a_port() {
        let address: HostAddress = "2001:db8::42".parse().expect("valid address");
        assert_eq!(address.to_string(), "[2001:db8::42]");
    }

    #[test]
    fn links_copied_from_a_browser_name_the_same_computer() {
        for (link, host, http) in [
            ("https://192.168.1.50:47990", "192.168.1.50", 47_989),
            ("HTTPS://Tower.local:47990/pin#top", "Tower.local", 47_989),
            ("https://tower:48001/", "tower", 48_000),
            ("https://tower/welcome?x=1", "tower", 47_989),
            ("http://192.168.1.50", "192.168.1.50", 47_989),
            (
                "http://192.168.1.50:48000/serverinfo",
                "192.168.1.50",
                48_000,
            ),
            ("https://[2001:db8::1]:47990/", "2001:db8::1", 47_989),
            ("tower.local/", "tower.local", 47_989),
        ] {
            let address: HostAddress = link.parse().expect(link);
            assert_eq!(
                (address.host(), address.ports().http),
                (host, http),
                "{link}"
            );
            assert_eq!(address.ports().https, http - 5, "{link}");
        }
    }

    #[test]
    fn an_unusable_address_says_what_is_wrong_with_it() {
        for (value, error) in [
            ("", AddressError::Empty),
            ("https://", AddressError::Empty),
            ("my pc", AddressError::Whitespace),
            ("pc?x", AddressError::InvalidCharacter('?')),
            ("pc#x", AddressError::InvalidCharacter('#')),
            ("pc\\share", AddressError::InvalidCharacter('\\')),
            ("192.168.1.0/24", AddressError::InvalidCharacter('/')),
            ("https://me@pc", AddressError::InvalidCharacter('@')),
            ("pc:0", AddressError::InvalidPort),
            ("pc:70000", AddressError::InvalidPort),
            ("pc:port", AddressError::InvalidPort),
            ("pc:1:2", AddressError::InvalidIpv6Port),
            ("[2001:db8::1", AddressError::InvalidIpv6Port),
            ("[2001:db8::1]47989", AddressError::InvalidIpv6Port),
        ] {
            assert_eq!(value.parse::<HostAddress>(), Err(error), "{value}");
        }
        for name in [
            "Gaming_PC",
            "xn--bcher-kva.example",
            "bücher.example",
            "pc-1",
        ] {
            assert!(name.parse::<HostAddress>().is_ok(), "{name}");
        }
    }

    #[test]
    fn a_settings_page_port_is_recognized_only_at_its_default() {
        for (value, expected) in [("pc:47990", true), ("pc", false), ("pc:48000", false)] {
            let address: HostAddress = value.parse().unwrap();
            assert_eq!(address.is_settings_page(), expected);
        }
    }
}
