//! The queries for documents that a node answers, made as Dash Platform's
//! Drive makes them.
//!
//! Each [`Shape`] is one kind of `DriveDocumentQuery`, over the documents
//! and the index of [`Documents`]. Drive answers a query without a proof
//! through `GroveDb::query_item_value` and one with a proof through
//! `GroveDb::prove_query`, both on the committed state and with no
//! transaction. A sitting measures every shape both ways
//! ([`ReadKind`](super::run)).
//!
//! | Shape | Asks for |
//! | --- | --- |
//! | [`Shape::Document`] | the document with an id |
//! | [`Shape::Absent`] | an id that no document has |
//! | [`Shape::Keys`] | the documents with 100 ids, the most Drive takes |
//! | [`Shape::Range`] | the 100 documents behind an id |
//! | [`Shape::Owner`] | 100 documents of an owner, by an index of the owner |
//! | [`Shape::Dated`] | 100 documents of an owner by the time they were created, by an index of both |
//!
//! Below an index's last property Drive looks for the references of a
//! value under the key 0, and has a second, conditional subquery for the
//! value of a document that lacks the property. The two index shapes carry
//! both, which [`Documents::owner_query`] does not: it asks one tree of
//! references for everything.

use std::collections::BTreeSet;

use grovedb::{PathQuery, Query, QueryItem, SizedQuery};

use super::BenchError;
use crate::workload::{
    aging::Aging,
    drive::{created_key, Documents, Index},
    Rng,
};

/// The results of a query for many, which is Drive's limit where a client
/// names none, and the most ids it takes in one.
pub const RESULTS: u16 = 100;

/// A kind of query for documents.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Shape {
    /// One document by its id.
    Document,
    /// One id that no document has.
    Absent,
    /// [`RESULTS`] documents by their ids.
    Keys,
    /// The [`RESULTS`] documents behind an id, in the order of the ids.
    Range,
    /// [`RESULTS`] documents of an owner, through [`Index::Owner`].
    Owner,
    /// [`RESULTS`] documents of an owner in the order of their creation,
    /// through [`Index::OwnerCreated`].
    Dated,
}

impl Shape {
    /// Every shape.
    pub const ALL: [Shape; 6] = [
        Shape::Document,
        Shape::Absent,
        Shape::Keys,
        Shape::Range,
        Shape::Owner,
        Shape::Dated,
    ];

    /// The shape's name as a phase: without a proof, and with one.
    pub fn ids(self) -> [&'static str; 2] {
        match self {
            Shape::Document => ["document_query", "document_proof"],
            Shape::Absent => ["absent_query", "absent_proof"],
            Shape::Keys => ["keys_query", "keys_proof"],
            Shape::Range => ["range_query", "range_proof"],
            Shape::Owner => ["owner_query", "owner_proof"],
            Shape::Dated => ["dated_query", "dated_proof"],
        }
    }

    /// Refuses a shape that needs another index than the documents have.
    pub fn check(self, index: Index) -> Result<(), BenchError> {
        let needs = match self {
            Shape::Owner => Index::Owner,
            Shape::Dated => Index::OwnerCreated,
            _ => return Ok(()),
        };
        if needs == index {
            return Ok(());
        }
        Err(BenchError::Check(format!(
            "{}: the state has no such index (--index {})",
            self.ids()[0],
            needs.name()
        )))
    }

    /// Whether a query of this shape can have found `results` documents.
    pub fn finds(self, results: usize) -> bool {
        match self {
            Shape::Document => results == 1,
            Shape::Absent => results == 0,
            // Fewer lie behind the last ids.
            Shape::Range => results <= usize::from(RESULTS),
            Shape::Keys | Shape::Owner | Shape::Dated => results == usize::from(RESULTS),
        }
    }

