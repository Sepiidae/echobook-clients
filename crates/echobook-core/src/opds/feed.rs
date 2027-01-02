//! Reading OPDS feeds: OPDS 1.2 (Atom XML) and OPDS 2.0 (JSON) into one model.
//!
//! Only what the app shows is kept: navigation links, publications with their acquisition,
//! cover and OPDS-PSE page-streaming links, the next page, and the search link. URLs are made
//! absolute against the feed's own URL.

use quick_xml::Reader;
use quick_xml::events::{BytesStart, Event};
use reqwest::Url;
use serde_json::Value;

use crate::error::{Error, Result};

/// Limits against hostile or broken feeds.
const MAX_NODES: usize = 500_000;
const MAX_DEPTH: usize = 64;

pub const REL_ACQUISITION: &str = "http://opds-spec.org/acquisition";
pub const REL_IMAGE: &str = "http://opds-spec.org/image";
pub const REL_THUMBNAIL: &str = "http://opds-spec.org/image/thumbnail";
pub const REL_PSE_STREAM: &str = "http://vaemendis.net/opds-pse/stream";

/// Which OPDS a feed was written in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Version {
    V1,
    V2,
}

/// A link to another feed: a section of the catalog.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NavLink {
    pub title: String,
    pub href: String,
    pub description: Option<String>,
    pub count: Option<usize>,
}

/// A file a publication can be fetched as.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Acquisition {
    pub href: String,
    pub mime: String,
    /// The acquisition relation (`…/acquisition`, `…/acquisition/open-access`, …).
    pub rel: String,
    pub size: Option<u64>,
}

/// OPDS-PSE: the pages of a comic, one request each.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PageStream {
    /// With `{pageNumber}` (0-based) and possibly `{maxWidth}`.
    pub template: String,
    pub count: usize,
    /// The last page the user read (0-based), as the server says.
    pub last_read: Option<usize>,
    pub last_read_date: Option<String>,
}

/// A publication.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Entry {
    pub id: String,
    pub title: String,
    pub authors: Vec<String>,
    pub summary: Option<String>,
    pub publisher: Option<String>,
    pub published: Option<String>,
    pub series: Option<String>,
    pub series_position: Option<String>,
    pub image: Option<String>,
    pub thumbnail: Option<String>,
    pub acquisitions: Vec<Acquisition>,
    pub stream: Option<PageStream>,
    /// The full entry, when the feed only has a partial one.
    pub full_entry: Option<String>,
}

/// One page of a feed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Feed {
    pub version: Version,
    pub title: String,
    pub navigation: Vec<NavLink>,
    pub entries: Vec<Entry>,
    pub next: Option<String>,
    /// A search link: an OpenSearch description (OPDS 1) or a URI template.
    pub search: Option<Search>,
    /// How many publications the whole feed has, when it says.
    pub total: Option<usize>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Search {
    /// An OpenSearch description document to fetch for the template.
    Description(String),
    /// A URL template with `{searchTerms}` (OPDS 1) or `{?query}` (OPDS 2).
    Template(String),
}

/// Parse a feed fetched from `url`: JSON is OPDS 2, anything else OPDS 1.
pub fn parse(body: &str, content_type: Option<&str>, url: &Url) -> Result<Feed> {
    let looks_json =
        content_type.is_some_and(|t| t.contains("json")) || body.trim_start().starts_with('{');
    if looks_json {
        parse_v2(body, url)
    } else {
        parse_v1(body, url)
    }
}

/// `href` made absolute against `base`.
fn absolute(base: &Url, href: &str) -> Option<String> {
    let href = href.trim();
    if href.is_empty() {
        return None;
    }
    base.join(href).ok().map(|u| u.to_string())
}

/// Fill a URL template with a search query: `{searchTerms}` (OpenSearch), `{?query}` and
/// `{query}` (RFC 6570, as OPDS 2 uses them). Other template parts are dropped.
pub fn fill_search_template(template: &str, query: &str) -> String {
    let enc: String = url_encode(query);
    let mut out = template
        .replace("{searchTerms}", &enc)
        .replace("{searchTerms?}", &enc)
        .replace("{query}", &enc);
    if out.contains("{?query}") {
        let sep = if out.split("{?query}").next().unwrap_or("").contains('?') {
            "&"
        } else {
            "?"
        };
        out = out.replace("{?query}", &format!("{sep}query={enc}"));
    }
    // Optional OpenSearch parameters we don't fill.
    while let (Some(a), Some(b)) = (out.find('{'), out.find('}')) {
        if b < a {
            break;
        }
        out.replace_range(a..=b, "");
    }
    out
}

