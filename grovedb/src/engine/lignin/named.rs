//! A group that is applied on what its batch says of its subtrees, with
//! no look at the subtree directory.
//!
//! The looks of this engine ([`enter`](super::enter), [`gone`](super::gone),
//! [`over`](super::over), [`moved`](super::moved)) work out, for every group
//! of batches, what the group owes the directory: they read the entry of
//! each subtree the group writes into, the element of each tree it
//! writes over, and what hangs under each node it removes. Most groups
//! owe nothing, or the enter of a tree that their own batch makes: one
//! batch that writes into subtrees which are entered or which a tree of
//! the batch hosts, puts the elements of the trees above again as the
//! trees they are, and removes no node that a subtree hangs under. Such
//! a group says all of that itself, but for what hangs under a node it
//! removes:
//!
//! - **Under which element each subtree hangs:** the handle that wrote
//!   into it was opened by its path, and names the element under the
//!   last segment ([`LigninSubtree::host`]).
//! - **What that element is once the group is applied:** the batch holds
//!   its value where it puts it ([`host_of`]).
//! - **That a tree which the batch puts where a tree was is that tree
//!   written again:** the batch writes on its Merk, through a handle that
//!   loaded the nodes of the Merk (`LigninSettled::over_trees`,
//!   `LigninSettled::began_empty`).
//! - **That a subtree is entered:** the engine found it so earlier in
//!   the same transaction ([`Known`]), or reads its entry once.
//! - **What hangs under a node that the batch removes** no batch says:
//!   the node's writer knows the element it held, and a subtree can be
//!   entered under an element that is no tree. So the directory is asked
//!   for the subtree of that node's own path, by one read of its entry:
//!   a group under whose removed nodes nothing is entered is planned
//!   for, and the looks are made for every other.
//!
//! [`plan`] is what such a group owes: the enters of the subtrees that
//! are not entered yet, each under the element that its handle names;
//! for each node it removes, the drop of what is entered under it when
//! the group is laid out, as the look for what leaves states it; and
//! nothing else. Every other group takes the looks, and [`Looked`] says
//! why.
//!
//! # What a plan rests on
//!
//! - **Nothing was committed beside the transaction.** A group is
//!   planned only while the latest version of the database is the one
//!   that was the latest when the transaction began: the version is
//!   read before the plan reads the directory and again after its last
//!   read ([`Known::may_plan`]), and a plan that finds another is given
//!   up. What the handles read, what the plan reads and what the engine
//!   keeps is then of that version under the transaction's own writes,
//!   as a look would find it. From the first commit beside it that a
//!   plan finds so, a transaction takes the looks for the rest of its
//!   life. A commit that is published after that second read finds
//!   the plan made. Where plans are applied, the group is handed to the
//!   transaction as planned, which is what looks that made their last
//!   read before that commit hand it: the transaction refuses a group
//!   that writes into a subtree which the commit took, and the looks
//!   are then made ([`Looked::Refused`]). Where plans are held to the
//!   looks, looks that are made after such a commit are not compared
//!   with the plan: the comparison asks for the version the plan was
//!   made at ([`Looked::CommitBeside`]). The next group finds the
//!   commit either way.
//! - **What the engine keeps of a subtree is forgotten with what could
//!   change it** ([`Known::forget`]): at a rollback of the transaction,
//!   to a savepoint or of an undo scope; at a group that the transaction
//!   refused; and at a group whose looks state a drop, a move, a
//!   statement anew or something of a node, or whose batch writes the
//!   directory itself. A transaction that is written past the batches
//!   of the seam, by a write of a handle that writes at once, through
//!   a write scope, by an adoption of restored subtrees or through the
//!   write transaction lent to a caller, takes the looks from there on
//!   ([`Known::turn_off`]). A handle that writes at once and only reads
//!   leaves the plans: GroveDB reads the marks of a write that stopped
//!   through one before every write, once a mark was put in the process.
//! - **A handle is taken at its word**, as the looks take it: the
//!   element it names is the one of its path. A handle of the engine
//!   derives both from one path.
//! - **A plan that states too little is refused where the group is laid
//!   out**: a write into a subtree that is not entered
//!   (`BatchError::NotEntered`), or an enter of a subtree that is entered
//!   otherwise (`BatchError::EnteredOtherwise`). The group is then
//!   looked for and applied as it was before there were plans.
//!
//! # The looks as the check
//!
//! In a build with debug assertions the looks are made for every group
//! that is planned, and the group is applied as they say
//! ([`applies_plans`]). The plan has to state what they state: the same
//! enters, in the same order, and nothing else ([`differs`]). A batch
//! that says something of its subtrees which the directory does not hold
//! fails there.

