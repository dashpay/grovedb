//! What the pages of a store say after each commit and each write-back,
//! and which of those states a crash may leave.
//!
//! The model knows no file, no place and no image. A page is its number
//! and a [`Content`], from which the bytes of the page are made again
//! wherever the store has put it.

use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
    sync::Arc,
};

/// What a page holds: which bytes, and of which kind.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Content {
    /// The bytes are a function of the page's number and of this.
    pub salt: u32,
    /// A leaf of the flat tree, which only a write-back writes; else a
    /// page of a long value.
    pub flat: bool,
}

/// A node that a hand-over gave a place: its identity, the page and the
/// slot.
pub type MovedNode = (u64, u32, u8);

/// The state that a pin holds.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Pinned {
    /// Its pages, by number.
    pub pages: BTreeMap<u32, Content>,
    /// The commit that the state was published at: a pin that stands is
    /// of a commit that has happened.
    pub at: u64,
}

/// What a store says at a version, after a number of write-backs.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct State {
    /// The pages, by number.
    pub pages: BTreeMap<u32, Content>,
    /// The root of the flat tree.
    pub flat_root: Option<u32>,
    /// The nodes that the last hand-over gave a place.
    pub moved: Vec<MovedNode>,
    /// The commit that the last write-back covers.
    pub covered: u64,
    /// The pages that a commit above the covered one adopted, with the
    /// version of that commit: a write-back that does not cover the commit
    /// names none of them.
    pub fresh: BTreeMap<u32, u64>,
}

/// A commit, with the pages of the load it adopts.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Commit {
    /// Its version.
    pub version: u64,
    /// The pages it adopts.
    pub adopts: Vec<(u32, Content)>,
}

/// A write-back.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Change {
    /// The commit it covers.
    pub covers: u64,
    /// The pages it writes, and with `None` those it gives up.
    pub pages: Vec<(u32, Option<Content>)>,
    /// The root of the flat tree from it on.
    pub flat_root: Option<u32>,
    /// The nodes it gives a place.
    pub moved: Vec<MovedNode>,
}

/// What is expected of the store at a moment.
#[derive(Clone, Debug, Default)]
pub struct Expect {
    /// A making is under way: there is no store, or the store as it is
    /// made.
    pub making: bool,
    /// The version that is known to be durable.
    pub floor: u64,
    /// The last commit that has happened.
    pub last: u64,
    /// The write-backs that are in force.
    pub records: usize,
    /// The commit whose append is under way, or was left in doubt.
    pub commit: Option<Arc<Commit>>,
    /// The write-back whose record is being made durable, or was left in
    /// doubt.
    pub change: Option<Arc<Change>>,
    /// The pins that stand, by their ids, each with the pages of the
    /// state it holds.
    pub pins: BTreeMap<u64, Arc<Pinned>>,
    /// The pages of the state of the pin that is being made, or whose
    /// making was left in doubt.
    pub pinning: Option<Arc<Pinned>>,
    /// The pin whose release is being recorded, or was left in doubt.
    pub releasing: Option<u64>,
}

/// How far a store of a lineage is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Stands {
    /// The call that makes the checkpoint is under way, or it answered
    /// an error: its directory may hold no store, and a store that opens
    /// there is the checkpoint.
    InDoubt,
    /// The first store, or a checkpoint whose making was answered: it
    /// opens behind every crash.
    Made,
    /// Its directory is being removed: some of its names are gone, and a
    /// crash may bring any of them back.
    Going,
    /// Its directory has no name any more, and that is not durable: a
    /// crash may bring any of it back.
    Removed,
    /// Its directory is removed, and no crash brings anything of it
    /// back.
    Gone,
}

/// What a checkpoint was made of.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Origin {
    /// The store it was made of, by its number in the world.
    pub parent: usize,
    /// The state it was made at, which the pin of that store holds for
    /// it.
    pub pinned: Arc<Pinned>,
    /// Its directory is on the other file system ([`OTHER_FS`]).
    pub other: bool,
    /// It is made of copies, and stands on no pin: no file is linked
    /// from one file system to another, and a state that lies in no page
    /// file has none to link. Until the making has answered this is what
    /// the making is expected to do.
    pub copy: bool,
}

/// What a checkpoint shares with the store it was made of: the page
/// files it inherited, by their numbers, and the places in them that the
/// state it was made at names, each a file and an index.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Shares {
    /// The page files that have a second name in its directory.
    pub files: Vec<u8>,
    /// The places of its state in those files.
    pub places: Vec<(u8, u32)>,
}