/// Percent-encode for a query string.
pub fn url_encode(s: &str) -> String {
    let mut out = String::new();
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

// ---------------------------------------------------------------------------------------------
// OPDS 1.2: a small element tree from quick-xml, then the Atom mapping.

#[derive(Debug, Default)]
struct El {
    /// Local name, without a namespace prefix.
    name: String,
    /// Attributes by local name (`pse:count` → `count`).
    attrs: Vec<(String, String)>,
    children: Vec<El>,
    text: String,
}

impl El {
    fn attr(&self, name: &str) -> Option<&str> {
        self.attrs
            .iter()
            .find(|(k, _)| k == name)
            .map(|(_, v)| v.as_str())
    }

    fn child(&self, name: &str) -> Option<&El> {
        self.children.iter().find(|c| c.name == name)
    }

    fn all<'a>(&'a self, name: &'a str) -> impl Iterator<Item = &'a El> + 'a {
        self.children.iter().filter(move |c| c.name == name)
    }

    fn child_text(&self, name: &str) -> Option<String> {
        self.child(name)
            .map(|c| c.all_text())
            .map(|t| t.trim().to_string())
            .filter(|t| !t.is_empty())
    }

    fn all_text(&self) -> String {
        let mut s = self.text.clone();
        for c in &self.children {
            s.push_str(&c.all_text());
        }
        s
    }
}

fn local(name: &[u8]) -> String {
    let s = String::from_utf8_lossy(name);
    match s.rsplit_once(':') {
        Some((_, l)) => l.to_string(),
        None => s.into_owned(),
    }
}

fn unescape(s: &str) -> String {
    quick_xml::escape::unescape(s)
        .map(|c| c.into_owned())
        .unwrap_or_else(|_| s.to_string())
}

fn element(e: &BytesStart<'_>) -> El {
    El {
        name: local(e.name().as_ref()),
        attrs: e
            .attributes()
            .flatten()
            .map(|a| {
                (
                    local(a.key.as_ref()),
                    unescape(&String::from_utf8_lossy(&a.value)),
                )
            })
            .collect(),
        ..El::default()
    }
}

fn parse_tree(body: &str) -> Result<El> {
    let bad = |e: String| Error::Decode(format!("the catalog isn't valid XML: {e}"));
    let mut reader = Reader::from_str(body);
    let config = reader.config_mut();
    config.check_end_names = false;
    config.allow_unmatched_ends = true;
    config.allow_dangling_amp = true;
    let mut stack: Vec<El> = vec![El::default()];
    let mut nodes = 0usize;
    loop {
        let event = reader.read_event().map_err(|e| bad(e.to_string()))?;
        nodes += 1;
        if nodes > MAX_NODES || stack.len() > MAX_DEPTH {
            return Err(bad("the catalog is too large".into()));
        }
        match event {
            Event::Start(e) => stack.push(element(&e)),
            Event::Empty(e) => {
                let el = element(&e);
                if let Some(top) = stack.last_mut() {
                    top.children.push(el);
                }
            }
            Event::End(_) => {
                if stack.len() > 1 {
                    let done = stack.pop().expect("non-empty");
                    if let Some(top) = stack.last_mut() {
                        top.children.push(done);
                    }
                }
            }
            Event::Text(t) => {
                if let Some(top) = stack.last_mut() {
                    top.text
                        .push_str(&unescape(&String::from_utf8_lossy(t.as_ref())));
                }
            }
            Event::CData(t) => {
                if let Some(top) = stack.last_mut() {
                    top.text.push_str(&String::from_utf8_lossy(t.as_ref()));
                }
            }
            Event::GeneralRef(r) => {
                let name = String::from_utf8_lossy(r.as_ref()).into_owned();
                if let Some(top) = stack.last_mut() {
                    top.text.push_str(&unescape(&format!("&{name};")));
                }
            }
            Event::Eof => break,
            _ => {}
        }
    }
    while stack.len() > 1 {
        let done = stack.pop().expect("non-empty");
        if let Some(top) = stack.last_mut() {
            top.children.push(done);
        }
    }
    stack
        .pop()
        .and_then(|doc| doc.children.into_iter().next())
        .ok_or_else(|| bad("an empty document".into()))
}

fn is_acquisition(rel: &str) -> bool {
    rel.starts_with(REL_ACQUISITION)
}

