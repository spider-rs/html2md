use lol_html::html_content::{ContentType, Element, TextChunk};
use std::error::Error;
use std::rc::Rc;
use std::sync::{atomic::AtomicUsize, Arc};

/// The deepest quote written. A page can nest them without end, and each line
/// repeats the mark of every quote around it, so the output of a page of open
/// `<blockquote>` tags grew with the square of its size. Text deeper than this
/// is quoted this deep.
const QUOTE_DEPTH_MAX: usize = 16;

/// The prefix of the deepest quote: two bytes for each level.
const QUOTE_PREFIX: &str = "> > > > > > > > > > > > > > > > ";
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

/// Apply quote prefixes to text lines without allocating a Vec.
#[inline]
fn apply_quote_prefix(text_chunk: &mut TextChunk<'_>, quote_depth: &AtomicUsize) {
    let depth = quote_depth.load(std::sync::atomic::Ordering::Relaxed);

    // Fast path: no quoting needed at depth 0
    if depth == 0 {
        return;
    }

    let quote_prefix = get_quote_prefix(depth);
    // This replaces the chunk, so the text handler's marker drop is lost.
    // Drop literal marker bytes here as well.
    // Only text that holds a marker byte is copied.
    // One scan counts the newlines for the capacity estimate and finds any
    // marker byte.
    let raw = text_chunk.as_str();
    let mut newline_count = 0usize;
    let mut has_marker = false;
    for &b in raw.as_bytes() {
        newline_count += usize::from(b == b'\n');
        has_marker |= crate::is_sift_marker(b);
    }
    let stripped: String;
    let text: &str = if has_marker {
        stripped = crate::strip_sift_markers(raw).into_owned();
        &stripped
    } else {
        raw
    };
    let last = text_chunk.last_in_text_node();
    let estimated_size = text.len() + quote_prefix.len() * (newline_count + 1);
    let mut modified_text = String::with_capacity(estimated_size);

    let mut lines = text.lines().peekable();
    let mut i = 0usize;
    while let Some(line) = lines.next() {
        if i >= 1 && lines.peek().is_none() {
            modified_text.push_str(line);
        } else {
            modified_text.push_str(quote_prefix);
            modified_text.push_str(line);
        }
        i += 1;
    }

    text_chunk.replace(&modified_text, ContentType::Html);

    if last {
        text_chunk.after("\n", ContentType::Text);
    }
}

// Function to handle text within <blockquote> elements
pub(crate) fn rewrite_blockquote_text(
    text_chunk: &mut TextChunk<'_>,
    quote_depth: &AtomicUsize,
) -> Result<(), Box<dyn Error + Send + Sync>> {
    apply_quote_prefix(text_chunk, quote_depth);
    Ok(())
}

// Function to handle text within <blockquote> elements sync
pub(crate) fn rewrite_blockquote_text_send(
    text_chunk: &mut TextChunk<'_>,
    quote_depth: &AtomicUsize,
) -> Result<(), Box<dyn Error + Send + Sync>> {
    apply_quote_prefix(text_chunk, quote_depth);
    Ok(())
}