use std::{
    collections::{BTreeMap, BTreeSet, HashMap},
    fmt,
    sync::atomic::{AtomicU64, Ordering},
};

use grovedb_element::indexed::IndexAxis;

use grovedb_merk::{
    element::tree_type::ElementTreeTypeExtensions,
    store::lignin::{
        tree_type_bytes, LigninEntry, LigninHost, LigninSettled, LigninSubtree, LigninView,
    },
    TreeType,
};
use grovedb_storage::{prefix::secondary_prefix_for, Error};

use super::{
    enter::{self, element_of, entered, host_of, hosting, Host, Hosting, Owed},
    gone::Gone,
    moved::Moved,
    over::{prefix_under, Left},
    ROOT,
};
use crate::Element;

/// Why a group took the looks.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Looked {
    /// The transaction is the view of a write scope.
    Scope,
    /// The transaction was written past the batches of the seam: by a
    /// write of a handle that writes at once, through a write scope, by
    /// an adoption of restored subtrees, or by a caller that was lent
    /// the write transaction. A handle that writes at once and only
    /// reads writes nothing past them.
    WrittenPast,
    /// A commit was published since the transaction began.
    CommitBeside,
    /// The group is of more than one batch.
    SeveralBatches,
    /// The batch enters, drops, clears or moves a subtree itself, or
    /// states one anew.
    WritesDirectory,
    /// The batch says something of a stop point.
    Stops,
    /// Handles of the batch name two elements for one subtree, or one
    /// element for two.
    NamedTwice,
    /// The batch writes a Merk of an indexed tree, or the element of
    /// one.
    Indexed,
    /// The batch removes a node under which a subtree is entered, or
    /// one of which the plan does not say that none is: a node of a
    /// subtree that is not entered, or one under whose key the batch
    /// writes a subtree.
    Removes,
    /// The batch puts an element where a tree was that is not that tree
    /// written again with its Merk written on.
    OverATree,
    /// The batch writes into a subtree that is not entered and does not
    /// say what its element is, or only removes from it; or into one
    /// that is entered otherwise than the batch says.
    NotEntered,
    /// The transaction refused the group as it was planned.
    Refused,
    /// A test waits inside a look.
    Waited,
}

impl Looked {
    /// Every reason, in the order they are counted in.
    pub const ALL: [Self; 13] = [
        Self::Scope,
        Self::WrittenPast,
        Self::CommitBeside,
        Self::SeveralBatches,
        Self::WritesDirectory,
        Self::Stops,
        Self::NamedTwice,
        Self::Indexed,
        Self::Removes,
        Self::OverATree,
        Self::NotEntered,
        Self::Refused,
        Self::Waited,
    ];
}

impl fmt::Display for Looked {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Scope => "the view of a write scope",
            Self::WrittenPast => "a transaction written past its batches",
            Self::CommitBeside => "a commit beside the transaction",
            Self::SeveralBatches => "several batches",
            Self::WritesDirectory => "a batch that writes the directory",
            Self::Stops => "a stop point",
            Self::NamedTwice => "a subtree named twice",
            Self::Indexed => "an indexed tree",
            Self::Removes => "a removed node",
            Self::OverATree => "an element over a tree",
            Self::NotEntered => "a subtree that is not entered",
            Self::Refused => "a planned group that was refused",
            Self::Waited => "a test inside a look",
        })
    }
}

/// How many groups an engine applied as planned, and how many took the
/// looks, by the reason.
#[derive(Debug, Default)]
pub(super) struct Taken {
    planned: AtomicU64,
    looked: [AtomicU64; Looked::ALL.len()],
    for_nothing: [AtomicU64; Looked::ALL.len()],
}

impl Taken {
    pub(super) fn plan(&self) {
        self.planned.fetch_add(1, Ordering::Relaxed);
    }

    /// A group takes the looks for `why`.
    pub(super) fn look(&self, why: Looked) {
        self.looked[why as usize].fetch_add(1, Ordering::Relaxed);
    }

    /// A group that took the looks for `why` was applied, and its looks
    /// stated nothing but enters.
    pub(super) fn looked_for_nothing(&self, why: Looked) {
        self.for_nothing[why as usize].fetch_add(1, Ordering::Relaxed);
    }