/// A link to another catalog feed (not a book file).
fn is_feed_type(t: &str) -> bool {
    t.starts_with("application/atom+xml") && !t.contains("type=entry")
        || t.starts_with("application/opds+json")
}

fn parse_v1(body: &str, url: &Url) -> Result<Feed> {
    let root = parse_tree(body)?;
    if root.name != "feed" {
        return Err(Error::Decode("that isn't an OPDS catalog".into()));
    }
    let mut feed = Feed {
        version: Version::V1,
        title: root.child_text("title").unwrap_or_default(),
        navigation: Vec::new(),
        entries: Vec::new(),
        next: None,
        search: None,
        total: root.child_text("totalResults").and_then(|t| t.parse().ok()),
    };
    for link in root.all("link") {
        let rel = link.attr("rel").unwrap_or_default();
        let ty = link.attr("type").unwrap_or_default();
        let Some(href) = link.attr("href").and_then(|h| absolute(url, h)) else {
            continue;
        };
        match rel {
            "next" => feed.next = Some(href),
            "search" if ty.contains("opensearchdescription") => {
                feed.search.get_or_insert(Search::Description(href));
            }
            "search" => feed.search = Some(Search::Template(href)),
            _ => {}
        }
    }
    for e in root.all("entry") {
        let links: Vec<&El> = e.all("link").collect();
        let has_acq = links
            .iter()
            .any(|l| is_acquisition(l.attr("rel").unwrap_or_default()))
            || links.iter().any(|l| l.attr("rel") == Some(REL_PSE_STREAM));
        if !has_acq {
            let nav = links
                .iter()
                .find(|l| is_feed_type(l.attr("type").unwrap_or_default()))
                .or_else(|| links.first());
            if let Some(href) = nav
                .and_then(|l| l.attr("href"))
                .and_then(|h| absolute(url, h))
            {
                feed.navigation.push(NavLink {
                    title: e.child_text("title").unwrap_or_else(|| "Untitled".into()),
                    href,
                    description: e.child_text("content").or_else(|| e.child_text("summary")),
                    count: nav
                        .and_then(|l| l.attr("count"))
                        .and_then(|c| c.parse().ok()),
                });
            }
            continue;
        }
        let mut entry = Entry {
            id: e
                .child_text("id")
                .unwrap_or_else(|| e.child_text("title").unwrap_or_default()),
            title: e.child_text("title").unwrap_or_else(|| "Untitled".into()),
            authors: e
                .all("author")
                .filter_map(|a| a.child_text("name"))
                .collect(),
            summary: e.child_text("summary").or_else(|| e.child_text("content")),
            publisher: e.child_text("publisher"),
            published: e.child_text("issued").or_else(|| e.child_text("published")),
            ..Entry::default()
        };
        // Calibre and others put series in a `<meta>`-less way: schema.org or calibre tags.
        for m in e.children.iter().filter(|c| c.name == "series") {
            entry.series = Some(m.all_text().trim().to_string()).filter(|s| !s.is_empty());
        }
        for l in links {
            let rel = l.attr("rel").unwrap_or_default();
            let ty = l.attr("type").unwrap_or_default().to_string();
            let Some(href) = l.attr("href").and_then(|h| absolute(url, h)) else {
                continue;
            };
            if is_acquisition(rel) {
                entry.acquisitions.push(Acquisition {
                    href,
                    mime: ty,
                    rel: rel.to_string(),
                    size: l.attr("length").and_then(|n| n.parse().ok()),
                });
            } else if rel == REL_IMAGE || rel == "http://opds-spec.org/cover" {
                entry.image = Some(href);
            } else if rel == REL_THUMBNAIL || rel == "http://opds-spec.org/thumbnail" {
                entry.thumbnail = Some(href);
            } else if rel == REL_PSE_STREAM {
                entry.stream = Some(PageStream {
                    template: l.attr("href").unwrap_or_default().to_string(),
                    count: l.attr("count").and_then(|c| c.parse().ok()).unwrap_or(0),
                    last_read: l.attr("lastRead").and_then(|c| c.parse().ok()),
                    last_read_date: l.attr("lastReadDate").map(str::to_string),
                });
            } else if (rel == "alternate" || rel == "self") && ty.contains("type=entry") {
                entry.full_entry = Some(href);
            }
        }
        // The PSE template keeps its braces, so it is joined by hand.
        if let Some(s) = &mut entry.stream {
            s.template = absolute_template(url, &s.template);
        }
        feed.entries.push(entry);
    }
    Ok(feed)
}

