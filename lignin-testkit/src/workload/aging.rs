//! The run that ages a loaded state of [`Documents`]: a stream of state
//! transitions that creates documents, deletes documents and replaces
//! documents, two of each of the first two kinds and one of the third in
//! every five, so that the state keeps its size while its documents change.
//! A deleted document and a replaced one are drawn from all that live, those
//! of the load and those the run made.
//!
//! The stream depends on its seed and on nothing else, so the engines that
//! are aged by it and the reads that are made afterwards agree on which
//! documents live.

use grovedb::{element::reference_path::ReferencePathType, Element};
use grovedb_version::version::GroveVersion;

use super::{
    build::{self, child},
    drive::{created_key, identity_id, Documents, Index},
    Op, Path, Rng,
};

const DOMAIN_AGING: u64 = 0x12A4;
const DOMAIN_AGED_DOCUMENT: u64 = 0x12A5;

/// The transitions of one block.
pub const BLOCK: u64 = 20;

/// The key of the documents' tree of a type, and of the references' below
/// the last value of an index.
const ZERO: &[u8] = &[0];

/// A document: the `n`-th of the load, or the `n`-th the run made.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Doc {
    /// Of the load.
    Loaded(u64),
    /// Made by the run.
    Made(u64),
}

/// One state transition of the run.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Step {
    /// A new document and its reference.
    Create(Doc),
    /// A document's body written again, for the `n`-th time of the run.
    Replace(Doc, u64),
    /// A document and its reference removed.
    Delete(Doc),
}

/// The run, and the documents that live after the steps it gave so far.
#[derive(Clone, Debug)]
pub struct Aging {
    workload: Documents,
    seed: u64,
    rng: Rng,
    /// The documents that live, in no order, each as its place in the order
    /// of creation: 4 bytes a document, since an engine that is measured
    /// under a small limit shares it with this list.
    live: Vec<u32>,
    /// How many of them each owner has.
    of_owner: Vec<u32>,
    made: u64,
    steps: u64,
    document_flags: usize,
    reference_flags: usize,
}

impl Aging {
    /// The run over the state that the load of `workload` with `seed`
    /// left, of which the first `steps` were made. What it writes is as long
    /// as what the load wrote in its place.
    pub fn new(workload: Documents, seed: u64, steps: u64) -> Self {
        let mut of_owner = vec![0; workload.owners as usize];
        for index in 0..workload.documents {
            of_owner[workload.owner_of(seed, index) as usize] += 1;
        }
        let mut aging = Self {
            workload,
            seed,
            rng: Rng::derive(seed, DOMAIN_AGING, 0),
            live: (0..workload.documents)
                .map(|index| u32::try_from(index).expect("fewer documents than 2^32"))
                .collect(),
            of_owner,
            made: 0,
            steps: 0,
            document_flags: 0,
            reference_flags: 0,
        };
        let version = GroveVersion::latest();
        let len = |element: Element| element.serialize(version).expect("an element").len();
        let (document, reference) = workload.elements(seed, 0);
        let (document, reference) = (len(document), len(reference));
        aging.document_flags = (0..128)
            .find(|&flags| {
                aging.document_flags = flags;
                len(aging.document(Doc::Loaded(0), 0)) == document
            })
            .expect("flags that give a document its length");
        aging.reference_flags = (0..128)
            .find(|&flags| {
                aging.reference_flags = flags;
                len(aging.reference(Doc::Loaded(0))) == reference
            })
            .expect("flags that give a reference its length");
        for _ in 0..steps {
            aging.next();
        }
        aging
    }

    /// How many documents live.
    pub fn live(&self) -> u64 {
        self.live.len() as u64
    }

    /// The document at the place `at` of those that live, which are in no
    /// order.
    pub fn living(&self, at: u64) -> Doc {
        self.doc(self.live[at as usize])
    }

    /// The document with the place `index` in the order of creation.
    fn doc(&self, index: u32) -> Doc {
        match u64::from(index).checked_sub(self.workload.documents) {
            Some(number) => Doc::Made(number),
            None => Doc::Loaded(index.into()),
        }
    }

    /// The owners with `least` documents or more.
    pub fn owners_with(&self, least: u32) -> Vec<u64> {
        (0..self.workload.owners)
            .filter(|owner| self.of_owner[*owner as usize] >= least)
            .collect()
    }

    /// How many steps the run gave.
    pub fn steps(&self) -> u64 {
        self.steps
    }

    /// The document's id.
    pub fn id(&self, doc: Doc) -> [u8; 32] {
        match doc {
            Doc::Loaded(index) => self.workload.document_id(self.seed, index),
            Doc::Made(number) => Rng::derive(self.seed, DOMAIN_AGED_DOCUMENT, number).id(),
        }
    }

    /// The owner the document belongs to, `0..owners`.
    pub fn owner(&self, doc: Doc) -> u64 {
        match doc {
            Doc::Loaded(index) => self.workload.owner_of(self.seed, index),
            Doc::Made(number) => {
                let mut rng = Rng::derive(self.seed, DOMAIN_AGED_DOCUMENT, number);
                rng.id();
                rng.below(self.workload.owners)
            }
        }
    }

    /// The document's place in the order of creation, those of the load
    /// first.
    fn index(&self, doc: Doc) -> u64 {
        match doc {
            Doc::Loaded(index) => index,
            Doc::Made(number) => self.workload.documents + number,
        }
    }

