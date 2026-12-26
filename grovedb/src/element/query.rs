//! Query
//! Implements functions in Element for querying
use grovedb_costs::{
    cost_return_on_error, cost_return_on_error_into_no_add, cost_return_on_error_no_add,
    CostResult, CostsExt, OperationCost,
};
use grovedb_element::Element;
use grovedb_merk::{
    element::{decode::ElementDecodeExtensions, get::ElementFetchFromStorageExtensions},
    error::MerkErrorExt,
    proofs::{query::query_item::QueryItem, Query},
    store::NodeStore,
};
use grovedb_path::SubtreePath;
use grovedb_storage::RawIterator;
use grovedb_version::{check_grovedb_v0, check_grovedb_v0_with_cost, version::GroveVersion};

use crate::{
    element::{
        path_query_push_args::PathQueryPushArgs, query_budget::QueryBudget,
        query_options::QueryOptions,
    },
    operations::proof::util::path_as_slices_hex_to_ascii,
    query_result_type::{
        Path, QueryResultElement, QueryResultElements, QueryResultType,
        QueryResultType::{
            QueryElementResultType, QueryKeyElementPairResultType,
            QueryPathKeyElementTrioResultType,
        },
    },
    Engine, Error, PathQuery, SizedQuery, TransactionArg,
};

/// Extension trait providing query operations on `Element`.
pub trait ElementQueryExtensions {
    /// Executes a query against a subtree and returns matching elements.
    fn get_query<'db, E: Engine>(
        storage: &'db E,
        merk_path: &[&[u8]],
        query: &Query,
        query_options: QueryOptions,
        result_type: QueryResultType,
        transaction: TransactionArg<'db, '_, E>,
        grove_version: &GroveVersion,
    ) -> CostResult<QueryResultElements, Error>;
    /// Executes a query and returns only the element values (no keys or paths).
    fn get_query_values<'db, E: Engine>(
        storage: &'db E,
        merk_path: &[&[u8]],
        query: &Query,
        query_options: QueryOptions,
        transaction: TransactionArg<'db, '_, E>,
        grove_version: &GroveVersion,
    ) -> CostResult<Vec<Element>, Error>;
    /// Executes a sized query using a custom element-processing function.
    fn get_query_apply_function<'db, E: Engine>(
        storage: &'db E,
        path: &[&[u8]],
        sized_query: &SizedQuery,
        query_options: QueryOptions,
        result_type: QueryResultType,
        transaction: TransactionArg<'db, '_, E>,
        add_element_function: fn(
            PathQueryPushArgs<'_, '_, '_, E>,
            &GroveVersion,
        ) -> CostResult<(), Error>,
        grove_version: &GroveVersion,
    ) -> CostResult<(QueryResultElements, u16), Error>;
    /// Executes a path query, resolving the path and running the sized query within it.
    fn get_path_query<'db, E: Engine>(
        storage: &'db E,
        path_query: &PathQuery,
        query_options: QueryOptions,
        result_type: QueryResultType,
        transaction: TransactionArg<'db, '_, E>,
        grove_version: &GroveVersion,
    ) -> CostResult<(QueryResultElements, u16), Error>;
    /// Returns a vector of elements, and the number of skipped elements
    fn get_sized_query<'db, E: Engine>(
        storage: &'db E,
        path: &[&[u8]],
        sized_query: &SizedQuery,
        query_options: QueryOptions,
        result_type: QueryResultType,
        transaction: TransactionArg<'db, '_, E>,
        grove_version: &GroveVersion,
    ) -> CostResult<(QueryResultElements, u16), Error>;
    /// Push arguments to path query
    fn path_query_push<E: Engine>(
        args: PathQueryPushArgs<'_, '_, '_, E>,
        grove_version: &GroveVersion,
    ) -> CostResult<(), Error>;

    /// Takes a sized query and a key and returns subquery key and subquery as
    /// tuple
    fn subquery_paths_and_value_for_sized_query(
        sized_query: &SizedQuery,
        key: &[u8],
    ) -> (Option<Path>, Option<Query>);
    /// `decrease_limit_on_range_with_no_sub_elements` should generally be set
    /// to true, as having it false could mean very expensive queries.
    /// The queries would be expensive because we could go through many
    /// trees where the sub elements have no matches, hence the limit would
    /// not decrease and hence we would continue on the increasingly
    /// expensive query.
    // TODO: refactor
    fn query_item<'db, E: Engine>(
        storage: &'db E,
        item: &QueryItem,
        results: &mut Vec<QueryResultElement>,
        path: &[&[u8]],
        sized_query: &SizedQuery,
        transaction: TransactionArg<'db, '_, E>,
        limit: &mut Option<u16>,
        offset: &mut Option<u16>,
        query_options: QueryOptions,
        result_type: QueryResultType,
        add_element_function: fn(
            PathQueryPushArgs<'_, '_, '_, E>,
            &GroveVersion,
        ) -> CostResult<(), Error>,
        grove_version: &GroveVersion,
    ) -> CostResult<(), Error>;
    /// Default push function that adds an element to the query results.
    fn basic_push<E: Engine>(
        args: PathQueryPushArgs<'_, '_, '_, E>,
        grove_version: &GroveVersion,
    ) -> Result<(), Error>;
}

