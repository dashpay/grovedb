//! What a commit changes of where Merks stand and of what hosts them
//! (`writer::after`), held to small views: the list is made from what
//! stands after the commit and from the view before it, and from
//! nothing else.

use std::{collections::BTreeMap, sync::Arc};

use lignin_tree::layer::{Generation, Small};

use crate::{
    txn::{HostName, Subtree},
    writer::{
        after::{changes, After, Changes, HostNode},
        stands::{Name, Standing},
    },
};

const BASE: Subtree = Subtree::new([1; 32]);
const UNDER: Subtree = Subtree::new([2; 32]);
const BELOW: Subtree = Subtree::new([3; 32]);
const MOVED: Subtree = Subtree::new([4; 32]);
const BELOW_MOVED: Subtree = Subtree::new([5; 32]);

fn generation(number: u64) -> Generation {
    Generation::new(number).expect("a generation")
}

/// The Merk of the generation `number`, hosted by the node `host`: the
/// prefix of the Merk that the node is in, its key and the place.
fn standing(number: u64, host: Option<(Subtree, &[u8], u8)>) -> Arc<Standing> {
    let generation = generation(number);
    Arc::new(Standing {
        name: Name::Made(number),
        above: Box::default(),
        generation,
        pages: None,
        flat: generation,
        flat_pages: None,
        tree_type: Small::new(&[0]),
        host: host.map(|(subtree, key, position)| HostName {
            subtree,
            key: key.into(),
            position,
        }),
        root: None,
        if_absent: false,
        cleared: false,
        host_in_pages: None,
        first: false,
        marked_in_pages: false,
    })
}

fn node(of: u64, key: &[u8], position: u8) -> Option<HostNode> {
    Some(HostNode {
        of: generation(of),
        key: key.into(),
        position,
    })
}

/// The view before each commit: the base Merk (1), a Merk (2) under
/// its node `h`, and a Merk (3) under the node `q` of that one.
fn before() -> BTreeMap<Subtree, Arc<Standing>> {
    BTreeMap::from([
        (BASE, standing(1, None)),
        (UNDER, standing(2, Some((BASE, b"h", 0)))),
        (BELOW, standing(3, Some((UNDER, b"q", 0)))),
    ])
}

/// The list of a commit that lays `after`, leaves the names of the
/// Merks under `left` and of what is below them, and after which the
/// Merks of the generations `gone` stand no more.
fn held(after: &After, left: &[Subtree], gone: &[u64]) -> Changes {
    let before = before();
    let committed = |subtree: Subtree| before.get(&subtree).cloned();
    let under_left_names = (left.iter())
        .map(|subtree| (*subtree, Arc::clone(&before[subtree])))
        .collect();
    let stands_after = |merk: &Standing| !gone.contains(&merk.generation.get());
    changes(after, &committed, under_left_names, &stands_after)
}

/// The changes of a list: each Merk with the prefix and the host it
/// had before, and those it has after.
type Shown = Vec<(
    u64,
    Option<(Subtree, Option<HostNode>)>,
    Option<(Subtree, Option<HostNode>)>,
)>;

fn shown(list: &Changes) -> Shown {
    (list.iter())
        .map(|change| {
            let of = |stands: &Option<super::super::after::Stands>| {
                (stands.as_ref()).map(|stands| (stands.subtree, stands.host.clone()))
            };
            (change.merk.get(), of(&change.before), of(&change.after))
        })
        .collect()
}

#[test]
fn a_commit_that_lays_nothing_and_leaves_no_name_changes_nothing() {
    let list = held(&After::default(), &[], &[]);
    assert_eq!(shown(&list), Vec::new());
    assert_eq!(list.after(generation(2)), None);
}

#[test]
fn a_merk_that_is_entered_stands_and_did_not() {
    let after = After {
        stands: vec![(MOVED, Some(standing(9, Some((UNDER, b"k", 1)))))],
    };
    let list = held(&after, &[], &[]);
    // Its host is named by the Merk that the node is in, which stood
    // before and stands still.
    assert_eq!(shown(&list), [(9, None, Some((MOVED, node(2, b"k", 1))))]);
    assert_eq!(list.after(generation(9)), Some(Some(MOVED)));
}

