//! The refusals of the writer that state a subtree by its name. Those
//! of a batch leave nothing of the batch taken: the refusals of a batch
//! that moves a subtree, with what a move finds below the Merk it
//! moves, and those of an enter, of a write under a subtree that is
//! removed under if it is entered, and of a kept value that names no
//! read. Those of a commit are of a subtree that was entered if it was
//! absent.
//!
//! A batch that states something of a subtree is held to the check of
//! a batch's form before the writer looks at what stands, so the
//! refusals of a move's form come from that check. The others are the
//! writer's own: where the moves are planned against what stands, and
//! where each is made.

use lignin_tree::layer::{Handle, Identity, Record};

use super::{
    cell, hosted_as_entered,
    looks::{apply, entered, merk, pages},
    put, Pages, X, Z,
};
use crate::{
    txn::{
        Batch, BatchError, Column, HostName, HostNode, HostPut, Hosted, MerkWrite, NodePut,
        RecordWrite, RootPut, Subtree, SubtreeWrite, Unit, ValuePut,
    },
    writer::{
        Base, Committed, Namespaces, PagesEntry, PagesHosted, Session, Staged, Txn, WriterError,
    },
};

/// The prefix that a tree is moved to.
pub(super) const T: Subtree = Subtree::new([30; 32]);
/// A prefix that nothing is entered under.
pub(super) const N: Subtree = Subtree::new([31; 32]);
/// The prefix of the tree that a transaction makes under the node `e`
/// of `X`.
pub(super) const P: Subtree = Subtree::new([40; 32]);
/// The prefix of the tree under the node `s` of that tree.
pub(super) const W: Subtree = Subtree::new([42; 32]);
/// The prefix of the tree under the node `s` of the tree under `W`: it
/// comes before `W` in the order of the prefixes.
const V: Subtree = Subtree::new([41; 32]);
/// The prefix of a tree under the node `f` of `X`, beside the others.
const S: Subtree = Subtree::new([43; 32]);
/// The prefix of the tree that the pages of [`Deeper`] have under the
/// node `s` of `Z`.
const D: Subtree = Subtree::new([44; 32]);
/// The prefixes that the trees below a moved one are brought to.
const W2: Subtree = Subtree::new([52; 32]);
const V2: Subtree = Subtree::new([51; 32]);

pub(super) const TO_P: [Subtree; 1] = [P];
const TO_W: [Subtree; 1] = [W];
const TO_V: [Subtree; 1] = [V];
const TO_S: [Subtree; 1] = [S];
pub(super) const TO_T: [Subtree; 1] = [T];
/// What an element names that has the moved tree at its second place.
const SECOND: [Subtree; 2] = [N, T];

/// The put of the element under `key`, which names the Merks `hosted`.
pub(super) fn element<'a>(key: &'a [u8], hosted: &'a [Subtree]) -> NodePut<'a> {
    NodePut {
        hosted: Hosted::Set(hosted),
        ..put(key, &[3; 32], ValuePut::Value(b"tree"), None)
    }
}

/// The put of a node that is no element.
pub(super) fn leaf() -> [NodePut<'static>; 1] {
    [put(b"n", &[4; 32], ValuePut::Value(b"v"), None)]
}

/// A change set of `subtree` that puts `nodes` and states the key of
/// its root.
pub(super) fn rooted<'a>(
    subtree: Subtree,
    nodes: &'a [NodePut<'a>],
    root: &'a [u8],
) -> MerkWrite<'a> {
    MerkWrite {
        root: RootPut::Set(Some(root)),
        ..merk(subtree, nodes, &[])
    }
}

/// The node `k` of `X`, as the host that a move states at `position`.
fn at_k(position: u8) -> HostPut<'static> {
    HostPut {
        subtree: X,
        key: b"k",
        position,
    }
}

