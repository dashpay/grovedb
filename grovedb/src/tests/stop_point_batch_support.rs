//! Two groves that are built alike, for the tests of a batch that stops at
//! stop points: one is written by grove version 5, which carries every
//! batch to the root, and one by grove version 6, which stops and is
//! carried by a finalize. What the second ends as is held to the first.

use grovedb_costs::OperationCost;
use grovedb_version::version::{v5::GROVE_V5, v6::GROVE_V6, GroveVersion};

use crate::{
    batch::{BatchApplyOptions, QualifiedGroveDbOp},
    propagation,
    tests::{make_empty_grovedb, TempGroveDb},
    Element, Error, GroveDb, Transaction,
};

/// The path of a subtree, owned.
pub(super) type Path = Vec<Vec<u8>>;

/// The path of the root Merk.
pub(super) const ROOT: &[&[u8]] = &[];

pub(super) fn path(segments: &[&[u8]]) -> Path {
    segments.iter().map(|segment| segment.to_vec()).collect()
}

/// An insert of `element` under `key` of the Merk at `at`.
pub(super) fn insert(at: &[&[u8]], key: &[u8], element: Element) -> QualifiedGroveDbOp {
    QualifiedGroveDbOp::insert_or_replace_op(path(at), key.to_vec(), element)
}

/// The paths of the subtrees that have a mark in `transaction`.
pub(super) fn marks(db: &GroveDb, transaction: &Transaction) -> Vec<Path> {
    propagation::marked_under(&db.db, &[], transaction).expect("the marks are listed")
}

/// Applies `ops` as one batch, and gives what the batch was charged.
pub(super) fn apply(
    db: &GroveDb,
    ops: Vec<QualifiedGroveDbOp>,
    transaction: &Transaction,
    grove_version: &GroveVersion,
) -> OperationCost {
    let applied = db.apply_batch(ops, None, Some(transaction), grove_version);
    applied.value.expect("the batch is applied");
    applied.cost
}

/// Applies `ops` as one batch that is refused, and gives the refusal.
pub(super) fn refused(
    db: &GroveDb,
    ops: Vec<QualifiedGroveDbOp>,
    options: Option<BatchApplyOptions>,
    transaction: &Transaction,
    grove_version: &GroveVersion,
) -> Error {
    db.apply_batch(ops, options, Some(transaction), grove_version)
        .unwrap()
        .expect_err("the batch is refused")
}

/// A grove whose batches carry to the root, and one built like it whose
/// batches stop.
pub(super) struct Groves {
    pub(super) carried: TempGroveDb,
    pub(super) stopped: TempGroveDb,
}

impl Groves {
    /// Two groves that `build` made, by writes of grove version 5 with no
    /// transaction.
    pub(super) fn built_by(build: impl Fn(&GroveDb, &GroveVersion)) -> Self {
        let groves = Groves {
            carried: make_empty_grovedb(),
            stopped: make_empty_grovedb(),
        };
        build(&groves.carried, &GROVE_V5);
        build(&groves.stopped, &GROVE_V5);
        assert_eq!(
            groves.carried.root_hash(None, &GROVE_V5).unwrap().unwrap(),
            groves.stopped.root_hash(None, &GROVE_V5).unwrap().unwrap(),
            "the two groves are built alike"
        );
        groves
    }