#[test]
fn a_merk_that_is_dropped_stands_no_more_and_neither_does_what_is_below_it() {
    // The commit lays nothing under the prefix of the Merk below: it
    // is in the list by the name that the commit leaves.
    let after = After {
        stands: vec![(UNDER, None)],
    };
    let list = held(&after, &[UNDER, BELOW], &[2, 3]);
    assert_eq!(
        shown(&list),
        [
            (2, Some((UNDER, node(1, b"h", 0))), None),
            (3, Some((BELOW, node(2, b"q", 0))), None),
        ]
    );
    assert_eq!(list.after(generation(2)), Some(None));
    assert_eq!(list.after(generation(3)), Some(None));
    assert_eq!(list.after(generation(1)), None);
}

#[test]
fn a_merk_that_is_laid_as_it_stood_is_no_change_and_is_answered_for() {
    let after = After {
        stands: vec![(UNDER, Some(Arc::clone(&before()[&UNDER])))],
    };
    let list = held(&after, &[], &[]);
    assert_eq!(shown(&list), Vec::new());
    assert_eq!(list.after(generation(2)), Some(Some(UNDER)));
}

#[test]
fn a_move_changes_the_host_of_the_moved_merk_and_not_of_one_that_it_carries_below() {
    // The Merk under `h` goes under a node `j`, to another prefix, and
    // the Merk below it goes with it: its host is the node `q` of the
    // same Merk, before and after.
    let after = After {
        stands: vec![
            (UNDER, None),
            (BELOW, None),
            (MOVED, Some(standing(2, Some((BASE, b"j", 0))))),
            (BELOW_MOVED, Some(standing(3, Some((MOVED, b"q", 0))))),
        ],
    };
    let list = held(&after, &[UNDER, BELOW], &[]);
    assert_eq!(
        shown(&list),
        [(
            2,
            Some((UNDER, node(1, b"h", 0))),
            Some((MOVED, node(1, b"j", 0)))
        )]
    );
    assert_eq!(list.after(generation(2)), Some(Some(MOVED)));
    assert_eq!(list.after(generation(3)), Some(Some(BELOW_MOVED)));
}

#[test]
fn the_same_node_at_another_place_is_a_change() {
    let after = After {
        stands: vec![(UNDER, Some(standing(2, Some((BASE, b"h", 1)))))],
    };
    let list = held(&after, &[], &[]);
    assert_eq!(
        shown(&list),
        [(
            2,
            Some((UNDER, node(1, b"h", 0))),
            Some((UNDER, node(1, b"h", 1)))
        )]
    );
}

#[test]
fn a_later_entry_of_a_prefix_stands_for_an_earlier_one() {
    let entered = || Some(standing(7, None));
    let taken_again = After {
        stands: vec![(MOVED, entered()), (MOVED, None)],
    };
    assert_eq!(taken_again.under(MOVED), Some(&None));
    let list = held(&taken_again, &[], &[]);
    assert_eq!(shown(&list), Vec::new());
    assert_eq!(list.after(generation(7)), None);

    let entered_again = After {
        stands: vec![(MOVED, None), (MOVED, entered())],
    };
    let list = held(&entered_again, &[], &[]);
    assert_eq!(shown(&list), [(7, None, Some((MOVED, None)))]);
}

#[test]
fn a_merk_under_a_host_whose_merk_stands_no_more_has_no_host_after() {
    // The commit lays nothing under the prefix of the host's Merk.
    let laid = After {
        stands: vec![(UNDER, None), (BELOW, Some(Arc::clone(&before()[&BELOW])))],
    };
    let list = held(&laid, &[UNDER], &[2]);
    assert_eq!(
        shown(&list),
        [
            (2, Some((UNDER, node(1, b"h", 0))), None),
            (3, Some((BELOW, node(2, b"q", 0))), Some((BELOW, None))),
        ]
    );
    // The commit lays nothing there, and the Merk that stood there
    // stands no more after it.
    let unlaid = After {
        stands: vec![(BELOW, Some(Arc::clone(&before()[&BELOW])))],
    };
    let list = held(&unlaid, &[], &[2]);
    assert_eq!(
        shown(&list),
        [(3, Some((BELOW, node(2, b"q", 0))), Some((BELOW, None)))]
    );
}

#[test]
fn a_merk_that_is_laid_and_stands_no_more_after_the_commit_is_not_in_the_list() {
    let after = After {
        stands: vec![(MOVED, Some(standing(8, None)))],
    };
    let list = held(&after, &[], &[8]);
    assert_eq!(shown(&list), Vec::new());
    assert_eq!(list.after(generation(8)), None);
}
