//! The rules of a chain of references, through every way a read follows
//! one: `get`, `follow_reference`, and the five functions that follow the
//! reference of each row of a query (`query`, `query_item_value`,
//! `query_item_value_or_sum`, `query_sums`, `query_encoded_many`).
//!
//! Three chains: one that runs into a cycle away from its first path, one
//! that comes back to its first path, and one that uses the budget of hops
//! exactly, which a hop more takes past it. Each way must end each chain
//! the same way, and a function that follows the row of a query must be
//! charged what the query and the chain are charged by themselves.
//!
//! A cycle cannot be written on the latest grove version. The groves are
//! written on `GROVE_V3`, whose direct insert resolves a chain from its
//! target alone and so accepts the overwrite that closes a cycle, and they
//! are read on every grove version.

#[cfg(test)]
mod tests {
    use grovedb_costs::OperationCost;
    use grovedb_version::version::{v3::GROVE_V3, GroveVersion, GROVE_VERSIONS};

    use crate::{
        operations::get::MAX_REFERENCE_HOPS,
        query_result_type::QueryResultType,
        reference_path::ReferencePathType,
        tests::{make_test_grovedb, TempGroveDb, TEST_LEAF},
        Element, Error, PathQuery, Query, SizedQuery,
    };

    /// How a chain ends.
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    enum Ends {
        AtAnItem,
        InACycle,
        PastTheBudget,
    }

    fn ends<T>(answer: Result<T, Error>, way: &str) -> Ends {
        match answer {
            Ok(_) => Ends::AtAnItem,
            Err(Error::CyclicReference) => Ends::InACycle,
            Err(Error::ReferenceLimit) => Ends::PastTheBudget,
            Err(other) => panic!("{way}: {other:?}"),
        }
    }

    fn qualified(key: &[u8]) -> Vec<Vec<u8>> {
        vec![TEST_LEAF.to_vec(), key.to_vec()]
    }

    fn to(key: &[u8]) -> Element {
        Element::new_reference(ReferencePathType::AbsolutePathReference(qualified(key)))
    }

    fn put(db: &TempGroveDb, key: &[u8], element: Element) {
        db.insert([TEST_LEAF].as_ref(), key, element, None, None, &GROVE_V3)
            .unwrap()
            .expect("an element is put");
    }

    /// The row under `row`, a reference to `target`, read every way on the
    /// grove version `v`: each way ends the chain as `expected`, and each
    /// function that follows the row of a query is charged the query and
    /// the chain from `target`.
    #[allow(deprecated)]
    fn every_way(db: &TempGroveDb, row: &[u8], target: &[u8], expected: Ends, v: &GroveVersion) {
        let said = |way: &str| {
            format!(
                "{way} of the row {} to {}",
                String::from_utf8_lossy(row),
                String::from_utf8_lossy(target)
            )
        };
        let got = db.get([TEST_LEAF].as_ref(), row, None, v).unwrap();
        assert_eq!(ends(got, "get"), expected, "{}", said("get"));

        let target_path = qualified(target);
        let got = (db.follow_reference(target_path.as_slice().into(), true, None, v)).unwrap();
        assert_eq!(
            ends(got, "follow_reference"),
            expected,
            "{}",
            said("follow_reference")
        );

        let mut query = Query::new();
        query.insert_key(row.to_vec());
        let path_query =
            PathQuery::new(vec![TEST_LEAF.to_vec()], SizedQuery::new(query, None, None));
        let elements = QueryResultType::QueryElementResultType;
        let rows = db.query_raw(&path_query, true, true, true, elements, None, v);
        (rows.value).expect("the row is read");
        let chain =
            db.follow_reference_with_max_hop(target_path.as_slice().into(), None, true, None, v);
        assert_eq!(
            ends(chain.value, "the chain"),
            expected,
            "{}",
            said("the chain")
        );
        let charged: OperationCost = rows.cost + chain.cost;

        let got = db.query(&path_query, true, true, true, elements, None, v);
        assert_eq!(ends(got.value, "query"), expected, "{}", said("query"));
        assert_eq!(got.cost, charged, "{}", said("query"));

        let got = db.query_item_value(&path_query, true, true, true, None, v);
        assert_eq!(
            ends(got.value, "query_item_value"),
            expected,
            "{}",
            said("query_item_value")
        );
        assert_eq!(got.cost, charged, "{}", said("query_item_value"));

        let got = db.query_item_value_or_sum(&path_query, true, true, true, None, v);
        let way = "query_item_value_or_sum";
        assert_eq!(ends(got.value, way), expected, "{}", said(way));
        assert_eq!(got.cost, charged, "{}", said(way));

        // A chain that ends at an item is no sum: the function says so
        // once the chain has ended.
        let got = db.query_sums(&path_query, true, true, true, None, v);
        let sums = match got.value {
            Err(Error::InvalidQuery(_)) => Ok(()),
            other => other.map(|_| ()),
        };
        assert_eq!(ends(sums, "query_sums"), expected, "{}", said("query_sums"));
        assert_eq!(got.cost, charged, "{}", said("query_sums"));

        let got = db.query_encoded_many(&[&path_query], true, true, true, None, v);
        let way = "query_encoded_many";
        assert_eq!(ends(got.value, way), expected, "{}", said(way));
        assert_eq!(got.cost, charged, "{}", said(way));
    }