/// One store of a lineage: the first, or a checkpoint.
#[derive(Clone, Debug)]
pub struct Member {
    /// What is expected of it.
    pub expect: Expect,
    /// How far it is.
    pub stands: Stands,
    /// What it was made of; `None` for the first store.
    pub of: Option<Arc<Origin>>,
    /// The pin that the store it was made of holds for it, once the
    /// making has answered.
    pub pin: Option<u64>,
    /// What it shares with that store, once the making has answered.
    pub shares: Option<Arc<Shares>>,
    /// The files that its directory held when its removal began: with
    /// all of them there again, a crash brought the whole of it back.
    pub names: Option<Arc<Vec<PathBuf>>>,
}

/// The stores of a lineage at a moment: the first, and the checkpoints
/// that were made of it and of one another.
#[derive(Clone, Debug)]
pub struct World {
    /// The stores, the first at 0 and each checkpoint behind the store
    /// it was made of.
    pub members: Vec<Member>,
    /// The store whose session is at work: what a session says is
    /// expected, it says of this one.
    pub current: usize,
}

impl World {
    /// A world of one store, of which `expect` is expected.
    pub fn of(expect: Expect) -> Self {
        let first = Member {
            expect,
            stands: Stands::Made,
            of: None,
            pin: None,
            shares: None,
            names: None,
        };
        Self {
            members: vec![first],
            current: 0,
        }
    }

    /// The directory of the member `member`: `/db` for the first store,
    /// and one beside it for each checkpoint, under another first letter
    /// where it is on another file system.
    pub fn dir(&self, member: usize) -> PathBuf {
        match self
            .members
            .get(member)
            .and_then(|member| member.of.as_ref())
        {
            None => PathBuf::from("/db"),
            Some(of) if of.other => PathBuf::from(format!("{OTHER_FS}{member}")),
            Some(_) => PathBuf::from(format!("/c{member}")),
        }
    }

    /// The member whose directory `path` lies in.
    pub fn owner(&self, path: &Path) -> Option<usize> {
        (0..self.members.len()).find(|member| path.starts_with(self.dir(*member)))
    }

    /// Whether the member `member` is a checkpoint that was made of the
    /// member `parent`.
    pub fn child_of(&self, member: usize, parent: usize) -> bool {
        (self.members[member].of.as_ref()).is_some_and(|of| of.parent == parent)
    }

    /// Whether the member `member` is a checkpoint that stands on a pin
    /// of the member `parent`.
    pub fn made_of(&self, member: usize, parent: usize) -> bool {
        (self.members[member].of.as_ref()).is_some_and(|of| of.parent == parent && !of.copy)
    }

    /// Whether the directory of the member `member` is on the other file
    /// system.
    pub fn other(&self, member: usize) -> bool {
        (self.members[member].of.as_ref()).is_some_and(|of| of.other)
    }
}

/// How the directories that are on another file system begin: no file is
/// linked from a directory that begins otherwise to one of these.
pub const OTHER_FS: &str = "/x";

/// The history of a lineage: the state it began with, and the commits and
/// write-backs since.
#[derive(Clone, Debug)]
pub struct Model {
    start: State,
    began: u64,
    commits: Vec<Arc<Commit>>,
    changes: Vec<Arc<Change>>,
    pins: BTreeMap<u64, Arc<Pinned>>,
}

impl Model {
    /// The model of a store that says `start` at the version `began`.
    pub fn new(start: State, began: u64) -> Self {
        Self {
            start,
            began,
            commits: Vec::new(),
            changes: Vec::new(),
            pins: BTreeMap::new(),
        }
    }

    /// The version the lineage began at.
    pub fn began(&self) -> u64 {
        self.began
    }

    /// The last commit that has happened.
    pub fn last(&self) -> u64 {
        self.began + self.commits.len() as u64
    }

    /// The write-backs that are in force.
    pub fn records(&self) -> usize {
        self.changes.len()
    }

    /// The commit `commit` has happened.
    pub fn committed(&mut self, commit: Arc<Commit>) {
        assert_eq!(commit.version, self.last() + 1, "the next commit");
        self.commits.push(commit);
    }

    /// The write-back `change` is in force.
    pub fn recorded(&mut self, change: Arc<Change>) {
        self.changes.push(change);
    }

    /// The pin `id` of a state with the pages `pages` stands.
    pub fn pinned(&mut self, id: u64, pages: Arc<Pinned>) {
        let before = self.pins.insert(id, pages);
        assert!(before.is_none(), "the pin {id} is made once");
    }

