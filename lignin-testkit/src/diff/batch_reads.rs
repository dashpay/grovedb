//! What a batch reads before it applies an operation.
//!
//! From the fourth grove version on a whole batch looks at its
//! operations before it applies any of them
//! (`expand_backward_references_ops` in GroveDB's `batch`):
//!
//! 1. For each operation that puts a tree, the shortest path first and
//!    otherwise as they are listed, it reads the element under the key,
//!    which opens the subtree of the path. Where that element is no
//!    tree, the position is a subtree that the batch makes, and no
//!    operation at or below it reads anything from then on.
//! 2. For each operation that puts an element under a key, removes the
//!    one under it or refreshes a reference there, as the batch lists
//!    them, it reads the element under the key, which opens the subtree
//!    of the path unless an earlier read opened it. An append to a tree
//!    of flat records and a move are passed. Where the operation puts
//!    an element whatever the key holds, or removes one by a plain
//!    delete, and that element is a tree which keeps a Merk with a
//!    node, it walks every record at and below the tree: the subtree of
//!    the tree, and the subtree under each record that is the element
//!    of a tree which keeps a Merk.
//!
//! A subtree that cannot be opened ends the look, and the batch with
//! it: an operation behind it is not looked at. The first pass can end
//! it so before any walk, wherever the batch lists that operation. The
//! batch applies nothing before the look has come to its last
//! operation.
//!
//! Once the look has come to its last operation, a batch that met an
//! element which takes part in backward references, as one it puts or
//! one it displaces, plans what such elements owe each other, and reads
//! more for that: such a batch is none of this statement. Where its
//! look ended before at a subtree that cannot be opened, it never came
//! to that. What a batch reads while it applies, as a move of a tree or
//! the cleanup of a tree's delete does, is none of the statement
//! either: a cost that differs by such a read is not explained by it.
//!
//! The walk of a subtree is charged by the cost model of the storage
//! layer, whatever the engine ([`walk_of`]): the open of the subtree,
//! which is the hash calls of its path; a move to its first record;
//! for each record its stored key twice (whether the cursor stands on
//! a record, and its key), its stored key and its bytes (its value),
//! and a move to the next; and at the end one look at what is no
//! record of the subtree.
//!
//! So an engine that holds more node records at and below a tree which
//! a batch removes is charged more by the walk of those records and of
//! the subtrees under them, and by nothing else. [`looked`] replays the
//! look over what two engines hold ([`Held`]) and gives that
//! difference.

use std::collections::BTreeSet;

use grovedb::Element;
use grovedb_costs::{cost_model::StorageCostModel, OperationCost};

use crate::workload::{BatchOp, Path};

/// The cost model that the storage layer charges a cursor by.
const MODEL: StorageCostModel = StorageCostModel::V0;

/// Reads, as an operation is charged them.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Reads {
    /// The seeks.
    pub seeks: u64,
    /// The bytes loaded.
    pub loaded: u64,
    /// The hash calls.
    pub hashes: u64,
}

impl Reads {
    /// The reads among the parts of `cost`.
    pub fn of(cost: &OperationCost) -> Self {
        Reads {
            seeks: u64::from(cost.seek_count),
            loaded: cost.storage_loaded_bytes,
            hashes: u64::from(cost.hash_node_calls),
        }
    }

    /// These and `more`.
    #[must_use]
    pub fn and(self, more: Reads) -> Reads {
        Reads {
            seeks: self.seeks + more.seeks,
            loaded: self.loaded + more.loaded,
            hashes: self.hashes + more.hashes,
        }
    }

    /// What these are more than `less`. None where a part of them is
    /// less than its part of `less`.
    pub fn more_than(self, less: Reads) -> Option<Reads> {
        Some(Reads {
            seeks: self.seeks.checked_sub(less.seeks)?,
            loaded: self.loaded.checked_sub(less.loaded)?,
            hashes: self.hashes.checked_sub(less.hashes)?,
        })
    }
}

/// What the walk of one subtree is charged: `path_hashes` are the hash
/// calls of the subtree's path, and `records` the length of the key and
/// of the stored bytes of each of its records, in any order.
///
/// It is the walk of GroveDB's iterator of elements over the cursor of
/// the subtree's nodes: a move to the first record; at each record
/// whether the cursor stands on one, its key, its value, and a move to
/// the next; and whether the cursor stands on one once more, where it
/// stands on none.
pub fn walk_of(path_hashes: u64, records: impl IntoIterator<Item = (usize, usize)>) -> Reads {
    let mut cost = MODEL.cursor_move();
    for (key, stored) in records {
        let stored_key = MODEL.stored_key_len(key);
        cost += MODEL.cursor_key(Some(stored_key));
        cost += MODEL.cursor_key(Some(stored_key));
        cost += MODEL.cursor_value(Some((stored_key, stored)));
        cost += MODEL.cursor_move();
    }
    cost += MODEL.cursor_key(None);
    let walked = Reads::of(&cost);
    Reads {
        hashes: walked.hashes + path_hashes,
        ..walked
    }
}

