//! The run of a migration into a store of pages
//! (`lignin migrate --trial-page-store`): what refuses a source for it,
//! the look, the making of the store, and what is held behind it.
//!
//! # What refuses a source, beside what refuses it for today's store
//!
//! - **A pending drop.** The store is made with no drop record and no
//!   mark, so a source that still holds the record of a drop which was
//!   not drained is refused, with what to do. GroveDB's open drains
//!   nothing: its host does, by `GroveDb::flush_pending_prefix_drops`,
//!   and a node does so when it opens its store and again after each
//!   block. So the node is started once on RocksDB and stopped, and the
//!   source is migrated then.
//! - **An item, a sum item or an item with a sum whose value hash is not
//!   the hash of its value.** The record of such an element goes without
//!   its hash in the new store, which makes it from the value: a source
//!   that holds another is damaged, and is refused by the path and the key
//!   of the element.
//! - **What the builders of the pages do not take**: a key of a flat
//!   record that is longer than a row holds, an element that hosts more
//!   subtrees than a record names.
//!
//! All of it is found before anything is written: the pending drops by
//! the survey, the rest by the look, which is the load made into nothing
//! (`page_store`).
//!
//! # The making, and what a stop leaves
//!
//! The store is made in `TARGET.migrating/database` by the making of a
//! store (`lignin_store::v2::Store::make`): its pages are written, and
//! nothing is a store until its end has made the manifest durable. So a
//! run that stops in the load leaves no store, and the next run clears
//! what it left and makes the store again from its first page. There is
//! no journal. A run that stops behind the making leaves a whole store
//! that has no name yet: the next run holds it to the source as it would
//! one it had made, and names it.

use std::{io::Write, path::Path, time::Instant};

use lignin_format::CommitVersion;
use lignin_io::{EntryKind, OpenMode, Vfs};
use lignin_store::v2::{
    files::{MARKER, PAGES_DIR},
    Error as StoreError, First, Options as StoreOptions, Store,
};
use lignin_tree::maker::BulkParams;

use super::{
    free_bytes, limit_of,
    page_check::{read_back, walked, Checked},
    page_store::{carried_tree_type, feed, Dry, Fed},
    refused,
    source::{Keyspace, Prefix, Source},
    survey::Survey,
    walk::Side,
    Migration, Run,
};
use crate::{args::Unreachable, hex, ToolError};

/// What the look found: the load made into nothing.
pub(crate) struct Looked {
    /// The prefixes that no element leads to whose records the run
    /// carries, each with the type of the tree that its entry states:
    /// the one the features of its nodes name, and no tree type where
    /// it holds no data record.
    pub(crate) beside: Vec<(Prefix, u8)>,
    /// What the load gives.
    pub(crate) fed: Fed,
    /// The pages it makes.
    pub(crate) pages: u64,
}

/// Whether `database` holds a store of pages, or what the making of one
/// left: a run that makes today's store takes neither for its own.
pub(crate) fn holds_pages(vfs: &dyn Vfs, database: &Path) -> Result<bool, ToolError> {
    let entries = match vfs.read_dir(database) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(false),
        Err(error) => return Err(ToolError::Io(error)),
    };
    let of_pages = |name: &std::ffi::OsStr| name == MARKER || name == PAGES_DIR;
    Ok(entries.iter().any(|entry| of_pages(&entry.name)))
}

/// What a run into a store of pages holds whatever its source is. The
/// fringe of the store is in it: it holds no more prefixes than each of
/// its six ends keeps, which at the command's 4,096 are a few MiB.
const FLOOR: u64 = 96 << 20;

/// What a node takes in the builder of the pages beside its key and its
/// value, in bytes: an allowance for its record, its links and what it
/// hosts.
const BUILT_A_NODE: u64 = 200;

/// What the walk of the source holds for each node of a Merk while it
/// reads the Merk for its tree: the keys of the node and of its children.
const WALKED_A_NODE: u64 = 150;

/// What the walk and the check hold for each element of a Merk that
/// leads to subtrees, while they are below it.
const HELD_A_TREE: u64 = 600;

/// What the sets of the check hold for each node of the grove, and for
/// each page of the store.
const CHECKED_A_NODE: u64 = 48;
const CHECKED_A_PAGE: u64 = 32;

/// About the bytes of a page that hold records of the source.
const FILLED_OF_A_PAGE: u64 = 3_400;

/// What a run keeps of each subtree it enters, from the survey to its
/// end: the prefix, in a list that grows by doubling.
const KEPT_A_SUBTREE: u64 = 64;