    /// Where the index has the document: the tree of its owner's times and
    /// its time, where the index has times, and the tree of references that
    /// holds its own.
    fn places(&self, doc: Doc) -> (Option<(Path, Vec<u8>)>, Path) {
        let owner = self.owner(doc);
        if self.workload.index == Index::Owner {
            return (None, self.workload.owner_references_path(self.seed, owner));
        }
        let owners = self.workload.owner_index_path(self.seed);
        let times = child(
            &child(&owners, &identity_id(self.seed, owner)),
            Documents::CREATED_AT,
        );
        let time = created_key(Some(self.index(doc)));
        let references = child(&child(&times, &time), ZERO);
        (Some((times, time)), references)
    }

    /// The writes of the next `count` steps, those of [`BLOCK`] steps
    /// behind each other for one transaction each.
    pub fn blocks(&mut self, count: u64) -> impl Iterator<Item = Vec<Op>> + '_ {
        (0..count).step_by(BLOCK as usize).map(move |done| {
            (0..BLOCK.min(count - done))
                .flat_map(|_| {
                    let step = self.next();
                    self.writes(step)
                })
                .collect()
        })
    }

    /// The writes of `step`.
    fn writes(&self, step: Step) -> Vec<Op> {
        let (Step::Create(doc) | Step::Replace(doc, _) | Step::Delete(doc)) = step;
        let (id, documents) = (self.id(doc), self.workload.primary_path(self.seed));
        let (time, references) = self.places(doc);
        let mut writes = Vec::new();
        let version = match step {
            Step::Delete(_) => {
                writes.push(build::delete(&documents, &id));
                // The tree of a time holds the reference of one document.
                writes.push(match time {
                    Some((times, time)) => build::delete(&times, &time),
                    None => build::delete(&references, &id),
                });
                return writes;
            }
            Step::Create(_) => 0,
            Step::Replace(_, version) => version,
        };
        writes.push(build::insert(&documents, &id, self.document(doc, version)));
        if let (Some((times, time)), Step::Create(_)) = (time, step) {
            let below = child(&times, &time);
            writes.push(build::insert(&times, &time, Element::empty_tree()));
            writes.push(build::insert(&below, ZERO, Element::empty_tree()));
        }
        writes.push(build::insert(&references, &id, self.reference(doc)));
        writes
    }

    /// The element of a document the run writes: `version` 0 where it
    /// creates it, and the count of its replaces after that.
    fn document(&self, doc: Doc, version: u64) -> Element {
        let mut body = vec![0u8; self.workload.document_size as usize];
        let mut rng = Rng::derive(
            self.seed,
            DOMAIN_AGED_DOCUMENT + 1 + version,
            self.index(doc),
        );
        for chunk in body.chunks_mut(32) {
            chunk.copy_from_slice(&rng.id()[..chunk.len()]);
        }
        Element::new_item_with_flags(body, Some(vec![0x5a; self.document_flags]))
    }

    /// The element of the document's reference in its owner's index.
    fn reference(&self, doc: Doc) -> Element {
        Element::new_reference_with_max_hops_and_flags(
            ReferencePathType::UpstreamRootHeightReference(
                4,
                vec![ZERO.to_vec(), self.id(doc).to_vec()],
            ),
            Some(1),
            Some(vec![0x5a; self.reference_flags]),
        )
    }

    /// The next step of the run. What lives is as the step leaves it.
    fn next(&mut self) -> Step {
        let turn = self.steps % 5;
        self.steps += 1;
        if turn < 2 || self.live.is_empty() {
            let doc = Doc::Made(self.made);
            self.made += 1;
            let index = u32::try_from(self.index(doc)).expect("fewer documents than 2^32");
            self.live.push(index);
            let owner = self.owner(doc) as usize;
            self.of_owner[owner] += 1;
            return Step::Create(doc);
        }
        let at = self.rng.below(self.live.len() as u64) as usize;
        if turn < 4 {
            let gone = self.live.swap_remove(at);
            let doc = self.doc(gone);
            let owner = self.owner(doc) as usize;
            self.of_owner[owner] -= 1;
            Step::Delete(doc)
        } else {
            Step::Replace(self.doc(self.live[at]), self.steps)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn workload(index: Index) -> Documents {
        Documents {
            documents: 400,
            owners: 4,
            index,
            ..Documents::reference()
        }
    }

    /// The run is the same however it is cut, keeps the number of documents,
    /// and counts those of every owner.
    #[test]
    fn a_run_goes_on_where_it_was_left() {
        let mut whole = Aging::new(workload(Index::Owner), 3, 0);
        let writes: usize = whole.blocks(1_000).map(|block| block.len()).sum();
        assert_eq!(writes, 2_000);
        let mut cut = Aging::new(workload(Index::Owner), 3, 615);
        assert_eq!(cut.blocks(385).count(), 20);
        assert_eq!((cut.steps(), &cut.live), (1_000, &whole.live));
        assert_eq!(cut.of_owner, whole.of_owner);
        assert_eq!(whole.live(), 400);
        let mut counted = vec![0; 4];
        for at in 0..whole.live() {
            counted[whole.owner(whole.living(at)) as usize] += 1;
        }
        assert_eq!(whole.of_owner, counted);
        let most = *counted.iter().max().unwrap();
        assert!(whole.owners_with(most + 1).is_empty());
        assert_eq!(whole.owners_with(0).len(), 4);
        let other = Aging::new(workload(Index::Owner), 4, 1_000);
        assert_ne!(other.live, whole.live);
    }

    /// A document of the index by time has a tree of its own for its time,
    /// made with it and deleted with it.
    #[test]
    fn a_document_by_time_brings_and_takes_its_trees() {
        let mut aging = Aging::new(workload(Index::OwnerCreated), 3, 0);
        let sizes: Vec<usize> = (0..5)
            .map(|_| {
                let step = aging.next();
                aging.writes(step).len()
            })
            .collect();
        assert_eq!(sizes, [4, 4, 2, 2, 2]);
    }
}
