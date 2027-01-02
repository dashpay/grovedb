//! A cursor over the nodes of a Merk (`transactions.md` RD6): the keys
//! it comes to ([`Txn::step`]), from the view of its open
//! ([`Txn::pin`]). A cursor over the flat records of a unit
//! ([`Txn::flat_step`]), and what lies beside a subtree
//! ([`Txn::beside`]).
//!
//! The pages have the Merk of `X` with the nodes `g` and `h`, and the
//! subtree `Z` under the node `h`. Nothing is entered under `Y`.

use std::{ops::Bound, sync::Arc};

use lignin_tree::layer::{Handle, Record};

use super::{
    cell,
    looks::{apply, merk, pages},
    named as named_of, put, Asked, Pages, X, Y, Z,
};
use crate::{
    txn::{
        Batch, BatchError, Column, HostPut, Hosted, NodePut, RecordWrite, StandIns, Subtree,
        SubtreeWrite, Unit, ValuePut,
    },
    writer::{
        fault::{plant, Fault},
        Committed, Flat, Kept, PagesEntry, Read, Session, Staged, Txn, View, WriterError,
    },
};

/// The keys that a cursor of `txn` over `subtree`, opened at `at`,
/// steps over: from the first on, or with `back` from the last back.
fn keys(
    txn: &Txn<'_>,
    pages: &Pages,
    at: &Arc<View>,
    subtree: Subtree,
    back: bool,
) -> Vec<Vec<u8>> {
    let mut keys = Vec::new();
    let mut from: Bound<Vec<u8>> = Bound::Unbounded;
    loop {
        let bound = match &from {
            Bound::Included(key) => Bound::Included(key.as_slice()),
            Bound::Excluded(key) => Bound::Excluded(key.as_slice()),
            Bound::Unbounded => Bound::Unbounded,
        };
        let Some(next) = (txn.step(&Asked(pages), at, subtree, bound, back)).expect("a step")
        else {
            return keys;
        };
        keys.push(next.clone());
        from = Bound::Excluded(next);
    }
}

fn named(keys: &[&[u8]]) -> Vec<Vec<u8>> {
    keys.iter().map(|key| key.to_vec()).collect()
}

/// A cursor steps over the nodes of the pages in the order of their
/// keys, both ways, and a seek comes to the nearest key on its side.
/// Under a prefix with no subtree it comes to no key.
#[test]
fn a_cursor_steps_over_the_nodes_of_the_pages_in_the_order_of_their_keys() {
    let session = Session::over(3).unwrap();
    let pages = pages();
    let txn = session.begin();
    let at = txn.pin();
    assert_eq!(keys(&txn, &pages, &at, X, false), named(&[b"g", b"h"]));
    assert_eq!(keys(&txn, &pages, &at, X, true), named(&[b"h", b"g"]));
    let seek = |from, back| txn.step(&Asked(&pages), &at, X, from, back).unwrap();
    assert_eq!(seek(Bound::Included(&b"g"[..]), false), Some(b"g".to_vec()));
    assert_eq!(seek(Bound::Excluded(&b"g"[..]), false), Some(b"h".to_vec()));
    assert_eq!(
        seek(Bound::Included(&b"gg"[..]), false),
        Some(b"h".to_vec())
    );
    assert_eq!(seek(Bound::Included(&b"gg"[..]), true), Some(b"g".to_vec()));
    assert_eq!(seek(Bound::Excluded(&b"h"[..]), false), None);
    assert_eq!(seek(Bound::Excluded(&b"g"[..]), true), None);
    assert!(keys(&txn, &pages, &at, Y, false).is_empty());
    assert!(keys(&txn, &pages, &at, Z, true).is_empty());
    assert!(txn.is_empty(), "a cursor writes nothing");
}

/// The transaction's own writes are as they are at each step: a node
/// that it makes after the cursor was opened is come to, and a key that
/// it removes has no node, whatever the pages have there. A subtree
/// that it drops has no node for the cursor, and one that it enters has
/// those it puts there.
#[test]
fn a_cursor_shows_the_writes_of_its_transaction_as_they_are_at_each_step() {
    let session = Session::over(3).unwrap();
    let pages = pages();
    let txn = session.begin();
    let at = txn.pin();
    let made = [put(b"gg", &[1; 32], ValuePut::Value(b"v"), None)];
    apply(&txn, &pages, &[], &[merk(X, &made, &[])], &[]).expect("a put");
    assert_eq!(
        keys(&txn, &pages, &at, X, false),
        named(&[b"g", b"gg", b"h"])
    );
    apply(&txn, &pages, &[], &[merk(X, &[], &[b"g"])], &[]).expect("a removal");
    assert_eq!(keys(&txn, &pages, &at, X, false), named(&[b"gg", b"h"]));
    assert_eq!(keys(&txn, &pages, &at, X, true), named(&[b"h", b"gg"]));
    // A node of the pages that it writes again is come to once.
    let again = [put(b"h", &[2; 32], ValuePut::Value(b"tree"), Some(cell(1)))];
    apply(&txn, &pages, &[], &[merk(X, &again, &[])], &[]).expect("a put");
    assert_eq!(keys(&txn, &pages, &at, X, false), named(&[b"gg", b"h"]));

    // A subtree that it enters, and writes into.
    let enter = [SubtreeWrite::Enter {
        subtree: Y,
        tree_type: &[0],
        host: None,
    }];
    let under = [put(b"n", &[3; 32], ValuePut::Value(b"v"), None)];
    apply(&txn, &pages, &enter, &[merk(Y, &under, &[])], &[]).expect("entered and written");
    assert_eq!(keys(&txn, &pages, &at, Y, false), named(&[b"n"]));
    let dropped = [SubtreeWrite::Drop { subtree: Y }];
    apply(&txn, &pages, &dropped, &[], &[]).expect("a drop");
    assert!(keys(&txn, &pages, &at, Y, false).is_empty());
    // A rewind of what it wrote is seen as any other change of it.
    txn.rollback().expect("no scope is open");
    assert_eq!(keys(&txn, &pages, &at, X, false), named(&[b"g", b"h"]));
}