fn moved_to<'a>(
    from: Subtree,
    to: Subtree,
    host: HostPut<'a>,
    read: Option<Handle>,
    below: &'a [(Subtree, Subtree)],
) -> SubtreeWrite<'a> {
    SubtreeWrite::Move {
        from,
        to,
        host,
        read: read.map(Handle::carried),
        below,
    }
}

/// The move of the tree under `from` to `T`, under the node `k` of `X`
/// at its first place, with what the move names below.
pub(super) fn moving<'a>(
    from: Subtree,
    read: Option<Handle>,
    below: &'a [(Subtree, Subtree)],
) -> SubtreeWrite<'a> {
    moved_to(from, T, at_k(0), read, below)
}

pub(super) fn enter<'a>(subtree: Subtree, under: Subtree, key: &'a [u8]) -> SubtreeWrite<'a> {
    SubtreeWrite::Enter {
        subtree,
        tree_type: &[0],
        host: Some(HostPut {
            subtree: under,
            key,
            position: 0,
        }),
    }
}

/// How a batch ended: what its application gave, whether the
/// transaction has written nothing afterwards, and what its commit
/// gave.
type Ended = (
    Result<(), WriterError>,
    bool,
    Result<Committed, WriterError>,
);

/// How a batch ends on a transaction that has written nothing.
fn ended(
    subtrees: &[SubtreeWrite<'_>],
    merks: &[MerkWrite<'_>],
    records: &[RecordWrite<'_>],
) -> Ended {
    let session = Session::over(3).unwrap();
    let pages = pages();
    let txn = session.begin();
    let applied = apply(&txn, &pages, subtrees, merks, records);
    (applied, txn.is_empty(), txn.commit())
}

/// How a batch ends that is refused as `refused` and of which nothing
/// is taken.
fn refused(refused: BatchError) -> Ended {
    let applied = Err(WriterError::Batch(refused));
    (applied, true, Ok(Committed::Empty))
}

/// What the form of a batch refuses beside a move, on the move of the
/// tree that the pages have under the node `h` of `X`: the batch as it
/// stands is taken, and each batch that differs from it in one
/// statement is refused by its name, with nothing of it taken. The last
/// of them has the one statement that the form leaves beside a move,
/// and is refused for what stands.
#[test]
fn a_batch_of_moves_is_refused_for_its_form_with_nothing_taken() {
    let host = [element(b"k", &TO_T)];
    let misplaced = [element(b"k", &SECOND)];
    let other = [put(b"j", &[4; 32], ValuePut::Value(b"v"), None)];
    let leaf = leaf();
    let gone: [&[u8]; 1] = [b"h"];
    let read = Some(cell(1));
    let plain = moving(Z, read, &[]);
    let above = merk(X, &host, &gone);
    let twice = |subtree| BatchError::SubtreeTwice { subtree };
    let moved = |subtree| BatchError::Moved { subtree };
    let no_host = BatchError::MoveHost { subtree: Z };
    let anew = |subtree| SubtreeWrite::Convert {
        subtree,
        tree_type: &[1],
        position: None,
    };
    let made = |subtree| SubtreeWrite::Enter {
        subtree,
        tree_type: &[0],
        host: None,
    };
    let in_merk = |subtree| HostPut {
        subtree,
        key: b"k",
        position: 0,
    };
    let aux = |subtree| RecordWrite::put(Column::Aux, subtree, b"a", b"v");
    let h = HostNode {
        subtree: X,
        key: b"h",
    };

    let taken = ended(&[plain], &[above], &[]);
    assert_eq!(taken, (Ok(()), false, Ok(Committed::Published(1))));

    type Case<'a> = (
        &'static str,
        Vec<SubtreeWrite<'a>>,
        Vec<MerkWrite<'a>>,
        Vec<RecordWrite<'a>>,
        BatchError,
    );
    let cases: Vec<Case<'_>> = vec![
        (
            "two moves take from one prefix",
            vec![plain, moved_to(Z, N, at_k(0), read, &[])],
            vec![above],
            vec![],
            twice(Z),
        ),
        (
            "a move names its own prefix below",
            vec![moving(Z, read, &[(Z, N)])],
            vec![above],
            vec![],
            twice(Z),
        ),
        (
            "two prefixes are brought to one",
            vec![moving(Z, read, &[(N, T)])],
            vec![above],
            vec![],
            twice(T),
        ),
        (
            "no change set of the host's Merk",
            vec![plain],
            vec![],
            vec![],
            no_host.clone(),
        ),
        (
            "no node under the host's key",
            vec![plain],
            vec![merk(X, &other, &gone)],
            vec![],
            no_host.clone(),
        ),
        (
            "the node names the Merk at another place",
            vec![plain],
            vec![merk(X, &misplaced, &gone)],
            vec![],
            no_host,
        ),
        (
            "the host is in the Merk that is taken",
            vec![moved_to(Z, T, in_merk(Z), read, &[])],
            vec![merk(Z, &host, &[])],
            vec![],
            moved(Z),
        ),
        (
            "the host is in the Merk that is brought",
            vec![moved_to(Z, T, in_merk(T), read, &[])],
            vec![merk(T, &host, &[])],
            vec![],
            moved(T),
        ),
        (
            "the tree that is taken is stated anew",
            vec![plain, anew(Z)],
            vec![above],
            vec![],
            BatchError::ConvertMoved { subtree: Z },
        ),
        (
            "a tree is stated anew where one is brought",
            vec![anew(T), plain],
            vec![above],
            vec![],
            BatchError::ConvertMoved { subtree: T },
        ),
        (
            "the tree that is taken is cleared",
            vec![SubtreeWrite::Clear { subtree: Z }, plain],
            vec![above],
            vec![],
            moved(Z),
        ),
        (
            "the tree that is taken is dropped",
            vec![plain, SubtreeWrite::Drop { subtree: Z }],
            vec![above],
            vec![],
            moved(Z),
        ),
        (
            "the tree that is taken is dropped if it is entered",
            vec![
                plain,
                SubtreeWrite::DropIfEntered {
                    subtree: Z,
                    host: h,
                },
            ],
            vec![above],
            vec![],
            moved(Z),
        ),
        (
            "a tree is entered where one is brought",
            vec![plain, made(T)],
            vec![above],
            vec![],
            moved(T),
        ),
        (
            "a tree is cleared where one is brought",
            vec![plain, SubtreeWrite::Clear { subtree: T }],
            vec![above],
            vec![],
            moved(T),
        ),
        (
            "nodes are removed if a tree is entered where one is brought",
            vec![plain, SubtreeWrite::RemoveIfEntered { subtree: T }],
            vec![above],
            vec![],
            moved(T),
        ),
        (
            "a tree is said not to hang where one is brought",
            vec![
                plain,
                SubtreeWrite::NotUnder {
                    subtree: T,
                    host: h,
                },
            ],
            vec![above],
            vec![],
            moved(T),
        ),
        (
            "a change set of the Merk that is taken",
            vec![plain],
            vec![above, merk(Z, &leaf, &[])],
            vec![],
            moved(Z),
        ),
        (
            "a change set of the Merk that is brought",
            vec![plain],
            vec![above, merk(T, &leaf, &[])],
            vec![],
            moved(T),
        ),
        (
            "a flat record under the prefix that is taken from",
            vec![plain],
            vec![above],
            vec![RecordWrite::delete(Column::Meta, Z, b"a")],
            moved(Z),
        ),
        (
            "a flat record under the prefix that is brought to",
            vec![plain],
            vec![above],
            vec![aux(T)],
            moved(T),
        ),
        // The one statement that the form leaves beside a move: the
        // drop of what stands where a tree is brought. Nothing stands
        // there.
        (
            "a drop where a tree is brought and none stands",
            vec![SubtreeWrite::Drop { subtree: T }, plain],
            vec![above],
            vec![],
            BatchError::NotEntered { subtree: T },
        ),
    ];
    let mut failed = Vec::new();
    for (name, subtrees, merks, records, refusal) in cases {
        let ended = ended(&subtrees, &merks, &records);
        if ended != refused(refusal) {
            failed.push(format!("{name}: {ended:?}"));
        }
    }
    assert!(failed.is_empty(), "{failed:#?}");
}

/// Makes the tree `P` under the node `e` of `X` with a node, with
/// `levels` above one the tree `W` under its node `s`, and with
/// `levels` above two the tree `V` under the node `s` of `W`. With
/// `beside`, the tree `S` under the node `f` of `X` as well.
pub(super) fn make(txn: &Txn<'_>, pages: &Pages, levels: usize, beside: bool) {
    let leaf = leaf();
    let above = [element(b"e", &TO_P)];
    let merks = [merk(X, &above, &[]), rooted(P, &leaf, b"n")];
    apply(txn, pages, &[enter(P, X, b"e")], &merks, &[]).expect("a tree");
    let hosts = [element(b"s", &TO_W)];
    if levels > 1 {
        let merks = [
            merk(X, &above, &[]),
            rooted(P, &hosts, b"n"),
            rooted(W, &leaf, b"n"),
        ];
        apply(txn, pages, &[enter(W, P, b"s")], &merks, &[]).expect("a tree under the tree");
    }
    if levels > 2 {
        let under = [element(b"s", &TO_V)];
        let merks = [
            merk(X, &above, &[]),
            rooted(P, &hosts, b"n"),
            rooted(W, &under, b"n"),
            rooted(V, &leaf, b"n"),
        ];
        apply(txn, pages, &[enter(V, W, b"s")], &merks, &[]).expect("a tree under that tree");
    }
    if beside {
        let above = [element(b"f", &TO_S)];
        let merks = [merk(X, &above, &[]), rooted(S, &leaf, b"n")];
        apply(txn, pages, &[enter(S, X, b"f")], &merks, &[]).expect("a tree beside the tree");
    }
}

/// How a batch ended on a transaction that had made trees: what its
/// application gave, the prefixes under which the transaction has a
/// subtree afterwards, and what its commit named in the group.
type EndedOver = (Result<(), WriterError>, Vec<Subtree>, String);

/// How the batch `batch` ends on a transaction that made the trees of
/// [`make`], or with no batch how that transaction ends.
fn ended_over(
    levels: usize,
    beside: bool,
    batch: Option<(&[SubtreeWrite<'_>], &[MerkWrite<'_>])>,
) -> EndedOver {
    let session = Session::over(3).unwrap();
    let pages = pages();
    let txn = session.begin();
    make(&txn, &pages, levels, beside);
    let applied = match batch {
        Some((subtrees, merks)) => apply(&txn, &pages, subtrees, merks, &[]),
        None => Ok(()),
    };
    let stands = [P, W, V, S, T, W2, V2].into_iter();
    let stands = stands.filter(|subtree| entered(&txn, &pages, *subtree));
    let stands: Vec<Subtree> = stands.collect();
    assert_eq!(txn.commit(), Ok(Committed::Published(1)));
    (applied, stands, format!("{:?}", session.group_named()))
}

/// The refusals of a move that the writer makes of what stands, on the
/// move of a tree that the transaction made itself: where the tree does
/// not hang at the host that the move states, where the move names a
/// tree below that is not below, where a tree below is left unnamed or
/// is named without the trees between, and where the batch drops or
/// clears a tree above or below the moved one. Each is refused by its
/// name and nothing of its batch is taken: the transaction has the
/// subtrees that it had, and its commit names the group that it names
/// where the batch was never applied.
#[test]
fn a_batch_of_moves_is_refused_for_what_stands_with_nothing_taken() {
    let host = [element(b"k", &TO_T)];
    let second = [element(b"k", &SECOND)];
    let gone: [&[u8]; 1] = [b"e"];
    let above = merk(X, &host, &gone);
    let plain = moving(P, None, &[]);
    let s = HostNode {
        subtree: P,
        key: b"s",
    };

    // The histories without a batch: each ends the same way twice.
    for (levels, beside) in [(1, false), (2, false), (3, false), (1, true)] {
        let without = ended_over(levels, beside, None);
        assert_eq!(without, ended_over(levels, beside, None));
        assert_eq!(without.0, Ok(()));
    }

    // The moves that are made: of the tree alone, of the tree with
    // every tree below it named, and of the tree with a prefix named
    // below under which nothing is entered.
    type Made<'a> = (usize, Vec<SubtreeWrite<'a>>, Vec<Subtree>);
    let made: Vec<Made<'_>> = vec![
        (1, vec![plain], vec![T]),
        (1, vec![moving(P, None, &[(N, W2)])], vec![T]),
        (2, vec![moving(P, None, &[(W, W2)])], vec![T, W2]),
        (
            3,
            vec![moving(P, None, &[(W, W2), (V, V2)])],
            vec![T, W2, V2],
        ),
    ];
    let mut failed = Vec::new();
    for (levels, subtrees, stands) in made {
        let (applied, mut stood, _) = ended_over(levels, false, Some((&subtrees, &[above])));
        stood.sort_unstable();
        let mut stands = stands;
        stands.sort_unstable();
        if (&applied, &stood) != (&Ok(()), &stands) {
            failed.push(format!("{subtrees:?}: {applied:?}, {stood:?}"));
        }
    }

    let moved = |subtree| BatchError::Moved { subtree };
    let unnamed = |subtree| BatchError::MoveUnnamed { subtree };
    let no_host = BatchError::MoveHost { subtree: P };
    let in_w = HostPut {
        subtree: W,
        key: b"k",
        position: 0,
    };
    type Case<'a> = (
        &'static str,
        (usize, bool),
        Vec<SubtreeWrite<'a>>,
        Vec<MerkWrite<'a>>,
        BatchError,
    );
    let cases: Vec<Case<'_>> = vec![
        (
            "the host is stated at another place of its node",
            (1, false),
            vec![moved_to(P, T, at_k(1), None, &[])],
            vec![merk(X, &second, &gone)],
            no_host.clone(),
        ),
        (
            "the host is stated in a Merk below the tree",
            (2, false),
            vec![moved_to(P, T, in_w, None, &[])],
            vec![merk(W, &host, &[])],
            no_host.clone(),
        ),
        (
            "the host is stated in a Merk beside",
            (1, true),
            vec![moved_to(P, T, HostPut { subtree: S, ..in_w }, None, &[])],
            vec![merk(S, &host, &[])],
            no_host,
        ),
        (
            "a tree is named below that is not below",
            (1, true),
            vec![moving(P, None, &[(S, W2)])],
            vec![above],
            moved(S),
        ),
        (
            "a tree below with a node is not named",
            (2, false),
            vec![plain],
            vec![above],
            unnamed(W),
        ),
        (
            "a tree below is named and the tree between is not",
            (3, false),
            vec![moving(P, None, &[(V, V2)])],
            vec![above],
            unnamed(V),
        ),
        (
            "a tree below a named tree is not named",
            (3, false),
            vec![moving(P, None, &[(W, W2)])],
            vec![above],
            unnamed(V),
        ),
        (
            "the Merk above the moved tree is cleared",
            (1, false),
            vec![SubtreeWrite::Clear { subtree: X }, plain],
            vec![above],
            moved(P),
        ),
        (
            "the Merk above the moved tree is dropped",
            (1, false),
            vec![SubtreeWrite::Drop { subtree: X }, plain],
            vec![above],
            moved(P),
        ),
        (
            "a tree below the moved tree is dropped",
            (2, false),
            vec![plain, SubtreeWrite::Drop { subtree: W }],
            vec![above],
            moved(P),
        ),
        (
            "a tree below the moved tree is cleared",
            (2, false),
            vec![plain, SubtreeWrite::Clear { subtree: W }],
            vec![above],
            moved(P),
        ),
        (
            "a tree below the moved tree is dropped if it is entered",
            (2, false),
            vec![
                plain,
                SubtreeWrite::DropIfEntered {
                    subtree: W,
                    host: s,
                },
            ],
            vec![above],
            moved(P),
        ),
    ];
    for (name, (levels, beside), subtrees, merks, refusal) in cases {
        let (_, stands, group) = ended_over(levels, beside, None);
        let ended = ended_over(levels, beside, Some((&subtrees, &merks)));
        let refused = (Err(WriterError::Batch(refusal)), stands, group);
        if ended != refused {
            failed.push(format!("{name}: {:?}, {:?}", ended.0, ended.1));
        }
    }
    assert!(failed.is_empty(), "{failed:#?}");
}