    pub(super) fn counts(&self) -> NamesTaken {
        let count = |counts: &[AtomicU64; Looked::ALL.len()], why: Looked| {
            counts[why as usize].load(Ordering::Relaxed)
        };
        NamesTaken {
            planned: self.planned.load(Ordering::Relaxed),
            looked: Looked::ALL.map(|why| LookedFor {
                why,
                groups: count(&self.looked, why),
                for_nothing: count(&self.for_nothing, why),
            }),
        }
    }
}

/// How many groups took the looks for one reason.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LookedFor {
    /// The reason.
    pub why: Looked,
    /// The groups that took the looks for it.
    pub groups: u64,
    /// Those of them that were applied and whose looks stated nothing
    /// but enters: no drop of a subtree that was found, no move, no
    /// statement anew and nothing of a node.
    pub for_nothing: u64,
}

/// How many groups of batches an engine applied on what the batches said
/// of their subtrees, and how many it looked for in the subtree
/// directory, by the reason (`LigninEngine::names_taken`). A group that
/// is refused before anything is looked for is in neither count: one of
/// a snapshot, of another engine's transaction, or from inside a
/// callback.
///
/// In a build with debug assertions a group that is planned is looked
/// for as well, as the check of its plan, and is counted as planned.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NamesTaken {
    /// The groups that were applied as planned.
    pub planned: u64,
    /// The groups that took the looks, by the reason.
    pub looked: [LookedFor; Looked::ALL.len()],
}

impl NamesTaken {
    /// The groups that took the looks, for any reason.
    pub fn looked_for(&self) -> u64 {
        self.looked.iter().map(|looked| looked.groups).sum()
    }
}

/// What the engine keeps of an entered subtree.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Kept {
    /// Whether an element hosts it.
    hosted: bool,
    /// Whether it is the one Merk of a tree: hosted at the first place,
    /// and entered as a tree that is no indexed tree.
    one_merk: bool,
    /// Whether it is entered as the primary of an indexed tree.
    indexed: bool,
}

impl Kept {
    fn of(entry: &LigninEntry) -> Self {
        let indexed = (entry.tree_type()).is_ok_and(|tree| tree.is_indexed_primary());
        let first = entry.host.as_ref().is_some_and(|at| at.position == 0);
        Self {
            hosted: entry.host.is_some(),
            one_merk: first && !indexed,
            indexed,
        }
    }

    /// A subtree that a plan entered under an element that hosts it
    /// alone, as a tree that is no indexed tree.
    const ENTERED: Self = Self {
        hosted: true,
        one_merk: true,
        indexed: false,
    };

    /// A subtree that a plan entered under no element.
    const ALONE: Self = Self {
        hosted: false,
        one_merk: false,
        indexed: false,
    };
}

/// What the engine keeps, for one write transaction, of the subtrees it
/// found entered, and whether the transaction may still be planned for.
#[derive(Debug)]
pub(super) struct Known {
    /// The latest version of the database when the transaction began.
    began_at: u64,
    /// Why the transaction takes the looks for the rest of its life.
    off: Option<Looked>,
    entered: HashMap<[u8; 32], Kept>,
}

impl Known {
    /// What is kept for a transaction that begins while `began_at` is
    /// the latest version of its database.
    pub(super) fn beginning_at(began_at: u64) -> Self {
        Self {
            began_at,
            off: None,
            entered: HashMap::new(),
        }
    }

    /// What is kept for a transaction that is never planned for.
    pub(super) fn never(why: Looked) -> Self {
        Self {
            off: Some(why),
            ..Self::beginning_at(0)
        }
    }

    /// Forgets every subtree: something may have changed what was found.
    pub(super) fn forget(&mut self) {
        self.entered.clear();
    }

    /// Has the transaction take the looks from here on.
    pub(super) fn turn_off(&mut self, why: Looked) {
        self.off.get_or_insert(why);
        self.forget();
    }

    /// Whether a group may be planned for the transaction, where `latest`
    /// is the latest version of the database now.
    pub(super) fn may_plan(&mut self, latest: u64) -> Result<(), Looked> {
        if self.off.is_none() && latest != self.began_at {
            self.turn_off(Looked::CommitBeside);
        }
        self.off.map_or(Ok(()), Err)
    }

    /// Takes in what a plan found and entered, once its group is applied.
    pub(super) fn learn(&mut self, planned: &Planned) {
        self.entered.extend(planned.found.iter().copied());
        for (subtree, _) in &planned.enters {
            let kept = match subtree.host {
                Some(_) => Kept::ENTERED,
                None => Kept::ALONE,
            };
            self.entered.insert(subtree.prefix, kept);
        }
    }