impl ElementQueryExtensions for Element {
    /// Returns a vector of result elements based on given query
    fn get_query<'db, E: Engine>(
        storage: &'db E,
        merk_path: &[&[u8]],
        query: &Query,
        query_options: QueryOptions,
        result_type: QueryResultType,
        transaction: TransactionArg<'db, '_, E>,
        grove_version: &GroveVersion,
    ) -> CostResult<QueryResultElements, Error> {
        check_grovedb_v0_with_cost!(
            "insert_subtree_into_batch_operations",
            grove_version.grovedb_versions.element.get_query
        );

        let sized_query = SizedQuery::new(query.clone(), None, None);
        Element::get_sized_query(
            storage,
            merk_path,
            &sized_query,
            query_options,
            result_type,
            transaction,
            grove_version,
        )
        .map_ok(|(elements, _)| elements)
    }

    /// Get values of result elements coming from given query
    fn get_query_values<'db, E: Engine>(
        storage: &'db E,
        merk_path: &[&[u8]],
        query: &Query,
        query_options: QueryOptions,
        transaction: TransactionArg<'db, '_, E>,
        grove_version: &GroveVersion,
    ) -> CostResult<Vec<Element>, Error> {
        check_grovedb_v0_with_cost!(
            "get_query_values",
            grove_version.grovedb_versions.element.get_query_values
        );

        Element::get_query(
            storage,
            merk_path,
            query,
            QueryOptions {
                include_parent_tree_on_subquery: false,
                ..query_options
            },
            QueryElementResultType,
            transaction,
            grove_version,
        )
        .flat_map_ok(|result_items| {
            let elements: Vec<Element> = result_items
                .elements
                .into_iter()
                .filter_map(|result_item| match result_item {
                    QueryResultElement::ElementResultItem(element) => Some(element),
                    QueryResultElement::KeyElementPairResultItem(_) => None,
                    QueryResultElement::PathKeyElementTrioResultItem(_) => None,
                })
                .collect();
            Ok(elements).wrap_with_cost(OperationCost::default())
        })
    }

    /// Returns a vector of result elements and the number of skipped items
    /// based on given query
    fn get_query_apply_function<'db, E: Engine>(
        storage: &'db E,
        path: &[&[u8]],
        sized_query: &SizedQuery,
        query_options: QueryOptions,
        result_type: QueryResultType,
        transaction: TransactionArg<'db, '_, E>,
        add_element_function: fn(
            PathQueryPushArgs<'_, '_, '_, E>,
            &GroveVersion,
        ) -> CostResult<(), Error>,
        grove_version: &GroveVersion,
    ) -> CostResult<(QueryResultElements, u16), Error> {
        check_grovedb_v0_with_cost!(
            "get_query_apply_function",
            grove_version
                .grovedb_versions
                .element
                .get_query_apply_function
        );

        let tx = crate::util::TxRef::for_read(storage, transaction);
        let transaction = Some(tx.as_ref());

        // Whole-query preflight: the per-frame checks inside the walk
        // only see nodes the walk reaches, so a per-instance limit in
        // an unmatched conditional branch would slip past them —
        // validate everything once at this public boundary.
        if let Err(e) = crate::query::reject_unserved_instance_limits_in_query(
            &sized_query.query,
            grove_version,
        ) {
            return Err(e).wrap_with_cost(OperationCost::default());
        }
        let mut cost = OperationCost::default();
        cost_return_on_error!(
            &mut cost,
            preflight_v5_trusted_read(
                storage,
                path,
                sized_query,
                sized_query.offset,
                query_options,
                transaction,
                grove_version
            )
        );

        get_query_apply_function_internal(
            storage,
            path,
            sized_query,
            None,
            query_options,
            result_type,
            transaction,
            add_element_function,
            grove_version,
        )
        .add_cost(cost)
        .map_ok(|(elements, skipped, _consumed, _rows)| (elements, skipped))
    }

    /// Returns a vector of elements excluding trees, and the number of skipped
    /// elements
    fn get_path_query<'db, E: Engine>(
        storage: &'db E,
        path_query: &PathQuery,
        query_options: QueryOptions,
        result_type: QueryResultType,
        transaction: TransactionArg<'db, '_, E>,
        grove_version: &GroveVersion,
    ) -> CostResult<(QueryResultElements, u16), Error> {
        check_grovedb_v0_with_cost!(
            "get_path_query",
            grove_version.grovedb_versions.element.get_path_query
        );

        let tx = crate::util::TxRef::for_read(storage, transaction);
        let transaction = Some(tx.as_ref());

        // Whole-query preflight — see `get_query_apply_function`.
        if let Err(e) = crate::query::reject_unserved_instance_limits_in_query(
            &path_query.query.query,
            grove_version,
        ) {
            return Err(e).wrap_with_cost(OperationCost::default());
        }
        let mut cost = OperationCost::default();
        let path: Vec<&[u8]> = path_query.path.iter().map(Vec::as_slice).collect();
        cost_return_on_error!(
            &mut cost,
            preflight_v5_trusted_read(
                storage,
                &path,
                &path_query.query,
                path_query.query.offset,
                query_options,
                transaction,
                grove_version
            )
        );

        get_path_query_internal(
            storage,
            path_query,
            None,
            query_options,
            result_type,
            transaction,
            grove_version,
        )
        .add_cost(cost)
        .map_ok(|(elements, skipped, _consumed, _rows)| (elements, skipped))
    }

    /// Returns a vector of elements, and the number of skipped elements
    fn get_sized_query<'db, E: Engine>(
        storage: &'db E,
        path: &[&[u8]],
        sized_query: &SizedQuery,
        query_options: QueryOptions,
        result_type: QueryResultType,
        transaction: TransactionArg<'db, '_, E>,
        grove_version: &GroveVersion,
    ) -> CostResult<(QueryResultElements, u16), Error> {
        check_grovedb_v0_with_cost!(
            "get_sized_query",
            grove_version.grovedb_versions.element.get_sized_query
        );

        Element::get_query_apply_function(
            storage,
            path,
            sized_query,
            query_options,
            result_type,
            transaction,
            Element::path_query_push,
            grove_version,
        )
    }

    /// Push arguments to path query
    ///
    /// Version dispatch — see the `path_query_push` module: v0 is the legacy
    /// limit/offset accounting frozen for `GROVE_V1`..`GROVE_V3`; v1
    /// (`GROVE_V4`+) no longer charges the outer limit for subqueries
    /// emptied by offset skips (issue #690), serves per-instance limits
    /// (`Query::limit`) and reconciles descents by total consumed budget
    /// instead of returned rows.
    fn path_query_push<E: Engine>(
        args: PathQueryPushArgs<'_, '_, '_, E>,
        grove_version: &GroveVersion,
    ) -> CostResult<(), Error> {
        match grove_version.grovedb_versions.element.path_query_push {
            0 => crate::element::path_query_push::path_query_push_v0(args, grove_version),
            1 => crate::element::path_query_push::path_query_push_v1(args, grove_version),
            2 => crate::element::path_query_push::path_query_push_v2(args, grove_version),
            version => Err(Error::VersionError(
                grovedb_version::error::GroveVersionError::UnknownVersionMismatch {
                    method: "path_query_push".to_string(),
                    known_versions: vec![0, 1, 2],
                    received: version,
                },
            ))
            .wrap_with_cost(OperationCost::default()),
        }
    }

    /// Takes a sized query and a key and returns subquery key and subquery as
    /// tuple
    fn subquery_paths_and_value_for_sized_query(
        sized_query: &SizedQuery,
        key: &[u8],
    ) -> (Option<Path>, Option<Query>) {
        if let Some(conditional_subquery_branches) =
            &sized_query.query.conditional_subquery_branches
        {
            for (query_item, subquery_branch) in conditional_subquery_branches {
                if query_item.contains(key) {
                    let subquery_path = subquery_branch.subquery_path.clone();
                    let subquery = subquery_branch
                        .subquery
                        .as_ref()
                        .map(|query| *query.clone());
                    return (subquery_path, subquery);
                }
            }
        }
        let subquery_path = sized_query
            .query
            .default_subquery_branch
            .subquery_path
            .clone();
        let subquery = sized_query
            .query
            .default_subquery_branch
            .subquery
            .as_ref()
            .map(|query| *query.clone());
        (subquery_path, subquery)
    }

    /// `decrease_limit_on_range_with_no_sub_elements` should generally be set
    /// to true, as having it false could mean very expensive queries.
    /// The queries would be expensive because we could go through many
    /// trees where the sub elements have no matches, hence the limit would
    /// not decrease and hence we would continue on the increasingly
    /// expensive query.
    fn query_item<'db, E: Engine>(
        storage: &'db E,
        item: &QueryItem,
        results: &mut Vec<QueryResultElement>,
        path: &[&[u8]],
        sized_query: &SizedQuery,
        transaction: TransactionArg<'db, '_, E>,
        limit: &mut Option<u16>,
        offset: &mut Option<u16>,
        query_options: QueryOptions,
        result_type: QueryResultType,
        add_element_function: fn(
            PathQueryPushArgs<'_, '_, '_, E>,
            &GroveVersion,
        ) -> CostResult<(), Error>,
        grove_version: &GroveVersion,
    ) -> CostResult<(), Error> {
        check_grovedb_v0_with_cost!(
            "query_item",
            grove_version.grovedb_versions.element.query_item
        );

        let tx = crate::util::TxRef::for_read(storage, transaction);
        let transaction = Some(tx.as_ref());

        // Whole-query preflight, exactly like the other public Element
        // wrappers: a per-instance limit hiding in an unmatched
        // conditional branch would otherwise make acceptance depend on
        // database contents (rejected only once stored data makes the
        // branch match during descent).
        if let Err(e) = crate::query::reject_unserved_instance_limits_in_query(
            &sized_query.query,
            grove_version,
        ) {
            return Err(e).wrap_with_cost(OperationCost::default());
        }
        // Additionally, this legacy signature threads only the global
        // limit/offset pair, and a per-instance budget cannot ride it:
        // the budget is per node *instance*, while this entry point is
        // called once per item — re-seeding a fresh cap per item would
        // silently change what the cap means. The engine's own walk
        // seeds the instance budget in
        // `get_query_apply_function_internal`; a direct caller whose
        // queried node carries its own cap fails closed here instead of
        // having the cap ignored. (Caps on subqueries BELOW this node
        // are served through the descent.)
        if sized_query.query.offset.is_some() {
            return Err(Error::NotSupported(
                "query_item cannot serve a node-local offset".to_string(),
            ))
            .wrap_with_cost(OperationCost::default());
        }
        if sized_query.query.limit.is_some() {
            return Err(Error::NotSupported(
                "ElementQueryExtensions::query_item does not serve a per-instance limit \
                 (Query::limit) on the queried node itself — use get_query_apply_function or \
                 get_path_query"
                    .to_string(),
            ))
            .wrap_with_cost(OperationCost::default());
        }

        if offset.is_some() && sized_query.query.has_instance_offset_anywhere() {
            return Err(Error::InvalidQuery(
                "global and local offsets cannot be combined",
            ))
            .wrap_with_cost(OperationCost::default());
        }
        // The other public entries' preflight, with this entry's own offset.
        let mut cost = OperationCost::default();
        cost_return_on_error!(
            &mut cost,
            preflight_v5_trusted_read(
                storage,
                path,
                sized_query,
                *offset,
                query_options,
                transaction,
                grove_version
            )
        );

        let mut budget = QueryBudget::new(*limit, None, *offset);
        let result = query_item_internal(
            storage,
            item,
            results,
            path,
            sized_query,
            transaction,
            &mut budget,
            query_options,
            result_type,
            add_element_function,
            grove_version,
        )
        .add_cost(cost);
        *limit = budget.global;
        *offset = budget.offset;
        result
    }
    fn basic_push<E: Engine>(
        args: PathQueryPushArgs<'_, '_, '_, E>,
        grove_version: &GroveVersion,
    ) -> Result<(), Error> {
        check_grovedb_v0!(
            "basic_push",
            grove_version.grovedb_versions.element.basic_push
        );

        // println!("basic_push {}", args);
        let PathQueryPushArgs {
            path,
            key,
            element,
            result_type,
            results,
            budget,
            ..
        } = args;

        let element = element.convert_if_reference_to_absolute_reference(path, key)?;
        // Public results never carry referrer lists — they are internal
        // bookkeeping (raw queries return backward-references elements
        // unresolved, but still stripped).
        let element = element.stripped_of_backward_references();

        if budget.offset.unwrap_or(0) == 0 {
            match result_type {
                QueryElementResultType => {
                    results.push(QueryResultElement::ElementResultItem(element));
                }
                QueryKeyElementPairResultType => {
                    let key = key.ok_or(Error::CorruptedPath(
                        "basic push must have a key".to_string(),
                    ))?;
                    results.push(QueryResultElement::KeyElementPairResultItem((
                        Vec::from(key),
                        element,
                    )));
                }
                QueryPathKeyElementTrioResultType => {
                    let key = key.ok_or(Error::CorruptedPath(
                        "basic push must have a key".to_string(),
                    ))?;
                    let path = path.iter().map(|a| a.to_vec()).collect();
                    results.push(QueryResultElement::PathKeyElementTrioResultItem((
                        path,
                        Vec::from(key),
                        element,
                    )));
                }
            }
            budget.charge_row();
        } else if let Some(offset) = budget.offset.as_mut() {
            *offset = offset.saturating_sub(1);
        }
        Ok(())
    }
}

