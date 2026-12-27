#![cfg(any(feature = "minimal", feature = "verify"))]

use grovedb::{PathQuery, Query, QueryItem, SizedQuery};
use grovedb_query::{error::Error as QueryError, SubqueryBranch};
use grovedb_version::version::{v3::GROVE_V3, v4::GROVE_V4, GroveVersion};
use indexmap::IndexMap;

#[derive(Clone, Copy)]
struct Rng(u64);

impl Rng {
    fn next(&mut self, upper: u64) -> u64 {
        self.0 = self
            .0
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1);
        (self.0 >> 33) % upper
    }

    fn chance(&mut self, num: u64, den: u64) -> bool {
        self.next(den) < num
    }

    fn key(&mut self) -> Vec<u8> {
        let len = self.next(3) as usize;
        (0..len).map(|_| self.next(5) as u8).collect()
    }

    fn item(&mut self) -> QueryItem {
        let a = self.key();
        let b = self.key();
        let (lo, hi) = if self.chance(1, 10) || a <= b {
            (a, b)
        } else {
            (b, a)
        };
        match self.next(18) {
            0..=5 => QueryItem::Key(lo),
            6 => QueryItem::Range(lo..hi),
            7 => QueryItem::RangeInclusive(lo..=hi),
            8 => QueryItem::RangeFull(..),
            9 => QueryItem::RangeFrom(lo..),
            10 => QueryItem::RangeTo(..hi),
            11 => QueryItem::RangeToInclusive(..=hi),
            12 => QueryItem::RangeAfter(lo..),
            13 => QueryItem::RangeAfterTo(lo..hi),
            14 => QueryItem::RangeAfterToInclusive(lo..=hi),
            15 => QueryItem::AggregateCountOnRange(Box::new(QueryItem::Range(lo..hi))),
            16 => QueryItem::AggregateSumOnRange(Box::new(QueryItem::RangeInclusive(lo..=hi))),
            _ => QueryItem::AggregateCountAndSumOnRange(Box::new(QueryItem::RangeFrom(lo..))),
        }
    }

    fn branch(&mut self, depth: u8, allow_budgets: bool) -> SubqueryBranch {
        let subquery_path = match self.next(4) {
            0 => None,
            1 => Some(vec![]),
            2 => Some(vec![self.key()]),
            _ => Some(vec![self.key(), self.key()]),
        };
        let subquery = if self.chance(3, 4) {
            Some(Box::new(self.query(depth, allow_budgets)))
        } else {
            None
        };
        SubqueryBranch {
            subquery_path,
            subquery,
        }
    }

    fn query(&mut self, depth: u8, allow_budgets: bool) -> Query {
        let mut q = Query::new_with_direction(self.chance(3, 4));
        q.add_parent_tree_on_subquery = self.chance(1, 8);
        for _ in 0..self.next(5) {
            let item = self.item();
            if self.chance(1, 8) {
                q.items.push(item);
            } else {
                q.insert_item(item);
            }
        }
        if allow_budgets {
            if self.chance(1, 10) {
                q.limit = Some(self.next(4) as u16 + 1);
            }
            if self.chance(1, 12) {
                q.offset = Some(self.next(3) as u16);
            }
        }
        if depth > 0 {
            if self.chance(1, 3) {
                q.default_subquery_branch.subquery =
                    Some(Box::new(self.query(depth - 1, allow_budgets)));
            }
            if self.chance(1, 5) {
                let len = self.next(3) as usize;
                q.default_subquery_branch.subquery_path =
                    Some((0..len).map(|_| self.key()).collect());
            }
            let cond_count = self.next(3);
            if cond_count > 0 {
                let mut branches = IndexMap::new();
                for _ in 0..cond_count {
                    let ci = if !q.items.is_empty() && self.chance(3, 5) {
                        q.items[self.next(q.items.len() as u64) as usize].clone()
                    } else {
                        self.item()
                    };
                    branches.insert(ci, self.branch(depth - 1, allow_budgets));
                }
                q.conditional_subquery_branches = Some(branches);
            }
        }
        q
    }
}

fn general_contains(item: &QueryItem, key: &[u8]) -> bool {
    let (lower_bound, lower_bound_non_inclusive) = item.lower_bound();
    let (upper_bound, upper_bound_inclusive) = item.upper_bound();
    (item.lower_unbounded()
        || Some(key) > lower_bound
        || (Some(key) == lower_bound && !lower_bound_non_inclusive))
        && (item.upper_unbounded()
            || Some(key) < upper_bound
            || (Some(key) == upper_bound && upper_bound_inclusive))
}

