//! The upper half of the reader for a path query with no proof: the
//! frame of each query, its budget and limits, the rows of a range, and
//! what each row puts into the result.
//!
//! It follows `get_query_apply_function_internal` and
//! `query_item_internal` of `grovedb/src/element/query.rs`, and the
//! versions of `Element::path_query_push` with `Element::basic_push`,
//! each of which a function here names. Where they open a Merk, read an
//! element and move a cursor, this asks the lower half and charges what
//! they are charged. What is pure in them is called as it is: the budget
//! of a query, the seek of a query item and its check of a key, the
//! subquery of a key.
//!
//! What it leaves to Merk's path, each by a rule: a query with an offset
//! of its own or a read mode, at any depth, and an aggregate over a range.

use std::collections::VecDeque;

use grovedb_costs::{CostContext, CostsExt, OperationCost};
use grovedb_element::reference_path::util::path_as_slices_hex_to_ascii;
use grovedb_merk::{
    cost_model::HANDLE_COST_MODEL as MODEL,
    proofs::{
        query::{Path, QueryItem},
        Query,
    },
    store::lignin::reader::{Line, Lower, Place as CursorPlace, Rule, Seek, Span},
    Error as MerkError,
};
use grovedb_storage::RawIterator;

use super::{
    hosts::{prefix_at, GroveNames},
    walk::{lens, Halt, Near, OpenFor, OpenMerk, Walk, Walked, FAILED, VERSION},
};
use crate::{
    element::{
        query::ElementQueryExtensions, query_budget::QueryBudget, query_options::QueryOptions,
    },
    query_result_type::{QueryResultElement, QueryResultType},
    Element, Error, SizedQuery,
};

/// A query with an offset of its own, at any depth
/// (`local_offset_read`).
pub(super) const LOCAL_OFFSET: Rule = Rule("a query with an offset of its own");
/// A query with a read mode, at any depth.
pub(super) const READ_MODE: Rule = Rule("a query with a read mode");
/// A query item that is an aggregate over a range.
pub(super) const AGGREGATE: Rule = Rule("an aggregate over a range");

/// The longest segment of a path (`crate::util::validate_path_segment_lengths`).
const MAX_SEGMENT_LEN: usize = 255;

/// How many rows a range reads in its first pass, and at most in a pass,
/// through a lower half whose reads are of one state. Through any other
/// a pass reads the one row that the cursor is moved to.
const FIRST_PASS: usize = 8;
const LONGEST_PASS: usize = 128;

/// What a query is asked with, down all its frames.
#[derive(Clone, Copy)]
pub(super) struct Asked {
    pub(super) options: QueryOptions,
    pub(super) result_type: QueryResultType,
}

/// What a frame answers: the rows, how many it skipped for the offset,
/// and how much of the budget it used, as rows and in all.
pub(super) type Answered = (Vec<QueryResultElement>, u16, u16, u16);

/// One record of a range, as a cursor over the nodes of a Merk shows it.
struct Row {
    key: Vec<u8>,
    /// The value of the node, or `None` for a record past the end of
    /// what the range reads, which is shown for its key alone.
    value: Option<Vec<u8>>,
    /// The length of Merk's record of the node, by which the read of its
    /// value is charged.
    record_len: usize,
}

/// The rows of one Merk for a range, as the cursor that `query_item` moves
/// over the nodes of the Merk's subtree.
///
/// It stands where a cursor of the store stands after the same moves
/// ([`CursorPlace`]): on a key of the Merk, or beside its keys, from where a
/// step goes by what the lower half says lies beside the Merk. Standing
/// on a key it holds the row under it. Where the reads of the lower half
/// are of one state it reads the rows after that one in passes; where
/// they are not, it reads each row at the move that comes to it, as the
/// cursor of Merk's path does. Either way the rows are read in one walk
/// of the Merk's keys, which is begun when the cursor is made.
///
/// A row is read whole, its key and its record together. The cursor of
/// Merk's path on this engine reads the key at the move and builds the
/// record at the first call for its value after the move. Where the
/// reads are not of one state, a write of the row between that move and
/// that call, through another handle of the same transaction, shows
/// there as a key from before the write with a record from after it,
/// and here as the row at the move. No read of GroveDB writes between
/// the two.
struct Rows<'p, L: Lower> {
    keys: L::Keys,
    /// The path of the subtree of the keys.
    path: &'p [&'p [u8]],
    place: CursorPlace,
    at: Option<Row>,
    /// The rows that were read after `at`, in the order `ascending`.
    ahead: VecDeque<Row>,
    ascending: bool,
    /// Whether the Merk may hold rows after those of `ahead`.
    more: bool,
    /// The order the range goes in, and the key at which it ends in that
    /// order where it has one: a pass in that order reads no value past
    /// it.
    travels_ascending: bool,
    end: Option<Vec<u8>>,
    /// How many rows the next pass reads at most, and whether a pass may
    /// read more than one.
    pass: usize,
    reads_ahead: bool,
    /// How many rows the query can still take from this range, where its
    /// budget bounds that, and one more: the row that the cursor is moved
    /// to when the last of them is taken. A pass reads no row past these.
    wanted: Option<usize>,
    /// Whether the row under the cursor was taken by the pass that read
    /// it ([`Take`]): it is in the result and charged, and what is left
    /// of it is the move from it. Its value is not kept.
    taken: bool,
    /// Why the cursor could not be moved, where it could not.
    halt: Option<Halt>,
}