/// The body of [`ElementQueryExtensions::query_item`], threading the
/// frame's [`QueryBudget`] instead of bare limit/offset counters.
#[allow(clippy::too_many_arguments)]
pub(crate) fn query_item_internal<'db, E: Engine>(
    storage: &'db E,
    item: &QueryItem,
    results: &mut Vec<QueryResultElement>,
    path: &[&[u8]],
    sized_query: &SizedQuery,
    transaction: TransactionArg<'db, '_, E>,
    budget: &mut QueryBudget,
    query_options: QueryOptions,
    result_type: QueryResultType,
    add_element_function: fn(
        PathQueryPushArgs<'_, '_, '_, E>,
        &GroveVersion,
    ) -> CostResult<(), Error>,
    grove_version: &GroveVersion,
) -> CostResult<(), Error> {
    use crate::util::{compat, validate_path_segment_lengths, TxRef};

    // Subordinate slot check — see `get_query_apply_function_internal`.
    check_grovedb_v0_with_cost!(
        "query_item",
        grove_version.grovedb_versions.element.query_item
    );

    let mut cost = OperationCost::default();
    let tx = TxRef::for_read(storage, transaction);
    let transaction = Some(tx.as_ref());

    let subtree_path: SubtreePath<_> = path.into();

    if !item.is_range() {
        // this is a query on a key
        if let QueryItem::Key(key) = item {
            let subtree_res =
                compat::merk_optional_tx(storage, subtree_path, tx.as_ref(), None, grove_version);

            if subtree_res.value().is_err()
                && !matches!(subtree_res.value(), Err(Error::PathParentLayerNotFound(..)))
            {
                // simulating old macro's behavior by letting this particular kind of error to
                // pass and to short circuit with the rest
                return subtree_res.map_ok(|_| ());
            }

            let element_res = subtree_res
                .flat_map_ok(|subtree| {
                    Element::get(&subtree, key, query_options.allow_cache, grove_version)
                        .add_context(format!("path is {}", path_as_slices_hex_to_ascii(path)))
                        .map_err(|e| e.into())
                })
                .unwrap_add_cost(&mut cost);

            match element_res {
                Ok(element) => {
                    let (subquery_path, subquery) =
                        Element::subquery_paths_and_value_for_sized_query(sized_query, key);
                    match add_element_function(
                        PathQueryPushArgs {
                            storage,
                            transaction,
                            key: Some(key.as_slice()),
                            element,
                            path,
                            subquery_path,
                            subquery,
                            left_to_right: sized_query.query.left_to_right,
                            add_parent_tree_on_subquery: sized_query
                                .query
                                .add_parent_tree_on_subquery,
                            query_options,
                            result_type,
                            results,
                            budget,
                        },
                        grove_version,
                    )
                    .unwrap_add_cost(&mut cost)
                    {
                        Ok(_) => Ok(()),
                        Err(e) => {
                            if !query_options.error_if_intermediate_path_tree_not_present {
                                match e {
                                    Error::PathParentLayerNotFound(_) => Ok(()),
                                    _ => Err(e),
                                }
                            } else {
                                Err(e)
                            }
                        }
                    }
                }
                Err(Error::PathKeyNotFound(_)) => Ok(()),
                Err(e) => {
                    if !query_options.error_if_intermediate_path_tree_not_present {
                        match e {
                            Error::PathParentLayerNotFound(_) => Ok(()),
                            _ => Err(e),
                        }
                    } else {
                        Err(e)
                    }
                }
            }
        } else {
            Err(Error::InternalError(
                "QueryItem must be a Key if not a range".to_string(),
            ))
        }
    } else {
        // this is a query on a range
        cost_return_on_error_no_add!(cost, validate_path_segment_lengths(&subtree_path));
        let ctx = storage
            .subtree(subtree_path, None, tx.as_ref())
            .unwrap_add_cost(&mut cost);

        let mut iter = NodeStore::cursor(&ctx);

        item.seek_for_iter(&mut iter, sized_query.query.left_to_right)
            .unwrap_add_cost(&mut cost);

        while item
            .iter_is_valid_for_type(
                &iter,
                budget.effective_limit(),
                None,
                sized_query.query.left_to_right,
            )
            .unwrap_add_cost(&mut cost)
        {
            let value_bytes = iter
                .value()
                .unwrap_add_cost(&mut cost)
                .ok_or_else(|| crate::element::elements_iterator::no_value_under_cursor(&iter));
            let element = cost_return_on_error_into_no_add!(
                cost,
                Element::raw_decode(
                    cost_return_on_error_no_add!(cost, value_bytes),
                    grove_version
                )
            );
            let key = iter
                .key()
                .unwrap_add_cost(&mut cost)
                .ok_or(Error::CorruptedData(
                    "expected iterator key but got None".to_string(),
                ));
            let key = cost_return_on_error_no_add!(cost, key);
            let (subquery_path, subquery) =
                Element::subquery_paths_and_value_for_sized_query(sized_query, key);
            let result_with_cost = add_element_function(
                PathQueryPushArgs {
                    storage,
                    transaction,
                    key: Some(key),
                    element,
                    path,
                    subquery_path,
                    subquery,
                    left_to_right: sized_query.query.left_to_right,
                    add_parent_tree_on_subquery: sized_query.query.add_parent_tree_on_subquery,
                    query_options,
                    result_type,
                    results,
                    budget,
                },
                grove_version,
            );
            let result = result_with_cost.unwrap_add_cost(&mut cost);
            match result {
                Ok(x) => x,
                Err(e) => {
                    if !query_options.error_if_intermediate_path_tree_not_present {
                        match e {
                            Error::PathKeyNotFound(_) | Error::PathParentLayerNotFound(_) => (),
                            _ => return Err(e).wrap_with_cost(cost),
                        }
                    } else {
                        return Err(e).wrap_with_cost(cost);
                    }
                }
            }
            if sized_query.query.left_to_right {
                iter.next().unwrap_add_cost(&mut cost);
            } else {
                iter.prev().unwrap_add_cost(&mut cost);
            }
            cost.seek_count += 1;
        }
        // The range has ended. It is at its last record only if the cursor
        // says so: a move that the storage did not make ends it as well.
        iter.status().map_err(Error::StorageError)
    }
    .wrap_with_cost(cost)
}