    /// The next query of this shape, drawn from `rng`, over the documents
    /// that live in `aging`, a state of `documents`. `owners` are those with
    /// [`RESULTS`] documents or more.
    pub fn draw(
        self,
        documents: &Documents,
        seed: u64,
        rng: &mut Rng,
        aging: &Aging,
        owners: &[u64],
    ) -> PathQuery {
        let live = aging.live();
        let loaded = live.len() as u64;
        let mut query = Query::new();
        let mut path = documents.primary_path(seed);
        let mut limit = RESULTS;
        let id = |at: u64| aging.id(live[at as usize]).to_vec();
        match self {
            Shape::Document => {
                query.insert_key(id(rng.below(loaded)));
                limit = 1;
            }
            Shape::Absent => {
                query.insert_key(rng.id().to_vec());
                limit = 1;
            }
            Shape::Keys => {
                let mut drawn = BTreeSet::new();
                while drawn.len() < usize::from(RESULTS) {
                    drawn.insert(rng.below(loaded));
                }
                drawn.into_iter().for_each(|one| query.insert_key(id(one)));
            }
            Shape::Range => query.insert_range_after(id(rng.below(loaded))..),
            Shape::Owner | Shape::Dated => {
                let owner = owners[rng.below(owners.len() as u64) as usize];
                let owner = crate::workload::drive::identity_id(seed, owner).to_vec();
                path = documents.owner_index_path(seed);
                if self == Shape::Owner {
                    query.insert_key(owner);
                } else {
                    path.extend([owner, Documents::CREATED_AT.to_vec()]);
                    query.insert_range_after(created_key(None)..);
                }
                below_the_last_property(&mut query);
            }
        }
        PathQuery::new(path, SizedQuery::new(query, Some(limit), None))
    }
}

/// What Drive asks for below each value of the last property of an index
/// that is not unique (`recursive_insert_on_query`).
fn below_the_last_property(query: &mut Query) {
    query.set_subquery_key(vec![0]);
    query.set_subquery(Query::new_range_full());
    query.add_conditional_subquery(
        QueryItem::Key(Vec::new()),
        Some(vec![vec![0]]),
        Some(Query::new_range_full()),
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    fn drawn(shape: Shape, documents: &Documents, seed: u64) -> PathQuery {
        let documents = Documents {
            documents: 1_000,
            owners: 10,
            ..*documents
        };
        let aging = Aging::new(documents, 1, 0);
        shape.draw(&documents, 1, &mut Rng::new(seed), &aging, &[4, 7])
    }

    /// A draw is the same for the same seed and another for another, and
    /// has the path, the items and the limit that Drive gives the shape.
    #[test]
    fn each_shape_is_the_path_query_that_drive_makes() {
        let by_owner = Documents::reference();
        let by_time = Documents {
            index: Index::OwnerCreated,
            ..by_owner
        };
        for (shape, documents, depth, items, limit) in [
            (Shape::Document, by_owner, 5, 1, 1),
            (Shape::Absent, by_owner, 5, 1, 1),
            (Shape::Keys, by_owner, 5, 100, 100),
            (Shape::Range, by_owner, 5, 1, 100),
            (Shape::Owner, by_owner, 5, 1, 100),
            (Shape::Dated, by_time, 7, 1, 100),
        ] {
            let one = drawn(shape, &documents, 5);
            assert_eq!(one, drawn(shape, &documents, 5));
            assert_ne!(one, drawn(shape, &documents, 6));
            assert_eq!(one.path.len(), depth, "{shape:?}");
            assert_eq!(one.query.query.items.len(), items, "{shape:?}");
            assert_eq!(one.query.limit, Some(limit));
            assert!(one.query.query.left_to_right);
            let below = &one.query.query.default_subquery_branch;
            let conditional = one.query.query.conditional_subquery_branches.as_ref();
            if matches!(shape, Shape::Owner | Shape::Dated) {
                assert_eq!(below.subquery_path, Some(vec![vec![0]]));
                assert_eq!(below.subquery, Some(Box::new(Query::new_range_full())));
                let lacking = &conditional.unwrap()[&QueryItem::Key(Vec::new())];
                assert_eq!(lacking, below);
            } else {
                assert!(below.subquery_path.is_none() && conditional.is_none());
            }
            shape.check(documents.index).unwrap();
        }
    }

    #[test]
    fn a_shape_says_what_it_finds() {
        let finds = |results: usize| Shape::ALL.map(|shape| shape.finds(results));
        assert_eq!(finds(0), [false, true, false, true, false, false]);
        assert_eq!(finds(1), [true, false, false, true, false, false]);
        assert_eq!(finds(100), [false, false, true, true, true, true]);
        assert_eq!(finds(101), [false; 6]);
    }

    #[test]
    fn times_are_keys_in_the_order_of_creation() {
        let keys = [None, Some(0), Some(1), Some(999_999)].map(created_key);
        assert!(keys.is_sorted() && keys.iter().all(|key| key.len() == 8));
        assert_eq!(keys[1][0], 0x80);
    }
}