/// What the load keeps until the rows are written, and the check until
/// they are walked, of each subtree that has a row of its own, and the
/// survey of each prefix that no element leads to: the prefix, the
/// generation, the generations of the subtrees above it and what its
/// entry states.
const KEPT_A_NAMESPACE: u64 = 400;

/// What the load keeps beside the key of each record that no tree links,
/// until the rows of its subtree are written.
const KEPT_AN_UNLINKED: u64 = 64;

/// Says what peak of memory a migration of `source` into a store of pages
/// projects, and refuses the source where that is above the limit.
///
/// The parts: what any such run holds ([`FLOOR`]); the builder of the
/// pages, which holds the nodes it was given up to its budget
/// (`BulkParams::DEFAULT`: it lays out early what it holds above seven
/// eighths of that, and the eighth is for what its account leaves out),
/// or behind it the pool of the store that is checked and the sets of
/// the check, whichever is more; what the walk of the source holds of
/// the Merk with the most nodes and of the Merk with the most subtrees
/// below it; and what is kept of every subtree until the run ends: its
/// prefix ([`KEPT_A_SUBTREE`]), and of each that has a row of its own
/// what its entry states ([`KEPT_A_NAMESPACE`]), with the key of each
/// record that no tree links. A subtree has such a row where it holds a
/// flat record, a record that no tree links, an aux or a meta record, so
/// there are no more of them than of those records; the root Merk, the
/// namespace of the pending-drop records and each prefix that no element
/// leads to are counted beside.
///
/// The figures a node, a tree and a page are allowances, set above what
/// two measured runs of this command held, and the projection is an
/// estimate, no cap that the process is held to. Those runs, of a
/// release build on Linux x86-64: a source of 780,962 nodes in 333,436
/// Merks, of 115 MB of data records, held 240 MiB at its peak, the
/// builder 226 MiB of them by its own account; one of 2,318,719 nodes in
/// 680,198 Merks, of 734 MB, whose largest Merk has 765,759 nodes, held
/// 534 MiB, the builder 448 MiB at its budget. A change of what the
/// builder, the walk or the check holds for a node changes them.
pub(crate) fn within_memory(
    migration: &Migration,
    source: &Source,
    survey: &Survey,
    out: &mut dyn Write,
) -> Result<(), ToolError> {
    let nodes = u128::from(survey.nodes);
    let bytes = u128::from(survey.counts.bytes()) + u128::from(survey.root_keys.count.bytes);
    let budget = BulkParams::DEFAULT.budget as u128;
    let builder = budget.min(bytes + u128::from(BUILT_A_NODE) * nodes);
    let pages = (bytes + 120 * nodes) / u128::from(FILLED_OF_A_PAGE) + 16;
    let pool = (StoreOptions::default().pool_bytes as u128).min(pages * 4096);
    let check = pool + u128::from(CHECKED_A_NODE) * nodes + u128::from(CHECKED_A_PAGE) * pages;
    let walk = u128::from(WALKED_A_NODE) * u128::from(survey.largest.nodes)
        + u128::from(HELD_A_TREE) * u128::from(survey.widest.0);
    let rows = u128::from(survey.flat.records)
        + u128::from(survey.unlinked.records)
        + u128::from(survey.counts.of(Keyspace::Aux).records)
        + u128::from(survey.counts.of(Keyspace::Meta).records);
    let subtrees = u128::from(survey.subtrees);
    let with_rows = subtrees.min(rows) + survey.orphans.len() as u128 + 2;
    let kept = u128::from(KEPT_A_SUBTREE) * subtrees
        + u128::from(KEPT_A_NAMESPACE) * with_rows
        + u128::from(KEPT_AN_UNLINKED) * u128::from(survey.unlinked.records)
        + u128::from(survey.unlinked.bytes);
    let projected = u128::from(FLOOR) + builder.max(check) + walk + kept;
    let (limit, whose) = limit_of(migration);
    writeln!(
        out,
        "the migration into a store of pages projects a peak of about {} MiB of memory: {} \
         MiB of any run; {} MiB for the builder of the pages, which holds no more than {} MiB \
         whatever the source, or {} MiB for the pool and the sets of the check behind it, \
         whichever is more; {} MiB for the walk of the source, by its largest Merk ({}) and \
         its widest ({} elements that lead to subtrees); and {} MiB for what is kept of each \
         of its {} subtrees until the run ends, of which {} at most have rows of their own. \
         {}",
        projected.div_ceil(1 << 20),
        FLOOR >> 20,
        builder.div_ceil(1 << 20),
        budget >> 20,
        check.div_ceil(1 << 20),
        walk.div_ceil(1 << 20),
        survey.largest.named(),
        survey.widest.0,
        kept.div_ceil(1 << 20),
        survey.subtrees,
        with_rows,
        match limit {
            Some(limit) => format!("The limit is {} MiB: {whose}", limit >> 20),
            None => "The memory of the machine is not read here (/proc/meminfo is not \
                     there, cannot be read or states no MemTotal), and no --memory-limit \
                     is given: no limit is held"
                .to_owned(),
        }
    )?;
    writeln!(
        out,
        "migrate: memory projected_peak_bytes={} limit_bytes={}",
        u64::try_from(projected).unwrap_or(u64::MAX),
        limit.map_or("none".to_owned(), |limit| limit.to_string())
    )?;
    match limit.filter(|limit| projected > u128::from(*limit)) {
        None => Ok(()),
        Some(limit) => Err(refused(format!(
            "the source {} projects a peak of about {} MiB of memory, above the limit of {} \
             MiB ({whose}). Nothing was written by this run: no setting of a migration into \
             a store of pages makes that less. Only a larger --memory-limit can take it, \
             where there is one and the machine has that memory",
            source.dir().display(),
            projected.div_ceil(1 << 20),
            limit >> 20
        ))),
    }
}