fn reference_merge_conditional(
    existing: Option<IndexMap<QueryItem, SubqueryBranch>>,
    incoming_item: QueryItem,
    incoming_branch: SubqueryBranch,
) -> Result<IndexMap<QueryItem, SubqueryBranch>, String> {
    let mut merged = IndexMap::new();
    if let Some(existing) = existing {
        let mut pending = vec![incoming_item];
        for (original_item, original_branch) in existing {
            let mut next = vec![];
            let mut hit = false;
            for item in pending {
                let intersection = original_item.intersect(&item);
                if let Some(in_both) = intersection.in_both {
                    hit = true;
                    let combined = original_branch
                        .merge(&incoming_branch)
                        .map_err(|e| e.to_string())?;
                    merged.insert(in_both, combined);
                    if let Some(left) = intersection.ours_left {
                        merged.insert(left, original_branch.clone());
                    }
                    if let Some(right) = intersection.ours_right {
                        merged.insert(right, original_branch.clone());
                    }
                    if let Some(left) = intersection.theirs_left {
                        next.push(left);
                    }
                    if let Some(right) = intersection.theirs_right {
                        next.push(right);
                    }
                } else {
                    next.push(item);
                }
            }
            if !hit {
                merged.insert(original_item, original_branch.clone());
            }
            pending = next;
        }
        for item in pending {
            merged.insert(item, incoming_branch.clone());
        }
    } else {
        merged.insert(incoming_item, incoming_branch);
    }
    Ok(merged)
}

fn reference_merge_multiple(mut queries: Vec<Query>) -> Result<Query, QueryError> {
    for q in &queries {
        if q.has_read_mode_anywhere() {
            return Err(QueryError::NotSupported(
                "cannot merge queries carrying read modes (axis / sum-budget reads)".to_string(),
            ));
        }
        if q.has_instance_limit_anywhere() || q.has_instance_offset_anywhere() {
            return Err(QueryError::NotSupported(
                "cannot merge queries carrying per-instance limits or offsets \
                 (Query::limit / Query::offset)"
                    .to_string(),
            ));
        }
    }
    if queries.is_empty() {
        return Ok(Query::new());
    }
    let mut acc = queries.swap_remove(0);
    for q in queries {
        acc.merge_with(q)?;
    }
    Ok(acc)
}

#[test]
fn contains_matches_general_bounds_for_every_item_kind() {
    let probes: Vec<Vec<u8>> = vec![
        vec![],
        vec![0],
        vec![0, 0],
        vec![1],
        vec![1, 0],
        vec![2],
        vec![3],
        vec![4],
        vec![255],
    ];
    let items = vec![
        QueryItem::Key(vec![]),
        QueryItem::Key(vec![1]),
        QueryItem::Key(vec![1, 0]),
        QueryItem::Key(vec![3]),
        QueryItem::Range(vec![1]..vec![3]),
        QueryItem::Range(vec![2]..vec![2]),
        QueryItem::Range(vec![3]..vec![1]),
        QueryItem::RangeInclusive(vec![1]..=vec![3]),
        QueryItem::RangeInclusive(vec![2]..=vec![2]),
        QueryItem::RangeFull(..),
        QueryItem::RangeFrom(vec![2]..),
        QueryItem::RangeTo(..vec![2]),
        QueryItem::RangeToInclusive(..=vec![2]),
        QueryItem::RangeAfter(vec![1]..),
        QueryItem::RangeAfterTo(vec![1]..vec![3]),
        QueryItem::RangeAfterToInclusive(vec![1]..=vec![3]),
        QueryItem::AggregateCountOnRange(Box::new(QueryItem::Range(vec![1]..vec![3]))),
        QueryItem::AggregateSumOnRange(Box::new(QueryItem::RangeInclusive(vec![1]..=vec![3]))),
        QueryItem::AggregateCountAndSumOnRange(Box::new(QueryItem::RangeFrom(vec![2]..))),
    ];
    for item in &items {
        for probe in &probes {
            assert_eq!(
                item.contains(probe),
                general_contains(item, probe),
                "contains mismatch for {item:?} on {probe:?}"
            );
        }
    }
    let mut rng = Rng(0x1122_3344_5566_7788);
    for _ in 0..1_000 {
        let item = rng.item();
        let probe = rng.key();
        assert_eq!(item.contains(&probe), general_contains(&item, &probe));
    }
}