/// A URL template made absolute without escaping its `{…}` parts.
fn absolute_template(base: &Url, template: &str) -> String {
    if template.contains("://") {
        return template.to_string();
    }
    let placeholder = template.replace('{', "__OPEN__").replace('}', "__CLOSE__");
    absolute(base, &placeholder)
        .map(|u| u.replace("__OPEN__", "{").replace("__CLOSE__", "}"))
        .unwrap_or_else(|| template.to_string())
}

/// The search template in an OpenSearch description: the Atom one, else the first.
pub fn parse_opensearch(body: &str, url: &Url) -> Result<String> {
    let root = parse_tree(body)?;
    let urls: Vec<&El> = root.all("Url").collect();
    let pick = urls
        .iter()
        .find(|u| u.attr("type").is_some_and(|t| t.contains("atom")))
        .or_else(|| urls.first())
        .and_then(|u| u.attr("template"))
        .ok_or_else(|| Error::Decode("the catalog's search description has no URL".into()))?;
    Ok(absolute_template(url, pick))
}

// ---------------------------------------------------------------------------------------------
// OPDS 2.0 (JSON).

fn s(v: &Value, key: &str) -> Option<String> {
    match v.get(key)? {
        Value::String(s) if !s.trim().is_empty() => Some(s.trim().to_string()),
        Value::Number(n) => Some(n.to_string()),
        _ => None,
    }
}

/// OPDS 2 names are a string, a language map, or an object with `name`.
fn name_of(v: &Value) -> Option<String> {
    match v {
        Value::String(s) => Some(s.clone()),
        Value::Object(o) => o
            .get("name")
            .and_then(name_of)
            .or_else(|| o.values().find_map(|x| x.as_str().map(str::to_string))),
        _ => None,
    }
}

fn names(v: Option<&Value>) -> Vec<String> {
    match v {
        Some(Value::Array(a)) => a.iter().filter_map(name_of).collect(),
        Some(other) => name_of(other).into_iter().collect(),
        None => Vec::new(),
    }
}

fn rels(link: &Value) -> Vec<String> {
    match link.get("rel") {
        Some(Value::String(r)) => vec![r.clone()],
        Some(Value::Array(a)) => a
            .iter()
            .filter_map(|r| r.as_str().map(str::to_string))
            .collect(),
        _ => Vec::new(),
    }
}

fn links(v: &Value, key: &str) -> Vec<Value> {
    v.get(key)
        .and_then(|l| l.as_array())
        .cloned()
        .unwrap_or_default()
}

fn parse_v2(body: &str, url: &Url) -> Result<Feed> {
    let doc: Value =
        serde_json::from_str(body).map_err(|e| Error::Decode(format!("the catalog: {e}")))?;
    if !doc.is_object() || (doc.get("metadata").is_none() && doc.get("links").is_none()) {
        return Err(Error::Decode("that isn't an OPDS catalog".into()));
    }
    let meta = doc.get("metadata").cloned().unwrap_or(Value::Null);
    let mut feed = Feed {
        version: Version::V2,
        title: meta.get("title").and_then(name_of).unwrap_or_default(),
        navigation: Vec::new(),
        entries: Vec::new(),
        next: None,
        search: None,
        total: meta
            .get("numberOfItems")
            .and_then(|n| n.as_u64())
            .map(|n| n as usize),
    };
    for l in links(&doc, "links") {
        let Some(href) = s(&l, "href") else { continue };
        let r = rels(&l);
        if r.iter().any(|r| r == "next") {
            feed.next = absolute(url, &href);
        } else if r.iter().any(|r| r == "search") {
            feed.search = Some(Search::Template(absolute_template(url, &href)));
        }
    }
    let add_nav = |feed: &mut Feed, list: Vec<Value>| {
        for n in list {
            if let Some(href) = s(&n, "href").and_then(|h| absolute(url, &h)) {
                feed.navigation.push(NavLink {
                    title: s(&n, "title").unwrap_or_else(|| "Untitled".into()),
                    href,
                    description: None,
                    count: n
                        .get("properties")
                        .and_then(|p| p.get("numberOfItems"))
                        .and_then(|c| c.as_u64())
                        .map(|c| c as usize),
                });
            }
        }
    };
    add_nav(&mut feed, links(&doc, "navigation"));
    let mut pubs = links(&doc, "publications");
    for g in links(&doc, "groups") {
        add_nav(&mut feed, links(&g, "navigation"));
        let group_pubs = links(&g, "publications");
        if group_pubs.is_empty() {
            continue;
        }
        // A group of publications with its own feed ("New books · more") becomes a section;
        // without one, its books are listed here.
        let more = links(&g, "links")
            .into_iter()
            .find(|l| rels(l).iter().any(|r| r == "self"))
            .and_then(|l| s(&l, "href"))
            .and_then(|h| absolute(url, &h));
        match more {
            Some(href) => feed.navigation.push(NavLink {
                title: g
                    .get("metadata")
                    .and_then(|m| m.get("title"))
                    .and_then(name_of)
                    .unwrap_or_else(|| "Untitled".into()),
                href,
                description: None,
                count: None,
            }),
            None => pubs.extend(group_pubs),
        }
    }
    for p in pubs {
        feed.entries.push(publication(&p, url));
    }
    Ok(feed)
}