/// The element under the key of an operation, before its batch.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Previous {
    /// Whether it is a tree.
    pub a_tree: bool,
    /// Whether it is a tree that keeps a Merk which has a node.
    pub a_merk_with_a_node: bool,
    /// Whether it takes part in backward references.
    pub takes_part: bool,
}

/// What two engines hold where a batch looks.
pub trait Held {
    /// Whether the subtree at `path` can be opened: its path is the
    /// root's, or the record of the element that hosts it is that of a
    /// tree. None where the engines do not hold the same record there.
    fn opens(&self, path: &Path) -> Option<bool>;

    /// The element under `key` in the subtree at `path`, which can be
    /// opened, as the batch reads it by the links of the Merk from its
    /// root: the inner value is none where the key holds no element.
    /// None where the engines do not show what the batch reads there.
    fn previous(&self, path: &Path, key: &[u8]) -> Option<Option<Previous>>;

    /// What the walk at and below `tree` is charged on the reference
    /// and on the candidate. None where what the engines hold there is
    /// none of this statement.
    fn walked(&self, tree: &Path) -> Option<(Reads, Reads)>;
}

/// What the look of a batch came to.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Looked {
    /// What the reference is charged more than the candidate for the
    /// walks of the look.
    pub more: Reads,
    /// The walks of the look.
    pub walks: usize,
    /// Whether the look ended at a subtree that cannot be opened.
    pub ended: bool,
}

/// The path and the key that the look reads for `op`, with the element
/// that `op` puts there. None for an operation that the look passes.
fn read_for(op: &BatchOp) -> Option<(&Path, &[u8], Option<&Element>)> {
    match op {
        BatchOp::InsertOrReplace {
            path, key, element, ..
        }
        | BatchOp::InsertOnly {
            path, key, element, ..
        }
        | BatchOp::InsertIfNotExists {
            path, key, element, ..
        }
        | BatchOp::Replace {
            path, key, element, ..
        }
        | BatchOp::Patch {
            path, key, element, ..
        } => Some((path, key, Some(element))),
        BatchOp::RefreshReference { path, key, .. }
        | BatchOp::Delete { path, key, .. }
        | BatchOp::DeleteTree { path, key, .. }
        | BatchOp::DropFlat { path, key, .. } => Some((path, key, None)),
        BatchOp::Append { .. } | BatchOp::Move { .. } => None,
    }
}

/// Whether the look walks below the tree that `op` removes or writes
/// over: a put that is made whatever the key holds, and a plain delete.
fn walks_below(op: &BatchOp) -> bool {
    matches!(
        op,
        BatchOp::InsertOrReplace { .. }
            | BatchOp::InsertOnly { .. }
            | BatchOp::Replace { .. }
            | BatchOp::Patch { .. }
            | BatchOp::Delete { .. }
    )
}

/// Whether `path` is at or below one of the subtrees `made`.
fn under(made: &BTreeSet<Path>, path: &Path) -> bool {
    (1..=path.len()).any(|len| made.contains(&path[..len]))
}

/// `path` with `key` behind it.
fn joined(path: &Path, key: &[u8]) -> Path {
    let mut joined = path.clone();
    joined.push(key.to_vec());
    joined
}

