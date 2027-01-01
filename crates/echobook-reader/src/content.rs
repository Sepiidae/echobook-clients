//! XHTML chapters turned into simple blocks of styled text that any UI can draw.
//!
//! Only structure is kept: paragraphs, headings, quotes, list items, preformatted text, images,
//! rules, emphasis and links. CSS is ignored and scripts are dropped unread, never run.
//!
//! Every block knows where its text starts in the chapter's plain text (see
//! [`echobook_core::locator`]), so a [`TextLocator`](echobook_core::locator::TextLocator) offset
//! can be turned into a block and back.

use std::collections::HashMap;

use crate::archive::{parent_dir, resolve_href};
use crate::dom::{Element, Node};

/// Inline style flags.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub struct Style {
    pub bold: bool,
    pub italic: bool,
    pub code: bool,
    pub underline: bool,
    pub strike: bool,
    /// Superscript or subscript (drawn smaller).
    pub small: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Link {
    /// Another place in the book: an entry name (empty means this chapter) and maybe an id.
    Internal {
        href: String,
        fragment: Option<String>,
    },
    /// A web address. The UI asks before opening it.
    External(String),
}

#[derive(Debug, Clone, PartialEq)]
pub struct Span {
    pub text: String,
    pub style: Style,
    pub link: Option<Link>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum BlockKind {
    Paragraph,
    /// `h1`–`h6`.
    Heading(u8),
    Quote,
    ListItem,
    Preformatted,
    /// An image: its entry name in the archive and its alternative text.
    Image {
        src: String,
        alt: String,
    },
    Rule,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Block {
    pub kind: BlockKind,
    pub spans: Vec<Span>,
    /// Where this block's text starts in [`Chapter::text`], in characters.
    pub start: usize,
    /// Length of this block's text in characters (0 for images and rules).
    pub len: usize,
}

impl Block {
    pub fn end(&self) -> usize {
        self.start + self.len
    }

    pub fn text(&self) -> String {
        self.spans.iter().map(|s| s.text.as_str()).collect()
    }
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Chapter {
    /// The chapter's entry name in the archive.
    pub href: String,
    pub title: Option<String>,
    pub blocks: Vec<Block>,
    /// Plain text: the blocks' texts joined by a blank line.
    pub text: String,
    /// Length of `text` in characters.
    pub chars: usize,
    /// Element `id` → character offset, for links and Media Overlays.
    pub ids: HashMap<String, usize>,
    /// Element `id` → character offset where its text ends.
    pub id_ends: HashMap<String, usize>,
}

impl Chapter {
    /// The block containing character `offset` (or the last block before it).
    pub fn block_at(&self, offset: usize) -> Option<usize> {
        if self.blocks.is_empty() {
            return None;
        }
        let i = self.blocks.partition_point(|b| b.start <= offset);
        Some(i.saturating_sub(1))
    }

    /// The character offset of an element id, if the chapter has it.
    pub fn offset_of(&self, id: &str) -> Option<usize> {
        self.ids.get(id).copied()
    }

    /// The characters an element's text covers, start to end.
    pub fn range_of(&self, id: &str) -> Option<(usize, usize)> {
        let start = self.offset_of(id)?;
        let end = self.id_ends.get(id).copied().unwrap_or(start).max(start);
        Some((start, end))
    }

    /// The plain text between two character offsets.
    pub fn slice(&self, start: usize, end: usize) -> String {
        self.text
            .chars()
            .skip(start)
            .take(end.saturating_sub(start))
            .collect()
    }
}

const SKIP: &[&str] = &[
    "head", "script", "style", "template", "noscript", "object", "embed", "iframe", "math",
];
const BLOCKS: &[&str] = &[
    "p",
    "div",
    "section",
    "article",
    "aside",
    "header",
    "footer",
    "nav",
    "main",
    "figure",
    "figcaption",
    "blockquote",
    "pre",
    "ul",
    "ol",
    "li",
    "dl",
    "dt",
    "dd",
    "table",
    "thead",
    "tbody",
    "tr",
    "td",
    "th",
    "caption",
    "h1",
    "h2",
    "h3",
    "h4",
    "h5",
    "h6",
    "hr",
    "address",
    "center",
    "body",
];

struct Builder<'a> {
    base_dir: &'a str,
    blocks: Vec<Block>,
    text: String,
    chars: usize,
    ids: HashMap<String, usize>,
    /// The block being filled.
    spans: Vec<Span>,
    block_chars: usize,
    /// Ids seen in the current block, with their offsets inside it.
    pending_ids: Vec<(String, usize)>,
    id_ends: HashMap<String, usize>,
    /// Ids that ended inside the current block, with their end offsets inside it.
    pending_ends: Vec<(String, usize)>,
    /// The current block needs a space before more text.
    space: bool,
}

#[derive(Clone)]
struct Ctx {
    style: Style,
    link: Option<Link>,
    kind: BlockKind,
    pre: bool,
}

/// Turn a parsed XHTML document into a chapter. `href` is its entry name, used to resolve the
/// relative links and images inside it.
pub fn chapter_from_xhtml(root: &Element, href: &str) -> Chapter {
    let base_dir = parent_dir(href);
    let mut b = Builder {
        base_dir,
        blocks: Vec::new(),
        text: String::new(),
        chars: 0,
        ids: HashMap::new(),
        spans: Vec::new(),
        block_chars: 0,
        pending_ids: Vec::new(),
        id_ends: HashMap::new(),
        pending_ends: Vec::new(),
        space: false,
    };
    let body = root.find("body").unwrap_or(root);
    let ctx = Ctx {
        style: Style::default(),
        link: None,
        kind: BlockKind::Paragraph,
        pre: false,
    };
    b.walk(body, &ctx);
    b.flush(&ctx.kind);
    // Ids at the very end point at the end of the text.
    for (id, _) in std::mem::take(&mut b.pending_ids) {
        b.ids.entry(id).or_insert(b.chars);
    }
    for (id, _) in std::mem::take(&mut b.pending_ends) {
        b.id_ends.entry(id).or_insert(b.chars);
    }
    let title = root
        .find("title")
        .map(|t| t.text())
        .filter(|t| !t.is_empty())
        .or_else(|| {
            b.blocks
                .iter()
                .find(|bl| matches!(bl.kind, BlockKind::Heading(_)))
                .map(|bl| bl.text())
        });
    Chapter {
        href: href.to_string(),
        title,
        blocks: b.blocks,
        text: b.text,
        chars: b.chars,
        ids: b.ids,
        id_ends: b.id_ends,
    }
}

impl Builder<'_> {
    fn walk(&mut self, e: &Element, ctx: &Ctx) {
        let name = e.local_name();
        if SKIP.contains(&name.as_str()) {
            return;
        }
        if let Some(id) = e.attr("id") {
            // A pending space will go before this element's text.
            let gap = usize::from(self.space && self.block_chars > 0);
            self.pending_ids
                .push((id.to_string(), self.block_chars + gap));
        }
        match name.as_str() {
            "img" | "image" => {
                let src = e
                    .attr("src")
                    .or_else(|| e.attr("xlink:href"))
                    .or_else(|| e.attr("href"));
                if let Some((src, _)) = src.and_then(|s| resolve_href(self.base_dir, s))
                    && !src.is_empty()
                {
                    self.flush(&ctx.kind);
                    let alt = e.attr("alt").unwrap_or("").to_string();
                    self.push_block(BlockKind::Image { src, alt }, Vec::new(), 0);
                }
                return;
            }
            "br" => {
                self.push_text("\n", ctx, true);
                self.space = false;
                return;
            }
            "hr" => {
                self.flush(&ctx.kind);
                self.push_block(BlockKind::Rule, Vec::new(), 0);
                return;
            }
            _ => {}
        }
        let is_block = BLOCKS.contains(&name.as_str());
        let mut inner = ctx.clone();
        match name.as_str() {
            "b" | "strong" => inner.style.bold = true,
            "i" | "em" | "cite" | "dfn" | "var" => inner.style.italic = true,
            "code" | "tt" | "kbd" | "samp" => inner.style.code = true,
            "u" | "ins" => inner.style.underline = true,
            "s" | "del" | "strike" => inner.style.strike = true,
            "sup" | "sub" | "small" => inner.style.small = true,
            "a" => {
                inner.link = e.attr("href").and_then(|h| self.link(h));
            }
            "h1" | "h2" | "h3" | "h4" | "h5" | "h6" => {
                let level = name.as_bytes()[1] - b'0';
                inner.kind = BlockKind::Heading(level);
                inner.style.bold = true;
            }
            "blockquote" => inner.kind = BlockKind::Quote,
            "li" | "dd" => inner.kind = BlockKind::ListItem,
            "pre" => {
                inner.kind = BlockKind::Preformatted;
                inner.pre = true;
                inner.style.code = true;
            }
            "dt" | "th" => inner.style.bold = true,
            _ => {}
        }
        if is_block {
            self.flush(&ctx.kind);
        }
        for child in &e.children {
            match child {
                Node::Element(c) => self.walk(c, &inner),
                Node::Text(t) => self.push_text(t, &inner, inner.pre),
            }
        }
        if is_block {
            self.flush(&inner.kind);
        }
        if let Some(id) = e.attr("id") {
            if self.block_chars > 0 {
                self.pending_ends.push((id.to_string(), self.block_chars));
            } else {
                self.id_ends.entry(id.to_string()).or_insert(self.chars);
            }
        }
    }

    fn link(&self, href: &str) -> Option<Link> {
        let lower = href.trim().to_ascii_lowercase();
        if lower.starts_with("http://") || lower.starts_with("https://") {
            return Some(Link::External(href.trim().to_string()));
        }
        let (href, fragment) = resolve_href(self.base_dir, href)?;
        Some(Link::Internal { href, fragment })
    }

    fn push_text(&mut self, raw: &str, ctx: &Ctx, verbatim: bool) {
        let mut out = String::new();
        if verbatim {
            out.push_str(raw);
        } else {
            for c in raw.chars() {
                // Every kind of whitespace collapses, non-breaking spaces included, as in the
                // server's text normalisation (Python's `\s`).
                if c.is_whitespace() {
                    self.space = true;
                } else {
                    if self.space && self.block_chars + out.chars().count() > 0 {
                        out.push(' ');
                    }
                    self.space = false;
                    out.push(c);
                }
            }
        }
        if out.is_empty() {
            return;
        }
        self.block_chars += out.chars().count();
        match self.spans.last_mut() {
            Some(last) if last.style == ctx.style && last.link == ctx.link => {
                last.text.push_str(&out)
            }
            _ => self.spans.push(Span {
                text: out,
                style: ctx.style,
                link: ctx.link.clone(),
            }),
        }
    }

    /// End the current block, if it has any text.
    fn flush(&mut self, kind: &BlockKind) {
        self.space = false;
        // Drop trailing line breaks and spaces.
        while let Some(last) = self.spans.last_mut() {
            let trimmed = last.text.trim_end_matches([' ', '\n']).len();
            let removed = last.text[trimmed..].chars().count();
            last.text.truncate(trimmed);
            self.block_chars -= removed;
            if last.text.is_empty() {
                self.spans.pop();
            } else {
                break;
            }
        }
        if self.spans.is_empty() {
            self.block_chars = 0;
            // Ids in an empty block belong to whatever comes next.
            for p in &mut self.pending_ids {
                p.1 = 0;
            }
            for (id, _) in std::mem::take(&mut self.pending_ends) {
                self.id_ends.entry(id).or_insert(self.chars);
            }
            return;
        }
        let spans = std::mem::take(&mut self.spans);
        let len = std::mem::take(&mut self.block_chars);
        self.push_block(kind.clone(), spans, len);
    }

    fn push_block(&mut self, kind: BlockKind, spans: Vec<Span>, len: usize) {
        if len > 0 && !self.text.is_empty() {
            self.text.push_str("\n\n");
            self.chars += 2;
        }
        let start = self.chars;
        for (id, local) in std::mem::take(&mut self.pending_ids) {
            self.ids.entry(id).or_insert(start + local.min(len));
        }
        for (id, local) in std::mem::take(&mut self.pending_ends) {
            self.id_ends.entry(id).or_insert(start + local.min(len));
        }
        for s in &spans {
            self.text.push_str(&s.text);
        }
        self.chars += len;
        self.blocks.push(Block {
            kind,
            spans,
            start,
            len,
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dom::parse;

    fn chapter(body: &str) -> Chapter {
        let doc = format!(
            r#"<html xmlns="http://www.w3.org/1999/xhtml"><head><title>T</title>
               <script>alert("never")</script><style>p{{}}</style></head><body>{body}</body></html>"#
        );
        chapter_from_xhtml(&parse(&doc).unwrap(), "OEBPS/text/ch1.xhtml")
    }

    #[test]
    fn blocks_text_and_offsets() {
        let c = chapter(
            r#"<h1 id="top">Chapter   One</h1>
               <p id="p1">It was a <em>dark</em> and <b>stormy</b>
                  night.</p>
               <div><p>Nested <a href="ch2.xhtml#x">link</a></p></div>
               <img src="../images/fig.png" alt="A figure"/>
               <p>Line<br/>break</p>
               <script>document.write("no")</script>"#,
        );
        assert_eq!(c.title.as_deref(), Some("T"));
        assert_eq!(
            c.text,
            "Chapter One\n\nIt was a dark and stormy night.\n\nNested link\n\nLine\nbreak"
        );
        assert_eq!(c.chars, c.text.chars().count());
        assert!(!c.text.contains("no\""));
        assert_eq!(c.blocks[0].kind, BlockKind::Heading(1));
        assert_eq!(c.blocks[1].spans.len(), 5);
        assert!(c.blocks[1].spans[1].style.italic);
        assert_eq!(c.blocks[1].start, 13);
        assert_eq!(
            c.slice(c.blocks[1].start, c.blocks[1].end()),
            c.blocks[1].text()
        );
        assert_eq!(
            c.blocks[2].spans[1].link,
            Some(Link::Internal {
                href: "OEBPS/text/ch2.xhtml".into(),
                fragment: Some("x".into())
            })
        );
        assert_eq!(
            c.blocks[3].kind,
            BlockKind::Image {
                src: "OEBPS/images/fig.png".into(),
                alt: "A figure".into()
            }
        );
        assert_eq!(c.offset_of("top"), Some(0));
        assert_eq!(c.range_of("top"), Some((0, 11)));
        assert_eq!(c.range_of("p1"), Some((13, 44)));
        assert_eq!(c.offset_of("p1"), Some(13));
        assert_eq!(c.block_at(0), Some(0));
        assert_eq!(c.block_at(14), Some(1));
        assert_eq!(c.block_at(10_000), Some(c.blocks.len() - 1));
    }

    #[test]
    fn links_to_the_web_and_scripts() {
        let c = chapter(
            r##"<p><a href="https://example.com">web</a> <a href="javascript:evil()">js</a>
               <a href="#n1">note</a></p>"##,
        );
        let links: Vec<_> = c.blocks[0].spans.iter().map(|s| s.link.clone()).collect();
        assert_eq!(links[0], Some(Link::External("https://example.com".into())));
        assert!(
            links
                .iter()
                .all(|l| !matches!(l, Some(Link::External(u)) if u.contains("javascript")))
        );
        assert!(links.contains(&Some(Link::Internal {
            href: String::new(),
            fragment: Some("n1".into())
        })));
    }

    #[test]
    fn preformatted_text_keeps_its_spaces() {
        let c = chapter("<pre>a  b\n  c</pre><p>  x  </p>");
        assert_eq!(c.blocks[0].text(), "a  b\n  c");
        assert_eq!(c.blocks[1].text(), "x");
    }
}
