#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PairingStatus {
    Unknown,
    NotPaired,
    Paired,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServerInfo {
    pub hostname: Option<String>,
    pub platform: Option<String>,
    pub state: Option<String>,
    pub current_game: Option<u32>,
    pub uuid: Option<String>,
    /// Host network address used for Wake-on-LAN when advertised by the
    /// GameStream server. Server implementations use several tag spellings,
    /// so the parser normalizes them into one field.
    pub mac_address: Option<String>,
    pub app_version: Option<String>,
    pub gfe_version: Option<String>,
    pub https_port: Option<u16>,
    pub nvidia_server_software: bool,
    pub pairing: PairingStatus,
    pub codec_support: u32,
}

const DEFAULT_CODEC_SUPPORT: u32 = 0x0001;

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum ServerInfoError {
    #[error("invalid server info XML: {0}")]
    Xml(String),
    #[error("invalid numeric value in server info field {field}: {value}")]
    Number { field: &'static str, value: String },
}

impl ServerInfo {
    /// Matches the protocol marker used by IS_SUNSHINE in moonlight-common-c.
    pub(crate) fn is_sunshine_version(version: &str) -> bool {
        version
            .split('.')
            .nth(3)
            .and_then(|build| build.parse::<i32>().ok())
            .is_some_and(|build| build < 0)
    }

    pub(crate) fn is_sunshine(&self) -> bool {
        self.app_version
            .as_deref()
            .is_some_and(Self::is_sunshine_version)
            || self
                .state
                .as_deref()
                .is_some_and(|state| state.starts_with("SUNSHINE_SERVER_"))
    }

    pub fn from_xml(xml: &str) -> Result<Self, ServerInfoError> {
        let document = super::xml::parse(xml).map_err(ServerInfoError::Xml)?;
        let value = |tag: &str| {
            document
                .descendants()
                .find(|node| node.has_tag_name(tag))
                .and_then(|node| node.text())
                .map(str::trim)
                .filter(|text| !text.is_empty())
                .map(ToOwned::to_owned)
        };

        let pairing = match value("PairStatus")
            .as_deref()
            .map(|value| value.to_ascii_lowercase())
            .as_deref()
        {
            Some("1") | Some("true") => PairingStatus::Paired,
            Some("0") | Some("false") => PairingStatus::NotPaired,
            _ => PairingStatus::Unknown,
        };
        let codec_support = value("ServerCodecModeSupport")
            .map(|raw| parse_number("ServerCodecModeSupport", &raw))
            .transpose()?
            .unwrap_or(DEFAULT_CODEC_SUPPORT);
        let state = value("state").or_else(|| value("State"));
        let reported_current_game = value("currentgame")
            .or_else(|| value("CurrentGame"))
            .map(|raw| parse_number("currentgame", &raw))
            .transpose()?;
        let current_game = reported_current_game.map(|game| {
            if state
                .as_deref()
                .is_some_and(|state| state.to_ascii_uppercase().ends_with("_SERVER_BUSY"))
            {
                game
            } else {
                0
            }
        });

        Ok(Self {
            hostname: value("hostname").or_else(|| value("HostName")),
            platform: value("Platform").or_else(|| value("platform")),
            state: state.clone(),
            current_game,
            uuid: value("UUID")
                .or_else(|| value("uuid"))
                .or_else(|| value("uniqueid")),
            mac_address: value("macaddress")
                .or_else(|| value("MACAddress"))
                .or_else(|| value("mac"))
                .or_else(|| value("MAC")),
            app_version: value("appversion").or_else(|| value("AppVersion")),
            gfe_version: value("GfeVersion").or_else(|| value("gfeVersion")),
            https_port: parse_port(value("HttpsPort"), "HttpsPort")?,
            nvidia_server_software: state
                .as_deref()
                .is_some_and(|state| state.to_ascii_uppercase().contains("MJOLNIR")),
            pairing,
            codec_support,
        })
    }
}

fn parse_number(field: &'static str, raw: &str) -> Result<u32, ServerInfoError> {
    let result = if let Some(hex) = raw.strip_prefix("0x").or_else(|| raw.strip_prefix("0X")) {
        u32::from_str_radix(hex, 16)
    } else {
        raw.parse()
    };
    result.map_err(|_| ServerInfoError::Number {
        field,
        value: raw.to_string(),
    })
}

fn parse_port(value: Option<String>, field: &'static str) -> Result<Option<u16>, ServerInfoError> {
    let Some(raw) = value else {
        return Ok(None);
    };
    let port = parse_number(field, &raw)?;
    let port = u16::try_from(port).map_err(|_| ServerInfoError::Number {
        field,
        value: raw.clone(),
    })?;
    Ok((port != 0).then_some(port))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_server_info_fields_and_hex_codecs() {
        let xml = r#"
            <root>
                <hostname>Living Room</hostname>
                <Platform>Windows</Platform>
                <state>NV_READY</state>
                <currentgame>0</currentgame>
                <UUID>abc-123</UUID>
                <appversion>7.1.0</appversion>
                <GfeVersion>3.28.0</GfeVersion>
                <HttpsPort>47984</HttpsPort>
                <PairStatus>1</PairStatus>
                <ServerCodecModeSupport>0x3100</ServerCodecModeSupport>
            </root>
        "#;
        let info = ServerInfo::from_xml(xml).expect("server info should parse");
        assert_eq!(info.hostname.as_deref(), Some("Living Room"));
        assert_eq!(info.platform.as_deref(), Some("Windows"));
        assert_eq!(info.state.as_deref(), Some("NV_READY"));
        assert_eq!(info.current_game, Some(0));
        assert_eq!(info.uuid.as_deref(), Some("abc-123"));
        assert_eq!(info.mac_address, None);
        assert_eq!(info.https_port, Some(47984));
        assert!(!info.nvidia_server_software);
        assert_eq!(info.pairing, PairingStatus::Paired);
        assert_eq!(info.codec_support, 0x3100);
    }

    #[test]
    fn rejects_malformed_xml() {
        let error = ServerInfo::from_xml("<root>").expect_err("malformed XML should fail");
        assert!(matches!(error, ServerInfoError::Xml(_)));
    }

    #[test]
    fn accepts_game_stream_uniqueid_as_host_uuid() {
        let info = ServerInfo::from_xml("<root><uniqueid>sunshine-id</uniqueid></root>")
            .expect("server info should parse");
        assert_eq!(info.uuid.as_deref(), Some("sunshine-id"));
    }

    #[test]
    fn accepts_common_mac_address_tag_spellings() {
        for tag in ["macaddress", "MACAddress", "mac", "MAC"] {
            let xml = format!("<root><{tag}>AA:BB:CC:DD:EE:FF</{tag}></root>");
            let info = ServerInfo::from_xml(&xml).expect("server info should parse");
            assert_eq!(info.mac_address.as_deref(), Some("AA:BB:CC:DD:EE:FF"));
        }
    }

    #[test]
    fn parses_busy_state_and_current_game() {
        let info = ServerInfo::from_xml(
            "<root><state>NV_SERVER_BUSY</state><currentgame>42</currentgame></root>",
        )
        .expect("server info should parse");
        assert_eq!(info.state.as_deref(), Some("NV_SERVER_BUSY"));
        assert_eq!(info.current_game, Some(42));
    }

    #[test]
    fn normalizes_stale_current_game_when_host_is_ready() {
        let info = ServerInfo::from_xml(
            "<root><state>NV_READY</state><currentgame>42</currentgame></root>",
        )
        .expect("server info should parse");
        assert_eq!(info.current_game, Some(0));
    }

    #[test]
    fn defaults_missing_codec_support_to_h264() {
        let info = ServerInfo::from_xml("<root><hostname>Legacy GFE</hostname></root>")
            .expect("server info should parse");
        assert_eq!(info.codec_support, DEFAULT_CODEC_SUPPORT);
    }

    #[test]
    fn recognizes_mjolnir_server_state_and_boolean_pairing() {
        let info = ServerInfo::from_xml(
            "<root><state>MJOLNIR_SERVER_BUSY</state><PairStatus>true</PairStatus></root>",
        )
        .expect("server info should parse");
        assert!(info.nvidia_server_software);
        assert_eq!(info.pairing, PairingStatus::Paired);
    }

    #[test]
    fn a_strange_value_that_nothing_needs_does_not_shut_a_host_out() {
        let xml = "<root><ExternalPort>-1</ExternalPort>\
                   <MaxLumaPixelsHEVC>99999999999</MaxLumaPixelsHEVC></root>";
        assert!(ServerInfo::from_xml(xml).is_ok());
    }

    #[test]
    fn rejects_port_values_outside_the_wire_type() {
        assert!(matches!(
            ServerInfo::from_xml("<root><HttpsPort>70000</HttpsPort></root>"),
            Err(ServerInfoError::Number {
                field: "HttpsPort",
                ..
            })
        ));
    }
}