impl<'p, L: Lower> Rows<'p, L> {
    fn new(
        keys: L::Keys,
        path: &'p [&'p [u8]],
        item: &QueryItem,
        ascending: bool,
        reads_ahead: bool,
    ) -> Self {
        let end = match ascending {
            true => item.upper_bound().0,
            false => item.lower_bound().0,
        };
        Self {
            keys,
            path,
            place: CursorPlace::default(),
            at: None,
            ahead: VecDeque::new(),
            ascending,
            more: false,
            travels_ascending: ascending,
            end: end.map(<[u8]>::to_vec),
            pass: match reads_ahead {
                true => FIRST_PASS,
                false => 1,
            },
            reads_ahead,
            wanted: None,
            taken: false,
            halt: None,
        }
    }

    fn stored_key_len(&self) -> Option<usize> {
        let at = self.at.as_ref()?;
        Some(MODEL.stored_key_len(at.key.len()))
    }

    /// `RawIterator::key` of the cursor, with its charge.
    fn key(&self) -> CostContext<Option<&[u8]>> {
        let key = self.at.as_ref().map(|at| at.key.as_slice());
        key.wrap_with_cost(MODEL.cursor_key(self.stored_key_len()))
    }

    /// `RawIterator::valid` of the cursor, with its charge.
    fn valid(&self) -> CostContext<bool> {
        (self.at.is_some()).wrap_with_cost(MODEL.cursor_key(self.stored_key_len()))
    }

    /// What `RawIterator::value` of the cursor is charged where it stands
    /// on a row with a value.
    fn value_cost(&self) -> OperationCost {
        match (&self.at, self.stored_key_len()) {
            (Some(at), Some(key_len)) => MODEL.cursor_value(Some((key_len, at.record_len))),
            _ => MODEL.cursor_key(None),
        }
    }
}

/// What the caller of a pass says of a row that the pass shows it.
enum Took {
    /// The row is taken: it is in the result, and charged.
    Taken,
    /// The row is the caller's to look at after the pass: the pass keeps
    /// it, and the rows after it.
    Kept,
    /// The caller's loop ends at the row: the pass keeps it and reads no
    /// further.
    Last,
}

/// A caller that takes rows as a pass visits them, in place of the copy
/// that the pass keeps of a row: it is shown the row's key, its value
/// where it has one, the length of Merk's record of it, and whether it
/// took the row before this one in the pass. A pass shows it a row while
/// it has taken every row of the pass before.
type Take<'t> = dyn FnMut(&[u8], Option<&[u8]>, usize, bool) -> Took + 't;

/// Reads the rows of the Merk of `keys` from `from` on in the order
/// `ascending`, without the row under `from` itself with `after`, and with
/// no value past `end`. A row that `take` takes is not kept; of the rows
/// that are kept the pass reads at most `most`. It answers the rows it
/// kept, whether the Merk may hold more in that order, and the key of the
/// row that was taken last.
#[allow(clippy::too_many_arguments)]
fn pass<L: Lower>(
    lower: &mut L,
    keys: &mut L::Keys,
    from: Option<&[u8]>,
    after: bool,
    ascending: bool,
    end: Option<&[u8]>,
    most: usize,
    mut take: Option<&mut Take<'_>>,
) -> Walked<(VecDeque<Row>, bool, Option<Vec<u8>>)> {
    let mut rows = VecDeque::new();
    let mut seen = false;
    let mut taken: Option<Vec<u8>> = None;
    let mut last = false;
    let span = Span {
        from,
        to: end,
        ascending,
    };
    let through = lower.values(keys, span, &mut |shown| {
        if after && !seen && Some(shown.key) == from {
            return Ok(true);
        }
        seen = true;
        if rows.is_empty()
            && let Some(take) = take.as_deref_mut()
        {
            match take(shown.key, shown.value, shown.record_len, taken.is_some()) {
                Took::Taken => {
                    let key = taken.get_or_insert_with(Vec::new);
                    key.clear();
                    key.extend_from_slice(shown.key);
                    return Ok(true);
                }
                Took::Kept => {}
                Took::Last => last = true,
            }
        }
        rows.push_back(Row {
            key: shown.key.to_vec(),
            value: shown.value.map(<[u8]>::to_vec),
            record_len: shown.record_len,
        });
        Ok(!last && rows.len() < most)
    })?;
    Ok((rows, !through, taken))
}