/// The committed side of a cursor is that of its open: a commit that is
/// published afterwards is not seen by it, and is seen by a cursor
/// that is opened then. With the rule taken out, the cursor of before
/// shows the commit.
#[test]
fn a_cursor_reads_the_committed_side_as_it_was_at_its_open() {
    let session = Session::over(3).unwrap();
    let pages = pages();
    let txn = session.begin();
    let before = txn.pin();
    let other = session.begin();
    let made = [put(b"a", &[1; 32], ValuePut::Value(b"v"), None)];
    apply(&other, &pages, &[], &[merk(X, &made, &[b"g"])], &[]).expect("a put and a removal");
    assert_eq!(other.commit(), Ok(Committed::Published(1)));

    assert_eq!(keys(&txn, &pages, &before, X, false), named(&[b"g", b"h"]));
    assert_eq!(keys(&txn, &pages, &before, X, true), named(&[b"h", b"g"]));
    let after = txn.pin();
    assert_eq!(keys(&txn, &pages, &after, X, false), named(&[b"a", b"h"]));
    assert_eq!(keys(&txn, &pages, &after, X, true), named(&[b"h", b"a"]));
    // A second commit: each cursor is of its own open.
    let made = [put(b"b", &[2; 32], ValuePut::Value(b"v"), None)];
    apply(&other, &pages, &[], &[merk(X, &made, &[])], &[]).expect("a put");
    assert_eq!(other.commit(), Ok(Committed::Published(2)));
    assert_eq!(keys(&txn, &pages, &before, X, false), named(&[b"g", b"h"]));
    assert_eq!(keys(&txn, &pages, &after, X, false), named(&[b"a", b"h"]));
    assert_eq!(
        keys(&txn, &pages, &txn.pin(), X, false),
        named(&[b"a", b"b", b"h"])
    );

    plant(Some(Fault::CursorReadsTheNewestView));
    let shown = keys(&txn, &pages, &before, X, false);
    plant(None);
    assert_eq!(shown, named(&[b"a", b"b", b"h"]));
}

/// A step of a cursor is a read of the nodes of its Merk for the claims
/// of the write scopes: through a scope it is refused while another
/// open scope has written the Merk, and taken once that scope ended.
#[test]
fn a_step_of_a_cursor_claims_a_read_of_the_nodes_of_its_merk() {
    let session = Session::over(3).unwrap();
    let pages = pages();
    let txn = session.begin();
    let (writer, reader) = (txn.scope().unwrap(), txn.scope().unwrap());
    let made = [put(b"k", &[1; 32], ValuePut::Value(b"v"), None)];
    apply(writer.txn(), &pages, &[], &[merk(X, &made, &[])], &[]).expect("a put");
    let at = txn.pin();
    let step = |through: &Txn<'_>| through.step(&Asked(&pages), &at, X, Bound::Unbounded, false);
    assert_eq!(
        step(reader.txn()),
        Err(WriterError::ScopeOverlap(Unit::data(X)))
    );
    assert_eq!(step(writer.txn()), Ok(Some(b"g".to_vec())));
    writer.merge();
    assert_eq!(step(reader.txn()), Ok(Some(b"g".to_vec())));
    assert_eq!(
        keys(reader.txn(), &pages, &at, X, false),
        named(&[b"g", b"h", b"k"])
    );
    reader.merge();
    assert_eq!(step(&txn), Ok(Some(b"g".to_vec())));
}

/// The keys that a cursor of `txn` over the flat records of `unit`,
/// opened at `at`, steps over.
fn flat_keys(txn: &Txn<'_>, pages: &Pages, at: &Arc<View>, unit: Unit, back: bool) -> Vec<Vec<u8>> {
    let mut keys = Vec::new();
    let mut from: Bound<Vec<u8>> = Bound::Unbounded;
    loop {
        let bound = match &from {
            Bound::Included(key) => Bound::Included(key.as_slice()),
            Bound::Excluded(key) => Bound::Excluded(key.as_slice()),
            Bound::Unbounded => Bound::Unbounded,
        };
        let next = txn.flat_step(&Asked(pages), at, unit, bound, back);
        let Some(next) = next.expect("a step") else {
            return keys;
        };
        keys.push(next.clone());
        from = Bound::Excluded(next);
    }
}

