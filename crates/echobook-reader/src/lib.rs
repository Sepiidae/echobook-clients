//! EchoBook's reading engine: EPUB and CBZ files from anywhere, parsed safely, with no UI.
//!
//! - [`archive`]: zip access with limits and path checks, shared by every format.
//! - [`epub`]: container, package, spine and table of contents.
//! - [`content`]: XHTML chapters as blocks of styled text, with character offsets for
//!   [`echobook_core::locator::TextLocator`].
//! - [`cbz`]: comic pages in natural order.
//! - [`picture`]: image decoding with limits.
//!
//! Scripts are never run and CSS is ignored. PDF isn't supported yet.

pub mod archive;
pub mod cbz;
pub mod content;
pub mod dom;
pub mod epub;
pub mod error;
pub mod picture;
pub mod sync;

pub use cbz::Comic;
pub use content::{Block, BlockKind, Chapter, Link, Span, Style};
pub use epub::{Epub, TocEntry};
pub use error::{ReaderError, Result};
