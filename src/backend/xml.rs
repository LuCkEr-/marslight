//! Every host reply is parsed here. Discovery reads replies from any device on
//! the network, so their nesting is checked before a recursive parser runs.
use roxmltree::Document;

/// GameStream replies are three or four levels deep.
const MAX_DEPTH: usize = 32;

pub(crate) fn parse(xml: &str) -> Result<Document<'_>, String> {
    check_nesting(xml)?;
    Document::parse(xml).map_err(|error| error.to_string())
}

/// `roxmltree` recurses once per nested element, so a long run of start tags
/// overflows the stack and aborts the process. Count the open elements first.
/// Anything this scan cannot follow is rejected.
fn check_nesting(xml: &str) -> Result<(), String> {
    let mut depth = 0usize;
    let mut rest = xml;
    while let Some(start) = rest.find('<') {
        rest = &rest[start..];
        if let Some(comment) = rest.strip_prefix("<!--") {
            rest = after(comment, "-->")?;
        } else if let Some(data) = rest.strip_prefix("<![CDATA[") {
            rest = after(data, "]]>")?;
        } else if let Some(instruction) = rest.strip_prefix("<?") {
            rest = after(instruction, "?>")?;
        } else if rest.starts_with("<!") {
            return Err("document types are not allowed".to_owned());
        } else {
            let end = tag_end(rest)?;
            let tag = &rest[..end];
            if tag.starts_with("</") {
                depth = depth.saturating_sub(1);
            } else if !tag.ends_with('/') {
                depth += 1;
                if depth > MAX_DEPTH {
                    return Err("elements are nested too deeply".to_owned());
                }
            }
            rest = &rest[end + 1..];
        }
    }
    Ok(())
}

fn after<'a>(text: &'a str, marker: &str) -> Result<&'a str, String> {
    text.split_once(marker)
        .map(|(_, rest)| rest)
        .ok_or_else(|| format!("missing {marker}"))
}

/// Find the `>` that closes a tag. Attribute values can contain one too.
fn tag_end(tag: &str) -> Result<usize, String> {
    let mut quote = None;
    for (index, byte) in tag.bytes().enumerate() {
        match quote {
            Some(open) if byte == open => quote = None,
            Some(_) => {}
            None if matches!(byte, b'"' | b'\'') => quote = Some(byte),
            None if byte == b'>' => return Ok(index),
            None => {}
        }
    }
    Err("unterminated tag".to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_hostile_nesting_depth_is_rejected_on_a_small_stack() {
        for tag in ["<a>", "<a b='>'>", "<a b=\"/>\">", "<!--</a>--><a>"] {
            let xml = tag.repeat(100_000);
            let result = std::thread::Builder::new()
                .stack_size(256 * 1024)
                .spawn(move || parse(&xml).map(|_| ()))
                .unwrap()
                .join()
                .unwrap();
            assert_eq!(
                result,
                Err("elements are nested too deeply".to_owned()),
                "{tag}"
            );
        }
    }

    #[test]
    fn markup_that_only_looks_like_nesting_is_accepted() {
        let siblings = "<a x='1>2'/><b></b><!-- <c><c> --><![CDATA[<d><d>]]><?pi <e>?>";
        let xml = format!(
            "<?xml version=\"1.0\"?><root>{}</root>",
            siblings.repeat(100)
        );
        let document = parse(&xml).unwrap();
        assert_eq!(
            document
                .descendants()
                .filter(|n| n.has_tag_name("b"))
                .count(),
            100
        );
    }

    #[test]
    fn malformed_markup_is_an_error() {
        for xml in [
            "<root",
            "<root a='",
            "<!-- ",
            "<![CDATA[",
            "<?xml",
            "<root>",
            "</root>",
            "",
        ] {
            assert!(parse(xml).is_err(), "{xml}");
        }
        assert!(parse("<!DOCTYPE root [<!ENTITY a \"b\">]><root>&a;</root>").is_err());
    }
}
