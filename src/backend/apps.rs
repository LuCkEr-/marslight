use roxmltree::Node;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MoonlightApp {
    pub id: u32,
    pub name: String,
    pub hdr_supported: bool,
    pub is_app_collector_game: bool,
    pub hidden: bool,
    pub direct_launch: bool,
}

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum AppListError {
    #[error("invalid app list XML: {0}")]
    Xml(String),
    #[error("app entry is missing a valid numeric ID")]
    MissingId,
    #[error("app entry is missing its title")]
    MissingTitle,
}

impl MoonlightApp {
    pub fn from_xml(xml: &str) -> Result<Vec<Self>, AppListError> {
        let document = super::xml::parse(xml).map_err(AppListError::Xml)?;
        document
            .descendants()
            .filter(|node| node.has_tag_name("App"))
            .map(parse_app)
            .collect()
    }
}

fn parse_app(node: Node<'_, '_>) -> Result<MoonlightApp, AppListError> {
    let value = |tag: &str| {
        node.children()
            .find(|child| child.has_tag_name(tag))
            .and_then(|child| child.text())
            .map(str::trim)
            .map(ToOwned::to_owned)
    };
    let id = value("ID")
        .and_then(|raw| raw.parse().ok())
        .filter(|id| *id != 0)
        .ok_or(AppListError::MissingId)?;
    let name = node
        .children()
        .find(|child| child.has_tag_name("AppTitle"))
        .map(|child| child.text().unwrap_or_default().trim().to_owned())
        .ok_or(AppListError::MissingTitle)?;
    let is_true = |tag: &str| {
        matches!(
            value(tag).as_deref(),
            Some("1") | Some("true") | Some("TRUE") | Some("True")
        )
    };
    let hdr_supported = is_true("IsHdrSupported");
    let is_app_collector_game = is_true("IsAppCollectorGame");
    let hidden = is_true("IsHidden");
    let direct_launch = is_true("IsDirectLaunch");
    Ok(MoonlightApp {
        id,
        name,
        hdr_supported,
        is_app_collector_game,
        hidden,
        direct_launch,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_game_list_entries() {
        let xml = r#"
            <root>
                <App><ID>42</ID><AppTitle>Control</AppTitle><IsHdrSupported>1</IsHdrSupported><IsAppCollectorGame>0</IsAppCollectorGame></App>
                <App><ID>43</ID><AppTitle>Steam</AppTitle><IsHdrSupported>0</IsHdrSupported><IsAppCollectorGame>1</IsAppCollectorGame></App>
            </root>
        "#;
        let apps = MoonlightApp::from_xml(xml).expect("app list should parse");
        assert_eq!(apps.len(), 2);
        assert_eq!(apps[0].id, 42);
        assert!(apps[0].hdr_supported);
        assert!(apps[1].is_app_collector_game);
    }

    #[test]
    fn accepts_empty_titles_and_boolean_variants() {
        let xml = r#"
            <root>
                <App><ID>44</ID><AppTitle/><IsHdrSupported>true</IsHdrSupported><IsAppCollectorGame>TRUE</IsAppCollectorGame><IsHidden>1</IsHidden><IsDirectLaunch>true</IsDirectLaunch></App>
            </root>
        "#;
        let apps = MoonlightApp::from_xml(xml).expect("empty app titles are valid");
        assert_eq!(apps[0].name, "");
        assert!(apps[0].hdr_supported);
        assert!(apps[0].is_app_collector_game);
        assert!(apps[0].hidden);
        assert!(apps[0].direct_launch);
    }

    #[test]
    fn rejects_zero_app_ids() {
        let xml = r#"<root><App><ID>0</ID><AppTitle>Invalid</AppTitle></App></root>"#;
        assert_eq!(MoonlightApp::from_xml(xml), Err(AppListError::MissingId));
    }
}