/// A cursor over the flat records of a unit merges the pages' records,
/// what the commits of its open wrote, and its transaction's own
/// writes as they are, both ways. A commit after its open is not seen,
/// and a record is read under the cursor as the cursor has it.
#[test]
fn a_cursor_over_flat_records_merges_its_writes_with_the_committed_side_of_its_open() {
    let session = Session::over(3).unwrap();
    let mut pages = pages();
    let unit = Unit::new(Column::Meta, X);
    pages.flat.insert((unit, b"b".to_vec()), b"1".to_vec());
    pages.flat.insert((unit, b"d".to_vec()), b"2".to_vec());
    pages
        .flat
        .insert((Unit::new(Column::Aux, X), b"c".to_vec()), b"9".to_vec());
    let txn = session.begin();
    let at = txn.pin();
    assert_eq!(
        flat_keys(&txn, &pages, &at, unit, false),
        named(&[b"b", b"d"])
    );
    assert_eq!(
        flat_keys(&txn, &pages, &at, unit, true),
        named(&[b"d", b"b"])
    );
    let seek = |from, back| {
        txn.flat_step(&Asked(&pages), &at, unit, from, back)
            .unwrap()
    };
    assert_eq!(seek(Bound::Included(&b"c"[..]), false), Some(b"d".to_vec()));
    assert_eq!(seek(Bound::Included(&b"c"[..]), true), Some(b"b".to_vec()));
    assert_eq!(seek(Bound::Excluded(&b"d"[..]), false), None);

    let wrote = [
        RecordWrite::Put {
            unit,
            key: b"c",
            value: b"3",
        },
        RecordWrite::Delete { unit, key: b"b" },
    ];
    apply(&txn, &pages, &[], &[], &wrote).expect("two flat writes");
    assert_eq!(
        flat_keys(&txn, &pages, &at, unit, false),
        named(&[b"c", b"d"])
    );
    assert_eq!(
        flat_keys(&txn, &pages, &at, unit, true),
        named(&[b"d", b"c"])
    );

    let other = session.begin();
    let theirs = [
        RecordWrite::Put {
            unit,
            key: b"a",
            value: b"4",
        },
        RecordWrite::Delete { unit, key: b"d" },
    ];
    apply(&other, &pages, &[], &[], &theirs).expect("two flat writes");
    assert_eq!(other.commit(), Ok(Committed::Published(1)));
    assert_eq!(
        flat_keys(&txn, &pages, &at, unit, false),
        named(&[b"c", b"d"])
    );
    let after = txn.pin();
    assert_eq!(
        flat_keys(&txn, &pages, &after, unit, false),
        named(&[b"a", b"c"])
    );
    assert_eq!(
        flat_keys(&txn, &pages, &after, unit, true),
        named(&[b"c", b"a"])
    );

    let value = |at: &Arc<View>, key: &[u8]| {
        let read = txn.flat_at(&Asked(&pages), at, unit, key);
        match read.expect("a read under a cursor") {
            Flat::Held(held) => held.map(|value| value.to_vec()),
            Flat::Pages(prefix) => {
                let under = Unit::new(unit.column, prefix);
                pages.flat.get(&(under, key.to_vec())).cloned()
            }
        }
    };
    assert_eq!(value(&at, b"d"), Some(b"2".to_vec()));
    assert_eq!(value(&after, b"d"), None);
    assert_eq!(value(&at, b"a"), None);
    assert_eq!(value(&after, b"a"), Some(b"4".to_vec()));
    assert_eq!(value(&at, b"c"), Some(b"3".to_vec()));
    assert_eq!(value(&at, b"b"), None);

    // Another column of the subtree is another unit.
    let aux = Unit::new(Column::Aux, X);
    assert_eq!(flat_keys(&txn, &pages, &at, aux, false), named(&[b"c"]));
    assert!(flat_keys(&txn, &pages, &at, Unit::new(Column::Aux, Z), false).is_empty());
}

/// What lies beside a subtree is counted as the transaction has it:
/// the nodes of the Merks under the prefixes on that side, up to the
/// limit, with its own writes as they are and the commits of the
/// cursor's open. A Merk that the pages have no node of is counted by
/// what was written into it: with that rule taken out it is passed.
#[test]
fn what_lies_beside_a_subtree_is_counted_as_the_transaction_has_it() {
    let session = Session::over(3).unwrap();
    let pages = pages();
    let txn = session.begin();
    let at = txn.pin();
    let beside = |at: &Arc<View>, subtree, back, limit| {
        let unit = Unit::data(subtree);
        txn.beside(&Asked(&pages), at, unit, back, limit, None)
            .expect("a count")
    };
    // The pages: two nodes under X, none under Z, and nothing else.
    assert_eq!(beside(&at, X, false, 5), 0);
    assert_eq!(beside(&at, X, true, 5), 0);
    assert_eq!(beside(&at, Z, true, 5), 2);
    assert_eq!(beside(&at, Z, true, 1), 1);
    assert_eq!(beside(&at, Y, true, 5), 2);
    assert_eq!(beside(&at, Z, false, 5), 0);

    // Its own writes: a node into the Merk under Z, which the pages
    // have none of, and a removal under X.
    let made = [put(b"n", &[3; 32], ValuePut::Value(b"v"), None)];
    apply(&txn, &pages, &[], &[merk(Z, &made, &[])], &[]).expect("a put");
    assert_eq!(beside(&at, X, false, 5), 1);
    assert_eq!(beside(&at, Y, false, 5), 1);
    apply(&txn, &pages, &[], &[merk(X, &[], &[b"g"])], &[]).expect("a removal");
    assert_eq!(beside(&at, Z, true, 5), 1);
    plant(Some(Fault::BesideAsksThePagesAlone));
    let passed = beside(&at, X, false, 5);
    plant(None);
    assert_eq!(passed, 0);

    // A commit after the open of the cursor is not counted by it.
    let other = session.begin();
    let more = [
        put(b"p", &[4; 32], ValuePut::Value(b"v"), None),
        put(b"q", &[5; 32], ValuePut::Value(b"v"), None),
    ];
    apply(&other, &pages, &[], &[merk(Z, &more, &[])], &[]).expect("two puts");
    assert_eq!(other.commit(), Ok(Committed::Published(1)));
    assert_eq!(beside(&at, X, false, 5), 1);
    let after = txn.pin();
    assert_eq!(beside(&after, X, false, 5), 3);
    assert_eq!(beside(&after, X, false, 2), 2);
}

/// One count beside the subtree under `Y`, which nothing is entered
/// under: `X` lies before it and `Z` after it.
fn beside_y(txn: &Txn<'_>, pages: &Pages, back: bool) -> usize {
    let at = txn.pin();
    txn.beside(&Asked(pages), &at, Unit::data(Y), back, 9, None)
        .expect("a count")
}

