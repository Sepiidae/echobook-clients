//! A small, forgiving XML tree for the XML inside books (OPF, NCX, XHTML, SMIL).
//!
//! External entities and DTDs are never loaded: quick-xml doesn't expand them, and named
//! references are resolved here from a fixed table of HTML entities. Depth and node counts are
//! capped so a crafted file can't exhaust memory or the stack.

use quick_xml::events::Event;

use crate::error::{ReaderError, Result};

const MAX_DEPTH: usize = 256;
const MAX_NODES: usize = 2_000_000;

#[derive(Debug, Clone, PartialEq)]
pub enum Node {
    Element(Element),
    Text(String),
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct Element {
    /// The qualified name as written (`dc:title`, `epub:switch`).
    pub name: String,
    /// Attributes with their qualified names, values unescaped.
    pub attrs: Vec<(String, String)>,
    pub children: Vec<Node>,
}

fn local(name: &str) -> &str {
    name.rsplit_once(':').map(|(_, l)| l).unwrap_or(name)
}

impl Element {
    /// The name without any namespace prefix, lowercased.
    pub fn local_name(&self) -> String {
        local(&self.name).to_ascii_lowercase()
    }

    pub fn is(&self, local_name: &str) -> bool {
        local(&self.name).eq_ignore_ascii_case(local_name)
    }

    /// An attribute by exact qualified name, or else by local name.
    pub fn attr(&self, name: &str) -> Option<&str> {
        self.attrs
            .iter()
            .find(|(k, _)| k == name)
            .or_else(|| {
                self.attrs
                    .iter()
                    .find(|(k, _)| local(k).eq_ignore_ascii_case(local(name)))
            })
            .map(|(_, v)| v.as_str())
    }

    pub fn elements(&self) -> impl Iterator<Item = &Element> {
        self.children.iter().filter_map(|n| match n {
            Node::Element(e) => Some(e),
            Node::Text(_) => None,
        })
    }

    pub fn child(&self, local_name: &str) -> Option<&Element> {
        self.elements().find(|e| e.is(local_name))
    }

    /// Every descendant element, depth first, in document order.
    pub fn descendants(&self) -> Vec<&Element> {
        let mut out = Vec::new();
        let mut stack: Vec<&Element> = self.elements().collect();
        stack.reverse();
        while let Some(e) = stack.pop() {
            out.push(e);
            let before = stack.len();
            stack.extend(e.elements());
            stack[before..].reverse();
        }
        out
    }

    pub fn find(&self, local_name: &str) -> Option<&Element> {
        self.descendants().into_iter().find(|e| e.is(local_name))
    }