/// The body of [`ElementQueryExtensions::get_query_apply_function`] —
/// one frame of the trusted query walk.
///
/// `inherited_instance_limit` is the enclosing frame's remaining
/// per-instance budget (`None` at the root and everywhere on queries
/// without per-instance limits); it is `min`-combined with this query
/// node's own `Query::limit` to seed the frame's instance budget.
/// Returns `(elements, skipped, consumed)` where `consumed` is
/// everything this frame's subtree charged against the global budget —
/// result rows plus empty-subtree charges — which the v1
/// `path_query_push` engine uses to reconcile the parent frame.
#[allow(clippy::too_many_arguments)]
pub(crate) fn get_query_apply_function_internal<'db, E: Engine>(
    storage: &'db E,
    path: &[&[u8]],
    sized_query: &SizedQuery,
    inherited_instance_limit: Option<u16>,
    query_options: QueryOptions,
    result_type: QueryResultType,
    transaction: TransactionArg<'db, '_, E>,
    add_element_function: fn(
        PathQueryPushArgs<'_, '_, '_, E>,
        &GroveVersion,
    ) -> CostResult<(), Error>,
    grove_version: &GroveVersion,
) -> CostResult<(QueryResultElements, u16, u16, u16), Error> {
    let tx = crate::util::TxRef::for_read(storage, transaction);
    let transaction = Some(tx.as_ref());

    // The subordinate method-version slot holds for the internal body
    // exactly as it did when the public wrapper was the only entry —
    // the engines recurse through here directly, and a future/replay
    // version table bumping the slot must not silently run today's
    // semantics.
    check_grovedb_v0_with_cost!(
        "get_query_apply_function",
        grove_version
            .grovedb_versions
            .element
            .get_query_apply_function
    );

    let mut cost = OperationCost::default();

    // Per-instance limits are serving-gated: grove versions whose
    // engines don't account for them must fail closed rather than run
    // the query with its caps silently ignored. This is the O(1)
    // per-frame mirror of `reject_unserved_instance_limits_in_query`
    // (which public entry points run recursively, once, up front):
    // exact capability-slot validation, engine coherence, and the
    // zero-cap rejection, scoped to this node's own `limit`.
    if let Some(instance_limit) = sized_query.query.limit {
        match grove_version
            .grovedb_versions
            .path_query_methods
            .per_instance_query_limits
        {
            0 => {
                return Err(Error::NotSupported(
                    "per-instance query limits (Query::limit) require a grove version that \
                     serves them"
                        .to_string(),
                ))
                .wrap_with_cost(cost);
            }
            1 => {
                // Exact-match the engine selector — see
                // `reject_unserved_instance_limits_in_query`.
                match grove_version.grovedb_versions.element.path_query_push {
                    0 => {
                        return Err(Error::CorruptedCodeExecution(
                            "grove version table serves per-instance limits but selects the v0 \
                             path_query_push engine, which cannot account for them",
                        ))
                        .wrap_with_cost(cost);
                    }
                    1 | 2 => {}
                    version => {
                        return Err(Error::VersionError(
                            grovedb_version::error::GroveVersionError::UnknownVersionMismatch {
                                method: "path_query_push".to_string(),
                                known_versions: vec![0, 1, 2],
                                received: version,
                            },
                        ))
                        .wrap_with_cost(cost);
                    }
                }
                if instance_limit == 0 {
                    return Err(Error::InvalidQuery(
                        "Query::limit must be at least 1 when set",
                    ))
                    .wrap_with_cost(cost);
                }
            }
            version => {
                return Err(Error::VersionError(
                    grovedb_version::error::GroveVersionError::UnknownVersionMismatch {
                        method: "per_instance_query_limits".to_string(),
                        known_versions: vec![0, 1],
                        received: version,
                    },
                ))
                .wrap_with_cost(cost);
            }
        }
    }

    let mut results = Vec::new();

    if sized_query.offset.is_some() && sized_query.query.has_instance_offset_anywhere() {
        return Err(Error::InvalidQuery(
            "global and local offsets cannot be combined",
        ))
        .wrap_with_cost(cost);
    }
    let original_offset = sized_query.offset;
    let mut budget = QueryBudget::new(
        sized_query.limit,
        QueryBudget::min_caps(inherited_instance_limit, sized_query.query.limit),
        original_offset,
    );

    if let Some(offset) = sized_query.query.offset {
        return super::local_offset_read::read_local_count_page(
            storage,
            path,
            sized_query,
            offset,
            &mut budget,
            query_options,
            result_type,
            transaction,
            add_element_function,
            grove_version,
        )
        .add_cost(cost);
    }

    if sized_query.query.left_to_right {
        for item in sized_query.query.iter() {
            cost_return_on_error!(
                &mut cost,
                query_item_internal(
                    storage,
                    item,
                    &mut results,
                    path,
                    sized_query,
                    transaction,
                    &mut budget,
                    query_options,
                    result_type,
                    add_element_function,
                    grove_version,
                )
            );
            if budget.is_exhausted() {
                break;
            }
        }
    } else {
        for item in sized_query.query.rev_iter() {
            cost_return_on_error!(
                &mut cost,
                query_item_internal(
                    storage,
                    item,
                    &mut results,
                    path,
                    sized_query,
                    transaction,
                    &mut budget,
                    query_options,
                    result_type,
                    add_element_function,
                    grove_version,
                )
            );
            if budget.is_exhausted() {
                break;
            }
        }
    }

    let skipped = if let Some(original_offset_unwrapped) = original_offset {
        original_offset_unwrapped - budget.offset.unwrap()
    } else {
        0
    };
    Ok((
        QueryResultElements::from_elements(results),
        skipped,
        budget.consumed,
        budget.rows,
    ))
    .wrap_with_cost(cost)
}