/// Looks at a source that the survey takes: refuses what a store of pages
/// does not hold, by name, and says what the load will make. Nothing is
/// written.
pub(crate) fn looked(
    migration: &Migration,
    source: &Source,
    side: &Side,
    survey: &Survey,
    out: &mut dyn Write,
) -> Result<Looked, ToolError> {
    let mut faults = Vec::new();
    if !survey.pending.is_empty() {
        faults.push(format!(
            "{} pending-drop records: drops that were not drained. Start the node once on \
             RocksDB, which drains them at its start or after its next block, stop it, and \
             migrate then",
            survey.pending.len()
        ));
    }
    let beside: Vec<(Prefix, u8)> = match migration.unreachable {
        Unreachable::Carry => (survey.orphans.iter())
            .map(|orphan| (orphan.prefix, carried_tree_type(orphan)))
            .collect(),
        _ => Vec::new(),
    };
    if let Some(twice) = survey.places.windows(2).find(|pair| pair[0] == pair[1]) {
        faults.push(format!(
            "two elements lead to the prefix {}: a store of pages has one subtree under a \
             prefix",
            hex(&twice[0])
        ));
    }
    let looking = Instant::now();
    let mut dry = Dry::default();
    let fed = feed(
        source,
        side,
        &beside,
        &mut dry,
        BulkParams::DEFAULT,
        true,
        migration.page_fringe,
    )?;
    faults.extend(fed.faults.iter().cloned());
    let loaded = &fed.loaded;
    writeln!(
        out,
        "a store of pages of this source takes {} pages of 4096 bytes: {} nodes in {} Merks of \
         {} subtrees, and {} rows of the flat tree with {} entries of namespaces",
        dry.pages,
        loaded.nodes,
        loaded.merks,
        loaded.subtrees,
        loaded.rows.iter().sum::<u64>(),
        loaded.namespaces
    )?;
    writeln!(
        out,
        "migrate: looked pages={} nodes={} seconds={:.1}",
        dry.pages,
        loaded.nodes,
        looking.elapsed().as_secs_f64()
    )?;
    // The nodes whose record goes without its value hash, and by their
    // kind those whose record keeps the hash that the source has.
    let kept = &loaded.kept;
    writeln!(
        out,
        "migrate: value_hashes left_out={} kept={} trees={} flat_trees={} references={} \
         other_elements={} no_element={} outside_their_record={}",
        loaded.hash_left_out,
        kept.all(),
        kept.trees,
        kept.flat_trees,
        kept.references,
        kept.other_elements,
        kept.no_element,
        kept.outside
    )?;
    if !faults.is_empty() {
        for fault in &faults {
            writeln!(out, "  NOT CARRIED INTO A STORE OF PAGES: {fault}")?;
        }
        return Err(refused(format!(
            "the source {} holds what a store of pages does not take (the lines NOT CARRIED \
             INTO A STORE OF PAGES above): nothing was written by this run",
            source.dir().display()
        )));
    }
    if loaded.nodes != survey.nodes || loaded.unlinked != survey.unlinked.records {
        return Err(refused(format!(
            "the source {}: the look came to {} nodes and {} records that no tree links, and \
             the survey to {} and {}: something wrote the source",
            source.dir().display(),
            loaded.nodes,
            loaded.unlinked,
            survey.nodes,
            survey.unlinked.records
        )));
    }
    Ok(Looked {
        beside,
        pages: dry.pages,
        fed,
    })
}

