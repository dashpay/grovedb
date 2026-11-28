//! Two groves that are made alike and then written by the same operations,
//! one on grove version 5, whose writes carry to the root, and one on grove
//! version 6, whose writes stop at stop points: after a finalize the two
//! have one root hash.

use grovedb_version::version::{v5::GROVE_V5, v6::GROVE_V6, GroveVersion};

use crate::{
    propagation,
    tests::{make_empty_grovedb, TempGroveDb},
    Element, Error, GroveDb, Transaction, TransactionArg,
};

pub(super) const EMPTY: &[&[u8]] = &[];

/// The path of a subtree, owned.
pub(super) type Path = Vec<Vec<u8>>;

/// A path from its segments.
pub(super) fn path(segments: &[&[u8]]) -> Path {
    segments.iter().map(|segment| segment.to_vec()).collect()
}

/// Whether `grove_version` is the one whose writes stop.
pub(super) fn stops(grove_version: &GroveVersion) -> bool {
    propagation::writes_stop(grove_version).expect("the rules of the grove version")
}

/// Puts `element` under `key` of the Merk at `path`.
pub(super) fn put<'db>(
    db: &'db GroveDb,
    path: &[&[u8]],
    key: &[u8],
    element: Element,
    transaction: TransactionArg<'db, '_>,
    grove_version: &GroveVersion,
) {
    db.insert(path, key, element, None, transaction, grove_version)
        .unwrap()
        .expect("the element is put");
}

/// Two groves made by the same writes.
pub(super) struct Twins {
    /// Written on grove version 5.
    pub carried: TempGroveDb,
    /// Written on grove version 6.
    pub stopped: TempGroveDb,
}

impl Twins {
    /// Two groves that `make` filled, on grove version 5 with no
    /// transaction.
    pub(super) fn made_by(make: impl Fn(&GroveDb)) -> Self {
        let twins = Twins {
            carried: make_empty_grovedb(),
            stopped: make_empty_grovedb(),
        };
        make(&twins.carried);
        make(&twins.stopped);
        assert_eq!(twins.committed_roots().0, twins.committed_roots().1);
        twins
    }

    fn committed_roots(&self) -> ([u8; 32], [u8; 32]) {
        let root = |db: &GroveDb, version| db.root_hash(None, version).unwrap().expect("a root");
        (
            root(&self.carried, &GROVE_V5),
            root(&self.stopped, &GROVE_V6),
        )
    }

    /// A transaction on each.
    pub(super) fn open(&self) -> Open<'_> {
        Open {
            twins: self,
            carried_tx: self.carried.start_transaction(),
            stopped_tx: self.stopped.start_transaction(),
        }
    }

    /// The committed root hashes are equal and the grove that was written
    /// on grove version 6 has no fault.
    pub(super) fn agree(&self) {
        let (carried, stopped) = self.committed_roots();
        assert_eq!(stopped, carried, "the committed root hashes");
        let issues = (self.stopped)
            .verify_grovedb(None, true, true, &GROVE_V6)
            .expect("the grove is verified");
        assert!(issues.is_empty(), "{issues:?}");
    }

    /// Runs `writes` on each with no transaction: every write finalizes
    /// itself, and the two agree.
    pub(super) fn agree_with_no_transaction(
        &self,
        writes: impl for<'db> Fn(&'db GroveDb, TransactionArg<'db, '_>, &GroveVersion),
    ) {
        writes(&self.carried, None, &GROVE_V5);
        writes(&self.stopped, None, &GROVE_V6);
        let read = self.stopped.start_transaction();
        assert!(self.stopped.is_finalized(Some(&read)).unwrap());
        drop(read);
        self.agree();
    }
}

/// A transaction on each of two groves.
pub(super) struct Open<'t> {
    twins: &'t Twins,
    pub carried_tx: Transaction<'t>,
    pub stopped_tx: Transaction<'t>,
}