/// Pages that have a tree under the node `s` of `Z` as well, with a
/// node: the tree `D`.
struct Deeper(Pages);

impl Deeper {
    fn new() -> Self {
        let mut pages = pages();
        pages.cell_under(Z, 3, b"s", b"tree", None);
        pages.root_of_z = Some(b"s".to_vec());
        pages.cell_under(D, 4, b"n", b"v", None);
        Self(pages)
    }

    /// What the pages hold of `D`.
    fn under(&self) -> PagesEntry {
        PagesEntry {
            id: 11,
            above: vec![7, 9],
            tree_type: vec![0],
            host: Some(HostName {
                subtree: Z,
                key: b"s"[..].into(),
                position: 0,
            }),
            root_key: Some(b"n".to_vec()),
            merk: None,
        }
    }
}

impl Base for Deeper {
    fn find(&self, subtree: Subtree, key: &[u8]) -> Result<Option<(Identity, Record)>, String> {
        self.0.find(subtree, key)
    }

    fn node(&self, subtree: Subtree, key: &[u8], at: Handle) -> Result<Option<Record>, String> {
        self.0.node(subtree, key, at)
    }

    fn value(&self, subtree: Subtree, key: &[u8], at: Handle) -> Result<Vec<u8>, String> {
        self.0.value(subtree, key, at)
    }

