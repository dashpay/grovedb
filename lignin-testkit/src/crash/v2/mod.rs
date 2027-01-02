//! Crash tests of the page store of 4 KiB pages (`lignin_store::v2`): the
//! store is crashed at every write boundary of random lives, the states
//! that the crash plans leave of each crash are recovered, and what a
//! recovery lands on is held to a model.
//!
//! It stands beside the campaign of today's store ([`super`]) and uses
//! its choice of crash plans. The store is `lignin_store::v2` behind its
//! public calls: a making, commits with and without a load they adopt,
//! the sync and the cut of the log, write-backs with their hand-overs,
//! bases, views that are held, pins that are made and released, holes
//! that are made of free places, checkpoints that are made of a store and
//! of one another, opened, written in and removed, and the open, which is
//! the recovery. The file layer is the simulated one of `lignin_io::sim`,
//! so a run needs no disk and is a function of its seed.
//!
//! ```
//! use lignin_testkit::crash::v2::campaign::{campaign, Settings, Shape};
//!
//! let settings = Settings {
//!     seed: 1,
//!     runs: Some(1),
//!     shape: Shape {
//!         ops: 6,
//!         lineages: 1,
//!         ..Shape::default()
//!     },
//!     ..Settings::default()
//! };
//! let report = campaign(&settings, &mut |_, _| {});
//! assert!(report.clean(), "{report}");
//! assert!(report.points > 50);
//! ```
//!
//! The command is `lignin-crash v2` ([`cli::USAGE`]):
//!
//! ```text
//! cargo run --release -p lignin-testkit --bin lignin-crash -- v2 run --points 1000000 --jobs 4
//! cargo run --release -p lignin-testkit --bin lignin-crash -- v2 seed --seed 4711
//! cargo run --release -p lignin-testkit --bin lignin-crash -- v2 planted
//! ```
//!
//! # What is run
//!
//! | Part | What it is |
//! | --- | --- |
//! | [`life::Session`] | An open store and its caller: the operations of a session, drawn from the seed, and what the model is told of each at the moment its answer is there. |
//! | [`model`] | What the pages say after each commit and each write-back, and which stores a lineage has ([`model::World`]). It knows no file, no place and no image. |
//! | [`watch::Watch`] | The file layer of the sessions of a lineage: it takes a crash image after every operation that changed what a crash can leave, with what was expected of the stores at that moment, and holds the stores to what a checkpoint shares. |
//! | [`campaign`] | Runs, their lineages, the checkpoints of a lineage, the check of each state, and what is counted. |
//!
//! A **write boundary** is an operation of the file layer after which a
//! crash can leave something new. A **crash state** is what one crash
//! plan leaves of the image of a boundary; the plans are those of the
//! campaign of today's store ([`super`], "What is run"): every plan of an
//! image that has at most 48, and of an image with more the two ends, the
//! plans of a file system that writes in order with every tear of the
//! first lost write, each change lost alone, each applied late, and a few
//! that are drawn. States are told apart by `SimVfs::fingerprint`, and
//! **the crash points a campaign counts are the distinct states it
//! recovered**.
//!
//! A store that a crash left does not only recover. One state in a few
//! goes on behind its recovery with a commit, a write-back, holes of
//! every place that is free then, a cut of the log and a base, and is
//! opened once more. A few states of each lineage
//! go on as lineages of their own, and are crashed again at every
//! boundary, to the depth the shape says: so the files that a recovery
//! writes and the recovery itself are crashed like anything else. What a
//! crash leaves of a making is no store or the store that was made, and a
//! making over it makes one.
//!
//! # What a recovered state is held to
//!
//! A recovery is `Store::open`. What it lands on is two numbers, which
//! the store says of itself: the commit it is at, and how many
//! write-backs of the lineage are in force (its epoch). The model says
//! what the pages are in that state ([`model::Model::at`]): the pages of
//! the write-backs in force, with the pages that the commits above the
//! last covered one adopted. Compared with the model
//! ([`life::compare`]):
//!
//! - the page numbers the view has, and the bytes of every page, made
//!   again for the place the table gives it;
//! - the root of the flat tree, the nodes that the last hand-over moved,
//!   and the commit that the pages cover;
//! - the identity counter, which is that of the commit;
//! - `Store::verify`, the store's own check: the free map of its base
//!   against the base's table, and every page of the newest state at its
//!   place;
//! - the pins that stand ([`life::compare_pins`]): each is a pin that was
//!   answered as made, or the one that was being made, and it reads the
//!   page numbers of the state it was made of, with the bytes of every
//!   page at the place that state named. A pin of a state that a view
//!   held is made behind write-backs that freed places of that state.
//!
//! Which states a crash may leave is bounded on both sides
//! ([`model::Expect`]):
//!
//! - **Not before what was durable.** The commit is not before the last
//!   one that the store reported durable: by the answer of a sync of the
//!   log, by `Store::versions` after any call, or by a write-back that
//!   covers it. The write-backs are not fewer than those that were
//!   answered as in force. And no state is before the one that the files
//!   held with no unsynced change at an earlier boundary of the lineage:
//!   what the durable part of the files recovers to is lost by no later
//!   crash, whatever the store said of it.
//! - **A crash that loses nothing loses no commit.** The plan that keeps
//!   every unsynced change leaves the store at the last commit that
//!   happened, or at the one whose append is under way.
//! - **Not behind what was made.** A state is at a commit that has
//!   happened or at the one that is being appended, and has the
//!   write-backs in force or the one more whose record is being made
//!   durable. An item that was answered as not known stays one that may
//!   be there until the store is opened again, and the model then takes
//!   what the store has.
//! - **No write-back over a commit the store is not at.**
//! - **The pins are those that were made.** A pin that was answered as
//!   made stands in every state from then on, until its release is under
//!   way; a pin that was answered as released stands in none; and beside
//!   them stands at most the one whose record is being made durable.
//!   These are the pins of the store's caller, which have no marker; the
//!   pins that a store keeps for its checkpoints are held to the
//!   checkpoints, below.
//!
//! # Checkpoints
//!
//! A lineage has up to five stores, or as many as the shape of the run
//! says ([`campaign::Shape`]): the first, and checkpoints that are made
//! of it and of one another ([`model::World`]). A session makes a
//! checkpoint of its store now and then (`Store::checkpoint`) and lives
//! in it at once for a few operations: the store of a checkpoint is a
//! store with a model of its own, and its session is the same code. An
//! operation in a checkpoint is one of the operations of the lineage. One
//! checkpoint in four is made on another file system. No file is linked
//! from one file system to the other, so a checkpoint whose directory is
//! not on the file system of the store it is made of is made of copies,
//! and so is one of a state that lies in no page file. Beside the
//! operations of a session,
//!
//! - a checkpoint that stands and is closed is opened and lived in again;
//! - the directory of a checkpoint that is closed is removed name by
//!   name, with nothing made durable and the store it was made of told
//!   nothing; where the session at work is that store's, the store is
//!   made to look at its markers behind the removal, and releases the
//!   pin while a crash can still bring the directory back;
//! - the removal is made durable then, by a sync of the directory that
//!   the directories of the stores lie in, or, one time in four, two
//!   operations later: until it is, every image has each name that was
//!   removed as a change that a crash can lose by itself;
//! - and now and then the directory of a checkpoint is removed under its
//!   open store, and the store that it was made of is made to look at
//!   its markers: it keeps the pin for as long as the checkpoint is
//!   open, the checkpoint reads what it said, and the pin is released
//!   behind its close.
//!
//! In a state that a crash left every store is opened: in the order they
//! were made in, each closed before the next, or the last first, with all
//! of them open at the end. Each store that opens is held to its own
//! model and bounds, as the first is. Beside that:
//!
//! - **A checkpoint that was answered as made opens,** until its removal
//!   begins. What a crash leaves of a making that was not answered, or
//!   of a removal, need not open.
//! - **A directory that opens as a checkpoint has its pin:** the store
//!   that it was made of keeps a pin for it, where that store opens, and
//!   the pin reads the state that the checkpoint was made at. So a
//!   directory that a crash brings back behind its removal opens only
//!   while its pin stands. One that comes back whole says what it said;
//!   one that comes back in part is held to its pin and to nothing it
//!   says.
//! - **No pin is kept for what is gone.** Behind an open each pin with a
//!   marker has a marker of two names and is the pin of a checkpoint
//!   that was made of that store, and that checkpoint or one that was
//!   made of it opens, or its directory is being removed.
//! - **A store that goes on behind its recovery leaves its checkpoints
//!   as they were:** behind its commit, its write-back, its holes of
//!   every free place and its base, each checkpoint that stands is
//!   opened and read again.
//!
//! A checkpoint that is asked for between the record of a write-back and
//! its hand-over is answered as not ready, and nothing is made.
//!
//! A store that was not crashed is held to the same: the pins that it
//! keeps for checkpoints are those of checkpoints that were made of it,
//! a checkpoint that stands has its pin, and behind a look with nothing
//! in its way no pin is left whose marker has one name.
//!
//! The file layer of the sessions holds the stores to what they share
//! ([`watch`]), by the file and not by its name: no store of a
//! checkpoint changes a file that it inherited, nobody changes a place
//! that a checkpoint which stands names, and nobody sets the length of a
//! file that has two names. What a store writes into a marker through
//! the marker's guard is a write boundary like any other.
//!
//! A lineage that goes on from a state that a crash left goes on with
//! the stores that the state has.
//!
//! # What a violation is
//!
//! | [`life::Kind`] | What was found |
//! | --- | --- |
//! | `NotRecovered` | A state that a crash left did not open, or there was no store where one had been made. |
//! | `Inconsistent` | It opened, and a page that its table names is not read, or its own check fails. |
//! | `NotCommitted` | It is in no state it may be in. |
//! | `NotTheSame` | It did not go on behind its recovery. |
//! | `NotRefused` | A record of a kind that this version does not give, in a frame whose checksum holds, was taken for the end of the log or the journal, or the store was changed where it was to be refused. |
//! | `Session` | A store that was not crashed says other than the model, a view that was held reads other than when it was taken, a store that was closed did not open, a store keeps a pin for a checkpoint that it is not to keep or has released one that it is to keep, or a call failed that no fault excuses. |
//! | `Shared` | A file that a checkpoint shares with the store it was made of was changed where it may not be. |
//! | `Panicked` | The store or the run panicked. |
//!
//! # Faults
//!
//! Two runs in four inject no fault. One in four fails syncs, and one in
//! four fails every kind of operation, leaves appends torn and fills the
//! device for a call ([`campaign::Faults`]). There a call that fails where
//! a fault was injected is counted and the session goes on as the store
//! says: a commit that failed has not happened, a commit that found no
//! file for the log to turn to is made again behind a cut, a write-back
//! that was not made is made again, a record or a commit that is not
//! known ends the session, and so does a sync that failed; the store is
//! then opened again with no crash. The states a crash leaves of those runs are
//! recovered with no fault and held to the same rules.
//!
//! # The campaign's own acceptance test
//!
//! `lignin-crash v2 planted` plants defects and requires each to be found
//! ([`cli::DEFECTS`]): every rule of the store that the feature `planted`
//! of `lignin-store` lets a test take out, but the one that no state of
//! the campaign can meet, and a file layer that reports a sync it did not
//! make, of the log, of the journal, of a page file, of the manifest and
//! of the directory.
//!
//! # What is not in it
//!
//! - **Threads.** A run is one thread, so that a seed gives one run. What
//!   a commit and a reader do beside the syncs of a write-back is
//!   `lignin-store`'s own tests on threads. The one exception is a
//!   campaign that is told to give its stores more than one write of a
//!   write-back in flight (`--writes`): there the store's threads write
//!   the images, a run is no function of its seed alone, and it is held
//!   to the same rules.
//! - **A write-back of the system that fails with no call reporting it,**
//!   which the campaign of today's store has: the sessions here sync each
//!   file through the handle that wrote it, and that rule is not shown
//!   here.
//! - **Damage.** A crash loses and tears what was not synced; it changes
//!   no byte that was durable.

pub mod campaign;
pub mod cli;
pub mod life;
pub mod model;
pub mod watch;
