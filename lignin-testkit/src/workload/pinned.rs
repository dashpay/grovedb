//! What lets [`super::apply()`] build against the engine the golden corpus
//! is pinned to.
//!
//! The corpus of grove versions 1 to 5 is recorded from upstream's engine
//! at a pinned commit (see `corpus/README.md`), with this crate taken from
//! the branch that adds to the corpus. Three things differ there, and this
//! file is the only place that knows any of them. The build script says
//! which of the two this build is: the cfg `grovedb_engine_seam` is set
//! where GroveDB has the `Engine` seam.
//!
//! # Savepoints
//!
//! Upstream's `GroveDb` has no `set_savepoint` and no
//! `rollback_to_savepoint`: there a savepoint is set on the transaction.
//! The branch's has both, and on an engine whose transaction is a type of
//! its own they are the only way to a savepoint.
//!
//! [`Savepoints`] gives `GroveDb` the two methods in upstream's form. An
//! inherent method is preferred to a trait's, so where `GroveDb` has them
//! the calls of [`super::apply()`] are GroveDB's own, and what is here is
//! not called.
//!
//! # The engine
//!
//! The branch's `GroveDb<E>` is generic over its engine, and
//! [`super::apply()`] applies an operation to a database of any engine
//! that is a [`StreamEngine`]. Upstream's `GroveDb` has no engine
//! parameter. So the functions that are generic over an engine `E` write
//! the parameter under `#[cfg(grovedb_engine_seam)]` and name the database
//! and its transactions through [`Db`], [`Tx`] and [`TxArg`]. Against
//! upstream's engine the parameter is gone and `E` is [`Upstream`], the
//! one engine there is, for which the three are upstream's own types.
//!
//! # Stop points
//!
//! From grove version 6 a write stops at a stop point, and
//! `GroveDb::finalize` carries what stopped to the root of the grove
//! (`docs/lignindb/stop-points.md`). Upstream's engine has no grove version
//! whose writes stop: no `GroveDb::finalize`, no `GroveDb::is_finalized`,
//! no `Error::NotFinalized`, and no rules in Merk to ask whether a write
//! stops. [`stop_points`] is what a consumer of a stream asks instead of
//! GroveDB: with the seam it answers from the engine, and without it it
//! answers that no write stops, that a finalize does nothing and costs
//! nothing, and that every transaction is finalized.

use grovedb::{Error, GroveDb, Transaction};

/// Savepoints set on the transaction, under the names and with the
/// signatures `GroveDb` has for them where it sets them itself.
#[allow(dead_code, clippy::result_large_err)]
pub(super) trait Savepoints {
    /// `Transaction::set_savepoint`.
    fn set_savepoint<'db>(&'db self, transaction: &Transaction<'db>) -> Result<(), Error>;

    /// `Transaction::rollback_to_savepoint`.
    fn rollback_to_savepoint<'db>(&'db self, transaction: &Transaction<'db>) -> Result<(), Error>;
}

impl Savepoints for GroveDb {
    fn set_savepoint<'db>(&'db self, transaction: &Transaction<'db>) -> Result<(), Error> {
        transaction.set_savepoint();
        Ok(())
    }

    fn rollback_to_savepoint<'db>(&'db self, transaction: &Transaction<'db>) -> Result<(), Error> {
        transaction.rollback_to_savepoint().map_err(Error::from)
    }
}

#[cfg(grovedb_engine_seam)]
mod engine {
    use grovedb::{Engine, GroveDb, Transaction, TransactionArg};

    /// The engine of a database that names none.
    pub use grovedb::engine::DefaultEngine;

    /// An engine a workload stream is applied to: an [`Engine`] whose
    /// transactions say which kind they are.
    ///
    /// A write transaction and a snapshot read transaction are one type of
    /// an engine, and `Engine` has no way to ask which a value is: whoever
    /// started it knows. [`apply`](super::super::apply()) is handed a
    /// transaction by its caller and refuses a step given the wrong kind,
    /// so it asks here.
    ///
    /// Registering an engine with the workloads is this one function.
    pub trait StreamEngine: Engine {
        /// Whether `transaction` is a snapshot read transaction.
        fn is_snapshot_read(transaction: &Transaction<'_, Self>) -> bool;
    }

    /// A database on engine `E`.
    pub type Db<E> = GroveDb<E>;
    /// A transaction of engine `E`.
    pub type Tx<'db, E> = Transaction<'db, E>;
    /// A transaction of engine `E`, or none.
    pub type TxArg<'db, 'a, E> = TransactionArg<'db, 'a, E>;
}

#[cfg(not(grovedb_engine_seam))]
mod engine {
    use grovedb::{GroveDb, Transaction};

    /// What stands for an engine where `GroveDb` has none to name: the
    /// types of the database and of its transactions.
    pub trait StreamEngine {
        /// The database.
        type Db;
        /// A transaction of the database.
        type Transaction<'db>;

        /// Whether `transaction` is a snapshot read transaction.
        fn is_snapshot_read(transaction: &Self::Transaction<'_>) -> bool;
    }

