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
//! that are made of free places, and the open, which is the recovery. The
//! file layer is the simulated one of `lignin_io::sim`, so a run needs no
//! disk and is a function of its seed.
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
//! | [`model`] | What the pages say after each commit and each write-back. It knows no file, no place and no image. |
//! | [`watch::Watch`] | The file layer of the sessions of a lineage: it takes a crash image after every operation that changed what a crash can leave, with what was expected of the store at that moment. |
//! | [`campaign`] | Runs, their lineages, the check of each state, and what is counted. |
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
//! | `Session` | A store that was not crashed says other than the model, a view that was held reads other than when it was taken, a store that was closed did not open, or a call failed that no fault excuses. |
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