/// What the column of RocksDB holds beside a subtree is counted,
/// whoever wrote it and wherever it stands: one kind of record at a
/// time, on the side after the subtree and on the side before it. The
/// kinds: a node of the pages and one that the transaction wrote, a
/// flat record of the data column that the transaction wrote, one that
/// a commit of the session wrote, one of the pages, and one of the
/// pages that the transaction removed, which is no record. The keys
/// that stand for records have a test of their own
/// (`keys_that_stand_for_records_are_counted_beside_a_subtree`), and so
/// has what a drop takes out
/// (`what_a_drop_takes_out_is_not_counted_beside_a_subtree`).
///
/// With the flat records of the data column taken out of the count,
/// each of them is passed, and the removed one of the pages is counted.
#[test]
fn each_kind_of_record_is_counted_beside_a_subtree_on_each_side() {
    // Each side: the subtree there, and how many nodes the pages have
    // under it.
    for (back, there, nodes) in [(false, Z, 0), (true, X, 2)] {
        let side = match back {
            false => "after",
            true => "before",
        };
        let put_flat = |key: &'static [u8]| [RecordWrite::put(Column::Data, there, key, b"flat")];
        let unit = Unit::data(there);
        let nodes_alone = |txn: &Txn<'_>, pages: &Pages| {
            plant(Some(Fault::BesideCountsNodesAlone));
            let counted = beside_y(txn, pages, back);
            plant(None);
            counted
        };

        // A node of the pages.
        let session = Session::over(3).unwrap();
        let mut pages = pages();
        let (record, value) = pages.nodes[&(X, b"g".to_vec())].clone();
        pages.nodes.insert((there, b"m".to_vec()), (record, value));
        let txn = session.begin();
        assert_eq!(
            beside_y(&txn, &pages, back),
            nodes + 1,
            "{side}: a node of the pages"
        );

        // A node that the transaction wrote.
        let session = Session::over(3).unwrap();
        let pages = self::pages();
        let txn = session.begin();
        assert_eq!(
            beside_y(&txn, &pages, back),
            nodes,
            "{side}: the pages alone"
        );
        let made = [put(b"n", &[3; 32], ValuePut::Value(b"v"), None)];
        apply(&txn, &pages, &[], &[merk(there, &made, &[])], &[]).expect("a put");
        assert_eq!(
            beside_y(&txn, &pages, back),
            nodes + 1,
            "{side}: a node it wrote"
        );

        // A flat record of the data column that the transaction wrote,
        // and the same once it is committed, for a transaction that
        // begins then.
        let session = Session::over(3).unwrap();
        let pages = self::pages();
        let txn = session.begin();
        apply(&txn, &pages, &[], &[], &put_flat(b"r")).expect("a flat record");
        assert_eq!(
            beside_y(&txn, &pages, back),
            nodes + 1,
            "{side}: a flat record it wrote"
        );
        assert_eq!(
            nodes_alone(&txn, &pages),
            nodes,
            "{side}: the flat record left out"
        );
        assert_eq!(txn.commit(), Ok(Committed::Published(1)));
        let later = session.begin();
        assert_eq!(
            beside_y(&later, &pages, back),
            nodes + 1,
            "{side}: a committed flat record"
        );
        assert_eq!(
            nodes_alone(&later, &pages),
            nodes,
            "{side}: the committed one left out"
        );

        // A flat record of the data column in the pages, and the same
        // once the transaction removed it.
        let session = Session::over(3).unwrap();
        let mut pages = self::pages();
        pages.flat.insert((unit, b"r".to_vec()), b"flat".to_vec());
        let txn = session.begin();
        assert_eq!(
            beside_y(&txn, &pages, back),
            nodes + 1,
            "{side}: a flat record of the pages"
        );
        let removed = [RecordWrite::delete(Column::Data, there, b"r")];
        apply(&txn, &pages, &[], &[], &removed).expect("a removal");
        assert_eq!(
            beside_y(&txn, &pages, back),
            nodes,
            "{side}: the removed one is no record"
        );
        assert_eq!(
            nodes_alone(&txn, &pages),
            nodes + 1,
            "{side}: the removed one counted"
        );

        // Both kinds under one prefix are counted in the order of their
        // keys, each once, up to the limit.
        let session = Session::over(3).unwrap();
        let mut pages = self::pages();
        pages.flat.insert((unit, b"a".to_vec()), b"flat".to_vec());
        let txn = session.begin();
        let made = [put(b"n", &[3; 32], ValuePut::Value(b"v"), None)];
        apply(
            &txn,
            &pages,
            &[],
            &[merk(there, &made, &[])],
            &put_flat(b"z"),
        )
        .expect("two writes");
        assert_eq!(
            beside_y(&txn, &pages, back),
            nodes + 3,
            "{side}: nodes and flat records"
        );
        let at = txn.pin();
        let two = txn.beside(&Asked(&pages), &at, Unit::data(Y), back, 2, None);
        assert_eq!(two, Ok(2), "{side}: up to the limit");
    }
}

/// What a drop takes out is no record beside a subtree, whatever the
/// pages hold under the dropped prefix: nodes, and flat records of the
/// data column. On the side after the subtree and on the side before
/// it.
#[test]
fn what_a_drop_takes_out_is_not_counted_beside_a_subtree() {
    // After: the subtree under Z, which the pages have entered, with a
    // node and a flat record of the pages under it.
    let session = Session::over(3).unwrap();
    let mut pages = pages();
    let (record, value) = pages.nodes[&(X, b"g".to_vec())].clone();
    pages.nodes.insert((Z, b"m".to_vec()), (record, value));
    let flat = (Unit::data(Z), b"r".to_vec());
    pages.flat.insert(flat, b"flat".to_vec());
    let txn = session.begin();
    assert_eq!(beside_y(&txn, &pages, false), 2);
    let dropped = [SubtreeWrite::Drop { subtree: Z }];
    apply(&txn, &pages, &dropped, &[], &[]).expect("a drop");
    assert_eq!(beside_y(&txn, &pages, false), 0);
    assert_eq!(txn.commit(), Ok(Committed::Published(1)));
    assert_eq!(beside_y(&session.begin(), &pages, false), 0);

    // Before: a subtree that the transaction enters under Y and writes
    // a node and a flat record into, seen from Z, and dropped.
    let session = Session::over(3).unwrap();
    let pages = self::pages();
    let txn = session.begin();
    let before_z = |txn: &Txn<'_>| {
        let at = txn.pin();
        txn.beside(&Asked(&pages), &at, Unit::data(Z), true, 9, None)
            .expect("a count")
    };
    assert_eq!(before_z(&txn), 2);
    let enter = [SubtreeWrite::Enter {
        subtree: Y,
        tree_type: &[0],
        host: None,
    }];
    let under = [put(b"n", &[3; 32], ValuePut::Value(b"v"), None)];
    let record = [RecordWrite::put(Column::Data, Y, b"r", b"flat")];
    apply(&txn, &pages, &enter, &[merk(Y, &under, &[])], &record).expect("entered and written");
    assert_eq!(before_z(&txn), 4);
    let dropped = [SubtreeWrite::Drop { subtree: Y }];
    apply(&txn, &pages, &dropped, &[], &[]).expect("a drop");
    assert_eq!(before_z(&txn), 2);
}