    /// How many subtrees are kept.
    #[cfg(test)]
    pub(super) fn kept(&self) -> usize {
        self.entered.len()
    }

    /// Keeps the subtree `prefix` as one that was found entered under an
    /// element, whatever the directory holds: for a test of a plan that
    /// states too little.
    #[cfg(test)]
    pub(super) fn keep_as_entered(&mut self, prefix: [u8; 32]) {
        self.entered.insert(prefix, Kept::ENTERED);
    }
}

/// What a group owes the directory, by what its batch says.
#[derive(Debug, Default)]
pub(super) struct Planned {
    /// The subtrees that are entered with the group, each with the bytes
    /// of its tree type, a subtree after the one its host is in.
    pub(super) enters: Vec<(LigninSubtree, Vec<u8>)>,
    /// What is dropped with the group if it is entered under a node the
    /// group removes when the group is laid out, as the look for what
    /// leaves states it for a node under which it found nothing: the
    /// prefix, the subtree that the node is in, and the node's key. For
    /// each removed node the prefix of its own path and the three
    /// beside it.
    pub(super) drops: Vec<([u8; 32], [u8; 32], Vec<u8>)>,
    /// The subtrees whose entry the plan read and found, each as it was
    /// found.
    found: Vec<([u8; 32], Kept)>,
}

/// Whether the subtree `prefix` is entered, and how: as the engine keeps
/// it for the transaction, or by a read of its entry, which is kept for
/// the plan.
fn kept(
    view: LigninView<'_>,
    known: &Known,
    found: &mut Vec<([u8; 32], Kept)>,
    prefix: [u8; 32],
) -> Result<Option<Kept>, Error> {
    if let Some(kept) = known.entered.get(&prefix) {
        return Ok(Some(*kept));
    }
    let kept = entered(view, prefix)?.as_ref().map(Kept::of);
    found.extend(kept.map(|kept| (prefix, kept)));
    Ok(kept)
}