#[test]
fn query_merge_multiple_matches_reference_on_random_queries() {
    let mut rng = Rng(0xA1B2_C3D4_E5F6_0718);
    for round in 0..2_000 {
        let n = rng.next(6) as usize;
        let allow_budgets = rng.chance(1, 6);
        let queries: Vec<Query> = (0..n).map(|_| rng.query(2, allow_budgets)).collect();

        let actual = Query::merge_multiple(queries.clone());
        let expected = reference_merge_multiple(queries.clone());
        assert_eq!(
            format!("{actual:?}"),
            format!("{expected:?}"),
            "merge_multiple diverged at round {round}"
        );

        let actual_dir = Query::merge_multiple_directional(queries.clone());
        let expected_dir = if let Some(first) = queries.first() {
            if queries
                .iter()
                .any(|q| q.left_to_right != first.left_to_right)
            {
                Err(QueryError::NotSupported(
                    "cannot merge queries with conflicting directions (left_to_right differs)"
                        .to_string(),
                ))
            } else {
                expected
            }
        } else {
            expected
        };
        assert_eq!(
            format!("{actual_dir:?}"),
            format!("{expected_dir:?}"),
            "merge_multiple_directional diverged at round {round}"
        );
    }
}

#[test]
fn conditional_branch_merge_matches_reference_order_and_values() {
    let mut rng = Rng(0x55AA_33CC_77EE_9911);
    for round in 0..2_000 {
        let existing = if rng.chance(1, 5) {
            None
        } else {
            let mut map = IndexMap::new();
            for _ in 0..rng.next(6) {
                map.insert(rng.item(), rng.branch(1, false));
            }
            Some(map)
        };
        let item = rng.item();
        let branch = rng.branch(1, false);
        let actual = Query::merge_conditional_subquery_branches_with_new_at_query_item(
            existing.clone(),
            item.clone(),
            branch.clone(),
        )
        .map_err(|e| e.to_string());
        let expected = reference_merge_conditional(existing, item, branch);
        assert_eq!(
            format!("{actual:?}"),
            format!("{expected:?}"),
            "conditional branch merge diverged at round {round}"
        );
    }
}