    /// `A` and `B` lead to one another, `X` leads to `A` and `W` to `X`,
    /// and `S` leads to itself. The chain of `W`'s row begins at `X` and
    /// meets `A` twice: a cycle away from its first path. The chains of
    /// the other rows come back to the path they began at.
    #[test]
    fn a_chain_that_runs_into_a_cycle_or_comes_back_to_its_first_path_ends_as_cyclic() {
        let db = make_test_grovedb(&GROVE_V3);
        put(&db, b"B", Element::new_item(b"b".to_vec()));
        put(&db, b"A", to(b"B"));
        put(&db, b"X", to(b"A"));
        put(&db, b"W", to(b"X"));
        put(&db, b"S", Element::new_item(b"s".to_vec()));
        for v in GROVE_VERSIONS {
            for (row, target) in [(b"W", b"X"), (b"X", b"A"), (b"A", b"B")] {
                every_way(&db, row, target, Ends::AtAnItem, v);
            }
        }
        // The overwrites that close the cycles.
        put(&db, b"B", to(b"A"));
        put(&db, b"S", to(b"S"));
        for v in GROVE_VERSIONS {
            let rows = [
                (b"W", b"X"),
                (b"X", b"A"),
                (b"A", b"B"),
                (b"B", b"A"),
                (b"S", b"S"),
            ];
            for (row, target) in rows {
                every_way(&db, row, target, Ends::InACycle, v);
            }
        }
    }

    /// A chain of as many references as the budget has hops, to an item:
    /// the row whose chain reads them all and the item after ends at the
    /// item. With the item replaced by one more reference the same row's
    /// chain is past the budget, and the row a hop nearer ends at the
    /// item, with the budget used exactly again.
    #[test]
    fn a_chain_ends_at_its_item_with_the_budget_used_exactly_and_not_a_hop_past_it() {
        let db = make_test_grovedb(&GROVE_V3);
        let key = |n: usize| format!("c{n:02}").into_bytes();
        put(&db, &key(0), Element::new_item(b"the end".to_vec()));
        for n in 1..=MAX_REFERENCE_HOPS {
            put(&db, &key(n), to(&key(n - 1)));
        }
        // The chain of the last row begins at the reference before it:
        // one read less than the budget for the references, and the item.
        let (last, before) = (key(MAX_REFERENCE_HOPS), key(MAX_REFERENCE_HOPS - 1));
        let nearer = key(MAX_REFERENCE_HOPS - 2);
        for v in GROVE_VERSIONS {
            every_way(&db, &last, &before, Ends::AtAnItem, v);
            every_way(&db, &before, &nearer, Ends::AtAnItem, v);
        }
        put(&db, b"z", Element::new_item(b"further".to_vec()));
        put(&db, &key(0), to(b"z"));
        for v in GROVE_VERSIONS {
            every_way(&db, &last, &before, Ends::PastTheBudget, v);
            every_way(&db, &before, &nearer, Ends::AtAnItem, v);
        }
    }
}