/// A row that a pass shows its caller, as the cursor that the check of a
/// range's item is asked with: it stands on the row, and is charged as
/// the cursor of the range is ([`Rows::valid`], [`Rows::key`]). It makes
/// no move.
struct Under<'r> {
    key: &'r [u8],
    charge: OperationCost,
}

impl RawIterator for Under<'_> {
    fn seek_to_first(&mut self) -> CostContext<()> {
        ().wrap_with_cost(OperationCost::default())
    }

    fn seek_to_last(&mut self) -> CostContext<()> {
        ().wrap_with_cost(OperationCost::default())
    }

    fn seek<K: AsRef<[u8]>>(&mut self, _: K) -> CostContext<()> {
        ().wrap_with_cost(OperationCost::default())
    }

    fn seek_for_prev<K: AsRef<[u8]>>(&mut self, _: K) -> CostContext<()> {
        ().wrap_with_cost(OperationCost::default())
    }

    fn next(&mut self) -> CostContext<()> {
        ().wrap_with_cost(OperationCost::default())
    }

    fn prev(&mut self) -> CostContext<()> {
        ().wrap_with_cost(OperationCost::default())
    }

    fn value(&self) -> CostContext<Option<&[u8]>> {
        None.wrap_with_cost(OperationCost::default())
    }

    fn key(&self) -> CostContext<Option<&[u8]>> {
        Some(self.key).wrap_with_cost(self.charge.clone())
    }

    fn valid(&self) -> CostContext<bool> {
        true.wrap_with_cost(self.charge.clone())
    }
}

/// How many rows a range can still give the query under `budget`, and
/// one more ([`Rows::wanted`]): a row gives a result or is skipped for the
/// offset, so the rows are at most the limit and the offset that are
/// left. A row that gives no result leaves the bound as it was, and the
/// next pass reads on.
fn wanted(budget: &QueryBudget) -> Option<usize> {
    let limit = usize::from(budget.effective_limit()?);
    let offset = usize::from(budget.offset.unwrap_or(0));
    Some(limit + offset + 1)
}

/// The error that a move of the cursor answers its place with where the
/// lower half gave no answer. What the lower half said is kept in the
/// rows, and this is shown to nobody.
fn halted() -> MerkError {
    MerkError::CorruptedState("a move of the reader's cursor was halted")
}

/// The cursor of a range for the length of one move: the rows, and the
/// lower half that the move reads through. Where the move is given a
/// taker, a pass that the move reads in the order of the range shows it
/// the rows it visits.
struct Cursor<'c, 'p, L: Lower> {
    lower: &'c mut L,
    rows: &'c mut Rows<'p, L>,
    take: Option<&'c mut Take<'c>>,
}

impl<L: Lower> Cursor<'_, '_, L> {
    /// Reads a pass from `from` in the order `ascending` and stands on
    /// its first row.
    fn read(&mut self, from: Option<&[u8]>, after: bool, ascending: bool) {
        let rows = &mut *self.rows;
        rows.at = None;
        rows.taken = false;
        rows.ahead.clear();
        rows.more = false;
        rows.ascending = ascending;
        // A move against the order of the range is a seek that a step
        // back follows: it needs the one row, and takes none.
        let (most, end, take) = match ascending == rows.travels_ascending {
            true => (
                rows.pass.min(rows.wanted.unwrap_or(usize::MAX)).max(1),
                rows.end.clone(),
                self.take.as_deref_mut(),
            ),
            false => (1, None, None),
        };
        let read = pass(
            self.lower,
            &mut rows.keys,
            from,
            after,
            ascending,
            end.as_deref(),
            most,
            take,
        );
        match read {
            Ok((mut read, more, taken)) => {
                rows.at = read.pop_front();
                if rows.at.is_none()
                    && let Some(key) = taken
                {
                    // Every row of the pass was taken: the cursor stands
                    // on the last of them.
                    rows.at = Some(Row {
                        key,
                        value: None,
                        record_len: 0,
                    });
                    rows.taken = true;
                }
                rows.ahead = read;
                rows.more = more;
                if rows.reads_ahead {
                    rows.pass = (rows.pass * 4).min(LONGEST_PASS);
                }
            }
            Err(halt) => rows.halt = Some(halt),
        }
    }

    /// Steps from the row the cursor stands on to the one beside it.
    fn step(&mut self, ascending: bool) {
        let Some(at) = self.rows.at.take() else {
            return;
        };
        if self.rows.ascending == ascending {
            if let Some(next) = self.rows.ahead.pop_front() {
                self.rows.at = Some(next);
                return;
            }
            if !self.rows.more {
                // The step went past the last row of the Merk.
                return;
            }
        }
        self.read(Some(&at.key), true, ascending);
    }