    fn record(&self, unit: Unit, key: &[u8]) -> Result<Option<Vec<u8>>, String> {
        self.0.record(unit, key)
    }

    fn flat_keys(
        &self,
        unit: Unit,
        start: &[u8],
        end: Option<&[u8]>,
    ) -> Result<Vec<Vec<u8>>, String> {
        self.0.flat_keys(unit, start, end)
    }

    fn entry(&self, subtree: Subtree) -> Result<Option<PagesEntry>, String> {
        match subtree == D {
            true => Ok(Some(self.under())),
            false => self.0.entry(subtree),
        }
    }

    fn hosted(
        &self,
        subtree: Subtree,
        host: &HostName,
        at: Option<Handle>,
    ) -> Result<PagesHosted, String> {
        match subtree == D {
            true => Ok(hosted_as_entered(Some(self.under()), host)),
            false => self.0.hosted(subtree, host, at),
        }
    }

    fn below(&self, subtree: Subtree) -> Result<Vec<(Subtree, PagesEntry)>, String> {
        let mut below = self.0.below(subtree)?;
        if subtree == X || subtree == Z {
            below.push((D, self.under()));
        }
        Ok(below)
    }
}

/// How a session comes to know the tree that the pages have below the
/// moved one, before the move walks the pages.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Known {
    /// Not at all: the walk's entry of the tree is what it has.
    Untold,
    /// Its host with its place: the record of the host is asked.
    Told,
    /// Its host from a place on: the cell of the host is asked whether
    /// it names a root there.
    ToldFrom,
}

