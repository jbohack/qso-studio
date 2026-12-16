//! A small XML tree for TQSL's files (config.xml, station_data, .tq6, cert_status.xml).

use std::collections::HashMap;

#[derive(Debug, Clone, Default)]
pub(crate) struct Element {
    pub name: String,
    pub attrs: HashMap<String, String>,
    pub children: Vec<Element>,
    pub text: String,
}

impl Element {
    pub fn attr(&self, key: &str) -> Option<&str> {
        self.attrs.get(key).map(String::as_str)
    }

    /// The first child named `name`.
    pub fn child(&self, name: &str) -> Option<&Element> {
        self.children.iter().find(|c| c.name == name)
    }

    /// Every child named `name`, in document order.
    pub fn all<'a>(&'a self, name: &'a str) -> impl Iterator<Item = &'a Element> + 'a {
        self.children.iter().filter(move |c| c.name == name)
    }
}

/// Deeper than any TQSL file (about 5 levels). A limit keeps a crafted file from building a
/// tree whose drop would overflow the stack.
const MAX_DEPTH: usize = 64;

/// Parses a document into its root element. TQSL writes some of these files gzip-compressed and
/// reads them either way, so a gzip header is undone first.
pub(crate) fn parse(bytes: &[u8]) -> Result<Element, String> {
    use quick_xml::events::Event;
    let bytes = crate::gunzip_if_needed(bytes).map_err(|e| format!("couldn't decompress ({e})"))?;
    let text = String::from_utf8_lossy(&bytes);
    let mut r = quick_xml::Reader::from_str(&text);
    r.config_mut().trim_text(false);
    let attrs = |e: &quick_xml::events::BytesStart| -> Result<HashMap<String, String>, String> {
        let mut m = HashMap::new();
        for a in e.attributes() {
            let a = a.map_err(|e| e.to_string())?;
            let k = a.key.as_ref().to_string();
            let v = a.normalized_value(quick_xml::XmlVersion::Implicit1_0).map_err(|e| e.to_string())?;
            m.insert(k, v.into_owned());
        }
        Ok(m)
    };
    // The document itself is a nameless element holding the top-level ones.
    let mut stack: Vec<Element> = vec![Element::default()];
    loop {
        match r.read_event().map_err(|e| e.to_string())? {
            Event::Start(e) => {
                if stack.len() > MAX_DEPTH {
                    return Err("XML nested too deeply".into());
                }
                stack.push(Element { name: e.name().as_ref().to_string(), attrs: attrs(&e)?, ..Element::default() });
            }
            Event::Empty(e) => {
                let el = Element { name: e.name().as_ref().to_string(), attrs: attrs(&e)?, ..Element::default() };
                stack.last_mut().ok_or("unbalanced XML")?.children.push(el);
            }
            Event::End(_) => {
                if stack.len() < 2 {
                    return Err("unbalanced XML".into());
                }
                let el = stack.pop().ok_or("unbalanced XML")?;
                stack.last_mut().ok_or("unbalanced XML")?.children.push(el);
            }
            Event::Text(t) => {
                let s = t.xml_content(quick_xml::XmlVersion::Implicit1_0);
                stack.last_mut().ok_or("unbalanced XML")?.text.push_str(&s);
            }
            Event::CData(t) => {
                let s = t.into_inner().to_string();
                stack.last_mut().ok_or("unbalanced XML")?.text.push_str(&s);
            }
            Event::GeneralRef(g) => {
                let resolved: String = if g.is_char_ref() {
                    g.resolve_char_ref().map_err(|e| e.to_string())?.map(String::from).unwrap_or_default()
                } else {
                    let name = g.as_ref().to_string();
                    match quick_xml::escape::resolve_predefined_entity(&name) {
                        Some(s) => s.to_string(),
                        None => return Err(format!("unknown entity &{name};")),
                    }
                };
                stack.last_mut().ok_or("unbalanced XML")?.text.push_str(&resolved);
            }
            Event::Eof => break,
            _ => {}
        }
    }
    if stack.len() != 1 {
        return Err("unbalanced XML".into());
    }
    Ok(stack.pop().unwrap_or_default())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn refuses_deep_nesting() {
        let deep = |n: usize| format!("<tqsldata>{}{}</tqsldata>", "<a>".repeat(n), "</a>".repeat(n));
        assert!(parse(deep(MAX_DEPTH - 1).as_bytes()).is_ok());
        assert_eq!(parse(deep(MAX_DEPTH).as_bytes()).unwrap_err(), "XML nested too deeply");
        // A million levels: refused at once, nothing deep is ever built.
        assert!(parse(deep(1_000_000).as_bytes()).is_err());
    }

    #[test]
    fn parses_nested_elements_and_entities() {
        let doc = parse(br#"<a x="1"><b>K1ABC &amp; W9XYZ</b><c y="2"/><b>two</b></a>"#).unwrap();
        let a = doc.child("a").unwrap();
        assert_eq!(a.attr("x"), Some("1"));
        assert_eq!(a.all("b").map(|b| b.text.as_str()).collect::<Vec<_>>(), ["K1ABC & W9XYZ", "two"]);
        assert_eq!(a.child("c").unwrap().attr("y"), Some("2"));
        assert!(parse(b"<a><b></a>").is_err());
    }
}
