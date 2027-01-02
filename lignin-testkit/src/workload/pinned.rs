//! What lets [`super::apply()`] build against the engine the golden corpus
//! is pinned to.
//!
//! The corpus is recorded from upstream's engine at a pinned commit (see
//! `corpus/README.md`), with this crate taken from the branch that adds to
//! the corpus. Two things differ there, and this file is the only place that
//! knows either. The build script says which of the two this build is: the
//! cfg `grovedb_engine_seam` is set where GroveDB has the `Engine` seam.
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

/// A step on the undo scopes of a transaction.
#[derive(Clone, Copy, Debug)]
pub(super) enum UndoStep {
    /// A scope is opened.
    Begin,
    /// The innermost scope is closed and its writes kept.
    Finish,
    /// The innermost scope is closed and its writes discarded.
    Rollback,
}

#[cfg(grovedb_engine_seam)]
mod engine {
    use grovedb::{
        operations::dump_load::DumpLoadError, Engine, Error, GroveDb, Transaction, TransactionArg,
    };
    use grovedb_costs::{CostResult, CostsExt, OperationCost};
    use grovedb_version::version::GroveVersion;

    use super::UndoStep;

    /// Makes `step` on the undo scopes of `transaction`, through the seam,
    /// and says how many scopes are open after it and whether the
    /// transaction is poisoned.
    #[allow(clippy::result_large_err)]
    pub(in super::super) fn undo_scope<E: StreamEngine>(
        db: &Db<E>,
        step: UndoStep,
        transaction: &Tx<'_, E>,
    ) -> Result<(usize, bool), Error> {
        let engine = db.engine();
        match step {
            UndoStep::Begin => engine.begin_undo_scope(transaction),
            UndoStep::Finish => engine.finish_undo_scope(transaction),
            UndoStep::Rollback => engine.rollback_undo_scope(transaction),
        }?;
        Ok((
            engine.undo_scope_depth(transaction),
            engine.is_poisoned(transaction),
        ))
    }

    /// The stream of a dump of the subtree under `key` in `path`
    /// (`GroveDb::dump_subtree`), read through `transaction`. A refusal
    /// of the dump is an error of the grove in the dump's words.
    #[allow(clippy::result_large_err)]
    pub(in super::super) fn dumped<'db, E: StreamEngine>(
        db: &'db Db<E>,
        path: &[Vec<u8>],
        key: &[u8],
        transaction: TxArg<'db, '_, E>,
        grove_version: &GroveVersion,
    ) -> Result<Vec<u8>, Error> {
        let mut stream = Vec::new();
        db.dump_subtree(path, key, &mut stream, transaction, grove_version)
            .map_err(of_the_hatch)?;
        Ok(stream)
    }

    /// The three calls of an apply (`GroveDb::load_subtree`,
    /// `subtree_root_as`, `replace_subtree_root`) of the dump `stream`
    /// to the subtree under `to` in `path`, in `transaction`.
    pub(in super::super) fn loaded<'db, E: StreamEngine>(
        db: &'db Db<E>,
        path: &[Vec<u8>],
        to: &[u8],
        stream: &[u8],
        transaction: TxArg<'db, '_, E>,
        grove_version: &GroveVersion,
    ) -> CostResult<(), Error> {
        let free = OperationCost::default();
        let loaded = match db.load_subtree(path, to, stream, transaction, grove_version) {
            Ok(loaded) => loaded,
            Err(error) => return Err(of_the_hatch(error)).wrap_with_cost(free),
        };
        let element = &loaded.element;
        let root = match db.subtree_root_as(path, to, element, transaction, grove_version) {
            Ok(root) => root,
            Err(error) => return Err(error).wrap_with_cost(free),
        };
        if root != loaded.root {
            let why = "the records that were loaded do not give the root the dump states";
            return Err(Error::CorruptedData(why.to_owned())).wrap_with_cost(free);
        }
        db.replace_subtree_root(
            path,
            to,
            loaded.element,
            loaded.root,
            transaction,
            grove_version,
        )
    }

    /// The error of a dump or a load as an error of the grove: the
    /// grove's own, or one that carries the words of the refusal.
    fn of_the_hatch(error: DumpLoadError) -> Error {
        match error {
            DumpLoadError::Grove(error) => error,
            DumpLoadError::Refused(why) => Error::NotSupported(format!("refused: {why}")),
            DumpLoadError::Malformed(what) => {
                Error::CorruptedData(format!("malformed dump: {what}"))
            }
            DumpLoadError::Io(error) => Error::CorruptedData(format!("i/o: {error}")),
        }
    }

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

        /// Whether the engine drops what was under a tree with the
        /// tree's element, where RocksDB keeps it
        /// (`docs/lignindb/engine.md`, "An element written over a
        /// tree"). The differential fuzzer holds a candidate that does
        /// to a copy of the reference that has lost those records
        /// (`diff::leaves`). No engine does unless it says so.
        fn drops_with_the_element() -> bool {
            false
        }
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
    use grovedb::{Error, GroveDb, Transaction};
    use grovedb_costs::{CostResult, CostsExt, OperationCost};
    use grovedb_version::version::GroveVersion;

    use super::UndoStep;

    /// The engine the corpus is pinned to has no undo scopes, and no
    /// stream of the corpus asks for one.
    #[allow(clippy::result_large_err)]
    pub(in super::super) fn undo_scope(
        _: &Db<Upstream>,
        _: UndoStep,
        _: &Tx<'_, Upstream>,
    ) -> Result<(usize, bool), Error> {
        Err(Error::InvalidInput(
            "the engine the corpus is pinned to has no undo scopes",
        ))
    }

    /// The engine the corpus is pinned to has no dump of a subtree, and
    /// no stream of the corpus asks for one.
    #[allow(clippy::result_large_err)]
    pub(in super::super) fn dumped<'db>(
        _: &'db Db<Upstream>,
        _: &[Vec<u8>],
        _: &[u8],
        _: TxArg<'db, '_, Upstream>,
        _: &GroveVersion,
    ) -> Result<Vec<u8>, Error> {
        Err(Error::InvalidInput(
            "the engine the corpus is pinned to has no dump of a subtree",
        ))
    }

    /// The engine the corpus is pinned to has no load of a subtree, and
    /// no stream of the corpus asks for one.
    pub(in super::super) fn loaded<'db>(
        _: &'db Db<Upstream>,
        _: &[Vec<u8>],
        _: &[u8],
        _: &[u8],
        _: TxArg<'db, '_, Upstream>,
        _: &GroveVersion,
    ) -> CostResult<(), Error> {
        Err(Error::InvalidInput(
            "the engine the corpus is pinned to has no load of a subtree",
        ))
        .wrap_with_cost(OperationCost::default())
    }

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