/// A move of a Merk of the pages walks what the pages have entered
/// below it. A tree that it finds there with a node and that the move
/// does not name refuses the batch by its name, with nothing taken, and
/// with the tree named the move is made: whether the session never
/// asked for that tree, or was told the element that hosts it.
#[test]
fn a_move_finds_what_the_pages_have_below_its_merk() {
    let host = [element(b"k", &TO_T)];
    let gone: [&[u8]; 1] = [b"h"];
    let carried = [(D, W2)];
    for known in [Known::Untold, Known::Told, Known::ToldFrom] {
        for named in [false, true] {
            let base = Deeper::new();
            let session = Session::over(3).unwrap();
            let session = match known {
                Known::Untold => session,
                Known::Told | Known::ToldFrom => {
                    let of_x = base.0.entered(X).expect("the pages have it");
                    session.with_namespaces(Namespaces::among([(X, of_x)]))
                }
            };
            let txn = session.begin();
            let hosting = || base.under().host;
            match known {
                Known::Untold => {}
                Known::Told => assert!(txn.tell_host(D, hosting)),
                Known::ToldFrom => assert!(txn.tell_host_from(D, None, hosting)),
            }
            let below = match named {
                true => &carried[..],
                false => &[],
            };
            let batch = Batch {
                subtrees: &[moving(Z, Some(cell(1)), below)],
                merks: &[merk(X, &host, &gone)],
                records: &[],
            };
            let applied = txn.apply(&batch, &Staged::at(txn.stamp()), &base);
            let ended = (applied.map(drop), txn.is_empty(), txn.commit());
            let expected = match named {
                true => (Ok(()), false, Ok(Committed::Published(1))),
                false => refused(BatchError::MoveUnnamed { subtree: D }),
            };
            assert_eq!(ended, expected, "{known:?}, named {named}");
        }
    }
}