/// The bytes that the process has given to the system to write, as the
/// system counts them: `None` where it does not say.
fn written_bytes() -> Option<u64> {
    let io = std::fs::read_to_string("/proc/self/io").ok()?;
    let line = io.lines().find(|line| line.starts_with("wchar:"))?;
    line.split_whitespace().nth(1)?.parse().ok()
}

/// The bytes of the files in `dir` and in the directories in it.
fn directory_bytes(vfs: &dyn Vfs, dir: &Path) -> std::io::Result<u64> {
    let mut bytes = 0;
    let mut to_list = vec![dir.to_path_buf()];
    while let Some(dir) = to_list.pop() {
        for entry in vfs.read_dir(&dir)? {
            let path = dir.join(&entry.name);
            match entry.kind {
                EntryKind::Dir => to_list.push(path),
                _ => bytes += vfs.open(&path, OpenMode::Read)?.len()?,
            }
        }
    }
    Ok(bytes)
}

/// What the store of pages in `database` is made of and held to: the
/// records of the data keyspaces that it carries, or `None` where the
/// store is not its source or not sound, which the report says.
pub(crate) fn made(
    run: &Run<'_>,
    looked: &Looked,
    database: &Path,
    out: &mut dyn Write,
) -> Result<Option<u64>, ToolError> {
    let Run {
        migration,
        source,
        side,
        survey,
        work,
        ..
    } = *run;
    let vfs = &migration.options.vfs;
    let options = StoreOptions::default();
    let needs = (looked.pages.saturating_add(looked.pages / 64 + 64)).saturating_mul(4096);
    writeln!(
        out,
        "the store needs about {} MiB on the device of {}; {}",
        needs.div_ceil(1 << 20),
        work.display(),
        match free_bytes(work.parent().unwrap_or(Path::new("."))) {
            Some(free) => format!("{} MiB are free there", free >> 20),
            None => "how much is free there is not known".to_owned(),
        }
    )?;
    let loading = Instant::now();
    let written_before = written_bytes();
    let earlier = match Store::make(vfs.clone(), database, options) {
        Ok(mut making) => {
            let fed = feed(
                source,
                side,
                &looked.beside,
                &mut making,
                BulkParams::DEFAULT,
                false,
                migration.page_fringe,
            )?;
            if fed.loaded != looked.fed.loaded {
                return Err(refused(format!(
                    "the source {}: the load gave other nodes or rows than the look of this \
                     run: something wrote the source",
                    source.dir().display()
                )));
            }
            let first = First {
                covers: CommitVersion::EMPTY,
                counter: fed.counter,
                flat_root: fed.flat_root,
            };
            drop(making.finish(first).map_err(ToolError::PageStore)?);
            let loaded = &fed.loaded;
            let written = written_before.zip(written_bytes());
            writeln!(
                out,
                "migrate: made pages={} written_bytes={} early_layouts={} builder_held_peak={}",
                looked.pages,
                written.map_or("unknown".to_owned(), |(before, after)| {
                    after.saturating_sub(before).to_string()
                }),
                loaded.bulk.stretches,
                loaded.bulk.held_peak
            )?;
            writeln!(
                out,
                "migrate: loaded subtrees={} merks={} nodes={} unlinked={} flat_and_unlinked={} \
                 aux={} root_keys={} root_keys_in_the_namespace={} meta={} namespaces={} \
                 fringe_rows={} unreachable={} hash_left_out={} hash_kept={} pages={} \
                 seconds={:.1}",
                loaded.subtrees,
                loaded.merks,
                loaded.nodes,
                loaded.unlinked,
                loaded.rows[0],
                loaded.rows[1],
                loaded.rows[2],
                loaded.kept_root_keys,
                loaded.rows[3],
                loaded.namespaces,
                loaded.fringe_rows,
                loaded.beside,
                loaded.hash_left_out,
                loaded.kept.all(),
                looked.pages,
                loading.elapsed().as_secs_f64()
            )?;
            false
        }
        // A store is there: a run made it whole, and stopped before it
        // had its name or found it to differ. It is held to the source
        // as one that this run made.
        Err(StoreError::Exists) => true,
        Err(StoreError::NotAMaking { name }) => {
            return Err(refused(format!(
                "{} holds {name}, which no making of a store of pages leaves: it is the work \
                 of a migration that was not told --trial-page-store, or of something else. \
                 Remove that directory to migrate anew",
                database.display()
            )));
        }
        Err(error) => return Err(ToolError::PageStore(error)),
    };
    source.unchanged()?;

    let store = match Store::open(vfs.clone(), database, options) {
        Ok(store) => store,
        // What an earlier run left there and is no store of pages. A
        // device that is full is known as that.
        Err(error) if earlier && !lignindb::space::out_of_space(&error) => {
            return Err(refused(format!(
                "{} holds no store of pages that opens ({error}): it is the work of a \
                 migration that was not told --trial-page-store, or of something else. \
                 Remove that directory to migrate anew",
                database.display()
            )));
        }
        Err(error) => return Err(ToolError::PageStore(error)),
    };
    if earlier {
        writeln!(
            out,
            "{} holds a store of pages that an earlier run made: it is held to the source",
            work.display()
        )?;
    }
    let comparing = Instant::now();
    let view = store.view();
    let flat_root = view.table().head().flat_root;
    let mut checked = Checked::default();
    read_back(source, side, survey, &view, flat_root, &mut checked)?;
    let beside = match migration.unreachable {
        Unreachable::Carry => survey.orphans.as_slice(),
        _ => &[],
    };
    let fringe = migration.page_fringe;
    walked(
        source,
        survey,
        beside,
        &view,
        flat_root,
        fringe,
        &mut checked,
    )?;
    source.unchanged()?;
    let hashes = &checked.hashes;
    writeln!(
        out,
        "migrate: compared subtrees={} nodes={} records={} data_rows={} aux={} root_keys={} \
         meta={} namespaces={} fringe_rows={} pages={} value_hashes_made={} at_insert={} \
         left_hashes={} \
         stated_references={} stated_flat_trees={} stated_no_element={} differing={} \
         root_hash={} seconds={:.1}",
        checked.subtrees,
        checked.nodes,
        checked.records,
        checked.rows[0],
        checked.rows[1],
        checked.rows[2],
        checked.rows[3],
        checked.namespaces,
        checked.fringe_rows,
        checked.pages,
        hashes.made,
        hashes.at_insert,
        hashes.left,
        hashes.references,
        hashes.flat_trees,
        hashes.no_element,
        checked.differing,
        hex(&survey.root_hash),
        comparing.elapsed().as_secs_f64()
    )?;
    for left in &checked.left_named {
        writeln!(
            out,
            "the value hash of the tree at {left} is the one that the delete of a tree left \
             (grove versions 1 to 3): it is carried as it is"
        )?;
    }
    if !checked.is_same() {
        for difference in &checked.differences {
            writeln!(out, "  DIFFERS: {difference}")?;
        }
        writeln!(
            out,
            "THE TARGET IS NOT ITS SOURCE: {} differences. It is left in {} and is not to be \
             used",
            checked.differing,
            work.display()
        )?;
        return Ok(None);
    }
    writeln!(
        out,
        "every node of the source reads the same from the store, through the reader and by \
         the walk of its pages, and every hash is the one Merk makes: {} nodes in {} subtrees, \
         {} rows of the flat tree. The root hash is {}",
        checked.nodes,
        checked.subtrees,
        checked.rows.iter().sum::<u64>(),
        hex(&survey.root_hash)
    )?;
    drop(view);
    let verifying = Instant::now();
    if let Err(error) = store.verify() {
        writeln!(
            out,
            "THE TARGET IS NOT SOUND: {error}. It is left in {} and is not to be used",
            work.display()
        )?;
        return Ok(None);
    }
    drop(store);
    // What the source's directory holds is read on the disk: a source is
    // on no other file system.
    let of_source = (std::fs::read_dir(source.dir()).ok()).map(|entries| {
        let lens = entries.flatten().filter_map(|entry| entry.metadata().ok());
        lens.filter(|file| file.is_file())
            .map(|file| file.len())
            .sum::<u64>()
    });
    writeln!(
        out,
        "migrate: verified store_bytes={} source_bytes={} seconds={:.1}",
        directory_bytes(vfs.as_ref(), database)?,
        of_source.map_or("unknown".to_owned(), |bytes| bytes.to_string()),
        verifying.elapsed().as_secs_f64()
    )?;
    let loaded = &looked.fed.loaded;
    Ok(Some(loaded.nodes + loaded.rows[0]))
}