    /// Upstream's engine: the one a `GroveDb` without the seam runs on.
    pub enum Upstream {}

    impl StreamEngine for Upstream {
        type Db = GroveDb;
        type Transaction<'db> = Transaction<'db>;

        fn is_snapshot_read(transaction: &Transaction<'_>) -> bool {
            transaction.is_snapshot_read()
        }
    }

    /// The engine of a database that names none.
    pub type DefaultEngine = Upstream;
    /// A database on engine `E`.
    pub type Db<E> = <E as StreamEngine>::Db;
    /// A transaction of engine `E`.
    pub type Tx<'db, E> = <E as StreamEngine>::Transaction<'db>;
    /// A transaction of engine `E`, or none.
    pub type TxArg<'db, 'a, E> = Option<&'a Tx<'db, E>>;
}

pub use engine::*;

/// What whoever applies a stream asks about stop points, on either engine
/// this crate builds against.
#[cfg(grovedb_engine_seam)]
pub mod stop_points {
    use grovedb::Error;
    use grovedb_costs::CostResult;
    use grovedb_merk::cost_model::{propagation_cost_model, Carrier};
    use grovedb_version::version::GroveVersion;

    use super::{Db, StreamEngine, Tx};

    /// Whether a write of `grove_version` stops at a stop point and leaves
    /// what is above it to a finalize. The answer is the engine's: the
    /// rules of the grove version say who carries a changed Merk into the
    /// element that hosts it, and no number of a version is named here.
    #[expect(
        clippy::result_large_err,
        reason = "the rules fail with GroveDB's own error, whatever its size"
    )]
    pub fn writes_stop(grove_version: &GroveVersion) -> Result<bool, Error> {
        propagation_cost_model(grove_version)
            .map(|rules| rules.carrier() == Carrier::Finalize)
            .map_err(Error::MerkError)
    }

    /// `GroveDb::finalize` of `transaction`: every subtree that a write of
    /// it stopped at is carried to the root of the grove. Its cost is the
    /// cost of that call, and nothing on a grove version whose writes
    /// carry to the root themselves.
    pub fn finalize<'db, E: StreamEngine>(
        db: &'db Db<E>,
        transaction: &Tx<'db, E>,
        grove_version: &GroveVersion,
    ) -> CostResult<(), Error> {
        db.finalize(transaction, grove_version)
    }

    /// `GroveDb::is_finalized` of `transaction`: whether no write of it
    /// stopped at a stop point since its last finalize. A root hash, a
    /// proof and a commit are refused of a transaction that is not.
    #[expect(
        clippy::result_large_err,
        reason = "the read fails with GroveDB's own error, whatever its size"
    )]
    pub fn is_finalized<E: StreamEngine>(
        db: &Db<E>,
        transaction: &Tx<'_, E>,
    ) -> Result<bool, Error> {
        db.is_finalized(Some(transaction))
    }

    /// Whether `refused` is the refusal of an operation that needs a
    /// finalized tree: what was asked is refused of a transaction that is
    /// not finalized, or the operation names a subtree that a write
    /// stopped at or under and says that a finalize comes first.
    pub fn asks_for_a_finalize(refused: &Error) -> bool {
        match refused {
            Error::NotFinalized(_) => true,
            Error::NotSupported(why) => why.contains("finalize"),
            _ => false,
        }
    }
}

/// What whoever applies a stream asks about stop points, on the engine the
/// golden corpus of grove versions 1 to 5 is pinned to: it has no grove
/// version whose writes stop.
#[cfg(not(grovedb_engine_seam))]
pub mod stop_points {
    use grovedb::Error;
    use grovedb_costs::{CostResult, CostsExt, OperationCost};
    use grovedb_version::version::GroveVersion;

    // The one engine there is: a function that is generic over an engine
    // where GroveDB has the seam names none here, as in `apply`.
    use super::{Db, Tx, Upstream as E};

    /// Whether a write of `grove_version` stops at a stop point: none
    /// does.
    #[expect(
        clippy::result_large_err,
        reason = "the form it has where the rules of the engine are asked"
    )]
    pub fn writes_stop(_grove_version: &GroveVersion) -> Result<bool, Error> {
        Ok(false)
    }

    /// A finalize of `transaction`: nothing, for nothing.
    pub fn finalize<'db>(
        _db: &'db Db<E>,
        _transaction: &Tx<'db, E>,
        _grove_version: &GroveVersion,
    ) -> CostResult<(), Error> {
        Ok(()).wrap_with_cost(OperationCost::default())
    }

    /// Whether `transaction` is finalized: every one is.
    #[expect(
        clippy::result_large_err,
        reason = "the form it has where the engine is asked"
    )]
    pub fn is_finalized(_db: &Db<E>, _transaction: &Tx<'_, E>) -> Result<bool, Error> {
        Ok(true)
    }

    /// Whether `refused` is the refusal of an operation that needs a
    /// finalized tree: no operation is refused for that.
    pub fn asks_for_a_finalize(_refused: &Error) -> bool {
        false
    }
}