#[test]
fn path_query_merge_v1_v2_exclusive_root_and_branch_invariants() {
    let gv_v1 = &GROVE_V4;
    let gv_v2 = GroveVersion::latest();

    // 1. Lone root-lander carrying a nested branch limit + unlimited sub-level branch on a disjoint key:
    //    must take the exclusive-graft path instead of calling merge_conditional_boxed_subquery (which
    //    rejects any receiver carrying an instance limit).
    let mut limited_leaf = Query::new_range_full();
    limited_leaf.limit = Some(2);
    let mut root_with_nested_limit = Query::new_single_key(b"a".to_vec());
    root_with_nested_limit.add_conditional_subquery(
        QueryItem::Key(b"a".to_vec()),
        None,
        Some(limited_leaf.clone()),
    );
    let pq_root_lim = PathQuery::new_unsized(vec![b"r".to_vec()], root_with_nested_limit.clone());
    let pq_free_disjoint =
        PathQuery::new_single_key(vec![b"r".to_vec(), b"b".to_vec()], b"x".to_vec());

    for gv in [gv_v1, gv_v2] {
        let merged = PathQuery::merge(vec![&pq_root_lim, &pq_free_disjoint], gv)
            .expect("exclusive graft onto root with nested limit must succeed");
        assert_eq!(merged.path, vec![b"r".to_vec()]);
        assert_eq!(
            merged.query.query.items,
            vec![QueryItem::Key(b"a".to_vec()), QueryItem::Key(b"b".to_vec())]
        );
        let branches = merged
            .query
            .query
            .conditional_subquery_branches
            .as_ref()
            .unwrap();
        assert_eq!(branches.len(), 2);
        assert_eq!(
            branches
                .get(&QueryItem::Key(b"a".to_vec()))
                .unwrap()
                .subquery
                .as_deref()
                .unwrap()
                .limit,
            Some(2)
        );
    }

    // 2. Lone root-lander with nested Query::offset (v2) + free sub-level branch:
    let mut offset_leaf = Query::new_range_full();
    offset_leaf.offset = Some(3);
    let mut root_with_nested_offset = Query::new_single_key(b"a".to_vec());
    root_with_nested_offset.add_conditional_subquery(
        QueryItem::Key(b"a".to_vec()),
        None,
        Some(offset_leaf),
    );
    let pq_root_off = PathQuery::new_unsized(vec![b"r".to_vec()], root_with_nested_offset);
    let merged_off = PathQuery::merge(vec![&pq_root_off, &pq_free_disjoint], gv_v2)
        .expect("v2 exclusive graft onto root with nested offset must succeed");
    assert_eq!(
        merged_off
            .query
            .query
            .conditional_subquery_branches
            .as_ref()
            .unwrap()
            .get(&QueryItem::Key(b"a".to_vec()))
            .unwrap()
            .subquery
            .as_deref()
            .unwrap()
            .offset,
        Some(3)
    );

    // 3. Lone root-lander with nested parent echo (v2) + free sub-level branch colliding on same key
    //    must refuse collision (cannot blend an echoing branch via free merge):
    let mut echoing_leaf = Query::new_single_key(b"x".to_vec());
    echoing_leaf.add_parent_tree_on_subquery = true;
    let mut root_with_nested_echo = Query::new_single_key(b"a".to_vec());
    root_with_nested_echo.add_conditional_subquery(
        QueryItem::Key(b"a".to_vec()),
        None,
        Some(echoing_leaf),
    );
    let pq_root_echo = PathQuery::new_unsized(vec![b"r".to_vec()], root_with_nested_echo);
    let pq_free_collide =
        PathQuery::new_single_key(vec![b"r".to_vec(), b"a".to_vec()], b"y".to_vec());
    let err = PathQuery::merge(vec![&pq_root_echo, &pq_free_collide], gv_v2)
        .expect_err("v2 must reject colliding free branch onto root with nested parent echo");
    assert!(
        err.to_string().contains("echoes"),
        "unexpected error: {err}"
    );

    // 4. Free sub-level branch + limited sub-level branch sharing prefix and diverging below:
    //    must succeed in either input order with identical merged structure.
    let pq_free_sub = PathQuery::new_single_key(
        vec![b"r".to_vec(), b"a".to_vec(), b"u".to_vec()],
        b"k1".to_vec(),
    );
    let pq_lim_sub = PathQuery::new_unsized(
        vec![b"r".to_vec(), b"a".to_vec(), b"v".to_vec()],
        limited_leaf,
    );
    for gv in [gv_v1, gv_v2] {
        let ab = PathQuery::merge(vec![&pq_free_sub, &pq_lim_sub], gv).unwrap();
        let ba = PathQuery::merge(vec![&pq_lim_sub, &pq_free_sub], gv).unwrap();
        assert_eq!(format!("{ab:?}"), format!("{ba:?}"));
    }

    // 5. Randomized PathQuery::merge across v0 (GROVE_V3), v1 (GROVE_V4), v2 (latest):
    //    checks both directions, nested limits/offsets/echoes, overlapping keys and ranges,
    //    and confirms v0 refuses all limits/offsets while v1/v2 remain deterministic.
    let mut rng = Rng(0xFACE_B00C_1234_5678);
    for _ in 0..400 {
        let n = rng.next(4) as usize + 2;
        let shared_dir = rng.chance(1, 2);
        let align_dir = rng.chance(4, 5);
        let pqs: Vec<PathQuery> = (0..n)
            .map(|_| {
                let path = (0..rng.next(4)).map(|_| vec![rng.next(3) as u8]).collect();
                let mut q = rng.query(2, true);
                if align_dir {
                    q.left_to_right = shared_dir;
                }
                let limit = rng.chance(1, 5).then(|| rng.next(4) as u16 + 1);
                let offset = rng.chance(1, 10).then(|| rng.next(2) as u16);
                PathQuery::new(path, SizedQuery::new(q, limit, offset))
            })
            .collect();
        let refs: Vec<&PathQuery> = pqs.iter().collect();
        let r0 = PathQuery::merge(refs.clone(), &GROVE_V3);
        let r1 = PathQuery::merge(refs.clone(), gv_v1);
        let r2 = PathQuery::merge(refs, gv_v2);

        if pqs
            .iter()
            .any(|p| p.query.limit.is_some() || p.query.offset.is_some() || p.has_instance_limits())
        {
            assert!(r0.is_err(), "v0 must refuse limits and offsets");
        }
        if align_dir
            && pqs.iter().all(|p| {
                p.query.limit.is_none()
                    && p.query.offset.is_none()
                    && !p.query.query.has_instance_limit_anywhere()
                    && !p.query.query.has_instance_offset_anywhere()
                    && !p.query.query.has_read_mode_anywhere()
            })
        {
            assert!(r0.is_ok(), "limit-free v0 merge must succeed");
            assert!(r1.is_ok(), "limit-free aligned v1 merge must succeed");
            if pqs
                .iter()
                .all(|p| !p.query.query.add_parent_tree_on_subquery)
            {
                // Free-only aligned queries without echoes must agree across v1 and v2.
                if let (Ok(m1), Ok(m2)) = (&r1, &r2) {
                    assert_eq!(format!("{m1:?}"), format!("{m2:?}"));
                }
            }
        }
    }
}