/// What the one batch `part` owes the directory, by what it says, or why
/// it takes the looks. `known` is what the engine keeps for the
/// transaction of `view`, which may be planned for
/// ([`Known::may_plan`]). A read of the directory that fails is the
/// looks' to answer: the group takes them.
pub(super) fn plan(
    view: LigninView<'_>,
    part: &LigninSettled,
    known: &Known,
) -> Result<Planned, Looked> {
    if part.writes_directory() || !part.moves().is_empty() || !part.moves_of_none().is_empty() {
        return Err(Looked::WritesDirectory);
    }
    if part.names_two_hosts() {
        return Err(Looked::NamedTwice);
    }
    let parts = std::slice::from_ref(part);
    let mut planned = Planned::default();
    // The subtrees that the batch puts a node or a record into.
    let mut put: Vec<[u8; 32]> = part.put_into().collect();
    put.sort_unstable();
    put.dedup();
    // Each subtree that a handle names an element for, with that
    // element as the batch states it, where it states one, and whether
    // the subtree is entered.
    let mut hosted: Vec<(&LigninSubtree, &LigninHost, Option<Option<Element>>, bool)> = Vec::new();
    // The subtrees that the batch writes into, and those of them that
    // are entered.
    let (mut written, mut entered_before) = (BTreeSet::new(), BTreeSet::new());
    for subtree in part.written() {
        let prefix = subtree.prefix;
        let read = kept(view, known, &mut planned.found, prefix);
        let entry = read.map_err(|_| Looked::NotEntered)?;
        written.insert(prefix);
        if entry.is_some() {
            entered_before.insert(prefix);
        }
        // Removals alone, for a subtree that is not entered, are made if
        // it is entered where the group is laid out: the looks say so.
        if entry.is_none() && put.binary_search(&prefix).is_err() {
            return Err(Looked::NotEntered);
        }
        let Some(host) = &subtree.host else {
            // A subtree that no element hosts: the root Merk of the
            // grove, or one that was opened by its prefix alone.
            if entry.is_none() {
                let tree_type = (prefix == ROOT).then_some(TreeType::NormalTree);
                let bytes = tree_type.map(tree_type_bytes).unwrap_or_default();
                planned.enters.push((subtree.clone(), bytes));
            }
            continue;
        };
        // A handle by path names the subtree of its path as the one its
        // element hosts. One that names another was opened beside that
        // subtree: for a Merk of an indexed tree.
        if host.hosted.as_slice() != [prefix] {
            return Err(Looked::Indexed);
        }
        // Two subtrees of the batch under one element: each handle names
        // its own as the one of the element's path.
        let same = |(_, known, ..): &(_, &LigninHost, _, _)| {
            (known.subtree, &known.key) == (host.subtree, &host.key)
        };
        if hosted.iter().any(same) {
            return Err(Looked::NamedTwice);
        }
        let stated = match host_of(parts, host) {
            Host::Stated(value) => {
                let element = element_of(value);
                let tree_type = match element.as_ref().map(|element| hosting(element, prefix)) {
                    None => None,
                    Some(Ok(Hosting::One(tree_type))) => tree_type,
                    Some(Ok(Hosting::Many(_) | Hosting::Nothing) | Err(_)) => {
                        return Err(Looked::Indexed)
                    }
                };
                match entry {
                    None => {
                        let bytes = tree_type.map(tree_type_bytes).unwrap_or_default();
                        planned.enters.push((subtree.clone(), bytes));
                    }
                    // No statement gives a subtree that is entered a
                    // host: the looks refuse the group.
                    Some(Kept { hosted: false, .. }) => return Err(Looked::NotEntered),
                    Some(_) => {}
                }
                Some(element)
            }
            // The subtree leaves with its element.
            Host::Removed => return Err(Looked::Removes),
            // The batch does not state the element: the entry of the one
            // Merk of a tree stands for it.
            Host::Stored => match entry {
                Some(Kept { one_merk: true, .. }) => None,
                Some(Kept { indexed: true, .. }) => return Err(Looked::Indexed),
                _ => return Err(Looked::NotEntered),
            },
        };
        hosted.push((subtree, host, stated, entry.is_some()));
    }
    // An element that is put where its writer had loaded a tree keeps
    // the subtree of that tree where it is the tree written again: a
    // tree of one Merk, whose Merk the batch writes on through a handle
    // that loaded its nodes, or writes first, into a subtree that is not
    // entered. A writer that began with no node in a subtree that is
    // entered makes another tree there, or the first node of a Merk
    // that was entered by a record: the looks say what leaves, and what
    // the node of the element names.
    for (above, key) in part.over_trees() {
        // Nothing is said of a node of a subtree whose path no handle
        // told the batch.
        if part.path(above).is_none() {
            continue;
        }
        let named = |(_, host, ..): &&(_, &LigninHost, _, _)| {
            (&host.subtree, host.key.as_slice()) == (above, key)
        };
        let Some((subtree, _, stated, entered)) = hosted.iter().find(named) else {
            return Err(Looked::OverATree);
        };
        // The batch states the value of such a node.
        let Some(element) = stated else {
            return Err(Looked::OverATree);
        };
        let tree = element
            .as_ref()
            .and_then(|element| element.root_key_and_tree_type());
        let merk = tree.is_some_and(|(_, tree_type)| !tree_type.uses_non_merk_data_storage());
        if !merk || (*entered && part.began_empty(&subtree.prefix)) {
            return Err(Looked::OverATree);
        }
    }
    // What is entered under a removed node leaves with it. The look
    // for what leaves asks the directory for the subtree of the node's
    // own path, and states of that prefix and of the three beside it
    // that each is dropped if it is entered under the node when the
    // group is laid out. So does the plan, in the look's order: the
    // subtrees by the length of their paths and then by prefix, and in
    // each the keys in theirs. Where the read finds an entry, or the
    // batch writes under one of the four prefixes, the looks are made:
    // a subtree that leaves takes writes of the group with it, and
    // leaves marks behind.
    let mut removed: BTreeMap<[u8; 32], BTreeSet<&[u8]>> = BTreeMap::new();
    for (subtree, key) in part.removed_nodes() {
        removed.entry(subtree).or_default().insert(key);
    }
    // A node of a subtree whose path no handle told the batch states no
    // drop.
    let mut removed: Vec<(&[Vec<u8>], [u8; 32], BTreeSet<&[u8]>)> = (removed.into_iter())
        .filter_map(|(subtree, keys)| Some((part.path(&subtree)?, subtree, keys)))
        .collect();
    removed.sort_by_key(|(path, ..)| path.len());
    for (path, subtree, keys) in removed {
        if !entered_before.contains(&subtree) {
            return Err(Looked::Removes);
        }
        for key in keys {
            let own = prefix_under(path, key);
            let beside = [IndexAxis::Count, IndexAxis::Sum, IndexAxis::Avg]
                .map(|axis| secondary_prefix_for(&own, axis.tag()).value);
            let under = [own, beside[0], beside[1], beside[2]];
            if under.iter().any(|prefix| written.contains(prefix)) {
                return Err(Looked::Removes);
            }
            let entry = match known.entered.contains_key(&own) {
                true => return Err(Looked::Removes),
                false => entered(view, own).map_err(|_| Looked::Removes)?,
            };
            if entry.is_some() {
                return Err(Looked::Removes);
            }
            let drops = under.map(|prefix| (prefix, subtree, key.to_vec()));
            planned.drops.extend(drops);
        }
    }
    // As the look has them before it orders them: by prefix.
    planned.enters.sort_by_key(|(subtree, _)| subtree.prefix);
    planned.enters = enter::in_order(planned.enters);
    Ok(planned)
}