/// The body of [`ElementQueryExtensions::get_path_query`], carrying the
/// per-instance budget chain — see
/// [`get_query_apply_function_internal`].
/// Checks a trusted read's whole query once, at a public entry:
/// - a V5 raw read echoes parent trees without charging rows, so a global
///   offset, which skips rows, would repeat or orphan the echoes it passes
///   over: the two are refused together (proofs refuse a global offset with
///   any subquery);
/// - a local offset anywhere requires Merk trees along the query's own path,
///   as the prover requires (a missing component reads as empty).
fn preflight_v5_trusted_read<'db, E: Engine>(
    storage: &'db E,
    path: &[&[u8]],
    sized_query: &SizedQuery,
    global_offset: Option<u16>,
    query_options: QueryOptions,
    transaction: TransactionArg<'db, '_, E>,
    grove_version: &GroveVersion,
) -> CostResult<(), Error> {
    use crate::util::TxRef;

    let mut cost = OperationCost::default();
    if global_offset.is_some_and(|offset| offset > 0)
        && query_options.allow_get_raw
        && query_options.include_parent_tree_on_subquery
        && grove_version.grovedb_versions.element.path_query_push >= 2
        && crate::query::local_offset::has_parent_echo(&sized_query.query)
    {
        return Err(Error::InvalidQuery(
            "parent tree echoes cannot be combined with a global offset",
        ))
        .wrap_with_cost(cost);
    }
    if sized_query.query.has_instance_offset_anywhere() && !path.is_empty() {
        let tx = TxRef::for_read(storage, transaction);
        cost_return_on_error!(
            &mut cost,
            super::local_offset_read::refuse_non_merk_on_offset_path(
                storage,
                path,
                0,
                tx.as_ref(),
                grove_version
            )
        );
    }
    Ok(()).wrap_with_cost(cost)
}

pub(crate) fn get_path_query_internal<'db, E: Engine>(
    storage: &'db E,
    path_query: &PathQuery,
    inherited_instance_limit: Option<u16>,
    query_options: QueryOptions,
    result_type: QueryResultType,
    transaction: TransactionArg<'db, '_, E>,
    grove_version: &GroveVersion,
) -> CostResult<(QueryResultElements, u16, u16, u16), Error> {
    // Subordinate slot check — see `get_query_apply_function_internal`.
    check_grovedb_v0_with_cost!(
        "get_path_query",
        grove_version.grovedb_versions.element.get_path_query
    );

    let path_slices = path_query
        .path
        .iter()
        .map(|x| x.as_slice())
        .collect::<Vec<_>>();
    if let Some(transaction) = transaction
        && let Some(read) = storage.read_query(
            path_slices.as_slice(),
            &path_query.query,
            inherited_instance_limit,
            query_options,
            result_type,
            transaction,
            grove_version,
        )
    {
        return read;
    }
    get_query_apply_function_internal(
        storage,
        path_slices.as_slice(),
        &path_query.query,
        inherited_instance_limit,
        query_options,
        result_type,
        transaction,
        Element::path_query_push,
        grove_version,
    )
}

#[cfg(all(test, grovedb_test_engine))]
mod tests {
    use grovedb_element::Element;
    use grovedb_merk::proofs::Query;
    use grovedb_version::version::GroveVersion;

    use crate::{
        element::query::{ElementQueryExtensions, QueryOptions},
        query_result_type::{
            KeyElementPair, QueryResultElement, QueryResultElements,
            QueryResultType::{
                QueryElementResultType, QueryKeyElementPairResultType,
                QueryPathKeyElementTrioResultType,
            },
        },
        tests::{make_test_grovedb, TEST_LEAF},
        PathQuery, SizedQuery,
    };

    #[test]
    fn get_query_values_ignores_parent_echoes_under_v4_and_v5() {
        let v5 = GroveVersion::latest();
        for host in [Element::empty_tree(), Element::empty_provable_count_tree()] {
            let db = crate::tests::make_empty_grovedb();
            db.insert(
                &[] as &[&[u8]],
                b"docs",
                Element::empty_tree(),
                None,
                None,
                v5,
            )
            .unwrap()
            .unwrap();
            db.insert(&[b"docs".as_slice()], b"full", host, None, None, v5)
                .unwrap()
                .unwrap();
            db.insert(
                &[b"docs".as_slice(), b"full"],
                b"k0",
                Element::new_item(vec![0]),
                None,
                None,
                v5,
            )
            .unwrap()
            .unwrap();
            let mut query = Query::new_range_full();
            query.add_parent_tree_on_subquery = true;
            query.set_subquery(Query::new_range_full());
            for v in [&grovedb_version::version::v4::GROVE_V4, v5] {
                let values = Element::get_query_values(
                    &db.db,
                    &[b"docs".as_slice()],
                    &query,
                    QueryOptions::default(),
                    None,
                    v,
                )
                .unwrap()
                .unwrap();
                assert_eq!(values, vec![Element::new_item(vec![0])]);
                // Non-raw reads never echo parents, whatever the options say.
                let (rows, _) = Element::get_path_query(
                    &db.db,
                    &PathQuery::new_unsized(vec![b"docs".to_vec()], query.clone()),
                    QueryOptions::default(),
                    QueryElementResultType,
                    None,
                    v,
                )
                .unwrap()
                .unwrap();
                assert_eq!(rows.to_elements(), vec![Element::new_item(vec![0])]);
            }
        }
    }