/// A map of two columns as RocksDB would hold them: for each subtree
/// the keys of its nodes and of its flat records of the data column,
/// which are one column there, and the keys of its flat records of the
/// aux column.
#[derive(Default)]
struct Columns {
    nodes: std::collections::BTreeSet<(Subtree, Vec<u8>)>,
    flat: std::collections::BTreeSet<(Subtree, Vec<u8>)>,
    aux: std::collections::BTreeSet<(Subtree, Vec<u8>)>,
}

impl Columns {
    /// How many records the column holds in the subtrees on one side of
    /// `subtree`.
    fn beside(&self, column: Column, subtree: Subtree, back: bool) -> usize {
        let that_way = |(of, _): &&(Subtree, Vec<u8>)| match back {
            false => *of > subtree,
            true => *of < subtree,
        };
        match column {
            Column::Data => {
                self.nodes.iter().filter(that_way).count()
                    + self.flat.iter().filter(that_way).count()
            }
            _ => self.aux.iter().filter(that_way).count(),
        }
    }

    fn of(&mut self, column: Column) -> &mut std::collections::BTreeSet<(Subtree, Vec<u8>)> {
        match column {
            Column::Data => &mut self.flat,
            _ => &mut self.aux,
        }
    }

    fn drop_under(&mut self, subtree: Subtree) {
        for records in [&mut self.nodes, &mut self.flat, &mut self.aux] {
            records.retain(|(of, _)| *of != subtree);
        }
    }
}

/// One history of the case `seed`: pages with nodes and flat records
/// under two subtrees, then nodes and flat records of two columns put
/// and removed through transactions of one session, a subtree entered,
/// a subtree dropped, and commits between. After every write, the count
/// beside each of the three subtrees, on each side, in each of the two
/// columns and up to three limits is held to the map.
fn counts_beside_are_the_maps(seed: u64) -> Result<(), String> {
    const NODES: [&[u8]; 3] = [b"n0", b"n1", b"n2"];
    const FLAT: [&[u8]; 3] = [b"f0", b"f1", b"f2"];
    let mut state = seed.wrapping_mul(0x9e37_79b9_7f4a_7c15) | 1;
    let mut below = |count: u64| {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        state % count
    };
    let session = Session::over(3).unwrap();
    let mut pages = pages();
    let mut map = Columns::default();
    map.nodes.extend([(X, b"g".to_vec()), (X, b"h".to_vec())]);
    if below(2) == 0 {
        let (record, value) = pages.nodes[&(X, b"g".to_vec())].clone();
        pages.nodes.insert((Z, b"m".to_vec()), (record, value));
        map.nodes.insert((Z, b"m".to_vec()));
    }
    for subtree in [X, Z] {
        for column in [Column::Data, Column::Aux] {
            for key in FLAT {
                if below(3) == 0 {
                    let unit = Unit::new(column, subtree);
                    pages.flat.insert((unit, key.to_vec()), b"flat".to_vec());
                    map.of(column).insert((subtree, key.to_vec()));
                }
            }
        }
    }
    let pages = pages;
    let mut stands = vec![X, Z];
    let (mut entered, mut dropped) = (false, false);
    let mut txn = session.begin();
    for step in 0..14 {
        let subtree = stands[below(stands.len() as u64) as usize];
        let column = [Column::Data, Column::Aux][below(2) as usize];
        let node = NODES[below(3) as usize];
        let flat = FLAT[below(3) as usize];
        let did = match below(9) {
            0 | 1 if !map.nodes.contains(&(subtree, node.to_vec())) => {
                let made = [put(node, &[3; 32], ValuePut::Value(b"v"), None)];
                map.nodes.insert((subtree, node.to_vec()));
                apply(&txn, &pages, &[], &[merk(subtree, &made, &[])], &[]).map(|_| "a node")
            }
            2 if map.nodes.contains(&(subtree, node.to_vec())) => {
                map.nodes.remove(&(subtree, node.to_vec()));
                apply(&txn, &pages, &[], &[merk(subtree, &[], &[node])], &[])
                    .map(|_| "a node removed")
            }
            3 | 4 => {
                let record = [RecordWrite::put(column, subtree, flat, b"flat")];
                map.of(column).insert((subtree, flat.to_vec()));
                apply(&txn, &pages, &[], &[], &record).map(|_| "a flat record")
            }
            5 | 6 if map.of(column).contains(&(subtree, flat.to_vec())) => {
                let record = [RecordWrite::delete(column, subtree, flat)];
                map.of(column).remove(&(subtree, flat.to_vec()));
                apply(&txn, &pages, &[], &[], &record).map(|_| "a flat record removed")
            }
            7 if !entered => {
                entered = true;
                stands.push(Y);
                let enter = [SubtreeWrite::Enter {
                    subtree: Y,
                    tree_type: &[0],
                    host: None,
                }];
                apply(&txn, &pages, &enter, &[], &[]).map(|_| "a subtree entered")
            }
            7 if !dropped && subtree != X => {
                dropped = true;
                stands.retain(|of| *of != subtree);
                map.drop_under(subtree);
                let drop = [SubtreeWrite::Drop { subtree }];
                apply(&txn, &pages, &drop, &[], &[]).map(|_| "a subtree dropped")
            }
            8 => {
                let committed = txn.commit();
                txn = session.begin();
                committed.map(|_| "a commit")
            }
            _ => continue,
        };
        let did = did.map_err(|error| format!("case {seed}, step {step}: refused: {error}"))?;
        let at = txn.pin();
        for of in [X, Y, Z] {
            for column in [Column::Data, Column::Aux] {
                for back in [false, true] {
                    let there = map.beside(column, of, back);
                    for limit in [1, 2, 9] {
                        let unit = Unit::new(column, of);
                        let counted = txn.beside(&Asked(&pages), &at, unit, back, limit, None);
                        if counted != Ok(there.min(limit)) {
                            return Err(format!(
                                "case {seed}, step {step}, after {did}: beside {unit} (back: \
                                 {back}, up to {limit}) the transaction counts {counted:?}, where \
                                 the map has {there}"
                            ));
                        }
                    }
                }
            }
        }
    }
    Ok(())
}