/// Whether a group that is planned is applied as its plan says. In a
/// build with debug assertions it is applied as the looks say, which the
/// plan is then held to ([`differs`]), unless the environment variable
/// `GROVEDB_LIGNIN_NAMES` is `trust` or a test said so for its thread.
/// In any other build a plan is applied, and the variable is not read.
pub(super) fn applies_plans() -> bool {
    #[cfg(debug_assertions)]
    {
        static ASKED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        let by_the_environment = || {
            let asked = std::env::var_os("GROVEDB_LIGNIN_NAMES");
            asked.is_some_and(|names| names == "trust")
        };
        #[cfg(test)]
        if let Some(trusted) = TRUSTS.get() {
            return trusted;
        }
        *ASKED.get_or_init(by_the_environment)
    }
    #[cfg(not(debug_assertions))]
    true
}

#[cfg(test)]
thread_local! {
    /// A test's word, for its thread, on whether a group that is planned
    /// is applied as its plan says.
    static TRUSTS: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
}

/// Runs `run` with every group of this thread that is planned applied as
/// its plan says (`true`), or as the looks say with the plan held to
/// them (`false`).
#[cfg(test)]
pub(crate) fn applying_plans<T>(trusted: bool, run: impl FnOnce() -> T) -> T {
    let before = TRUSTS.replace(Some(trusted));
    let ran = std::panic::catch_unwind(std::panic::AssertUnwindSafe(run));
    TRUSTS.set(before);
    ran.unwrap_or_else(|panic| std::panic::resume_unwind(panic))
}

/// What the looks of a group state, for the plan of the group to be held
/// to.
pub(super) struct Stated<'a> {
    pub(super) owed: &'a Owed,
    pub(super) left: &'a Left,
    pub(super) gone: &'a Gone,
    pub(super) moved: &'a Moved,
    /// The enters that are handed over with the group.
    pub(super) enters: &'a [(LigninSubtree, Vec<u8>)],
}

impl Stated<'_> {
    /// Whether the looks state nothing but enters, and found nothing
    /// under a node that the group removes.
    pub(super) fn enters_alone(&self) -> bool {
        self.owed.owes_enters_alone()
            && self.left.says_nothing()
            && self.gone.found_nothing()
            && self.moved.says_nothing()
    }
}

/// What the looks state and the plan does not, or the plan and not the
/// looks: `None` where the two say the same.
pub(super) fn differs(planned: &Planned, stated: &Stated<'_>) -> Option<String> {
    let Stated {
        owed,
        left,
        gone,
        moved,
        enters,
    } = stated;
    let mut differs = Vec::new();
    if *enters != planned.enters.as_slice() {
        differs.push(format!(
            "the looks enter {enters:?}, the plan {:?}",
            planned.enters
        ));
    }
    if !owed.owes_enters_alone() {
        differs.push(format!("the look for what is entered owes {owed:?}"));
    }
    if !left.says_nothing() {
        differs.push(format!("the look for what is written over says {left:?}"));
    }
    let drops = (gone.drops.iter())
        .map(|under| (under.part, under.prefix, under.above, under.key.as_slice()));
    let planned_drops =
        (planned.drops.iter()).map(|(prefix, above, key)| (0, *prefix, *above, key.as_slice()));
    if !(gone.found_nothing() && drops.eq(planned_drops)) {
        differs.push(format!(
            "the look for what is removed says {gone:?}, the plan drops {:?}",
            planned.drops
        ));
    }
    if !moved.says_nothing() {
        differs.push(format!("the look for what is moved says {moved:?}"));
    }
    (!differs.is_empty()).then(|| differs.join("; "))
}
