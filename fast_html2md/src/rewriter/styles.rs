use lol_html::html_content::{ContentType::Text, Element, TextChunk};
use lol_html::HandlerTypes;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering::Relaxed};
use std::sync::Arc;

/// Two bits of [`Styles::waiting`] each. Zero is no mark.
const MARKS: [&str; 4] = ["", "**", "*", "~~"];

/// The marks of the open `<b>`, `<i>` and the like that hold nothing yet.
///
/// An icon is an empty tag: `<i class="icon-cart"></i>`. A mark written when
/// the tag opens cannot be taken back, so it waits here for the first thing
/// written inside. A tag that ends first writes no mark at all.
///
/// One rewriter's handlers never run at the same time, so a load and a store
/// are enough, and one type serves the rewriter that is `Send` and the one
/// that is not.
#[derive(Default)]
pub(crate) struct Styles {
    /// The marks that wait, two bits each, the innermost in the lowest.
    waiting: AtomicU64,
    /// The number the last tag got. The first is 1.
    last: AtomicU32,
    /// Every tag up to this number has its opening mark in the output.
    written: AtomicU32,
    /// How many elements around this point are removed with their content.
    removed: AtomicU32,
}

impl Styles {
    /// The marks to write before what comes next, as [`Self::waiting`] held
    /// them: read them outermost first with [`marks`].
    #[inline]
    fn take(&self) -> Option<u64> {
        let waiting = self.waiting.load(Relaxed);
        if waiting == 0 || self.removed.load(Relaxed) != 0 {
            return None;
        }
        self.waiting.store(0, Relaxed);
        self.written.store(self.last.load(Relaxed), Relaxed);
        Some(waiting)
    }

    /// Write the waiting marks before an element that writes something.
    #[inline]
    pub(crate) fn before_element<H: HandlerTypes>(&self, el: &mut Element<'_, '_, H>, tag: &str) {
        if self.waiting.load(Relaxed) != 0 && !quiet(tag) && !el.removed() {
            self.write(el);
        }
    }

    fn write<H: HandlerTypes>(&self, el: &mut Element<'_, '_, H>) {
        if let Some(waiting) = self.take() {
            for mark in marks(waiting) {
                el.before(mark, Text);
            }
        }
    }

    /// Write the waiting marks before a piece of text that is written.
    #[inline]
    pub(crate) fn before_text(&self, chunk: &mut TextChunk<'_>) {
        if self.waiting.load(Relaxed) != 0 && !chunk.as_str().is_empty() {
            if let Some(waiting) = self.take() {
                for mark in marks(waiting) {
                    chunk.before(mark, Text);
                }
            }
        }
    }

    /// A tag opens: its mark waits. The number is for [`Self::end`].
    fn open<H: HandlerTypes>(&self, el: &mut Element<'_, '_, H>, mark: usize) -> u32 {
        if self.waiting.load(Relaxed) >> (u64::BITS - 2) != 0 {
            self.write(el);
        }
        self.waiting
            .store(self.waiting.load(Relaxed) << 2 | mark as u64, Relaxed);
        let number = self.last.load(Relaxed).wrapping_add(1);
        self.last.store(number, Relaxed);
        number
    }

    /// The tag with this number ends. True when its opening mark is written,
    /// so the closing one is due.
    fn end(&self, number: u32) -> bool {
        if number <= self.written.load(Relaxed) {
            return true;
        }
        // The tags inside it that never ended wait above it. They go too.
        let Some(inside) = self.last.load(Relaxed).checked_sub(number) else {
            return false;
        };
        self.last.store(number - 1, Relaxed);
        let waiting = self.waiting.load(Relaxed);
        self.waiting
            .store(waiting.checked_shr(2 * (inside + 1)).unwrap_or(0), Relaxed);
        false
    }
}

/// The marks held in `waiting`, outermost first. Read from the bits, so
/// writing them makes no list.
#[inline]
fn marks(waiting: u64) -> impl Iterator<Item = &'static str> {
    let count = (u64::BITS - waiting.leading_zeros()).div_ceil(2);
    (0..count)
        .rev()
        .filter_map(move |n| MARKS.get((waiting >> (2 * n)) as usize & 3).copied())
}

/// Tags that write nothing themselves, so a mark can go on waiting.
fn quiet(tag: &str) -> bool {
    mark_of(tag) != 0 || matches!(tag, "span" | "svg" | "g" | "path" | "use" | "circle" | "rect" | "line" | "polyline" | "polygon")
}

/// Where the tag's mark is in [`MARKS`].
fn mark_of(tag: &str) -> usize {
    match tag {
        "b" | "strong" => 1,
        "i" | "em" => 2,
        "s" | "del" => 3,
        _ => 0,
    }
}

macro_rules! style_fns {
    ($style:ident, $removed:ident, $element:ty, $handler:ty) => {
        /// Rewrite the elements that need a mark on both sides.
        pub(crate) fn $style(el: &mut $element, tag_name: &str, styles: &Arc<Styles>) {
            let mark = mark_of(tag_name);
            if mark == 0 || styles.removed.load(Relaxed) != 0 || !el.can_have_content() {
                return;
            }
            let number = styles.open(el, mark);
            if let Some(handlers) = el.end_tag_handlers() {
                let styles = styles.clone();
                let close: $handler = Box::new(move |end| {
                    if styles.end(number) {
                        end.after(MARKS.get(mark).copied().unwrap_or_default(), Text);
                    }
                    Ok(())
                });
                handlers.push(close);
            }
        }

        /// The element is removed with its content, so nothing inside it is
        /// written, though its handlers run.
        pub(crate) fn $removed(el: &mut $element, styles: &Arc<Styles>) {
            if let Some(handlers) = el.end_tag_handlers() {
                styles.removed.fetch_add(1, Relaxed);
                let styles = styles.clone();
                let close: $handler = Box::new(move |_end| {
                    styles.removed.fetch_sub(1, Relaxed);
                    Ok(())
                });
                handlers.push(close);
            }
        }
    };
}

style_fns!(
    rewrite_style_element,
    removed_element,
    Element<'_, '_>,
    lol_html::EndTagHandler<'static>
);
style_fns!(
    rewrite_style_element_send,
    removed_element_send,
    lol_html::send::Element<'_, '_>,
    lol_html::send::EndTagHandler<'static>
);