    /// Runs `write` in a transaction of each grove: by grove version 5 on
    /// the one that carries, by grove version 6 on the one that stops.
    pub(super) fn write<'db>(
        &'db self,
        carried_tx: &Transaction<'db>,
        stopped_tx: &Transaction<'db>,
        write: impl Fn(&'db GroveDb, &Transaction<'db>, &GroveVersion),
    ) {
        write(&self.carried, carried_tx, &GROVE_V5);
        write(&self.stopped, stopped_tx, &GROVE_V6);
    }

    /// Applies the batch `ops` gives to each grove
    /// ([`Self::write`]), and gives what each was charged: the batch that
    /// carried first.
    pub(super) fn apply<'db>(
        &'db self,
        carried_tx: &Transaction<'db>,
        stopped_tx: &Transaction<'db>,
        ops: impl Fn() -> Vec<QualifiedGroveDbOp>,
    ) -> (OperationCost, OperationCost) {
        (
            apply(&self.carried, ops(), carried_tx, &GROVE_V5),
            apply(&self.stopped, ops(), stopped_tx, &GROVE_V6),
        )
    }

    /// The marks that stand in the grove that stops.
    pub(super) fn marks(&self, stopped_tx: &Transaction) -> Vec<Path> {
        marks(&self.stopped, stopped_tx)
    }

    /// Finalizes the grove that stops, in the middle of its transaction,
    /// and holds its root hash to that of the grove that carries.
    pub(super) fn finalize<'db>(
        &'db self,
        carried_tx: &Transaction<'db>,
        stopped_tx: &Transaction<'db>,
    ) {
        let stopped = &self.stopped;
        assert!(!stopped.is_finalized(Some(stopped_tx)).unwrap());
        assert!(matches!(
            stopped.root_hash(Some(stopped_tx), &GROVE_V6).unwrap(),
            Err(Error::NotFinalized(_))
        ));
        let finalize = stopped.finalize(stopped_tx, &GROVE_V6);
        finalize.value.expect("the finalize");
        assert_eq!(finalize.cost.storage_cost.added_bytes, 0);
        assert_eq!(
            finalize
                .cost
                .storage_cost
                .removed_bytes
                .total_removed_bytes(),
            0
        );
        assert!(stopped.is_finalized(Some(stopped_tx)).unwrap());
        assert!(self.marks(stopped_tx).is_empty());
        assert_eq!(
            stopped
                .root_hash(Some(stopped_tx), &GROVE_V6)
                .unwrap()
                .expect("a finalized transaction has a root hash"),
            (self.carried)
                .root_hash(Some(carried_tx), &GROVE_V5)
                .unwrap()
                .unwrap(),
            "the finalized grove has the root hash of the one that carried"
        );
    }

    /// What every test of a batch that stops ends with. The grove that
    /// stops is not finalized and gives no root hash. One finalize, which
    /// adds and removes no bytes, gives it the root hash of the grove that
    /// carries, and so it stays once both are committed. `hosts` are
    /// elements, each by its path and key, that are read from both groves
    /// and held to be the same.
    pub(super) fn end_alike<'db>(
        &'db self,
        carried_tx: Transaction<'db>,
        stopped_tx: Transaction<'db>,
        hosts: &[(&[&[u8]], &[u8])],
    ) {
        self.finalize(&carried_tx, &stopped_tx);
        self.commit_alike(carried_tx, stopped_tx, hosts);
    }

    /// The end of [`Self::end_alike`], for a test that made the finalize
    /// itself ([`Self::finalize`]).
    pub(super) fn commit_alike<'db>(
        &'db self,
        carried_tx: Transaction<'db>,
        stopped_tx: Transaction<'db>,
        hosts: &[(&[&[u8]], &[u8])],
    ) {
        for (at, key) in hosts {
            assert_eq!(
                (self.stopped)
                    .get(*at, key, Some(&stopped_tx), &GROVE_V6)
                    .unwrap()
                    .expect("the host is read where writes stopped"),
                (self.carried)
                    .get(*at, key, Some(&carried_tx), &GROVE_V5)
                    .unwrap()
                    .expect("the host is read where writes carried"),
                "the element under {key:?} of {at:?}"
            );
        }
        (self.stopped)
            .commit_transaction(stopped_tx)
            .unwrap()
            .expect("a finalized transaction commits");
        (self.carried)
            .commit_transaction(carried_tx)
            .unwrap()
            .expect("the transaction that carried commits");
        assert_eq!(
            self.stopped.root_hash(None, &GROVE_V6).unwrap().unwrap(),
            self.carried.root_hash(None, &GROVE_V5).unwrap().unwrap(),
            "the committed groves have one root hash"
        );
        for (db, grove_version) in [(&self.stopped, &GROVE_V6), (&self.carried, &GROVE_V5)] {
            let issues = db
                .verify_grovedb(None, true, false, grove_version)
                .expect("the grove is verified");
            assert!(issues.is_empty(), "the grove verifies: {issues:?}");
        }
    }
}
