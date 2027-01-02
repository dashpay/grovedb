//! Ages a kept database by the run of [`Aging`]
//! (`lignin-bench age --steps N`).
//!
//! A database that was loaded and never written to again shows an engine as
//! no node has it: RocksDB with whatever files its last flushes left, and
//! LigninDB with pages that no write has split or moved. The same steps age
//! both, and nothing is compacted by hand. How many steps a database has had
//! stands in a note beside it, from which the reads know what lives there.

use std::path::{Path, PathBuf};

use grovedb_version::version::GroveVersion;

use super::{
    engine::{Block, Engine},
    run::{disk_usage, kept_database, Settings},
    BenchError,
};
use crate::workload::{aging::Aging, drive::Documents, Op};

/// The note of `E`'s kept database in `scratch`.
fn note<E: Engine>(scratch: &Path) -> PathBuf {
    scratch.join(format!("{}.aged", E::NAME))
}

/// Removes the note of `E`: the database it was of is there no more.
pub(super) fn forget<E: Engine>(scratch: &Path) -> Result<(), BenchError> {
    let path = note::<E>(scratch);
    match std::fs::remove_file(&path) {
        Err(error) if error.kind() != std::io::ErrorKind::NotFound => Err(BenchError::io(
            format!("removing {}", path.display()),
            error,
        )),
        _ => Ok(()),
    }
}

/// Refuses a run whose load left an owner without a document.
pub(super) fn check(aging: &Aging) -> Result<(), BenchError> {
    match aging.bare_owner() {
        Some(owner) => Err(BenchError::Check(format!(
            "the state cannot be aged: owner {owner} had no document of the load"
        ))),
        None => Ok(()),
    }
}

/// How many steps the kept database of `E` has been aged by: 0 without a
/// note. Refused where the note says that an ageing did not end, since what
/// lives there is not known then.
pub(super) fn steps_of<E: Engine>(settings: &Settings) -> Result<u64, BenchError> {
    let path = note::<E>(&settings.scratch);
    let text = match std::fs::read_to_string(&path) {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(0),
        Err(error) => return Err(BenchError::io(format!("reading {}", path.display()), error)),
    };
    (text.lines())
        .find_map(|line| line.strip_prefix("aged=")?.trim().parse().ok())
        .ok_or_else(|| {
            BenchError::Check(format!(
                "{} names no steps: the database was left in the middle of an ageing",
                path.display()
            ))
        })
}

/// Commits `blocks`, each as one transaction.
pub(super) fn commit_blocks<E: Engine>(
    engine: &mut E,
    blocks: impl IntoIterator<Item = Vec<Op>>,
    grove_version: &GroveVersion,
) -> Result<(), BenchError> {
    for block in blocks {
        let mut transaction = engine.begin_block();
        for op in &block {
            transaction.apply(op, grove_version)?;
        }
        transaction.commit()?;
        engine.settle()?;
    }
    Ok(())
}

/// Ages the kept database of `E` by `steps` more steps, flushes it, and says
/// what it was left as.
pub(super) fn age<E: Engine>(
    settings: &Settings,
    steps: u64,
    grove_version: &GroveVersion,
) -> Result<String, BenchError> {
    let dir = kept_database::<E>(settings)?;
    let from = steps_of::<E>(settings)?;
    let loaded = Documents {
        documents: settings.documents,
        ..settings.workload()
    };
    let mut aging = Aging::new(loaded, settings.seed, from);
    check(&aging)?;
    let path = note::<E>(&settings.scratch);
    let noted = |text: String| {
        std::fs::write(&path, text)
            .map_err(|error| BenchError::io(format!("writing {}", path.display()), error))
    };
    let mut engine = E::open_with(&dir, &settings.engine)?;
    engine.settle()?;
    noted(format!("aging from {from} by {steps}\n"))?;
    commit_blocks(&mut engine, aging.blocks(steps), grove_version)?;
    engine.flush()?;
    engine.wait_for_background()?;
    let (root, levels) = (engine.root_hash(grove_version)?, engine.levels()?);
    let size = disk_usage(&dir)?.bytes;
    drop(engine);
    noted(format!("aged={}\n", aging.steps()))?;
    Ok(format!(
        "{}: {} steps since the load, {} documents live, root hash {}, {size} bytes on disk{}\n",
        E::NAME,
        aging.steps(),
        aging.live(),
        hex::encode(root),
        levels.map_or(String::new(), |levels| format!(
            ", files by level {levels:?}"
        )),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bench::RocksDbEngine;

    /// The count of an ageing goes with the database it was of.
    #[test]
    fn a_new_load_has_no_note_of_the_ageing_before_it() {
        let dir = tempfile::tempdir().unwrap();
        let settings = Settings::reference(dir.path().to_path_buf());
        let steps = || steps_of::<RocksDbEngine>(&settings);
        forget::<RocksDbEngine>(dir.path()).unwrap();
        std::fs::write(note::<RocksDbEngine>(dir.path()), "aged=5\n").unwrap();
        assert_eq!(steps().unwrap(), 5);
        forget::<RocksDbEngine>(dir.path()).unwrap();
        assert_eq!(steps().unwrap(), 0);
        std::fs::write(note::<RocksDbEngine>(dir.path()), "aging from 0 by 5\n").unwrap();
        assert!(steps().is_err());
    }
}