/// The look of a whole batch of `ops` over what the engines hold
/// (`held`): what the reference is charged more than the candidate for
/// its walks (the module documentation). None where the look is none of
/// this statement: the engines hold other records where the batch opens
/// a subtree or do not show the element under a key as the batch reads
/// it, a walk is none of it ([`Held::walked`]) or charges the candidate
/// more in a part, or the look comes to its last operation in a batch
/// that met an element which takes part in backward references.
pub fn looked<'a>(ops: impl IntoIterator<Item = &'a BatchOp>, held: &impl Held) -> Option<Looked> {
    let ops: Vec<&BatchOp> = ops.into_iter().collect();
    let mut made: BTreeSet<Path> = BTreeSet::new();
    let mut trees: Vec<(&Path, &[u8])> = Vec::new();
    for op in &ops {
        if let Some((path, key, Some(element))) = read_for(op)
            && element.is_any_tree()
        {
            trees.push((path, key));
        }
    }
    trees.sort_by_key(|(path, _)| path.len());
    for (path, key) in trees {
        let over_a_tree = if under(&made, path) {
            false
        } else {
            if !held.opens(path)? {
                return Some(Looked {
                    ended: true,
                    ..Looked::default()
                });
            }
            let previous = held.previous(path, key)?;
            previous.is_some_and(|previous| previous.a_tree)
        };
        if !over_a_tree {
            made.insert(joined(path, key));
        }
    }
    let mut looked = Looked::default();
    // Whether the batch plans for backward references once its look has
    // come to its last operation.
    let mut plans = false;
    for op in &ops {
        let Some((path, key, element)) = read_for(op) else {
            continue;
        };
        let puts_one = element.is_some_and(Element::supports_backward_references);
        if under(&made, path) {
            plans |= puts_one;
            continue;
        }
        if !held.opens(path)? {
            return Some(Looked {
                ended: true,
                ..looked
            });
        }
        let previous = held.previous(path, key)?;
        plans |= puts_one || previous.is_some_and(|previous| previous.takes_part);
        let Some(previous) = previous else {
            continue;
        };
        if walks_below(op) && previous.a_merk_with_a_node {
            let (reference, candidate) = held.walked(&joined(path, key))?;
            looked.more = looked.more.and(reference.more_than(candidate)?);
            looked.walks += 1;
        }
    }
    (!plans).then_some(looked)
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use grovedb::element::reference_path::ReferencePathType;

    use super::*;

    fn path(segments: &[&[u8]]) -> Path {
        segments.iter().map(|segment| segment.to_vec()).collect()
    }

    fn delete(at: &[&[u8]], key: &[u8]) -> BatchOp {
        BatchOp::Delete {
            path: path(at),
            key: key.to_vec(),
        }
    }

    fn put(at: &[&[u8]], key: &[u8], element: Element) -> BatchOp {
        BatchOp::InsertOrReplace {
            path: path(at),
            key: key.to_vec(),
            element,
        }
    }

    /// What a test says the engines hold.
    #[derive(Default)]
    struct Says {
        /// The subtrees that cannot be opened.
        closed: Vec<Path>,
        /// The subtrees where the engines hold other records.
        other: Vec<Path>,
        /// The elements, by the path of what is under them.
        elements: BTreeMap<Path, Previous>,
        /// The places where the engines do not show what the batch
        /// reads.
        untold: Vec<Path>,
        /// The walks, by their tree.
        walks: BTreeMap<Path, (Reads, Reads)>,
    }

    impl Held for Says {
        fn opens(&self, path: &Path) -> Option<bool> {
            (!self.other.contains(path)).then(|| !self.closed.contains(path))
        }

        fn previous(&self, path: &Path, key: &[u8]) -> Option<Option<Previous>> {
            let at = joined(path, key);
            (!self.untold.contains(&at)).then(|| self.elements.get(&at).copied())
        }

        fn walked(&self, tree: &Path) -> Option<(Reads, Reads)> {
            self.walks.get(tree).copied()
        }
    }

    const A_MERK: Previous = Previous {
        a_tree: true,
        a_merk_with_a_node: true,
        takes_part: false,
    };

    fn reads(seeks: u64, loaded: u64, hashes: u64) -> Reads {
        Reads {
            seeks,
            loaded,
            hashes,
        }
    }

    /// A tree `t` under `p` whose walk the reference is charged `more`
    /// for than the candidate.
    fn with_a_walk(says: &mut Says, tree: &[&[u8]], more: Reads) {
        let candidate = reads(1, 288, 1);
        says.elements.insert(path(tree), A_MERK);
        says.walks
            .insert(path(tree), (candidate.and(more), candidate));
    }

    /// The walk of a subtree with no record is its open, one move and
    /// the look at what is no record; a record adds a move, its stored
    /// key three times and its bytes.
    #[test]
    fn a_walk_is_charged_by_the_cost_model_of_the_cursor() {
        assert_eq!(walk_of(1, []), reads(1, 288, 1));
        assert_eq!(walk_of(0, [(1, 71)]), reads(2, 3 * 33 + 71 + 288, 0));
        let two = walk_of(2, [(1, 71), (17, 80)]);
        assert_eq!(two, reads(3, 3 * 33 + 71 + 3 * 49 + 80 + 288, 2));
        // A record that is the element of a tree which keeps a Merk,
        // with the subtree under it: what the reference is charged more
        // where it alone holds the record.
        let record = walk_of(0, [(1, 71)]).more_than(walk_of(0, [])).unwrap();
        assert_eq!(record.and(walk_of(1, [])), reads(2, 458, 1));
    }

    /// The walks of the operations as they are listed are added, and a
    /// subtree that cannot be opened ends the look before the walks of
    /// the operations behind it.
    #[test]
    fn the_look_ends_at_a_subtree_that_cannot_be_opened() {
        let mut says = Says::default();
        with_a_walk(&mut says, &[b"p", b"t"], reads(1, 218, 0));
        with_a_walk(&mut says, &[b"p", b"u"], reads(2, 458, 1));
        let both = [delete(&[b"p"], b"t"), delete(&[b"p"], b"u")];
        let all = looked(&both, &says).unwrap();
        assert_eq!(
            (all.more, all.walks, all.ended),
            (reads(3, 676, 1), 2, false)
        );
        says.closed.push(path(&[b"p", b"gone"]));
        let between = [
            delete(&[b"p"], b"t"),
            delete(&[b"p", b"gone"], b"k"),
            delete(&[b"p"], b"u"),
        ];
        let first = looked(&between, &says).unwrap();
        assert_eq!(
            (first.more, first.walks, first.ended),
            (reads(1, 218, 0), 1, true)
        );
        let before = [delete(&[b"p", b"gone"], b"k"), delete(&[b"p"], b"t")];
        let none = looked(&before, &says).unwrap();
        assert_eq!(
            (none.more, none.walks, none.ended),
            (Reads::default(), 0, true)
        );
    }

    /// A delete of a tree, a conditional insert and a refresh of a
    /// reference walk nothing, and neither does an operation over an
    /// element that is no tree with a node in its Merk.
    #[test]
    fn only_a_put_and_a_plain_delete_over_a_merk_with_a_node_walk() {
        let mut says = Says::default();
        with_a_walk(&mut says, &[b"p", b"t"], reads(1, 218, 0));
        let item = Element::new_item(b"v".to_vec());
        let walked = |op: BatchOp| looked(&[op], &says).unwrap().walks;
        assert_eq!(walked(delete(&[b"p"], b"t")), 1);
        assert_eq!(walked(put(&[b"p"], b"t", item.clone())), 1);
        let tree_delete = BatchOp::DeleteTree {
            path: path(&[b"p"]),
            key: b"t".to_vec(),
            tree_type: grovedb::TreeType::NormalTree,
        };
        assert_eq!(walked(tree_delete), 0);
        let conditional = BatchOp::InsertIfNotExists {
            path: path(&[b"p"]),
            key: b"t".to_vec(),
            element: item.clone(),
        };
        assert_eq!(walked(conditional), 0);
        let refresh = BatchOp::RefreshReference {
            path: path(&[b"p"]),
            key: b"t".to_vec(),
            reference: ReferencePathType::AbsolutePathReference(path(&[b"p", b"t"])),
            max_hop: None,
            flags: None,
            non_counted: false,
            trusted: false,
        };
        assert_eq!(walked(refresh), 0);
        assert_eq!(walked(delete(&[b"p"], b"none")), 0);
        let mut empty = Says::default();
        let no_node = Previous {
            a_merk_with_a_node: false,
            ..A_MERK
        };
        empty.elements.insert(path(&[b"p", b"t"]), no_node);
        assert_eq!(looked(&[delete(&[b"p"], b"t")], &empty).unwrap().walks, 0);
    }

    /// A tree put where the key holds no tree makes a subtree: an
    /// operation at or below it reads nothing, wherever the batch lists
    /// it, and so is not stopped by a subtree that cannot be opened.
    #[test]
    fn nothing_is_read_at_or_below_a_subtree_that_the_batch_makes() {
        let mut says = Says::default();
        with_a_walk(&mut says, &[b"p", b"t"], reads(1, 218, 0));
        says.closed.push(path(&[b"p", b"new"]));
        let ops = [
            put(&[b"p", b"new"], b"k", Element::new_item(b"v".to_vec())),
            put(&[b"p"], b"new", Element::empty_tree()),
            delete(&[b"p"], b"t"),
        ];
        let made = looked(&ops, &says).unwrap();
        assert_eq!((made.walks, made.ended), (1, false));
        // Over a tree the position is no subtree that the batch makes.
        says.elements.insert(path(&[b"p", b"new"]), A_MERK);
        says.walks
            .insert(path(&[b"p", b"new"]), (reads(1, 288, 1), reads(1, 288, 1)));
        let over = looked(&ops, &says).unwrap();
        assert_eq!((over.walks, over.ended), (0, true));
    }

    /// The first pass reads for every tree that the batch puts before
    /// the second walks anything: a tree put into a subtree that cannot
    /// be opened ends the look with no walk, though the batch lists it
    /// behind a delete that would walk.
    #[test]
    fn a_tree_put_into_a_subtree_that_cannot_be_opened_ends_the_look_before_any_walk() {
        let mut says = Says::default();
        with_a_walk(&mut says, &[b"p", b"t"], reads(1, 218, 0));
        says.closed.push(path(&[b"p", b"gone"]));
        let ops = [
            delete(&[b"p"], b"t"),
            put(&[b"p", b"gone"], b"k", Element::empty_tree()),
        ];
        let ended = looked(&ops, &says).unwrap();
        assert_eq!(
            (ended.more, ended.walks, ended.ended),
            (Reads::default(), 0, true)
        );
        // An item put there is read in the second pass, behind the walk.
        let item = [
            delete(&[b"p"], b"t"),
            put(&[b"p", b"gone"], b"k", Element::new_item(b"v".to_vec())),
        ];
        let behind = looked(&item, &says).unwrap();
        assert_eq!(
            (behind.more, behind.walks, behind.ended),
            (reads(1, 218, 0), 1, true)
        );
    }

    /// The look is none of the statement where the engines hold other
    /// records at a subtree it opens, where a walk is none of it or
    /// charges the candidate more, and where the batch meets an element
    /// that takes part in backward references.
    #[test]
    fn a_look_outside_the_statement_is_none() {
        let mut says = Says::default();
        with_a_walk(&mut says, &[b"p", b"t"], reads(1, 218, 0));
        let ops = [delete(&[b"p"], b"t")];
        assert!(looked(&ops, &says).is_some());
        says.other.push(path(&[b"p"]));
        assert_eq!(looked(&ops, &says), None);
        says.other.clear();
        says.walks.clear();
        assert_eq!(looked(&ops, &says), None);
        let less = (reads(1, 288, 1), reads(2, 506, 1));
        says.walks.insert(path(&[b"p", b"t"]), less);
        assert_eq!(looked(&ops, &says), None);
        with_a_walk(&mut says, &[b"p", b"t"], reads(1, 218, 0));
        says.untold.push(path(&[b"p", b"t"]));
        assert_eq!(looked(&ops, &says), None);
        says.untold.clear();
        assert!(looked(&ops, &says).is_some());
    }

    /// A batch that meets an element which takes part in backward
    /// references is none of the statement where its look comes to its
    /// last operation: by an element that it displaces, one that it
    /// puts, and one that it puts into a subtree it makes. Where the
    /// look ends before at a subtree that cannot be opened, also the
    /// subtree of that very put, it is the look of the statement.
    #[test]
    fn an_element_that_takes_part_counts_where_the_look_comes_to_its_end() {
        let mut says = Says::default();
        with_a_walk(&mut says, &[b"p", b"t"], reads(1, 218, 0));
        let taking_part = Previous {
            a_tree: false,
            a_merk_with_a_node: false,
            takes_part: true,
        };
        says.elements.insert(path(&[b"p", b"r"]), taking_part);
        let one = || Element::new_item_allowing_bidirectional_references(b"v".to_vec());
        let displaces = [delete(&[b"p"], b"t"), delete(&[b"p"], b"r")];
        assert_eq!(looked(&displaces, &says), None);
        let puts = [put(&[b"p"], b"j", one()), delete(&[b"p"], b"t")];
        assert_eq!(looked(&puts, &says), None);
        let into_a_new_tree = [
            delete(&[b"p"], b"t"),
            put(&[b"p"], b"new", Element::empty_tree()),
            put(&[b"p", b"new"], b"j", one()),
        ];
        assert_eq!(looked(&into_a_new_tree, &says), None);
        // The look ends at a subtree that cannot be opened.
        says.closed.push(path(&[b"p", b"gone"]));
        let walked = Some(Looked {
            more: reads(1, 218, 0),
            walks: 1,
            ended: true,
        });
        let before_a_refusal = [
            put(&[b"p"], b"j", one()),
            delete(&[b"p"], b"t"),
            delete(&[b"p", b"gone"], b"k"),
        ];
        assert_eq!(looked(&before_a_refusal, &says), walked);
        let at_the_refusal = [delete(&[b"p"], b"t"), put(&[b"p", b"gone"], b"j", one())];
        assert_eq!(looked(&at_the_refusal, &says), walked);
        let displaced_before = [
            delete(&[b"p"], b"r"),
            delete(&[b"p"], b"t"),
            delete(&[b"p", b"gone"], b"k"),
        ];
        assert_eq!(looked(&displaced_before, &says), walked);
    }
}