/// An enter names the element that hosts its subtree. Where no subtree
/// is entered under the prefix of that element's Merk, the batch is
/// refused by the name of that prefix, with nothing taken.
#[test]
fn an_enter_under_a_merk_that_is_not_entered_is_refused() {
    let leaf = leaf();
    let host = Some(HostPut {
        subtree: N,
        key: b"e",
        position: 0,
    });
    for if_absent in [false, true] {
        let entering = match if_absent {
            false => SubtreeWrite::Enter {
                subtree: P,
                tree_type: &[0],
                host,
            },
            true => SubtreeWrite::EnterIfAbsent {
                subtree: P,
                tree_type: &[0],
                host,
            },
        };
        let ended = ended(&[entering], &[rooted(P, &leaf, b"n")], &[]);
        let not_entered = BatchError::NotEntered { subtree: N };
        assert_eq!(ended, refused(not_entered), "if absent: {if_absent}");
    }
}

/// Under a subtree that a batch removes under if the subtree is
/// entered, the batch states removals and nothing else. A put of a
/// node, a stated root and a put of a flat record there refuse the
/// batch by name, with nothing taken, whether a subtree is entered
/// under the prefix or not.
#[test]
fn a_put_under_a_subtree_that_is_removed_under_if_entered_is_refused() {
    let leaf = leaf();
    let gone: [&[u8]; 1] = [b"a"];
    for subtree in [N, Z] {
        let removing = [SubtreeWrite::RemoveIfEntered { subtree }];
        let if_entered = || refused(BatchError::IfEntered { subtree });
        let puts = [merk(subtree, &leaf, &[])];
        assert_eq!(ended(&removing, &puts, &[]), if_entered());
        let states = [MerkWrite {
            root: RootPut::Set(Some(b"r")),
            ..merk(subtree, &[], &gone)
        }];
        assert_eq!(ended(&removing, &states, &[]), if_entered());
        let record = [RecordWrite::put(Column::Aux, subtree, b"a", b"v")];
        assert_eq!(ended(&removing, &[], &record), if_entered());
    }
    // The removals alone are taken where nothing is entered.
    let removing = [SubtreeWrite::RemoveIfEntered { subtree: N }];
    let record = [RecordWrite::delete(Column::Aux, N, b"a")];
    let (applied, ..) = ended(&removing, &[merk(N, &[], &gone)], &record);
    assert_eq!(applied, Ok(()));
}