    /// Makes a move of the cursor, with its charge. A move that the lower
    /// half gave no answer for leaves the cursor on no key, and the rows
    /// keep what the lower half said.
    fn go_to(&mut self, to: Seek<'_>) -> CostContext<()> {
        let mut place = std::mem::take(&mut self.rows.place);
        let _ = place.go(self, to);
        self.rows.place = place;
        ().wrap_with_cost(MODEL.cursor_move())
    }
}

impl<L: Lower> Line for Cursor<'_, '_, L> {
    fn go(&mut self, to: Seek<'_>, key: &mut Vec<u8>) -> Result<bool, MerkError> {
        match to {
            Seek::First => self.read(None, false, true),
            Seek::Last => self.read(None, false, false),
            Seek::From(from) => self.read(Some(from), false, true),
            Seek::Back(from) => self.read(Some(from), false, false),
            Seek::Next => self.step(true),
            Seek::Prev => self.step(false),
        }
        key.clear();
        if self.rows.halt.is_some() {
            self.rows.at = None;
            return Err(halted());
        }
        match &self.rows.at {
            Some(at) => {
                key.extend_from_slice(&at.key);
                Ok(true)
            }
            None => Ok(false),
        }
    }

    fn beside(&mut self, back: bool, limit: usize) -> Result<usize, MerkError> {
        // The prefix of the subtree is made where a lower half asks for
        // it, and for no other read.
        let path = self.rows.path;
        let mut own = || Ok(prefix_at(path));
        let beside =
            (self.lower).beside(&mut self.rows.keys, back, limit, &mut own, &mut GroveNames);
        match beside {
            Ok(beside) => Ok(beside),
            Err(stop) => {
                self.rows.halt = Some(stop.into());
                Err(halted())
            }
        }
    }
}

impl<L: Lower> RawIterator for Cursor<'_, '_, L> {
    fn seek_to_first(&mut self) -> CostContext<()> {
        self.go_to(Seek::First)
    }

    fn seek_to_last(&mut self) -> CostContext<()> {
        self.go_to(Seek::Last)
    }

    fn seek<K: AsRef<[u8]>>(&mut self, key: K) -> CostContext<()> {
        self.go_to(Seek::From(key.as_ref()))
    }

    fn seek_for_prev<K: AsRef<[u8]>>(&mut self, key: K) -> CostContext<()> {
        self.go_to(Seek::Back(key.as_ref()))
    }

    fn next(&mut self) -> CostContext<()> {
        self.go_to(Seek::Next)
    }

    fn prev(&mut self) -> CostContext<()> {
        self.go_to(Seek::Prev)
    }

    fn value(&self) -> CostContext<Option<&[u8]>> {
        let value = self.rows.at.as_ref().and_then(|at| at.value.as_deref());
        value.wrap_with_cost(self.rows.value_cost())
    }

    fn key(&self) -> CostContext<Option<&[u8]>> {
        self.rows.key()
    }

    fn valid(&self) -> CostContext<bool> {
        self.rows.valid()
    }
}

/// A path as `query_item` names it in an error. The text is made where
/// an error shows it: Merk's path makes it for every key, and drops it
/// for a key that is read.
struct Shown<'p>(&'p [&'p [u8]]);

impl std::fmt::Display for Shown<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&path_as_slices_hex_to_ascii(self.0))
    }
}

/// The Merk at the path of a frame, as the frame's key items open it.
struct Place<'p, L: Lower> {
    path: &'p [&'p [u8]],
    near: Option<Near<L>>,
    /// The open of the Merk and what it was charged, kept from one key to
    /// the next where the lower half reads one state. Merk's path opens
    /// the Merk again for every key and is charged every open.
    opened: Option<(OpenMerk<L>, OperationCost)>,
}

/// One row as a push is handed it (`PathQueryPushArgs`).
struct Pushed<'r, L: Lower> {
    path: &'r [&'r [u8]],
    key: &'r [u8],
    element: Element,
    /// The Merk the row is of, where the walk has it: a Merk below the
    /// row is then gone down to from it.
    of: Option<&'r L::Merk>,
    subquery_path: Option<Path>,
    subquery: Option<Query>,
    add_parent_tree_on_subquery: bool,
}

fn row(
    result_type: QueryResultType,
    path: &[&[u8]],
    key: &[u8],
    element: Element,
) -> QueryResultElement {
    match result_type {
        QueryResultType::QueryElementResultType => QueryResultElement::ElementResultItem(element),
        QueryResultType::QueryKeyElementPairResultType => {
            QueryResultElement::KeyElementPairResultItem((key.to_vec(), element))
        }
        QueryResultType::QueryPathKeyElementTrioResultType => {
            QueryResultElement::PathKeyElementTrioResultItem((
                path.iter().map(|segment| segment.to_vec()).collect(),
                key.to_vec(),
                element,
            ))
        }
    }
}

