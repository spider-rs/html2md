use lol_html::html_content::ContentType;
use lol_html::html_content::{Element, EndTag};
use std::cell::Cell;
use std::rc::Rc;
use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};
use std::sync::Arc;

/// The innermost open list: [`BULLETS`], or an ordered list, whose next
/// number sits above [`ORDERED`]. A nested list puts back the one around it
/// where it ends.
pub(crate) type LocalList = Cell<usize>;

/// [`LocalList`] for the rewriter that is `Send`. One rewriter's handlers
/// never run at the same time, so a load and a store are enough.
pub(crate) type SendList = AtomicUsize;

/// Items take a bullet. Also the state outside every list.
const BULLETS: usize = 0;
/// Set for an ordered list.
const ORDERED: usize = 1;

/// The state an `<ol>` opens with. `start` is its first number, 1 when it
/// names none that markdown can write: at most nine digits, no sign.
fn ordered(start: Option<String>) -> usize {
    let first = start
        .and_then(|s| s.trim().parse::<u32>().ok())
        .filter(|n| *n < 1_000_000_000)
        .unwrap_or(1);
    (first as usize) << 1 | ORDERED
}

/// The state after an item, and the item's own number in an ordered list.
fn item(list: usize) -> (usize, Option<usize>) {
    if list & ORDERED == 0 {
        return (list, None);
    }
    (list.saturating_add(2) | ORDERED, Some(list >> 1))
}

/// Pre-computed ordered list markers for common cases (1-20).
/// Avoids format! allocation for the most common list lengths.
const OL_MARKERS: [&str; 21] = [
    "\n0. ", "\n1. ", "\n2. ", "\n3. ", "\n4. ", "\n5. ", "\n6. ", "\n7. ", "\n8. ", "\n9. ",
    "\n10. ", "\n11. ", "\n12. ", "\n13. ", "\n14. ", "\n15. ", "\n16. ", "\n17. ", "\n18. ",
    "\n19. ", "\n20. ",
];

/// Get ordered list marker, using pre-computed for common cases.
#[inline]
fn get_ol_marker(n: usize) -> std::borrow::Cow<'static, str> {
    if n < OL_MARKERS.len() {
        std::borrow::Cow::Borrowed(OL_MARKERS[n])
    } else {
        std::borrow::Cow::Owned(format!("\n{}. ", n))
    }
}

/// Function to handle list elements and items
///
/// IMPORTANT: `list_item_start` is set to true when we emit a list marker.
/// The tag handler uses it to avoid inserting a newline before the first <p>
/// and the text handler can drop whitespace-only nodes while this is true.
#[inline]
pub(crate) fn handle_list_or_item(
    element: &mut Element,
    tag_name: &str,
    list: &Rc<LocalList>,
    list_item_start: &mut bool,
) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    match tag_name {
        "ul" | "menu" | "ol" => {
            let opened = if tag_name == "ol" {
                ordered(element.get_attribute("start"))
            } else {
                BULLETS
            };
            let around = list.get();
            list.set(opened);
            if let Some(handlers) = element.end_tag_handlers() {
                let list = list.clone();
                let restore: lol_html::EndTagHandler<'static> = Box::new(move |_end: &mut EndTag<'_>| {
                    list.set(around);
                    Ok(())
                });
                handlers.push(restore);
            }
        }
        "li" => {
            *list_item_start = true;

            let (next, number) = item(list.get());
            match number {
                Some(number) => {
                    list.set(next);
                    element.before(&get_ol_marker(number), ContentType::Text);
                }
                None => element.before("\n* ", ContentType::Text),
            }
        }
        _ => (),
    }

    Ok(())
}

/// Function to handle list elements and items (send)
///
/// IMPORTANT: `list_item_start` is set to true when we emit a list marker.
/// The tag handler uses it to avoid inserting a newline before the first <p>
/// and the text handler can drop whitespace-only nodes while this is true.
#[inline]
pub(crate) fn handle_list_or_item_send(
    element: &mut lol_html::send::Element,
    tag_name: &str,
    list: &Arc<SendList>,
    list_item_start: &mut bool,
) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    match tag_name {
        "ul" | "menu" | "ol" => {
            let opened = if tag_name == "ol" {
                ordered(element.get_attribute("start"))
            } else {
                BULLETS
            };
            let around = list.load(Relaxed);
            list.store(opened, Relaxed);
            if let Some(handlers) = element.end_tag_handlers() {
                let list = list.clone();
                let restore: lol_html::send::EndTagHandler<'static> = Box::new(move |_end: &mut EndTag<'_>| {
                    list.store(around, Relaxed);
                    Ok(())
                });
                handlers.push(restore);
            }
        }
        "li" => {
            *list_item_start = true;

            let (next, number) = item(list.load(Relaxed));
            match number {
                Some(number) => {
                    list.store(next, Relaxed);
                    element.before(&get_ol_marker(number), ContentType::Text);
                }
                None => element.before("\n* ", ContentType::Text),
            }
        }
        _ => (),
    }

    Ok(())
}