    #[test]
    fn test_get_query() {
        let grove_version = GroveVersion::latest();
        let db = make_test_grovedb(grove_version);

        db.insert(
            [TEST_LEAF].as_ref(),
            b"d",
            Element::new_item(b"ayyd".to_vec()),
            None,
            None,
            grove_version,
        )
        .unwrap()
        .expect("cannot insert element");
        db.insert(
            [TEST_LEAF].as_ref(),
            b"c",
            Element::new_item(b"ayyc".to_vec()),
            None,
            None,
            grove_version,
        )
        .unwrap()
        .expect("cannot insert element");
        db.insert(
            [TEST_LEAF].as_ref(),
            b"a",
            Element::new_item(b"ayya".to_vec()),
            None,
            None,
            grove_version,
        )
        .unwrap()
        .expect("cannot insert element");
        db.insert(
            [TEST_LEAF].as_ref(),
            b"b",
            Element::new_item(b"ayyb".to_vec()),
            None,
            None,
            grove_version,
        )
        .unwrap()
        .expect("cannot insert element");

        // Test queries by key
        let mut query = Query::new();
        query.insert_key(b"c".to_vec());
        query.insert_key(b"a".to_vec());

        assert_eq!(
            Element::get_query_values(
                &db.db,
                &[TEST_LEAF],
                &query,
                QueryOptions::default(),
                None,
                grove_version
            )
            .unwrap()
            .expect("expected successful get_query"),
            vec![
                Element::new_item(b"ayya".to_vec()),
                Element::new_item(b"ayyc".to_vec())
            ]
        );

        // Test range query
        let mut query = Query::new();
        query.insert_range(b"b".to_vec()..b"d".to_vec());
        query.insert_range(b"a".to_vec()..b"c".to_vec());
        assert_eq!(
            Element::get_query_values(
                &db.db,
                &[TEST_LEAF],
                &query,
                QueryOptions::default(),
                None,
                grove_version
            )
            .unwrap()
            .expect("expected successful get_query"),
            vec![
                Element::new_item(b"ayya".to_vec()),
                Element::new_item(b"ayyb".to_vec()),
                Element::new_item(b"ayyc".to_vec())
            ]
        );

        // Test range inclusive query
        let mut query = Query::new();
        query.insert_range_inclusive(b"b".to_vec()..=b"d".to_vec());
        query.insert_range(b"b".to_vec()..b"c".to_vec());
        assert_eq!(
            Element::get_query_values(
                &db.db,
                &[TEST_LEAF],
                &query,
                QueryOptions::default(),
                None,
                grove_version
            )
            .unwrap()
            .expect("expected successful get_query"),
            vec![
                Element::new_item(b"ayyb".to_vec()),
                Element::new_item(b"ayyc".to_vec()),
                Element::new_item(b"ayyd".to_vec())
            ]
        );

        // Test overlaps
        let mut query = Query::new();
        query.insert_key(b"a".to_vec());
        query.insert_range(b"b".to_vec()..b"d".to_vec());
        query.insert_range(b"a".to_vec()..b"c".to_vec());
        assert_eq!(
            Element::get_query_values(
                &db.db,
                &[TEST_LEAF],
                &query,
                QueryOptions::default(),
                None,
                grove_version
            )
            .unwrap()
            .expect("expected successful get_query"),
            vec![
                Element::new_item(b"ayya".to_vec()),
                Element::new_item(b"ayyb".to_vec()),
                Element::new_item(b"ayyc".to_vec())
            ]
        );
    }

    #[test]
    fn test_get_query_with_path() {
        let grove_version = GroveVersion::latest();
        let db = make_test_grovedb(grove_version);

        db.insert(
            [TEST_LEAF].as_ref(),
            b"d",
            Element::new_item(b"ayyd".to_vec()),
            None,
            None,
            grove_version,
        )
        .unwrap()
        .expect("cannot insert element");
        db.insert(
            [TEST_LEAF].as_ref(),
            b"c",
            Element::new_item(b"ayyc".to_vec()),
            None,
            None,
            grove_version,
        )
        .unwrap()
        .expect("cannot insert element");
        db.insert(
            [TEST_LEAF].as_ref(),
            b"a",
            Element::new_item(b"ayya".to_vec()),
            None,
            None,
            grove_version,
        )
        .unwrap()
        .expect("cannot insert element");
        db.insert(
            [TEST_LEAF].as_ref(),
            b"b",
            Element::new_item(b"ayyb".to_vec()),
            None,
            None,
            grove_version,
        )
        .unwrap()
        .expect("cannot insert element");

        // Test queries by key
        let mut query = Query::new();
        query.insert_key(b"c".to_vec());
        query.insert_key(b"a".to_vec());
        assert_eq!(
            Element::get_query(
                &db.db,
                &[TEST_LEAF],
                &query,
                QueryOptions::default(),
                QueryPathKeyElementTrioResultType,
                None,
                grove_version
            )
            .unwrap()
            .expect("expected successful get_query")
            .to_path_key_elements(),
            vec![
                (
                    vec![TEST_LEAF.to_vec()],
                    b"a".to_vec(),
                    Element::new_item(b"ayya".to_vec())
                ),
                (
                    vec![TEST_LEAF.to_vec()],
                    b"c".to_vec(),
                    Element::new_item(b"ayyc".to_vec())
                )
            ]
        );
    }