impl<'v, L: Lower> Walk<'v, L> {
    /// Passes a query on that a function of another version than the
    /// reader says would make.
    fn query_is_said(&self) -> Walked<()> {
        self.point_read_is_said()?;
        let versions = &self.grove_version.grovedb_versions;
        let element = &versions.element;
        let said = element.get_query_apply_function == 0
            && element.query_item == 0
            && element.basic_push == 0
            && element.get_path_query == 0
            && element.get_with_absolute_refs == 0
            && element.path_query_push <= 2
            && versions.path_query_methods.per_instance_query_limits <= 1;
        match said {
            true => Ok(()),
            false => Err(Halt::Passed(VERSION)),
        }
    }

    /// `get_query_apply_function_internal` with `Element::path_query_push`:
    /// the query `sized_query` at `path`, under the limit of an instance
    /// that the frame above hands down.
    pub(super) fn query(
        &mut self,
        path: &[&[u8]],
        sized_query: &SizedQuery,
        inherited_instance_limit: Option<u16>,
        asked: Asked,
        near: Option<Near<L>>,
        cost: &mut OperationCost,
    ) -> Walked<Answered> {
        self.query_is_said()?;
        let query = &sized_query.query;
        if query.has_instance_offset_anywhere() {
            return Err(Halt::Passed(LOCAL_OFFSET));
        }
        if query.has_read_mode_anywhere() {
            return Err(Halt::Passed(READ_MODE));
        }
        let versions = &self.grove_version.grovedb_versions;
        if let Some(instance_limit) = query.limit {
            match versions.path_query_methods.per_instance_query_limits {
                0 => {
                    return Err(Halt::Failed(Error::NotSupported(
                        "per-instance query limits (Query::limit) require a grove version that \
                         serves them"
                            .to_string(),
                    )));
                }
                _ => {
                    if versions.element.path_query_push == 0 {
                        return Err(Halt::Failed(Error::CorruptedCodeExecution(
                            "grove version table serves per-instance limits but selects the v0 \
                             path_query_push engine, which cannot account for them",
                        )));
                    }
                    if instance_limit == 0 {
                        return Err(Halt::Failed(Error::InvalidQuery(
                            "Query::limit must be at least 1 when set",
                        )));
                    }
                }
            }
        }
        let mut results = Vec::new();
        let original_offset = sized_query.offset;
        let mut budget = QueryBudget::new(
            sized_query.limit,
            QueryBudget::min_caps(inherited_instance_limit, query.limit),
            original_offset,
        );
        let mut place = Place {
            path,
            near,
            opened: None,
        };
        let items: Vec<&QueryItem> = match query.left_to_right {
            true => query.iter().collect(),
            false => query.rev_iter().collect(),
        };
        for item in items {
            self.item(
                item,
                &mut place,
                sized_query,
                asked,
                &mut budget,
                &mut results,
                cost,
            )?;
            if budget.is_exhausted() {
                break;
            }
        }
        let skipped = match (original_offset, budget.offset) {
            (Some(original), Some(left)) => original - left,
            _ => 0,
        };
        Ok((results, skipped, budget.consumed, budget.rows))
    }

    /// The open of the Merk of `place` for a key, as `merk_optional_tx`
    /// makes it, charged once for each key.
    fn open_at(
        &mut self,
        place: &mut Place<'_, L>,
        cost: &mut OperationCost,
    ) -> Walked<OpenMerk<L>> {
        if let Some((opened, charged)) = &place.opened {
            *cost += charged.clone();
            return Ok(opened.clone());
        }
        let mut charged = OperationCost::default();
        let opened = self.open_for(
            place.path,
            OpenFor::OptionalTx,
            place.near.as_ref(),
            &mut charged,
        );
        *cost += charged.clone();
        let opened = opened?;
        if self.lower.reads_one_state() {
            place.opened = Some((opened.clone(), charged));
        }
        Ok(opened)
    }