    /// The pin `id` is released.
    pub fn released(&mut self, id: u64) {
        let before = self.pins.remove(&id);
        assert!(before.is_some(), "the pin {id} stood");
    }

    /// The pins that stand.
    pub fn pins(&self) -> &BTreeMap<u64, Arc<Pinned>> {
        &self.pins
    }

    /// What is expected of a store of this history that is at rest.
    pub fn at_rest(&self) -> Expect {
        Expect {
            floor: self.last(),
            last: self.last(),
            records: self.records(),
            pins: self.pins.clone(),
            ..Expect::default()
        }
    }

    /// What the store says after `records` write-backs at the last
    /// commit.
    pub fn now(&self, records: usize) -> State {
        let expect = Expect {
            last: self.last(),
            records,
            ..Expect::default()
        };
        self.at(&expect, records, self.last())
            .expect("the state of what has happened")
    }

    /// What the store says after `records` write-backs at the version
    /// `version`, with what had happened at the moment of `expect`, or
    /// why it can be in no such state.
    pub fn at(&self, expect: &Expect, records: usize, version: u64) -> Result<State, String> {
        if version < self.began {
            return Err(format!(
                "the version {version} is before {}, where this store began",
                self.began
            ));
        }
        let known = (expect.last - self.began) as usize;
        let mut commits: Vec<&Commit> = (self.commits[..known].iter())
            .map(|commit| &**commit)
            .collect();
        match &expect.commit {
            Some(commit) if commit.version == expect.last + 1 => commits.push(commit),
            _ => {}
        }
        let wanted = (version - self.began) as usize;
        if wanted > commits.len() {
            return Err(format!(
                "the version {version} is above the last commit {}",
                self.began + commits.len() as u64
            ));
        }
        commits.truncate(wanted);
        let mut changes: Vec<&Change> = (self.changes[..expect.records].iter())
            .map(|change| &**change)
            .collect();
        changes.extend(expect.change.as_deref());
        if records > changes.len() {
            return Err(format!(
                "{records} write-backs, and {} were made",
                changes.len()
            ));
        }
        changes.truncate(records);

        let mut state = self.start.clone();
        let mut commits = commits.into_iter().peekable();
        let mut adopt = |state: &mut State, up_to: u64| {
            while let Some(commit) = commits.next_if(|commit| commit.version <= up_to) {
                for (page, content) in &commit.adopts {
                    state.pages.insert(*page, *content);
                    state.fresh.insert(*page, commit.version);
                }
            }
        };
        for change in changes {
            if change.covers > version {
                return Err(format!(
                    "a write-back that covers the commit {} is in force at the version {version}",
                    change.covers
                ));
            }
            adopt(&mut state, change.covers);
            for (page, content) in &change.pages {
                match content {
                    Some(content) => state.pages.insert(*page, *content),
                    None => state.pages.remove(page),
                };
            }
            state.flat_root = change.flat_root;
            state.moved.clone_from(&change.moved);
            state.covered = change.covers;
            state.fresh.retain(|_, adopted| *adopted > change.covers);
        }
        adopt(&mut state, version);
        Ok(state)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn long(salt: u32) -> Content {
        Content { salt, flat: false }
    }

    fn start() -> State {
        State {
            pages: [(1, long(0)), (2, long(0))].into(),
            covered: 10,
            ..State::default()
        }
    }

    fn commit(version: u64, adopts: &[(u32, Content)]) -> Arc<Commit> {
        Arc::new(Commit {
            version,
            adopts: adopts.to_vec(),
        })
    }

    fn change(covers: u64, pages: &[(u32, Option<Content>)]) -> Arc<Change> {
        Arc::new(Change {
            covers,
            pages: pages.to_vec(),
            flat_root: None,
            moved: vec![(7, 1, 0)],
        })
    }

    #[test]
    fn a_state_is_the_write_backs_in_force_and_the_commits_up_to_its_version() {
        let mut model = Model::new(start(), 10);
        model.committed(commit(11, &[(3, long(1))]));
        model.committed(commit(12, &[(4, long(2))]));
        // It covers 11 and was made after 12: it writes the page that 11
        // adopted again, and not the one of 12.
        model.recorded(change(11, &[(3, Some(long(9))), (2, None)]));
        assert_eq!((model.last(), model.records()), (12, 1));

        let rest = model.at_rest();
        let pages = |records, version| {
            let state = model.at(&rest, records, version).expect("a state");
            (state.pages.into_iter())
                .map(|(page, content)| (page, content.salt))
                .collect::<Vec<_>>()
        };
        assert_eq!(pages(0, 10), [(1, 0), (2, 0)]);
        assert_eq!(pages(0, 11), [(1, 0), (2, 0), (3, 1)]);
        assert_eq!(pages(0, 12), [(1, 0), (2, 0), (3, 1), (4, 2)]);
        assert_eq!(pages(1, 11), [(1, 0), (3, 9)]);
        assert_eq!(pages(1, 12), [(1, 0), (3, 9), (4, 2)]);
        let now = model.now(1);
        assert_eq!(now.covered, 11);
        assert_eq!(now.fresh, [(4, 12)].into());
        assert_eq!(now.moved, [(7, 1, 0)]);
        assert_eq!(model.now(0).fresh, [(3, 11), (4, 12)].into());

        // No state: a record over a commit the store is not at, a version
        // or a write-back that was never made, a version before the start.
        for (records, version) in [(1, 10), (0, 13), (2, 12), (0, 9)] {
            assert!(
                model.at(&rest, records, version).is_err(),
                "{records} {version}"
            );
        }
    }

    #[test]
    fn what_is_under_way_at_a_moment_may_be_there_and_what_came_later_may_not() {
        let mut model = Model::new(start(), 10);
        let first = commit(11, &[(3, long(1))]);
        // The moment: the commit 11 is being appended, and a write-back
        // of the commit 10 is being recorded.
        let moment = Expect {
            floor: 10,
            last: 10,
            records: 0,
            commit: Some(Arc::clone(&first)),
            change: Some(change(10, &[(1, Some(long(5)))])),
            ..Expect::default()
        };
        // That commit failed, and another one took its version; the
        // write-back was not made, and another was.
        model.committed(commit(11, &[]));
        model.recorded(change(11, &[(2, Some(long(6)))]));

        let state = model.at(&moment, 1, 11).expect("a state");
        assert_eq!(state.pages[&1], long(5));
        assert_eq!(state.pages[&2], long(0));
        assert_eq!(state.pages[&3], long(1));
        // At rest the same numbers are what happened in the end.
        let state = model.at(&model.at_rest(), 1, 11).expect("a state");
        assert_eq!(state.pages[&1], long(0));
        assert_eq!(state.pages[&2], long(6));
        assert!(!state.pages.contains_key(&3));
        // Nothing was under way then beyond one commit and one write-back.
        assert!(model.at(&moment, 2, 11).is_err());
        assert!(model.at(&moment, 0, 12).is_err());
    }

    #[test]
    fn the_stores_of_a_world_have_a_directory_each() {
        let mut world = World::of(Expect::default());
        let pinned = Arc::new(Pinned::default());
        for (parent, copy) in [(0, false), (1, true), (1, false)] {
            let of = Origin {
                parent,
                pinned: Arc::clone(&pinned),
                other: copy,
                copy,
            };
            world.members.push(Member {
                of: Some(Arc::new(of)),
                stands: Stands::InDoubt,
                ..world.members[0].clone()
            });
        }
        let dirs: Vec<PathBuf> = (0..4).map(|member| world.dir(member)).collect();
        let want = ["/db", "/c1", "/x2", "/c3"].map(PathBuf::from);
        assert_eq!(dirs, want);
        assert_eq!(world.owner(Path::new("/db/pages/01.pg")), Some(0));
        assert_eq!(world.owner(Path::new("/c3/MANIFEST")), Some(3));
        assert_eq!(world.owner(Path::new("/x2")), Some(2));
        assert_eq!(world.owner(Path::new("/c30/MANIFEST")), None);
        assert_eq!(world.owner(Path::new("/")), None);
        // A copy stands on no pin of the store it was made of.
        assert!(world.made_of(1, 0) && world.made_of(3, 1));
        assert!(!world.made_of(2, 1) && !world.made_of(3, 0) && !world.made_of(0, 0));
        assert!(world.child_of(2, 1) && !world.child_of(2, 0));
        assert_eq!(
            [0, 1, 2, 3].map(|member| world.other(member)),
            [false, false, true, false]
        );
    }

    #[test]
    fn a_store_at_rest_has_the_pins_that_were_made_and_not_released() {
        let mut model = Model::new(start(), 10);
        assert!(model.at_rest().pins.is_empty());
        let pages = Arc::new(Pinned {
            pages: start().pages,
            at: 10,
        });
        model.pinned(7, Arc::clone(&pages));
        model.pinned(9, Arc::new(Pinned::default()));
        model.released(9);
        let rest = model.at_rest();
        assert_eq!(rest.pins, [(7, pages)].into());
        assert_eq!((rest.pinning, rest.releasing), (None, None));
    }
}