    #[test]
    fn test_get_range_query() {
        let grove_version = GroveVersion::latest();
        let db = make_test_grovedb(grove_version);

        let storage = &db.db;
        // Through GroveDB, which tells the element of the tree its root: a
        // Merk written by hand under an element that names no root is no
        // state of a grove, and an engine that checks its store says so.
        db.insert(
            [TEST_LEAF].as_ref(),
            b"d",
            Element::new_item(b"ayyd".to_vec()),
            None,
            None,
            grove_version,
        )
        .unwrap()
        .expect("expected successful insertion");
        db.insert(
            [TEST_LEAF].as_ref(),
            b"c",
            Element::new_item(b"ayyc".to_vec()),
            None,
            None,
            grove_version,
        )
        .unwrap()
        .expect("expected successful insertion");
        db.insert(
            [TEST_LEAF].as_ref(),
            b"a",
            Element::new_item(b"ayya".to_vec()),
            None,
            None,
            grove_version,
        )
        .unwrap()
        .expect("expected successful insertion");
        db.insert(
            [TEST_LEAF].as_ref(),
            b"b",
            Element::new_item(b"ayyb".to_vec()),
            None,
            None,
            grove_version,
        )
        .unwrap()
        .expect("expected successful insertion");

        // Test range inclusive query
        let mut query = Query::new();
        query.insert_range(b"a".to_vec()..b"d".to_vec());

        let ascending_query = SizedQuery::new(query.clone(), None, None);
        let (elements, skipped) = Element::get_sized_query(
            storage,
            &[TEST_LEAF],
            &ascending_query,
            QueryOptions::default(),
            QueryKeyElementPairResultType,
            None,
            grove_version,
        )
        .unwrap()
        .expect("expected successful get_query");

        let elements: Vec<KeyElementPair> = elements
            .into_iterator()
            .filter_map(|result_item| match result_item {
                QueryResultElement::ElementResultItem(_element) => None,
                QueryResultElement::KeyElementPairResultItem(key_element_pair) => {
                    Some(key_element_pair)
                }
                QueryResultElement::PathKeyElementTrioResultItem(_) => None,
            })
            .collect();
        assert_eq!(
            elements,
            vec![
                (b"a".to_vec(), Element::new_item(b"ayya".to_vec())),
                (b"b".to_vec(), Element::new_item(b"ayyb".to_vec())),
                (b"c".to_vec(), Element::new_item(b"ayyc".to_vec())),
            ]
        );
        assert_eq!(skipped, 0);

        query.left_to_right = false;

        let backwards_query = SizedQuery::new(query.clone(), None, None);
        let (elements, skipped) = Element::get_sized_query(
            storage,
            &[TEST_LEAF],
            &backwards_query,
            QueryOptions::default(),
            QueryKeyElementPairResultType,
            None,
            grove_version,
        )
        .unwrap()
        .expect("expected successful get_query");

        let elements: Vec<KeyElementPair> = elements
            .into_iterator()
            .filter_map(|result_item| match result_item {
                QueryResultElement::ElementResultItem(_element) => None,
                QueryResultElement::KeyElementPairResultItem(key_element_pair) => {
                    Some(key_element_pair)
                }
                QueryResultElement::PathKeyElementTrioResultItem(_) => None,
            })
            .collect();
        assert_eq!(
            elements,
            vec![
                (b"c".to_vec(), Element::new_item(b"ayyc".to_vec())),
                (b"b".to_vec(), Element::new_item(b"ayyb".to_vec())),
                (b"a".to_vec(), Element::new_item(b"ayya".to_vec())),
            ]
        );
        assert_eq!(skipped, 0);
    }

    #[test]
    fn test_get_range_inclusive_query() {
        let grove_version = GroveVersion::latest();
        let db = make_test_grovedb(grove_version);

        let storage = &db.db;
        // Through GroveDB, which tells the element of the tree its root: a
        // Merk written by hand under an element that names no root is no
        // state of a grove, and an engine that checks its store says so.
        db.insert(
            [TEST_LEAF].as_ref(),
            b"d",
            Element::new_item(b"ayyd".to_vec()),
            None,
            None,
            grove_version,
        )
        .unwrap()
        .expect("expected successful insertion");
        db.insert(
            [TEST_LEAF].as_ref(),
            b"c",
            Element::new_item(b"ayyc".to_vec()),
            None,
            None,
            grove_version,
        )
        .unwrap()
        .expect("expected successful insertion");
        db.insert(
            [TEST_LEAF].as_ref(),
            b"a",
            Element::new_item(b"ayya".to_vec()),
            None,
            None,
            grove_version,
        )
        .unwrap()
        .expect("expected successful insertion");
        db.insert(
            [TEST_LEAF].as_ref(),
            b"b",
            Element::new_item(b"ayyb".to_vec()),
            None,
            None,
            grove_version,
        )
        .unwrap()
        .expect("expected successful insertion");

        // Test range inclusive query
        let mut query = Query::new_with_direction(true);
        query.insert_range_inclusive(b"a".to_vec()..=b"d".to_vec());

        let ascending_query = SizedQuery::new(query.clone(), None, None);
        fn check_elements_no_skipped(
            (elements, skipped): (QueryResultElements, u16),
            reverse: bool,
        ) {
            let mut expected = vec![
                (b"a".to_vec(), Element::new_item(b"ayya".to_vec())),
                (b"b".to_vec(), Element::new_item(b"ayyb".to_vec())),
                (b"c".to_vec(), Element::new_item(b"ayyc".to_vec())),
                (b"d".to_vec(), Element::new_item(b"ayyd".to_vec())),
            ];
            if reverse {
                expected.reverse();
            }
            assert_eq!(elements.to_key_elements(), expected);
            assert_eq!(skipped, 0);
        }

        check_elements_no_skipped(
            Element::get_sized_query(
                storage,
                &[TEST_LEAF],
                &ascending_query,
                QueryOptions::default(),
                QueryKeyElementPairResultType,
                None,
                grove_version,
            )
            .unwrap()
            .expect("expected successful get_query"),
            false,
        );

        query.left_to_right = false;

        let backwards_query = SizedQuery::new(query.clone(), None, None);
        check_elements_no_skipped(
            Element::get_sized_query(
                storage,
                &[TEST_LEAF],
                &backwards_query,
                QueryOptions::default(),
                QueryKeyElementPairResultType,
                None,
                grove_version,
            )
            .unwrap()
            .expect("expected successful get_query"),
            true,
        );

        // Test range inclusive query
        let mut query = Query::new_with_direction(false);
        query.insert_range_inclusive(b"b".to_vec()..=b"d".to_vec());
        query.insert_range(b"a".to_vec()..b"c".to_vec());

        let backwards_query = SizedQuery::new(query.clone(), None, None);
        check_elements_no_skipped(
            Element::get_sized_query(
                storage,
                &[TEST_LEAF],
                &backwards_query,
                QueryOptions::default(),
                QueryKeyElementPairResultType,
                None,
                grove_version,
            )
            .unwrap()
            .expect("expected successful get_query"),
            true,
        );
    }