    /// `query_item_internal`: one item of the query of a frame.
    #[allow(clippy::too_many_arguments)]
    fn item(
        &mut self,
        item: &QueryItem,
        place: &mut Place<'_, L>,
        sized_query: &SizedQuery,
        asked: Asked,
        budget: &mut QueryBudget,
        results: &mut Vec<QueryResultElement>,
        cost: &mut OperationCost,
    ) -> Walked<()> {
        let path = place.path;
        let options = asked.options;
        // What a push that failed is for the item: the error, or nothing
        // where the caller does not ask for the trees on the way.
        let lenient = |halt: Halt, also_no_key: bool| match halt {
            Halt::Failed(Error::PathParentLayerNotFound(_))
                if !options.error_if_intermediate_path_tree_not_present =>
            {
                Ok(())
            }
            Halt::Failed(Error::PathKeyNotFound(_))
                if also_no_key && !options.error_if_intermediate_path_tree_not_present =>
            {
                Ok(())
            }
            halt => Err(halt),
        };
        if let QueryItem::Key(key) = item {
            let at = match self.open_at(place, cost) {
                Ok(at) => at,
                Err(Halt::Failed(Error::PathParentLayerNotFound(text))) => {
                    return lenient(Halt::Failed(Error::PathParentLayerNotFound(text)), false);
                }
                Err(halt) => return Err(halt),
            };
            // `Element::get`, with the path as `query_item` names it in an
            // error. A key that the Merk does not hold is no row: its
            // error is not made, since the item would drop it.
            let shown = Shown(path);
            let found = self.get_optional_in(&at, path, &shown, key, options.allow_cache, cost)?;
            let element = match found {
                Ok(Some(element)) => element,
                Ok(None) | Err(Error::PathKeyNotFound(_)) => return Ok(()),
                Err(error) => return lenient(Halt::Failed(error), false),
            };
            let (subquery_path, subquery) =
                Element::subquery_paths_and_value_for_sized_query(sized_query, key);
            let pushed = Pushed {
                path,
                key,
                element,
                of: Some(&at.merk),
                subquery_path,
                subquery,
                add_parent_tree_on_subquery: sized_query.query.add_parent_tree_on_subquery,
            };
            return match self.push(pushed, asked, budget, results, cost) {
                Ok(()) => Ok(()),
                Err(halt) => lenient(halt, false),
            };
        }
        if matches!(
            item,
            QueryItem::AggregateCountOnRange(_)
                | QueryItem::AggregateSumOnRange(_)
                | QueryItem::AggregateCountAndSumOnRange(_)
        ) {
            return Err(Halt::Passed(AGGREGATE));
        }

        // A range, through a cursor over the nodes of the subtree at the
        // path, which is opened by its path and with no Merk.
        if lens(path).any(|len| len > MAX_SEGMENT_LEN) {
            return Err(Halt::Failed(Error::InvalidInput(
                "path segment length must be at most 255 bytes",
            )));
        }
        *cost += MODEL.open_by_path(lens(path));
        let merk = self.way_down(path, place.near.as_ref())?;
        let keys = self.lower.keys(merk.as_ref(), path)?;
        let ascending = sized_query.query.left_to_right;
        let reads_ahead = self.lower.reads_one_state();
        let mut rows = Rows::<L>::new(keys, path, item, ascending, reads_ahead);
        rows.wanted = wanted(budget);
        let moved = |rows: &mut Rows<'_, L>| match rows.halt.take() {
            Some(halt) => Err(halt),
            None => Ok(()),
        };
        {
            let mut cursor = Cursor {
                lower: &mut self.lower,
                rows: &mut rows,
                take: None,
            };
            (item.seek_for_iter(&mut cursor, ascending)).unwrap_add_cost(cost);
        }
        moved(&mut rows)?;
        let grove_version = self.grove_version;
        loop {
            // A row that the pass took is in the result: the move from it
            // is what is left of it.
            if !std::mem::take(&mut rows.taken) {
                let valid = {
                    let cursor = Cursor {
                        lower: &mut self.lower,
                        rows: &mut rows,
                        take: None,
                    };
                    item.iter_is_valid_for_type(&cursor, budget.effective_limit(), None, ascending)
                        .unwrap_add_cost(cost)
                };
                if !valid {
                    break;
                }
                // The value under the cursor and its key, each as the
                // cursor is asked for it.
                *cost += rows.value_cost();
                let _ = rows.key().unwrap_add_cost(cost);
                let Some(at) = rows.at.as_ref() else {
                    break;
                };
                let Some(value) = at.value.as_deref() else {
                    // A record past the end of the range is one the
                    // range's check ends at.
                    return Err(Halt::Passed(FAILED));
                };
                let element = match Element::deserialize(value, grove_version) {
                    Ok(element) => element,
                    // What `Element::raw_decode` says of a record that
                    // holds no element is Merk's to say.
                    Err(_) => return Err(Halt::Passed(FAILED)),
                };
                let (subquery_path, subquery) =
                    Element::subquery_paths_and_value_for_sized_query(sized_query, &at.key);
                let key = at.key.clone();
                let pushed = Pushed {
                    path,
                    key: &key,
                    element,
                    of: merk.as_ref(),
                    subquery_path,
                    subquery,
                    add_parent_tree_on_subquery: sized_query.query.add_parent_tree_on_subquery,
                };
                if let Err(halt) = self.push(pushed, asked, budget, results, cost) {
                    lenient(halt, true)?;
                }
            }
            rows.wanted = wanted(budget);
            let stepped = {
                // The rows that the move's pass visits are taken where
                // they are shown, each as this loop takes a row: the move
                // that came to it from the row before, the item's check
                // of it, its charges, its push. A row that the loop does
                // more with than push it is left to the loop, with
                // nothing charged for it but the move that came to it: a
                // row with no value, one that the item's check ends at,
                // one that holds no element, a tree, and a row whose push
                // fails. Where the reads are not of one state a row is
                // read at the move that comes to it, and none is taken.
                let mut take = |key: &[u8],
                                value: Option<&[u8]>,
                                record_len: usize,
                                moved: bool| {
                    if moved {
                        *cost += MODEL.cursor_move();
                        cost.seek_count += 1;
                    }
                    let Some(value) = value else {
                        return Took::Kept;
                    };
                    let key_len = MODEL.stored_key_len(key.len());
                    let under = Under {
                        key,
                        charge: MODEL.cursor_key(Some(key_len)),
                    };
                    let valid = item.iter_is_valid_for_type(
                        &under,
                        budget.effective_limit(),
                        None,
                        ascending,
                    );
                    if !valid.value {
                        return Took::Last;
                    }
                    let Ok(element) = Element::deserialize(value, grove_version) else {
                        return Took::Kept;
                    };
                    if element.is_any_tree() {
                        return Took::Kept;
                    }
                    let pushed =
                        basic_push(asked.result_type, path, Some(key), element, budget, results);
                    if pushed.is_err() {
                        return Took::Kept;
                    }
                    *cost += valid.cost;
                    *cost += MODEL.cursor_value(Some((key_len, record_len)));
                    *cost += MODEL.cursor_key(Some(key_len));
                    Took::Taken
                };
                let take: Option<&mut Take<'_>> = match reads_ahead {
                    true => Some(&mut take),
                    false => None,
                };
                let mut cursor = Cursor {
                    lower: &mut self.lower,
                    rows: &mut rows,
                    take,
                };
                match ascending {
                    true => cursor.next(),
                    false => cursor.prev(),
                }
            };
            stepped.unwrap_add_cost(cost);
            moved(&mut rows)?;
            cost.seek_count += 1;
        }
        Ok(())
    }

    /// `Element::path_query_push`: what the row `pushed` puts into the
    /// result, by the version of the push that the grove version has.
    fn push(
        &mut self,
        pushed: Pushed<'_, L>,
        asked: Asked,
        budget: &mut QueryBudget,
        results: &mut Vec<QueryResultElement>,
        cost: &mut OperationCost,
    ) -> Walked<()> {
        let version = self.grove_version.grovedb_versions.element.path_query_push;
        let Pushed {
            path,
            key,
            element,
            of,
            subquery_path,
            subquery,
            add_parent_tree_on_subquery,
        } = pushed;
        let QueryOptions {
            allow_get_raw,
            allow_cache,
            decrease_limit_on_range_with_no_sub_elements,
            decrease_instance_limits_on_range_with_no_sub_elements,
            include_parent_tree_on_subquery,
            ..
        } = asked.options;
        if !element.is_any_tree() {
            return basic_push(asked.result_type, path, Some(key), element, budget, results);
        }
        let mut path_vec = path.to_vec();
        path_vec.push(key);
        // The Merk that the row's element hosts is gone down to from the
        // Merk the row is of.
        let near = of.map(|merk| Near {
            merk: merk.clone(),
            depth: path.len(),
        });
        if version == 2
            && allow_get_raw
            && include_parent_tree_on_subquery
            && add_parent_tree_on_subquery
            && (subquery.is_some() || subquery_path.is_some())
        {
            results.push(row(asked.result_type, path, key, element.clone()));
        }
        if let Some(subquery) = subquery {
            if let Some(subquery_path) = &subquery_path {
                path_vec.extend(subquery_path.iter().map(|segment| segment.as_slice()));
            }
            let inner = SizedQuery::new(subquery, budget.global, budget.offset);
            match version {
                0 => {
                    // `Element::get_path_query`, which asks first whether
                    // the grove version serves the limits of the query.
                    if let Err(error) = crate::query::reject_unserved_instance_limits_in_query(
                        &inner.query,
                        self.grove_version,
                    ) {
                        return Err(Halt::Failed(error));
                    }
                    let (mut rows, skipped, ..) =
                        self.query(&path_vec, &inner, None, asked, near, cost)?;
                    if let Some(limit) = budget.global.as_mut() {
                        if rows.is_empty() && decrease_limit_on_range_with_no_sub_elements {
                            *limit = limit.saturating_sub(1);
                        } else {
                            *limit = limit.saturating_sub(rows.len().min(u16::MAX as usize) as u16);
                        }
                    }
                    if let Some(offset) = budget.offset.as_mut() {
                        *offset = offset.saturating_sub(skipped);
                    }
                    results.append(&mut rows);
                }
                _ => {
                    let (mut rows, skipped, child_consumed, child_rows) =
                        self.query(&path_vec, &inner, budget.instance, asked, near, cost)?;
                    let child_rows = match version {
                        1 => rows.len().min(u16::MAX as usize) as u16,
                        _ => child_rows,
                    };
                    if let Some(global) = budget.global.as_mut() {
                        *global = global.saturating_sub(child_consumed);
                    }
                    let instance_charge = if decrease_limit_on_range_with_no_sub_elements
                        && decrease_instance_limits_on_range_with_no_sub_elements
                    {
                        child_consumed
                    } else {
                        child_rows
                    };
                    if let Some(instance) = budget.instance.as_mut() {
                        *instance = instance.saturating_sub(instance_charge);
                    }
                    budget.consumed = budget.consumed.saturating_add(child_consumed);
                    if version == 2 {
                        budget.rows = budget.rows.saturating_add(child_rows);
                    }
                    if child_consumed == 0
                        && skipped == 0
                        && decrease_limit_on_range_with_no_sub_elements
                    {
                        budget.charge_empty_subtree(
                            decrease_instance_limits_on_range_with_no_sub_elements,
                        );
                    }
                    if let Some(offset) = budget.offset.as_mut() {
                        *offset = offset.saturating_sub(skipped);
                    }
                    results.append(&mut rows);
                }
            }
            return Ok(());
        }
        if let Some(subquery_path) = subquery_path {
            if budget.offset.unwrap_or(0) != 0 {
                if let Some(offset) = budget.offset.as_mut() {
                    *offset = offset.saturating_sub(1);
                }
                return Ok(());
            }
            let Some((last_key, front_keys)) = subquery_path.split_last() else {
                return Err(Halt::Failed(Error::CorruptedCodeExecution(
                    "subquery_paths can not be empty",
                )));
            };
            path_vec.extend(front_keys.iter().map(|segment| segment.as_slice()));
            // `merk_optional_tx` and `Element::get_optional_with_absolute_refs`.
            let at = self.open_for(&path_vec, OpenFor::OptionalTx, near.as_ref(), cost)?;
            let shown = Shown(&path_vec);
            let found =
                self.get_optional_in(&at, &path_vec, &shown, last_key, allow_cache, cost)?;
            let found = match found {
                Ok(Some(element)) => {
                    let absolute = element
                        .convert_if_reference_to_absolute_reference(&path_vec, Some(last_key));
                    // The error of a reference that leads nowhere is Merk's
                    // error of an element, as the function hands it on.
                    let absolute = absolute.map_err(grovedb_merk::Error::from);
                    Some(absolute.map_err(|error| Halt::Failed(error.into()))?)
                }
                Ok(None) => None,
                Err(error) => return Err(Halt::Failed(error)),
            };
            match (version, found) {
                (0, found) => {
                    results.extend(
                        found.map(|element| row(asked.result_type, &path_vec, last_key, element)),
                    );
                    if let Some(limit) = budget.global.as_mut() {
                        *limit = limit.saturating_sub(1);
                    }
                }
                (_, Some(element)) => {
                    results.push(row(asked.result_type, &path_vec, last_key, element));
                    budget.charge_row();
                }
                (_, None) => budget.charge_empty_subtree(
                    decrease_limit_on_range_with_no_sub_elements
                        && decrease_instance_limits_on_range_with_no_sub_elements,
                ),
            }
            return Ok(());
        }
        if allow_get_raw {
            return basic_push(asked.result_type, path, Some(key), element, budget, results);
        }
        Err(Halt::Failed(Error::InvalidPath(
            "you must provide a subquery or a subquery_path when interacting with a Tree of trees"
                .to_owned(),
        )))
    }
}