/// A node that keeps the value of a node of the committed state names
/// the read that it keeps it from. A batch that is applied as its
/// handles read and names no place for such a node is refused by name,
/// with nothing taken; with the place it is taken.
#[test]
fn a_kept_value_that_names_no_read_is_refused() {
    let keep = [put(b"h", &[5; 32], ValuePut::Keep, None)];
    let no_read = BatchError::NoRead { subtree: X };
    assert_eq!(ended(&[], &[merk(X, &keep, &[])], &[]), refused(no_read));
    let keep = [put(b"h", &[5; 32], ValuePut::Keep, Some(cell(1)))];
    let taken = (Ok(()), false, Ok(Committed::Published(1)));
    assert_eq!(ended(&[], &[merk(X, &keep, &[])], &[]), taken);
}

/// An enter if absent that found a committed subtree is held at the
/// commit against what is committed under the prefix then. Where a
/// commit beside it dropped the tree above, the subtree went with that
/// tree, and the transaction does not enter it in its place: its
/// commit is refused by the name of the subtree. With no such commit
/// beside it, it commits.
#[test]
fn an_enter_if_absent_whose_subtree_went_with_the_tree_above_is_refused_at_its_commit() {
    let ended = |dropped: bool| {
        let session = Session::over(3).unwrap();
        let pages = pages();
        let first = session.begin();
        make(&first, &pages, 2, false);
        assert_eq!(first.commit(), Ok(Committed::Published(1)));
        let txn = session.begin();
        let found = [SubtreeWrite::EnterIfAbsent {
            subtree: W,
            tree_type: &[0],
            host: Some(HostPut {
                subtree: P,
                key: b"s",
                position: 0,
            }),
        }];
        let record = [RecordWrite::put(Column::Aux, X, b"a", b"v")];
        apply(&txn, &pages, &found, &[], &record).expect("an enter that finds the subtree");
        if dropped {
            let other = session.begin();
            let gone: [&[u8]; 1] = [b"e"];
            let above = [merk(X, &[], &gone)];
            let drop = [SubtreeWrite::Drop { subtree: P }];
            apply(&other, &pages, &drop, &above, &[]).expect("a drop of the tree above");
            assert_eq!(other.commit(), Ok(Committed::Published(2)));
        }
        txn.commit()
    };
    assert_eq!(ended(false), Ok(Committed::Published(2)));
    let host_absent = BatchError::HostAbsent { subtree: W };
    assert_eq!(ended(true), Err(WriterError::Batch(host_absent)));
}

