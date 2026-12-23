use lol_html::html_content::{ContentType, Element, TextChunk};
use std::error::Error;
use std::rc::Rc;
use std::sync::{atomic::AtomicUsize, Arc};

/// The deepest quote written. A page can nest them without end, and each line
/// repeats the mark of every quote around it, so the output of a page of open
/// `<blockquote>` tags grew with the square of its size. Text deeper than this
/// is quoted this deep. It is where markdown-it stops reading nested blocks.
const QUOTE_DEPTH_MAX: usize = 100;

/// The prefix of the deepest quote: two bytes for each level.
const QUOTE_PREFIX: &str = "> > > > > > > > > > > > > > > > > > > > > > > > > > > > > > > > > > > > > > > > > > > > > > > > > > > > > > > > > > > > > > > > > > > > > > > > > > > > > > > > > > > > > > > > > > > > > > > > > > > > ";
const _: () = assert!(QUOTE_PREFIX.len() == 2 * QUOTE_DEPTH_MAX);

/// The prefix of a line `depth` quotes deep.
#[inline]
fn get_quote_prefix(depth: usize) -> &'static str {
    QUOTE_PREFIX
        .get(..2 * depth.min(QUOTE_DEPTH_MAX))
        .unwrap_or(QUOTE_PREFIX)
}

// Function to handle <blockquote> elements
pub(crate) fn rewrite_blockquote_element(
    el: &mut Element,
    quote_depth: &Rc<AtomicUsize>,
) -> Result<(), Box<dyn Error + Send + Sync>> {
    quote_depth.fetch_add(1, std::sync::atomic::Ordering::Relaxed);

    if let Some(end_tag_handlers) = el.end_tag_handlers() {
        end_tag_handlers.push(Box::new({
            let quote_depth = quote_depth.clone();
            move |_end| {
                quote_depth.fetch_sub(1, std::sync::atomic::Ordering::Relaxed);

                Ok(())
            }
        }));
    }

    Ok(())
}

// Function to handle <blockquote> elements sync
pub(crate) fn rewrite_blockquote_element_send(
    el: &mut lol_html::send::Element,
    quote_depth: &Arc<AtomicUsize>,
) -> Result<(), Box<dyn Error + Send + Sync>> {
    quote_depth.fetch_add(1, std::sync::atomic::Ordering::Relaxed);

    if let Some(end_tag_handlers) = el.end_tag_handlers() {
        end_tag_handlers.push(Box::new({
            let quote_depth = quote_depth.clone();
            move |_end: &mut lol_html::html_content::EndTag<'_>| {
                quote_depth.fetch_sub(1, std::sync::atomic::Ordering::Relaxed);
                Ok(())
            }
        }));
    }

    Ok(())
}

/// Write one piece of a text node inside a quote: the quote's prefix before
/// the first piece, the text on one line, and a newline after the last piece.
///
/// `open` is true between the first and the last piece of a node. A node
/// reaches the handler in pieces cut wherever the input was cut, so a prefix
/// on each piece landed in the middle of words.
#[inline]
fn apply_quote_prefix(text_chunk: &mut TextChunk<'_>, quote_depth: &AtomicUsize, open: &mut bool) {
    let last = text_chunk.last_in_text_node();
    let started = std::mem::replace(open, !last);
    let depth = quote_depth.load(std::sync::atomic::Ordering::Relaxed);

    // Fast path: no quoting needed at depth 0
    if depth == 0 {
        return;
    }

    // This replaces the chunk, so the text handler's marker drop is lost.
    // Literal marker bytes are dropped here as well. Only text that holds one
    // is copied for it.
    let text = crate::strip_sift_markers(text_chunk.as_str());
    let mut quoted = String::new();
    if !text.is_empty() {
        let prefix = if started { "" } else { get_quote_prefix(depth) };
        quoted.reserve_exact(prefix.len() + text.len());
        quoted.push_str(prefix);
        // A line break in the source is a space between two words.
        for (i, line) in text.split(['\n', '\r']).enumerate() {
            if i != 0 {
                quoted.push(' ');
            }
            quoted.push_str(line);
        }
    } else if !last {
        // Nothing was written, so the prefix is still due.
        *open = started;
    }
    drop(text);
    text_chunk.replace(&quoted, ContentType::Html);

    if last {
        text_chunk.after("\n", ContentType::Text);
    }
}

// Function to handle text within <blockquote> elements
pub(crate) fn rewrite_blockquote_text(
    text_chunk: &mut TextChunk<'_>,
    quote_depth: &AtomicUsize,
    open: &mut bool,
) -> Result<(), Box<dyn Error + Send + Sync>> {
    apply_quote_prefix(text_chunk, quote_depth, open);
    Ok(())
}

// Function to handle text within <blockquote> elements sync
pub(crate) fn rewrite_blockquote_text_send(
    text_chunk: &mut TextChunk<'_>,
    quote_depth: &AtomicUsize,
    open: &mut bool,
) -> Result<(), Box<dyn Error + Send + Sync>> {
    apply_quote_prefix(text_chunk, quote_depth, open);
    Ok(())
}