/// `Element::basic_push`: the row of an element that is gone down into
/// no further.
fn basic_push(
    result_type: QueryResultType,
    path: &[&[u8]],
    key: Option<&[u8]>,
    element: Element,
    budget: &mut QueryBudget,
    results: &mut Vec<QueryResultElement>,
) -> Walked<()> {
    let mut element = element
        .convert_if_reference_to_absolute_reference(path, key)
        .map_err(|error| Halt::Failed(error.into()))?;
    // `Element::stripped_of_backward_references`, on the element itself:
    // that function makes a copy of the element to take them out of.
    if let Some(backward) = element.backward_references_mut() {
        backward.clear();
    }
    if budget.offset.unwrap_or(0) != 0 {
        if let Some(offset) = budget.offset.as_mut() {
            *offset = offset.saturating_sub(1);
        }
        return Ok(());
    }
    let pushed = match (result_type, key) {
        (QueryResultType::QueryElementResultType, _) => {
            QueryResultElement::ElementResultItem(element)
        }
        (_, None) => {
            return Err(Halt::Failed(Error::CorruptedPath(
                "basic push must have a key".to_string(),
            )));
        }
        (_, Some(key)) => row(result_type, path, key, element),
    };
    results.push(pushed);
    budget.charge_row();
    Ok(())
}