/// A subtree that a transaction entered if it was absent is held to
/// its host at the commit. Where the transaction removed the node of
/// the host itself, the commit is refused by the name of the subtree
/// and the transaction is as it was; it commits once it has put the
/// node again.
#[test]
fn an_enter_if_absent_under_a_node_that_its_transaction_removed_is_refused_at_its_commit() {
    let session = Session::over(3).unwrap();
    let pages = pages();
    let txn = session.begin();
    let found = [SubtreeWrite::EnterIfAbsent {
        subtree: P,
        tree_type: &[0],
        host: Some(HostPut {
            subtree: X,
            key: b"g",
            position: 0,
        }),
    }];
    apply(&txn, &pages, &found, &[], &[]).expect("the subtree is entered");
    let gone: [&[u8]; 1] = [b"g"];
    apply(&txn, &pages, &[], &[merk(X, &[], &gone)], &[]).expect("the node is removed");
    let host_absent = BatchError::HostAbsent { subtree: P };
    assert_eq!(txn.commit(), Err(WriterError::Batch(host_absent)));
    assert!(entered(&txn, &pages, P), "the transaction is as it was");
    let again = [put(b"g", &[1; 32], ValuePut::Value(b"tree"), None)];
    apply(&txn, &pages, &[], &[merk(X, &again, &[])], &[]).expect("the node is put again");
    assert_eq!(txn.commit(), Ok(Committed::Published(1)));
}