fn publication(p: &Value, url: &Url) -> Entry {
    let meta = p.get("metadata").cloned().unwrap_or(Value::Null);
    let mut entry = Entry {
        id: s(&meta, "identifier").unwrap_or_default(),
        title: meta
            .get("title")
            .and_then(name_of)
            .unwrap_or_else(|| "Untitled".into()),
        authors: names(meta.get("author")),
        summary: s(&meta, "description"),
        publisher: names(meta.get("publisher")).into_iter().next(),
        published: s(&meta, "published"),
        ..Entry::default()
    };
    if let Some(series) = meta.get("belongsTo").and_then(|b| b.get("series")) {
        let first = match series {
            Value::Array(a) => a.first().cloned(),
            other => Some(other.clone()),
        };
        if let Some(first) = first {
            entry.series = name_of(&first);
            entry.series_position = s(&first, "position");
        }
    }
    for l in links(p, "links") {
        let Some(href) = s(&l, "href") else { continue };
        let ty = s(&l, "type").unwrap_or_default();
        let r = rels(&l);
        if let Some(rel) = r.iter().find(|r| is_acquisition(r)) {
            if let Some(href) = absolute(url, &href) {
                entry.acquisitions.push(Acquisition {
                    href,
                    mime: ty,
                    rel: rel.clone(),
                    size: l
                        .get("properties")
                        .and_then(|p| p.get("length"))
                        .and_then(|n| n.as_u64()),
                });
            }
        } else if r.iter().any(|r| r == REL_PSE_STREAM) {
            entry.stream = Some(PageStream {
                template: absolute_template(url, &href),
                count: l
                    .get("properties")
                    .and_then(|p| p.get("numberOfItems").or(p.get("count")))
                    .and_then(|c| c.as_u64())
                    .unwrap_or(0) as usize,
                last_read: None,
                last_read_date: None,
            });
        } else if r.iter().any(|r| r == "self") && entry.full_entry.is_none() {
            entry.full_entry = absolute(url, &href);
        }
    }
    for img in links(p, "images") {
        if let Some(href) = s(&img, "href").and_then(|h| absolute(url, &h)) {
            let width = img.get("width").and_then(|w| w.as_u64()).unwrap_or(0);
            if entry.image.is_none() {
                entry.image = Some(href.clone());
            }
            if (width > 0 && width <= 600) || entry.thumbnail.is_none() {
                entry.thumbnail = Some(href);
            }
        }
    }
    if entry.id.is_empty() {
        entry.id = entry
            .full_entry
            .clone()
            .or_else(|| entry.acquisitions.first().map(|a| a.href.clone()))
            .unwrap_or_else(|| entry.title.clone());
    }
    entry
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn search_templates() {
        assert_eq!(
            fill_search_template(
                "https://x.test/search?q={searchTerms}&p={startPage?}",
                "a b"
            ),
            "https://x.test/search?q=a%20b&p="
        );
        assert_eq!(
            fill_search_template("https://x.test/search{?query}", "dune"),
            "https://x.test/search?query=dune"
        );
        assert_eq!(
            fill_search_template("https://x.test/s?lang=en{?query}", "x"),
            "https://x.test/s?lang=en&query=x"
        );
    }

    #[test]
    fn templates_keep_their_braces() {
        let base = Url::parse("https://x.test/opds/catalog").unwrap();
        assert_eq!(
            absolute_template(&base, "/api/pages/{pageNumber}?w={maxWidth}"),
            "https://x.test/api/pages/{pageNumber}?w={maxWidth}"
        );
    }
}