    #[test]
    fn test_get_limit_query() {
        let grove_version = GroveVersion::latest();
        let db = make_test_grovedb(grove_version);

        db.insert(
            [TEST_LEAF].as_ref(),
            b"d",
            Element::new_item(b"ayyd".to_vec()),
            None,
            None,
            grove_version,
        )
        .unwrap()
        .expect("cannot insert element");
        db.insert(
            [TEST_LEAF].as_ref(),
            b"c",
            Element::new_item(b"ayyc".to_vec()),
            None,
            None,
            grove_version,
        )
        .unwrap()
        .expect("cannot insert element");
        db.insert(
            [TEST_LEAF].as_ref(),
            b"a",
            Element::new_item(b"ayya".to_vec()),
            None,
            None,
            grove_version,
        )
        .unwrap()
        .expect("cannot insert element");
        db.insert(
            [TEST_LEAF].as_ref(),
            b"b",
            Element::new_item(b"ayyb".to_vec()),
            None,
            None,
            grove_version,
        )
        .unwrap()
        .expect("cannot insert element");

        // Test queries by key
        let mut query = Query::new_with_direction(true);
        query.insert_key(b"c".to_vec());
        query.insert_key(b"a".to_vec());

        // since these are just keys a backwards query will keep same order
        let backwards_query = SizedQuery::new(query.clone(), None, None);
        let (elements, skipped) = Element::get_sized_query(
            &db.db,
            &[TEST_LEAF],
            &backwards_query,
            QueryOptions::default(),
            QueryKeyElementPairResultType,
            None,
            grove_version,
        )
        .unwrap()
        .expect("expected successful get_query");
        assert_eq!(
            elements.to_key_elements(),
            vec![
                (b"a".to_vec(), Element::new_item(b"ayya".to_vec())),
                (b"c".to_vec(), Element::new_item(b"ayyc".to_vec())),
            ]
        );
        assert_eq!(skipped, 0);

        // Test queries by key
        let mut query = Query::new_with_direction(false);
        query.insert_key(b"c".to_vec());
        query.insert_key(b"a".to_vec());

        // since these are just keys a backwards query will keep same order
        let backwards_query = SizedQuery::new(query.clone(), None, None);
        let (elements, skipped) = Element::get_sized_query(
            &db.db,
            &[TEST_LEAF],
            &backwards_query,
            QueryOptions::default(),
            QueryKeyElementPairResultType,
            None,
            grove_version,
        )
        .unwrap()
        .expect("expected successful get_query");
        assert_eq!(
            elements.to_key_elements(),
            vec![
                (b"c".to_vec(), Element::new_item(b"ayyc".to_vec())),
                (b"a".to_vec(), Element::new_item(b"ayya".to_vec())),
            ]
        );
        assert_eq!(skipped, 0);

        // The limit will mean we will only get back 1 item
        let limit_query = SizedQuery::new(query.clone(), Some(1), None);
        let (elements, skipped) = Element::get_sized_query(
            &db.db,
            &[TEST_LEAF],
            &limit_query,
            QueryOptions::default(),
            QueryKeyElementPairResultType,
            None,
            grove_version,
        )
        .unwrap()
        .expect("expected successful get_query");
        assert_eq!(
            elements.to_key_elements(),
            vec![(b"c".to_vec(), Element::new_item(b"ayyc".to_vec())),]
        );
        assert_eq!(skipped, 0);

        // Test range query
        let mut query = Query::new_with_direction(true);
        query.insert_range(b"b".to_vec()..b"d".to_vec());
        query.insert_range(b"a".to_vec()..b"c".to_vec());
        let limit_query = SizedQuery::new(query.clone(), Some(2), None);
        let (elements, skipped) = Element::get_sized_query(
            &db.db,
            &[TEST_LEAF],
            &limit_query,
            QueryOptions::default(),
            QueryKeyElementPairResultType,
            None,
            grove_version,
        )
        .unwrap()
        .expect("expected successful get_query");
        assert_eq!(
            elements.to_key_elements(),
            vec![
                (b"a".to_vec(), Element::new_item(b"ayya".to_vec())),
                (b"b".to_vec(), Element::new_item(b"ayyb".to_vec()))
            ]
        );
        assert_eq!(skipped, 0);

        let limit_offset_query = SizedQuery::new(query.clone(), Some(2), Some(1));
        let (elements, skipped) = Element::get_sized_query(
            &db.db,
            &[TEST_LEAF],
            &limit_offset_query,
            QueryOptions::default(),
            QueryKeyElementPairResultType,
            None,
            grove_version,
        )
        .unwrap()
        .expect("expected successful get_query");
        assert_eq!(
            elements.to_key_elements(),
            vec![
                (b"b".to_vec(), Element::new_item(b"ayyb".to_vec())),
                (b"c".to_vec(), Element::new_item(b"ayyc".to_vec()))
            ]
        );
        assert_eq!(skipped, 1);

        // Test range query
        let mut query = Query::new_with_direction(false);
        query.insert_range(b"b".to_vec()..b"d".to_vec());
        query.insert_range(b"a".to_vec()..b"c".to_vec());

        let limit_offset_backwards_query = SizedQuery::new(query.clone(), Some(2), Some(1));
        let (elements, skipped) = Element::get_sized_query(
            &db.db,
            &[TEST_LEAF],
            &limit_offset_backwards_query,
            QueryOptions::default(),
            QueryKeyElementPairResultType,
            None,
            grove_version,
        )
        .unwrap()
        .expect("expected successful get_query");
        assert_eq!(
            elements.to_key_elements(),
            vec![
                (b"b".to_vec(), Element::new_item(b"ayyb".to_vec())),
                (b"a".to_vec(), Element::new_item(b"ayya".to_vec()))
            ]
        );
        assert_eq!(skipped, 1);

        // Test range inclusive query
        let mut query = Query::new_with_direction(true);
        query.insert_range_inclusive(b"b".to_vec()..=b"d".to_vec());
        query.insert_range(b"b".to_vec()..b"c".to_vec());
        let limit_full_query = SizedQuery::new(query.clone(), Some(5), Some(0));
        let (elements, skipped) = Element::get_sized_query(
            &db.db,
            &[TEST_LEAF],
            &limit_full_query,
            QueryOptions::default(),
            QueryKeyElementPairResultType,
            None,
            grove_version,
        )
        .unwrap()
        .expect("expected successful get_query");
        assert_eq!(
            elements.to_key_elements(),
            vec![
                (b"b".to_vec(), Element::new_item(b"ayyb".to_vec())),
                (b"c".to_vec(), Element::new_item(b"ayyc".to_vec())),
                (b"d".to_vec(), Element::new_item(b"ayyd".to_vec())),
            ]
        );
        assert_eq!(skipped, 0);

        let mut query = Query::new_with_direction(false);
        query.insert_range_inclusive(b"b".to_vec()..=b"d".to_vec());
        query.insert_range(b"b".to_vec()..b"c".to_vec());

        let limit_offset_backwards_query = SizedQuery::new(query.clone(), Some(2), Some(1));
        let (elements, skipped) = Element::get_sized_query(
            &db.db,
            &[TEST_LEAF],
            &limit_offset_backwards_query,
            QueryOptions::default(),
            QueryKeyElementPairResultType,
            None,
            grove_version,
        )
        .unwrap()
        .expect("expected successful get_query");
        assert_eq!(
            elements.to_key_elements(),
            vec![
                (b"c".to_vec(), Element::new_item(b"ayyc".to_vec())),
                (b"b".to_vec(), Element::new_item(b"ayyb".to_vec())),
            ]
        );
        assert_eq!(skipped, 1);

        // Test overlaps
        let mut query = Query::new_with_direction(false);
        query.insert_key(b"a".to_vec());
        query.insert_range(b"b".to_vec()..b"d".to_vec());
        query.insert_range(b"b".to_vec()..b"c".to_vec());
        let limit_backwards_query = SizedQuery::new(query.clone(), Some(2), Some(1));
        let (elements, skipped) = Element::get_sized_query(
            &db.db,
            &[TEST_LEAF],
            &limit_backwards_query,
            QueryOptions::default(),
            QueryKeyElementPairResultType,
            None,
            grove_version,
        )
        .unwrap()
        .expect("expected successful get_query");
        assert_eq!(
            elements.to_key_elements(),
            vec![
                (b"b".to_vec(), Element::new_item(b"ayyb".to_vec())),
                (b"a".to_vec(), Element::new_item(b"ayya".to_vec())),
            ]
        );
        assert_eq!(skipped, 1);
    }
}
