//! The soak's stream: the reference shape held at a constant size.
//!
//! The load creates `documents` documents, 20 a block, as
//! [`Documents::stream`] does. Then every block makes `creates` creates,
//! as many deletes and `updates` replacements, in an order shuffled per
//! block: a create takes the next new document, a delete the oldest live
//! one, a replacement a live one drawn uniformly. The live documents are
//! always the `documents` last created, so what the database holds stays
//! the same size however long the stream runs, while every document is in
//! time replaced by a new one, and the ids being random, the deletes fall
//! all over the key space.

use std::ops::Range;

use crate::workload::{
    drive::{DocumentWrites, Documents},
    Op, Rng,
};

const DOMAIN_SOAK: u64 = 0x50AC;
const DOMAIN_SOAK_READS: u64 = 0x50AD;

/// What one block of the churn holds.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Kind {
    Create,
    Update,
    Delete,
}

/// The stream of a soak.
pub struct Churn {
    config: Documents,
    seed: u64,
    writes: DocumentWrites,
    rng: Rng,
    reads: Rng,
    creates: u32,
    updates: u32,
    /// The next document to create.
    next: u64,
    /// The oldest live document.
    oldest: u64,
    /// Replacements made so far.
    replaced: u64,
}

impl Churn {
    /// The stream of `documents` documents over `owners` owners for `seed`,
    /// with `creates` creates, as many deletes and `updates` replacements
    /// a block once they are loaded.
    pub fn new(seed: u64, documents: u64, owners: u64, creates: u32, updates: u32) -> Self {
        let config = Documents {
            documents,
            owners,
            updates: 0,
            deletes: 0,
            reads_per_block: 0,
            ..Documents::reference()
        };
        Churn {
            config,
            seed,
            writes: DocumentWrites::new(config, seed),
            rng: Rng::derive(seed, DOMAIN_SOAK, 0),
            reads: Rng::derive(seed, DOMAIN_SOAK_READS, 0),
            creates,
            updates,
            next: 0,
            oldest: 0,
            replaced: 0,
        }
    }

    /// The workload's seed.
    pub fn seed(&self) -> u64 {
        self.seed
    }

    /// The documents' shape: their paths, ids and size.
    pub fn documents(&self) -> &Documents {
        &self.config
    }

    /// The contract's set-up: the first block.
    pub fn setup(&self) -> Vec<Op> {
        self.writes.setup()
    }

    /// The next block of the load, or `None` once every document is
    /// created.
    pub fn load_block(&mut self) -> Option<Vec<Op>> {
        let per_block = u64::from(self.config.transitions_per_block);
        let end = (self.next + per_block).min(self.config.documents);
        let block: Vec<Op> = (self.next..end)
            .map(|index| self.writes.create(index))
            .collect();
        self.next = end;
        (!block.is_empty()).then_some(block)
    }

    /// The state transitions of a block of the churn.
    pub fn transitions_per_block(&self) -> u64 {
        2 * u64::from(self.creates) + u64::from(self.updates)
    }

    /// The next block of the churn: its creates, deletes and replacements
    /// in a shuffled order.
    pub fn churn_block(&mut self) -> Vec<Op> {
        (self.next_block().into_iter())
            .map(|(kind, index, replaced)| match kind {
                Kind::Create => self.writes.create(index),
                Kind::Delete => self.writes.remove(index),
                Kind::Update => self.writes.replace(index, replaced),
            })
            .collect()
    }

    /// Moves a stream that has made nothing to where it is once the load
    /// and `blocks` blocks of the churn are made, without making their
    /// writes: what it makes next is what it would make then.
    pub fn skip(&mut self, blocks: u64) {
        assert_eq!(
            (self.next, self.oldest),
            (0, 0),
            "a stream skips from its start"
        );
        self.next = self.config.documents;
        for _ in 0..blocks {
            self.next_block();
        }
        self.writes.set_live(self.live());
    }

    /// What the next block of the churn does, in order: each kind with its
    /// document, and for a replacement the replacements made with it.
    fn next_block(&mut self) -> Vec<(Kind, u64, u64)> {
        let mut kinds = Vec::with_capacity(self.transitions_per_block() as usize);
        for _ in 0..self.creates {
            kinds.push(Kind::Create);
            kinds.push(Kind::Delete);
        }
        kinds.extend((0..self.updates).map(|_| Kind::Update));
        self.rng.shuffle(&mut kinds);
        kinds
            .into_iter()
            .map(|kind| match kind {
                Kind::Create => {
                    self.next += 1;
                    (kind, self.next - 1, 0)
                }
                Kind::Delete => {
                    self.oldest += 1;
                    (kind, self.oldest - 1, 0)
                }
                Kind::Update => {
                    let live = self.live();
                    let index = live.start + self.rng.below(live.end - live.start);
                    self.replaced += 1;
                    (kind, index, self.replaced)
                }
            })
            .collect()
    }

    /// The live documents once the blocks made so far are committed.
    pub fn live(&self) -> Range<u64> {
        self.oldest..self.next
    }