impl<'t> Open<'t> {
    /// Runs `writes` in both transactions, each on its grove version.
    pub(super) fn both(
        &self,
        writes: impl for<'a> Fn(&'t GroveDb, TransactionArg<'t, 'a>, &GroveVersion),
    ) {
        writes(&self.twins.carried, Some(&self.carried_tx), &GROVE_V5);
        writes(&self.twins.stopped, Some(&self.stopped_tx), &GROVE_V6);
    }

    /// Runs `asks` in both transactions, each on its grove version: the two
    /// answer alike, and the answer is returned.
    pub(super) fn both_answer<T: PartialEq + std::fmt::Debug>(
        &self,
        asks: impl for<'a> Fn(&'t GroveDb, TransactionArg<'t, 'a>, &GroveVersion) -> T,
    ) -> T {
        let carried = asks(&self.twins.carried, Some(&self.carried_tx), &GROVE_V5);
        let stopped = asks(&self.twins.stopped, Some(&self.stopped_tx), &GROVE_V6);
        assert_eq!(stopped, carried, "grove version 6 beside grove version 5");
        stopped
    }

    /// The grove that is written on grove version 6.
    pub(super) fn stopped(&self) -> &'t GroveDb {
        &self.twins.stopped
    }

    /// The grove that is written on grove version 5.
    pub(super) fn carried(&self) -> &'t GroveDb {
        &self.twins.carried
    }

    /// The paths of the subtrees that have a mark, in the transaction of
    /// grove version 6.
    pub(super) fn marks(&self) -> Vec<Path> {
        propagation::marked_under(&self.twins.stopped.db, &[], &self.stopped_tx)
            .expect("the marks are listed")
    }

    /// The marks are those of `paths`, whatever their order.
    pub(super) fn marked(&self, paths: &[&[&[u8]]]) {
        let mut expected: Vec<Path> = paths.iter().map(|segments| path(segments)).collect();
        let mut marked = self.marks();
        expected.sort();
        marked.sort();
        assert_eq!(marked, expected, "the marks that stand");
    }

    /// A write stopped in the transaction of grove version 6: it is not
    /// finalized, and it has no root hash.
    pub(super) fn is_not_finalized(&self) {
        let stopped = self.stopped();
        assert!(!stopped.is_finalized(Some(&self.stopped_tx)).unwrap());
        assert!(matches!(
            stopped
                .root_hash(Some(&self.stopped_tx), &GROVE_V6)
                .unwrap(),
            Err(Error::NotFinalized(_))
        ));
    }

    /// Finalizes the transaction of grove version 6: the finalize adds and
    /// removes no bytes, and the two transactions then have one root hash.
    pub(super) fn finalize(&self) {
        let stopped = self.stopped();
        let finalize = stopped.finalize(&self.stopped_tx, &GROVE_V6);
        finalize.value.expect("the finalize");
        assert_eq!(finalize.cost.storage_cost.added_bytes, 0);
        assert!(!finalize.cost.storage_cost.removed_bytes.has_removal());
        assert!(stopped.is_finalized(Some(&self.stopped_tx)).unwrap());
        let stopped_root = stopped
            .root_hash(Some(&self.stopped_tx), &GROVE_V6)
            .unwrap()
            .expect("a finalized transaction has a root hash");
        let carried_root = (self.twins.carried)
            .root_hash(Some(&self.carried_tx), &GROVE_V5)
            .unwrap()
            .expect("a root hash");
        assert_eq!(
            stopped_root, carried_root,
            "the root hashes after the finalize"
        );
    }

    /// Ends both transactions: the one of grove version 6, which is not
    /// finalized, is finalized, both are committed, and the two groves
    /// agree.
    pub(super) fn close(self) {
        self.is_not_finalized();
        self.close_finalized_or_not();
    }

    /// As [`Self::close`], for a transaction that may be finalized.
    pub(super) fn close_finalized_or_not(self) {
        self.finalize();
        let Open {
            twins,
            carried_tx,
            stopped_tx,
        } = self;
        (twins.stopped.commit_transaction(stopped_tx).unwrap())
            .expect("a finalized transaction commits");
        (twins.carried.commit_transaction(carried_tx).unwrap()).expect("the commit");
        twins.agree();
    }
}