/// The count beside a subtree is the count of a map of the column, in
/// random histories: a kind of record that the count leaves out, or
/// takes where there is none, fails a case. The plant that takes the
/// flat records of the data column out of the count fails a share of
/// the cases.
#[test]
fn the_count_beside_a_subtree_is_that_of_a_map_of_the_column() {
    const CASES: u64 = 400;
    for seed in 0..CASES {
        if let Err(differs) = counts_beside_are_the_maps(seed) {
            panic!("{differs}");
        }
    }
    plant(Some(Fault::BesideCountsNodesAlone));
    let failing = (0..CASES).filter(|seed| counts_beside_are_the_maps(*seed).is_err());
    let failing = failing.count() as u64;
    plant(None);
    println!("BesideCountsNodesAlone: {failing} of {CASES} cases fail");
    assert!(
        failing * 2 > CASES,
        "the plant fails {failing} of {CASES} cases"
    );
}

/// Keys of one unit can stand for records beside a subtree: they are
/// counted after the records of the subtrees, within their range, and
/// the subtree of their unit is passed where the unit is of the
/// cursor's column.
#[test]
fn keys_that_stand_for_records_are_counted_beside_a_subtree() {
    let session = Session::over(3).unwrap();
    let mut pages = pages();
    let marks = Unit::new(Column::Aux, X);
    for key in [&b"da"[..], b"db", b"e"] {
        pages.flat.insert((marks, key.to_vec()), Vec::new());
    }
    let txn = session.begin();
    let at = txn.pin();
    let stand_ins = StandIns {
        unit: marks,
        low: b"d",
        high: b"e",
    };
    let count = |unit, back, limit, stand_ins| {
        txn.beside(&Asked(&pages), &at, unit, back, limit, stand_ins)
            .expect("a count")
    };
    // A cursor over the nodes under Z: two nodes under X before it,
    // and the two keys that stand for records, whichever way.
    assert_eq!(count(Unit::data(Z), true, 5, Some(stand_ins)), 4);
    assert_eq!(count(Unit::data(Z), true, 3, Some(stand_ins)), 3);
    assert_eq!(count(Unit::data(Z), false, 5, Some(stand_ins)), 2);
    // A cursor of the column that holds them: the records of their
    // unit are not counted as records of its subtree.
    let aux = Unit::new(Column::Aux, Z);
    assert_eq!(count(aux, true, 5, None), 3);
    assert_eq!(count(aux, true, 5, Some(stand_ins)), 2);
    // The transaction's own writes of the unit are counted as they are.
    let wrote = [
        RecordWrite::Delete {
            unit: marks,
            key: b"da",
        },
        RecordWrite::Put {
            unit: marks,
            key: b"dz",
            value: b"",
        },
        RecordWrite::Put {
            unit: marks,
            key: b"dy",
            value: b"",
        },
    ];
    apply(&txn, &pages, &[], &[], &wrote).expect("three flat writes");
    assert_eq!(count(aux, true, 5, Some(stand_ins)), 3);
    assert_eq!(count(aux, true, 5, None), 4);
}

/// Moves, through `txn`, the subtree under `Z`, which the node `h` of
/// `X` hosts, to `Y` under a new node `k` of `X`.
fn moved(txn: &Txn<'_>, pages: &Pages) -> Result<(), WriterError> {
    let hosted = [Y];
    let host = NodePut {
        hosted: Hosted::Set(&hosted),
        ..put(b"k", &[3; 32], ValuePut::Value(b"tree"), None)
    };
    let moves = [SubtreeWrite::Move {
        from: Z,
        to: Y,
        host: HostPut {
            subtree: X,
            key: b"k",
            position: 0,
        },
        read: Some(cell(1).carried()),
        below: &[],
    }];
    let nodes = [host];
    let merks = [merk(X, &nodes, &[])];
    let batch = Batch {
        records: &[],
        merks: &merks,
        subtrees: &moves,
    };
    txn.apply(&batch, &Staged::at(txn.stamp()), pages).map(drop)
}

fn beside_the_move(subtree: Subtree) -> WriterError {
    WriterError::Batch(BatchError::MoveBeside { subtree })
}