    /// A document of `live` to read, from the reads' own generator.
    pub fn pick(&mut self, live: &Range<u64>) -> u64 {
        live.start + self.reads.below((live.end - live.start).max(1))
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;

    use grovedb::Element;

    use super::*;
    use crate::workload::op::BatchOp;

    type Keys = Vec<Vec<u8>>;

    /// The keys a block inserts into, replaces in and deletes from the
    /// primary key tree.
    fn primary_keys(churn: &Churn, block: &[Op]) -> (Keys, Keys, Keys) {
        let primary = churn.documents().primary_path(churn.seed);
        let (mut inserted, mut replaced, mut deleted) = (Vec::new(), Vec::new(), Vec::new());
        for op in block {
            let Op::Batch(ops) = op else {
                panic!("a transition that is no batch: {op:?}");
            };
            for op in ops {
                match op {
                    BatchOp::InsertOnly { path, key, element } if *path == primary => {
                        assert!(matches!(element, Element::Item(body, _) if body.len() == 400));
                        inserted.push(key.clone());
                    }
                    BatchOp::Replace { path, key, .. } if *path == primary => {
                        replaced.push(key.clone())
                    }
                    BatchOp::Delete { path, key } if *path == primary => deleted.push(key.clone()),
                    _ => {}
                }
            }
        }
        (inserted, replaced, deleted)
    }

    /// A stream moved on by blocks it does not make goes on as the stream
    /// that made them, the owners' index trees included: with 80 owners
    /// over 100 documents, blocks delete an owner's last document.
    #[test]
    fn a_stream_moved_on_makes_what_the_stream_that_made_the_blocks_makes() {
        let mut made = Churn::new(7, 100, 80, 3, 4);
        while made.load_block().is_some() {}
        let trees_deleted = |block: &[Op]| {
            (block.iter())
                .flat_map(|op| match op {
                    Op::Batch(ops) => ops.as_slice(),
                    _ => &[],
                })
                .filter(|op| matches!(op, BatchOp::DeleteTree { .. }))
                .count()
        };
        let mut fresh = Churn::new(7, 100, 80, 3, 4);
        while fresh.load_block().is_some() {}
        let mut skipped = 0;
        for _ in 0..37 {
            skipped += trees_deleted(&made.churn_block());
        }
        assert!(skipped > 0, "the skipped blocks delete an owner's trees");
        let mut moved = Churn::new(7, 100, 80, 3, 4);
        moved.skip(37);
        assert_eq!(moved.live(), made.live());
        assert_eq!(moved.live(), 111..211);
        let mut after = 0;
        for _ in 0..40 {
            let block = made.churn_block();
            assert_eq!(moved.churn_block(), block);
            after += trees_deleted(&block);
        }
        assert!(after > 0);
        let mut not_moved = Churn::new(7, 100, 80, 3, 4);
        not_moved.skip(0);
        assert_eq!(not_moved.live(), 0..100);
        for _ in 0..10 {
            assert_eq!(not_moved.churn_block(), fresh.churn_block());
        }
    }

    /// The load creates every document once, 20 a block; then each block
    /// creates new documents, deletes the oldest and replaces live ones,
    /// so that the live documents are always the last `documents`
    /// created, and the stream is the same for the same seed.
    #[test]
    fn the_churn_keeps_the_live_documents_at_their_number() {
        let mut churn = Churn::new(7, 100, 5, 3, 4);
        assert_eq!(churn.transitions_per_block(), 10);
        assert!(!churn.setup().is_empty());
        let mut loaded = Vec::new();
        while let Some(block) = churn.load_block() {
            assert!(block.len() <= 20);
            let (inserted, replaced, deleted) = primary_keys(&churn, &block);
            assert_eq!(
                (inserted.len(), replaced.len(), deleted.len()),
                (block.len(), 0, 0)
            );
            loaded.extend(inserted);
        }
        assert_eq!(loaded.len(), 100);
        assert_eq!(churn.live(), 0..100);
        let documents = *churn.documents();
        let id = move |index| documents.document_id(7, index).to_vec();
        assert_eq!(loaded, (0..100).map(id).collect::<Vec<_>>());

        let mut live: BTreeSet<Vec<u8>> = loaded.into_iter().collect();
        let mut kinds_seen = [0usize; 3];
        for block in 0..50u64 {
            let ops = churn.churn_block();
            assert_eq!(ops.len(), 10);
            let (inserted, replaced, deleted) = primary_keys(&churn, &ops);
            assert_eq!((inserted.len(), replaced.len(), deleted.len()), (3, 4, 3));
            for key in &replaced {
                assert!(
                    live.contains(key) || inserted.contains(key),
                    "a replaced document lives"
                );
            }
            for key in &deleted {
                assert!(live.remove(key), "a deleted document lived");
            }
            for key in inserted {
                assert!(live.insert(key), "a created document was new");
            }
            assert_eq!(live.len(), 100);
            assert_eq!(churn.live(), 3 * (block + 1)..100 + 3 * (block + 1));
            let expected: BTreeSet<Vec<u8>> = churn.live().map(id).collect();
            assert_eq!(live, expected);
            let (created, replaced, _) = primary_keys(&churn, &ops[..1]);
            kinds_seen[match (created.len(), replaced.len()) {
                (1, _) => 0,
                (_, 1) => 1,
                _ => 2,
            }] += 1;
        }
        assert!(
            kinds_seen.iter().all(|seen| *seen > 0),
            "each kind opens some block: {kinds_seen:?}"
        );

        let mut again = Churn::new(7, 100, 5, 3, 4);
        while again.load_block().is_some() {}
        for _ in 0..50 {
            again.churn_block();
        }
        assert_eq!(again.churn_block(), churn.churn_block());
        let range = churn.live();
        for _ in 0..100 {
            assert!(range.contains(&churn.pick(&range)));
        }
    }
}