    /// All the text inside, whitespace collapsed.
    pub fn text(&self) -> String {
        let mut s = String::new();
        collect_text(self, &mut s);
        collapse_whitespace(&s)
    }
}

fn collect_text(e: &Element, out: &mut String) {
    for n in &e.children {
        match n {
            Node::Text(t) => out.push_str(t),
            Node::Element(c) => collect_text(c, out),
        }
    }
}

/// Collapse runs of whitespace to one space and trim the ends.
pub fn collapse_whitespace(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Parse a document into its root element.
pub fn parse(text: &str) -> Result<Element> {
    let mut reader = quick_xml::Reader::from_str(text);
    let config = reader.config_mut();
    config.check_end_names = false;
    config.allow_unmatched_ends = true;
    config.allow_dangling_amp = true;
    config.expand_empty_elements = false;

    // stack[0] is a synthetic document node.
    let mut stack: Vec<Element> = vec![Element::default()];
    let mut nodes = 0usize;
    loop {
        let event = reader
            .read_event()
            .map_err(|e| ReaderError::Malformed(format!("bad XML: {e}")))?;
        nodes += 1;
        if nodes > MAX_NODES {
            return Err(ReaderError::Unsafe("the document is too large".into()));
        }
        match event {
            Event::Start(e) => {
                if stack.len() > MAX_DEPTH {
                    return Err(ReaderError::Unsafe(
                        "the document is nested too deeply".into(),
                    ));
                }
                stack.push(element(&e));
            }
            Event::Empty(e) => {
                let el = element(&e);
                push_node(&mut stack, Node::Element(el));
            }
            Event::End(e) => {
                let name = String::from_utf8_lossy(e.name().as_ref()).into_owned();
                // Close up to the matching element; an end tag that matches nothing is ignored.
                if let Some(pos) = stack.iter().rposition(|el| el.name == name)
                    && pos > 0
                {
                    while stack.len() > pos {
                        let done = stack.pop().expect("non-empty");
                        push_node(&mut stack, Node::Element(done));
                    }
                }
            }
            Event::Text(t) => {
                let raw = String::from_utf8_lossy(t.as_ref()).into_owned();
                push_text(&mut stack, &unescape(&raw));
            }
            Event::CData(t) => {
                let raw = String::from_utf8_lossy(t.as_ref()).into_owned();
                push_text(&mut stack, &raw);
            }
            Event::GeneralRef(r) => {
                let name = String::from_utf8_lossy(r.as_ref()).into_owned();
                push_text(&mut stack, &entity(&name).unwrap_or(format!("&{name};")));
            }
            Event::Eof => break,
            Event::Comment(_) | Event::Decl(_) | Event::PI(_) | Event::DocType(_) => {}
        }
    }
    while stack.len() > 1 {
        let done = stack.pop().expect("non-empty");
        push_node(&mut stack, Node::Element(done));
    }
    let doc = stack.pop().expect("document node");
    doc.children
        .into_iter()
        .find_map(|n| match n {
            Node::Element(e) => Some(e),
            Node::Text(_) => None,
        })
        .ok_or_else(|| ReaderError::Malformed("an empty XML document".into()))
}

fn element(e: &quick_xml::events::BytesStart<'_>) -> Element {
    let name = String::from_utf8_lossy(e.name().as_ref()).into_owned();
    let attrs = e
        .html_attributes()
        .filter_map(|a| a.ok())
        .map(|a| {
            (
                String::from_utf8_lossy(a.key.as_ref()).into_owned(),
                unescape(&String::from_utf8_lossy(&a.value)),
            )
        })
        .collect();
    Element {
        name,
        attrs,
        children: Vec::new(),
    }
}

fn push_node(stack: &mut [Element], node: Node) {
    if let Some(top) = stack.last_mut() {
        top.children.push(node);
    }
}

fn push_text(stack: &mut [Element], text: &str) {
    if text.is_empty() {
        return;
    }
    if let Some(top) = stack.last_mut() {
        if let Some(Node::Text(t)) = top.children.last_mut() {
            t.push_str(text);
        } else {
            top.children.push(Node::Text(text.to_string()));
        }
    }
}

/// Replace `&name;` and `&#n;` references in `s`.
pub fn unescape(s: &str) -> String {
    if !s.contains('&') {
        return s.to_string();
    }
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(amp) = rest.find('&') {
        out.push_str(&rest[..amp]);
        let after = &rest[amp + 1..];
        match after.find(';').filter(|&semi| semi <= 32) {
            Some(semi) => match entity(&after[..semi]) {
                Some(v) => {
                    out.push_str(&v);
                    rest = &after[semi + 1..];
                }
                None => {
                    out.push('&');
                    rest = after;
                }
            },
            None => {
                out.push('&');
                rest = after;
            }
        }
    }
    out.push_str(rest);
    out
}

/// The value of a named or numeric character reference (without `&` and `;`).
fn entity(name: &str) -> Option<String> {
    if let Some(num) = name.strip_prefix('#') {
        let code = match num.strip_prefix(['x', 'X']) {
            Some(hex) => u32::from_str_radix(hex, 16).ok()?,
            None => num.parse().ok()?,
        };
        return char::from_u32(code)
            .filter(|c| *c != '\0')
            .map(String::from);
    }
    let c = match name {
        "amp" => '&',
        "lt" => '<',
        "gt" => '>',
        "quot" => '"',
        "apos" => '\'',
        "nbsp" => '\u{a0}',
        "shy" => '\u{ad}',
        "ensp" => '\u{2002}',
        "emsp" => '\u{2003}',
        "thinsp" => '\u{2009}',
        "zwnj" => '\u{200c}',
        "zwj" => '\u{200d}',
        "ndash" => '–',
        "mdash" => '—',
        "lsquo" => '‘',
        "rsquo" => '’',
        "sbquo" => '‚',
        "ldquo" => '“',
        "rdquo" => '”',
        "bdquo" => '„',
        "laquo" => '«',
        "raquo" => '»',
        "lsaquo" => '‹',
        "rsaquo" => '›',
        "hellip" => '…',
        "bull" => '•',
        "middot" => '·',
        "dagger" => '†',
        "Dagger" => '‡',
        "sect" => '§',
        "para" => '¶',
        "copy" => '©',
        "reg" => '®',
        "trade" => '™',
        "deg" => '°',
        "plusmn" => '±',
        "times" => '×',
        "divide" => '÷',
        "frac12" => '½',
        "frac14" => '¼',
        "frac34" => '¾',
        "prime" => '′',
        "Prime" => '″',
        "euro" => '€',
        "pound" => '£',
        "yen" => '¥',
        "cent" => '¢',
        "iexcl" => '¡',
        "iquest" => '¿',
        "aacute" => 'á',
        "Aacute" => 'Á',
        "agrave" => 'à',
        "Agrave" => 'À',
        "acirc" => 'â',
        "auml" => 'ä',
        "Auml" => 'Ä',
        "aring" => 'å',
        "aelig" => 'æ',
        "ccedil" => 'ç',
        "Ccedil" => 'Ç',
        "eacute" => 'é',
        "Eacute" => 'É',
        "egrave" => 'è',
        "ecirc" => 'ê',
        "euml" => 'ë',
        "iacute" => 'í',
        "icirc" => 'î',
        "iuml" => 'ï',
        "ntilde" => 'ñ',
        "Ntilde" => 'Ñ',
        "oacute" => 'ó',
        "ograve" => 'ò',
        "ocirc" => 'ô',
        "ouml" => 'ö',
        "Ouml" => 'Ö',
        "oslash" => 'ø',
        "szlig" => 'ß',
        "uacute" => 'ú',
        "ugrave" => 'ù',
        "ucirc" => 'û',
        "uuml" => 'ü',
        "Uuml" => 'Ü',
        _ => return None,
    };
    Some(c.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_forgiving_xml_with_html_entities() {
        let root = parse(
            r#"<?xml version="1.0"?><!DOCTYPE html><html xmlns:epub="x"><body>
               <p class="a" epub:type="note">Tom&nbsp;&amp;&#x20AC;&mdash;<b>bold</i></b> end</p>
               <br/><p>unknown &foo; entity</p></body></html>"#,
        )
        .unwrap();
        assert!(root.is("html"));
        let p = root.find("p").unwrap();
        assert_eq!(p.attr("class"), Some("a"));
        assert_eq!(p.attr("epub:type"), Some("note"));
        assert_eq!(p.attr("type"), Some("note"));
        assert_eq!(p.text(), "Tom &€—bold end");
        assert_eq!(root.descendants().iter().filter(|e| e.is("p")).count(), 2);
        assert!(root.text().contains("unknown &foo; entity"));
    }

    #[test]
    fn external_entities_are_not_expanded() {
        let root = parse(
            r#"<?xml version="1.0"?><!DOCTYPE x [<!ENTITY xxe SYSTEM "file:///etc/passwd">]>
               <x>&xxe;</x>"#,
        )
        .unwrap();
        assert_eq!(root.text(), "&xxe;");
    }

    #[test]
    fn deep_nesting_is_refused() {
        let doc = "<a>".repeat(MAX_DEPTH + 10);
        assert!(matches!(parse(&doc), Err(ReaderError::Unsafe(_))));
    }

    #[test]
    fn unescape_handles_stray_ampersands() {
        assert_eq!(unescape("a & b &amp; c &#65; &"), "a & b & c A &");
    }
}