/// A cursor reads the committed side of the view it was opened on, and
/// the moves of a transaction are those of the newest view. So a cursor
/// from before a commit reads on until the transaction moves a subtree,
/// and is refused from then on where the move decides what is under its
/// subtree (MV7): by a step, a seek and the read under it, over the
/// nodes and over the flat records. The refusal is no conflict, and is
/// of that cursor alone: a cursor over a subtree that no move decides
/// reads on, of its view, and a cursor that is opened after the commit
/// reads what the transaction reads, until the next commit is
/// published, whichever it is.
#[test]
fn a_cursor_from_before_a_commit_is_refused_where_a_move_decides() {
    let session = Session::over(3).unwrap();
    let pages = pages();
    let txn = session.begin();
    let before = txn.pin();
    // A commit beside puts a node into the Merk under `Z`.
    let other = session.begin();
    let made = [put(b"n", &[4; 32], ValuePut::Value(b"v"), None)];
    apply(&other, &pages, &[], &[merk(Z, &made, &[])], &[]).expect("a put");
    assert_eq!(other.commit(), Ok(Committed::Published(1)));
    // Before the move, the cursor reads its view.
    assert!(keys(&txn, &pages, &before, Z, false).is_empty());
    assert!(keys(&txn, &pages, &before, Y, false).is_empty());

    moved(&txn, &pages).expect("the subtree is moved");
    let step =
        |at: &Arc<View>, subtree| txn.step(&Asked(&pages), at, subtree, Bound::Unbounded, false);
    let aux = |subtree| Unit::new(Column::Aux, subtree);
    for subtree in [Z, Y] {
        let refused = Some(beside_the_move(subtree));
        assert_eq!(step(&before, subtree).err(), refused);
        let seek = txn.step(
            &Asked(&pages),
            &before,
            subtree,
            Bound::Included(b"n"),
            true,
        );
        assert_eq!(seek.err(), refused);
        let read = txn.read_at(&Asked(&pages), &before, subtree, b"n", false);
        assert_eq!(read.err(), refused);
        let flat = txn.flat_step(
            &Asked(&pages),
            &before,
            aux(subtree),
            Bound::Unbounded,
            false,
        );
        assert_eq!(flat.err(), refused);
        let record = txn.flat_at(&Asked(&pages), &before, aux(subtree), b"a");
        assert_eq!(record.err(), refused);
    }
    // What lies beside a subtree is counted by cursors of the others:
    // one of them is refused.
    let counted = txn.beside(&Asked(&pages), &before, Unit::data(X), false, 1, None);
    assert_eq!(counted.err(), Some(beside_the_move(Y)));
    // The Merk that hosts the subtree is decided by no move: its cursor
    // reads on, with the node that the move put.
    assert_eq!(
        keys(&txn, &pages, &before, X, false),
        named(&[b"g", b"h", b"k"])
    );

    // A cursor that is opened now reads the Merk under its new prefix,
    // with the node that the commit put, and nothing under the old.
    let now = txn.pin();
    assert_eq!(keys(&txn, &pages, &now, Y, false), named(&[b"n"]));
    assert!(keys(&txn, &pages, &now, Z, false).is_empty());
    assert_eq!(
        txn.beside(&Asked(&pages), &now, Unit::data(X), false, 5, None),
        Ok(1)
    );

    // The next commit does the same to that cursor.
    let third = session.begin();
    let record = [RecordWrite::Put {
        unit: Unit::new(Column::Meta, X),
        key: b"u",
        value: b"beside",
    }];
    apply(&third, &pages, &[], &[], &record).expect("a flat put");
    assert_eq!(third.commit(), Ok(Committed::Published(2)));
    assert_eq!(step(&now, Y).err(), Some(beside_the_move(Y)));
    assert_eq!(
        keys(&txn, &pages, &now, X, false),
        named(&[b"g", b"h", b"k"])
    );
    let newer = txn.pin();
    assert_eq!(keys(&txn, &pages, &newer, Y, false), named(&[b"n"]));
    assert_eq!(txn.commit(), Ok(Committed::Published(3)));
}

/// Whose commit it is makes no difference. A cursor is kept across the
/// commit of its own transaction, and the transaction, used again,
/// moves a subtree to the cursor's prefix: the cursor is refused, and
/// one that is opened then reads the subtree there.
#[test]
fn a_cursor_kept_across_the_commit_of_its_own_transaction_is_refused_where_a_move_decides() {
    let session = Session::over(3).unwrap();
    let pages = pages();
    let txn = session.begin();
    let kept = txn.pin();
    let made = [put(b"n", &[4; 32], ValuePut::Value(b"v"), None)];
    apply(&txn, &pages, &[], &[merk(Z, &made, &[])], &[]).expect("a put");
    assert_eq!(txn.commit(), Ok(Committed::Published(1)));
    assert!(keys(&txn, &pages, &kept, Y, false).is_empty());
    assert!(keys(&txn, &pages, &kept, Z, false).is_empty());

    moved(&txn, &pages).expect("the subtree is moved");
    let step = |at: &Arc<View>| txn.step(&Asked(&pages), at, Y, Bound::Unbounded, false);
    assert_eq!(step(&kept).err(), Some(beside_the_move(Y)));
    let now = txn.pin();
    assert_eq!(step(&now), Ok(Some(b"n".to_vec())));
    assert_eq!(txn.commit(), Ok(Committed::Published(2)));
}

/// A cursor is the first call of the mover after a commit met its
/// move. The transaction then serves its records by key and answers
/// for no move: the cursor is refused where the move decides, as a read
/// by key is, and that refusal is the conflict its commit ends in.
#[test]
fn a_cursor_that_is_opened_after_a_commit_met_the_move_is_refused() {
    let session = Session::over(3).unwrap();
    let pages = pages();
    let mover = session.begin();
    moved(&mover, &pages).expect("the subtree is moved");
    // A commit beside writes under the prefix that the move took the
    // subtree from.
    let other = session.begin();
    let made = [put(b"n", &[4; 32], ValuePut::Value(b"v"), None)];
    apply(&other, &pages, &[], &[merk(Z, &made, &[])], &[]).expect("a put");
    assert_eq!(other.commit(), Ok(Committed::Published(1)));

    let now = mover.pin();
    let by_key = |subtree| Some(WriterError::Batch(BatchError::MovedByKey { subtree }));
    let step = mover.step(&Asked(&pages), &now, Y, Bound::Unbounded, false);
    assert_eq!(step.err(), by_key(Y));
    let flat = mover.flat_step(
        &Asked(&pages),
        &now,
        Unit::new(Column::Aux, Y),
        Bound::Unbounded,
        false,
    );
    assert_eq!(flat.err(), by_key(Y));
    // A subtree that no move decides is read on.
    assert_eq!(
        keys(&mover, &pages, &now, X, false),
        named(&[b"g", b"h", b"k"])
    );
    assert_eq!(mover.commit(), Err(WriterError::Conflict));
}

/// The pages as a cursor reads a node of them: the node under the key
/// as the pages have it.
pub(super) struct Shown<'a>(pub(super) &'a Pages);

