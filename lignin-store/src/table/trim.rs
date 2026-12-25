//! Which links of a chain a trim removes (`page-table.md` T11): the rule,
//! in one place, for the table's own trim and for whoever counts what a
//! trim would remove before it asks for one.

use super::page_table::{Link, LinkKind};
use crate::alloc::Pinned;

fn is_delta(link: &Link) -> bool {
    matches!(link.kind, LinkKind::Delta(_))
}

fn is_free(link: &Link) -> bool {
    link.kind == LinkKind::Free
}

/// Says which links of `chain` a trim removes while the pins are as
/// `pinned` says: `goes[at]` for `chain[at]`. `chain` is the whole chain of
/// one page, oldest first. Returns how many links go.
///
/// **What stays is what a reader is given** (T5): a reader on a pinned
/// version, and a reader on [`Pinned::from`] or any later version.
///
/// - The **top** is the newest link at or below [`Pinned::from`] that is
///   a base image or a free link. With none, nothing goes. Every link
///   newer than the top stays, and a base image at the top stays.
/// - Each pinned version below [`Pinned::from`] has a newest link that is
///   not above it. Where that link is older than the top and is a base
///   image or a delta, it stays with the links before it back to its base
///   image: the page version a reader on that pin is given.
/// - Where it is a free link older than the top, it stays if the newest
///   older link that stays is a base image or a delta, and says to the
///   reader on that pin that the page has no version there. With no older
///   link left, or with a free link for the newest of them, the reader
///   finds as much without it.
/// - A free link at the top stays if an older link stays, and goes with
///   every older link if none does. Where the newest older link that
///   stays is itself a free link, the newest base image below the top
///   stays too: a free link is followed by a base image or by nothing
///   (T4). No reader is given that image. It is of the page version that
///   the top freed, and a pinned version at which it could be read would
///   have kept a link of that page version.
/// - Every other link older than the top goes.
///
/// With no pinned version below [`Pinned::from`] this is the simple test:
/// the links before the newest base image at or below it go, or, if a free
/// link is newer than that image and at or below it, that free link and
/// every link before it.
///
/// The chain that is left keeps the order of T4. A reader on a pinned
/// version, or on [`Pinned::from`] or a later one, is given the blocks it
/// was given before, of a page version born at the same version, or
/// nothing as before. The link that follows what a pinned reader is given
/// can be a newer one than before: no reader is on a version between the
/// two. A reader on any other version may be given another page version:
/// there is none, and whoever trims has waited for the operations that
/// could still read at one (`transactions.md` PN6).
pub(crate) fn trim_plan(chain: &[Link], pinned: &Pinned, goes: &mut Vec<bool>) -> usize {
    goes.clear();
    goes.resize(chain.len(), false);
    let top = chain
        .iter()
        .rposition(|link| link.version <= pinned.from() && !is_delta(link));
    let Some(top) = top else {
        return 0;
    };
    if top == 0 {
        // Nothing is older than the top: a free link goes, by itself.
        goes[0] = is_free(&chain[0]);
        return usize::from(goes[0]);
    }
    goes[..top].fill(true);
    // The newest link older than the top that stays. The pinned versions
    // ascend, so the links their readers find do.
    let mut stays: Option<usize> = None;
    for &pin in pinned.below() {
        if chain[top].version <= pin {
            break;
        }
        let Some(found) = chain[..top].iter().rposition(|link| link.version <= pin) else {
            continue;
        };
        if stays == Some(found) {
            continue;
        }
        if is_free(&chain[found]) {
            if !stays.is_some_and(|older| !is_free(&chain[older])) {
                continue;
            }
            goes[found] = false;
        } else {
            // A delta follows a base image or a delta (T4), so the walk
            // back ends at the base image of the page version.
            for at in (0..=found).rev() {
                goes[at] = false;
                if !is_delta(&chain[at]) {
                    break;
                }
            }
        }
        stays = Some(found);
    }
    if is_free(&chain[top]) {
        match stays {
            None => goes[top] = true,
            Some(older) if is_free(&chain[older]) => {
                let image = chain[..top].iter().rposition(|link| !is_delta(link));
                goes[image.unwrap_or(older)] = false;
            }
            Some(_) => {}
        }
    }
    goes.iter().filter(|goes| **goes).count()
}