impl crate::writer::Pages for Shown<'_> {
    type Node = Record;
    type Error = WriterError;

    fn node(
        &self,
        subtree: Subtree,
        key: &[u8],
        _hint: Option<Handle>,
        with_value: bool,
    ) -> Result<Option<Record>, WriterError> {
        let found = self.0.nodes.get(&(subtree, key.to_vec()));
        Ok(found.map(|(record, value)| {
            let record = record.clone();
            if with_value {
                record.brought.keep(Arc::from(value.as_slice()));
            }
            record
        }))
    }

    fn root_at(&self, subtree: Subtree, key: &[u8]) -> Result<Option<Handle>, WriterError> {
        crate::writer::Pages::root_at(&Asked(self.0), subtree, key)
    }

    fn entry(&self, subtree: Subtree) -> Result<Option<PagesEntry>, WriterError> {
        crate::writer::Pages::entry(&Asked(self.0), subtree)
    }

    fn hosted(
        &self,
        subtree: Subtree,
        host: &crate::txn::HostName,
        at: Option<Handle>,
    ) -> Result<crate::writer::PagesHosted, WriterError> {
        crate::writer::Pages::hosted(&Asked(self.0), subtree, host, at)
    }

    fn beside(
        &self,
        subtree: Subtree,
        from: Bound<&[u8]>,
        back: bool,
    ) -> Result<Option<Vec<u8>>, WriterError> {
        crate::writer::Pages::beside(&Asked(self.0), subtree, from, back)
    }

    fn flat_beside(
        &self,
        unit: Unit,
        from: Bound<&[u8]>,
        back: bool,
    ) -> Result<Option<Vec<u8>>, WriterError> {
        crate::writer::Pages::flat_beside(&Asked(self.0), unit, from, back)
    }

    fn neighbour(
        &self,
        column: Column,
        from: Subtree,
        back: bool,
    ) -> Result<Option<Subtree>, WriterError> {
        crate::writer::Pages::neighbour(&Asked(self.0), column, from, back)
    }

    fn handle(&self, node: &Record) -> Option<Handle> {
        node.cell.map(|place| Handle::at(named_of(node), place))
    }

    fn record(&self, _key: &[u8], node: &Record) -> Option<Record> {
        Some(node.clone())
    }
}

/// What happens between the open of a cursor and the put that keeps the
/// value of a node it showed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Since {
    Nothing,
    /// A commit beside the transaction writes the node.
    ACommit,
    /// The transaction is rolled back, which ends what it held, and the
    /// cursor reads the node again: the handle is of that read.
    ARollbackAndARead,
    /// The transaction is rolled back, and the put is by the handle
    /// from before.
    ARollback,
}

/// A node that a cursor shows is its caller's to keep by the handle it
/// is shown with, and the keep is of the moment the handle was given.
///
/// With nothing since, the keep is answered for and the transaction
/// commits. After a rollback the cursor reads the node again, and the
/// handle of that read keeps it as well. A commit beside the
/// transaction that wrote the node since the cursor's open is not seen
/// by the cursor, which shows the node as it was: the keep by its
/// handle takes the bytes that were shown and is taken to be met, so
/// the commit ends in a conflict and not with a value that nobody
/// read. A handle from before a rollback dates nothing: its keep is
/// taken to be met too.
#[test]
fn a_node_that_a_cursor_shows_is_kept_by_its_handle_as_of_the_cursor_s_open() {
    let ended = |since: Since| {
        let session = Session::over(3).unwrap();
        let pages = pages();
        let txn = session.begin();
        let mut opened = txn.stamp();
        let at = txn.pin();
        let came = txn.step(&Asked(&pages), &at, X, Bound::Included(&b"g"[..]), false);
        assert_eq!(came, Ok(Some(b"g".to_vec())), "{since:?}");
        let shown = || match txn.read_at(&Shown(&pages), &at, X, b"g", true) {
            Ok(Read::Page(node)) => node.cell.map(|place| Handle::at(named_of(&node), place)),
            other => panic!("{since:?}: the node of the pages, and not {other:?}"),
        };
        let mut handle = shown();
        match since {
            Since::Nothing => {}
            Since::ACommit => {
                let other = session.begin();
                let node = [put(
                    b"g",
                    &[8; 32],
                    ValuePut::Value(b"other"),
                    Some(cell(2)),
                )];
                apply(&other, &pages, &[], &[merk(X, &node, &[])], &[]).expect("a put");
                assert_eq!(other.commit(), Ok(Committed::Published(1)));
                // The cursor shows the node as it was at its open.
                assert_eq!(shown(), Some(cell(2)));
            }
            Since::ARollbackAndARead => {
                txn.rollback().expect("no scope is open");
                opened = txn.stamp();
                handle = shown();
            }
            Since::ARollback => txn.rollback().expect("no scope is open"),
        }
        assert_eq!(handle, Some(cell(2)), "{since:?}");
        // The put keeps the value by the handle, with the bytes that
        // the cursor showed, under the stamp of the handle.
        let kept = |_: Subtree, _: &[u8]| {
            Some(Kept {
                bytes: b"item",
                read: None,
                stamp: None,
            })
        };
        let staged = Staged {
            stamp: Some(opened),
            oldest: None,
            kept: &kept,
            made: &|_, _| false,
            tight: true,
        };
        let node = [put(b"g", &[5; 32], ValuePut::Keep, handle)];
        let batch = Batch {
            merks: &[merk(X, &node, &[])],
            ..Batch::default()
        };
        let applied = txn.apply(&batch, &staged, &pages).map(|_| ());
        assert_eq!(applied, Ok(()), "{since:?}");
        // What the transaction reads under the key is what was shown.
        let own = txn.read_at(&Shown(&pages), &txn.pin(), X, b"g", true);
        let value = match own {
            Ok(Read::Entry(identity, record)) => {
                (txn.value_of(&Shown(&pages), X, identity, &record)).expect("the value")
            }
            other => panic!("{since:?}: the transaction's own node, and not {other:?}"),
        };
        assert_eq!(&*value, b"item", "{since:?}");
        txn.commit()
    };
    assert_eq!(ended(Since::Nothing), Ok(Committed::Published(1)));
    assert_eq!(ended(Since::ARollbackAndARead), Ok(Committed::Published(1)));
    assert_eq!(ended(Since::ACommit), Err(WriterError::Conflict));
    assert_eq!(ended(Since::ARollback), Err(WriterError::Conflict));
}
