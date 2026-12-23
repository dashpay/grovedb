//! One step of a trace: what the engine returned for one operation.
//!
//! A [`Step`] holds everything that is compared: the cost, what was
//! returned, the root hash and, for a query, the proof. It has two
//! renderings. [`Step::line`] is the short form stored for every step, one
//! 16-bit digest per part, so a replay can say which part of which step
//! differs. [`Step::detail`] is the long form, every value written out,
//! stored for a sample of steps and for every step of a full dump.
//! [`TraceDigest`] chains the canonical bytes of every step into the one
//! digest that decides whether two traces are the same.
//!
//! On a grove version whose writes stop at a stop point the runner does
//! things of its own before some operations: a finalize, a commit, a first
//! application that was refused. Each is a [`Before`] of the step of that
//! operation, with a short line and long lines of its own, and is part of
//! the step's canonical bytes. A step with none, which is every step of a
//! grove version whose writes carry to the root, has the bytes and the
//! lines it had before there were any.

use std::fmt::Write as _;

use grovedb_costs::{storage_cost::removal::StorageRemovedBytes, OperationCost};

/// What one operation of a trace produced.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Step {
    /// What the runner did before it applied the operation, in the order
    /// it did it. Empty on a grove version whose writes carry to the root
    /// of the grove.
    pub before: Vec<Before>,
    /// The cost the operation reported, whether or not it succeeded.
    pub cost: OperationCost,
    /// What the operation returned.
    pub outcome: Outcome,
    /// The root hash after the operation, for everything but a read. On a
    /// grove version whose writes stop, none either where the transaction
    /// is not finalized after the operation: a root hash is refused there.
    pub root_hash: Option<[u8; 32]>,
    /// The proof of the operation, for a query.
    pub proof: Option<Proof>,
}

/// Something the runner did before it applied the operation of a step, on
/// a grove version whose writes stop at a stop point. It is what an
/// application does there, and it is recorded because the engine answers
/// for it: with a cost, and with a root hash or an error.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Before {
    /// What it was.
    pub kind: BeforeKind,
    /// The cost the engine reported for it.
    pub cost: OperationCost,
    /// The name of the error it failed with. A first application that was
    /// refused always has one.
    pub failed: Option<String>,
    /// The root hash after it: in the block's transaction after a
    /// finalize, of the committed state after a commit. None after a
    /// first application that was refused, and after a finalize that
    /// failed.
    pub root_hash: Option<[u8; 32]>,
}

/// What the runner did before an operation.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum BeforeKind {
    /// It applied the operation, and the operation was refused because it
    /// needs a finalized tree. The operation is applied again after a
    /// finalize, and what that returns is the step.
    Refused,
    /// It finalized the block's transaction.
    Finalize,
    /// It committed the block's transaction, where the stream has no
    /// commit: before an operation that moves a subtree.
    Commit,
}

impl BeforeKind {
    const ALL: [BeforeKind; 3] = [
        BeforeKind::Refused,
        BeforeKind::Finalize,
        BeforeKind::Commit,
    ];

    /// The word that introduces it in a trace file.
    pub fn word(self) -> &'static str {
        match self {
            BeforeKind::Refused => "refused",
            BeforeKind::Finalize => "finalize",
            BeforeKind::Commit => "commit",
        }
    }

    fn of_word(word: &str) -> Option<BeforeKind> {
        BeforeKind::ALL.into_iter().find(|kind| kind.word() == word)
    }

    fn code(self) -> u8 {
        match self {
            BeforeKind::Refused => 0,
            BeforeKind::Finalize => 1,
            BeforeKind::Commit => 2,
        }
    }
}

impl Before {
    /// Its canonical bytes, in the conventions of [`Step::encode`].
    fn encode(&self, out: &mut Vec<u8>) {
        out.push(self.kind.code());
        put_cost(out, &self.cost);
        match &self.failed {
            Some(error) => {
                out.push(1);
                put_bytes(out, error.as_bytes());
            }
            None => out.push(0),
        }
        match &self.root_hash {
            Some(root_hash) => {
                out.push(1);
                out.extend_from_slice(root_hash);
            }
            None => out.push(0),
        }
    }

    /// Its parts, each with the bytes its digest is taken over: the ones a
    /// step has for its cost, its error and its root hash.
    fn parts(&self) -> Vec<(Part, Vec<u8>)> {
        let mut cost = Vec::new();
        put_cost(&mut cost, &self.cost);
        let mut parts = vec![(Part::Cost, cost)];
        if let Some(error) = &self.failed {
            parts.push((Part::Error, error.clone().into_bytes()));
        }
        if let Some(root_hash) = &self.root_hash {
            parts.push((Part::RootHash, root_hash.to_vec()));
        }
        parts
    }

    /// Its short form: its word, then the letters and digests a step line
    /// has for a cost, an error and a root hash, as in
    /// `finalize c8a41r62cf`.
    pub fn line(&self) -> String {
        format!("{} {}", self.kind.word(), digests(&self.parts()))
    }

    /// Its long form, one line per value, each under its word.
    pub fn detail(&self) -> Vec<String> {
        let word = self.kind.word();
        let mut lines = vec![format!("{word} cost {}", cost_text(&self.cost))];
        if let Some(error) = &self.failed {
            lines.push(format!("{word} failed {error}"));
        }
        if let Some(root_hash) = &self.root_hash {
            lines.push(format!("{word} root {}", hex::encode(root_hash)));
        }
        lines
    }

    /// Whether it is a failure of the trace: a finalize or a commit that
    /// failed. A first application that was refused is none: the operation
    /// is applied again, and its step says what that returned.
    pub fn failed(&self) -> bool {
        self.kind != BeforeKind::Refused && self.failed.is_some()
    }
}

/// The letters and digests of `parts`, as a step line has them.
fn digests(parts: &[(Part, Vec<u8>)]) -> String {
    let mut line = String::new();
    for (part, bytes) in parts {
        let digest = blake3::hash(bytes);
        line.push(part.tag());
        line.push_str(&hex::encode(&digest.as_bytes()[..2]));
    }
    line
}

/// The kind and the parts of a line [`Before::line`] writes, or `None` for
/// any other line.
fn parse_before_line(line: &str) -> Option<(BeforeKind, Vec<(Part, String)>)> {
    let (word, rest) = line.split_once(' ')?;
    let kind = BeforeKind::of_word(word)?;
    let fields = parse_line(rest)?;
    let has = |part: Part| fields.iter().any(|(field, _)| *field == part);
    let known = fields
        .iter()
        .all(|(part, _)| matches!(part, Part::Cost | Part::Error | Part::RootHash));
    (known && has(Part::Cost)).then_some((kind, fields))
}

/// Whether `line` has the form [`Before::line`] writes.
pub fn is_before_line(line: &str) -> bool {
    parse_before_line(line).is_some()
}

/// The kind of thing a line of [`Before::line`] stands for, and the digest
/// it holds of the root hash after it, if it holds one. `None` for any
/// other line.
pub fn before_line_root(line: &str) -> Option<(BeforeKind, Option<String>)> {
    let (kind, fields) = parse_before_line(line)?;
    let root = fields
        .into_iter()
        .find_map(|(part, digest)| (part == Part::RootHash).then_some(digest));
    Some((kind, root))
}

/// The digest a step line holds of the root hash of its step, if it holds
/// one. `None` also for a line that is no step line.
pub fn step_line_root(line: &str) -> Option<String> {
    parse_line(line)?
        .into_iter()
        .find_map(|(part, digest)| (part == Part::RootHash).then_some(digest))
}

/// How two lines of [`Before::line`] differ, for a report: the parts, or
/// that they are of another kind. `None` when either is no such line.
pub fn before_lines_differ_in(expected: &str, actual: &str) -> Option<Vec<Part>> {
    let (expected_kind, _) = parse_before_line(expected)?;
    let (actual_kind, _) = parse_before_line(actual)?;
    if expected_kind != actual_kind {
        return Some(Vec::new());
    }
    differing_parts(expected.split_once(' ')?.1, actual.split_once(' ')?.1)
}

/// What an operation returned.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Outcome {
    /// The value returned.
    Returned(Value),
    /// The operation failed with the error of this name.
    Failed(String),
}

/// A value an operation returned.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Value {
    /// Nothing: a write, a batch and a commit return no value.
    Nothing,
    /// One element, as its GroveDB serialization.
    Element(Vec<u8>),
    /// The rows of a query, in the order returned.
    Rows(Vec<Row>),
    /// A result of any other shape: what it is, and its fields in order,
    /// each under the name the long form gives it.
    Record(&'static str, Vec<(&'static str, Field)>),
}

/// One field of a [`Value::Record`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Field {
    /// A count, a sum or an average.
    Number(i128),
    /// A key or a stored value.
    Bytes(Vec<u8>),
    /// A yes or a no.
    Flag(bool),
    /// A value the engine may return and did not.
    Absent,
    /// One of a fixed set of names, such as the axis of an indexed tree.
    Word(&'static str),
    /// A cost the engine reported besides the cost of the operation.
    Cost(OperationCost),
    /// Rows, in the order returned.
    Rows(Vec<Row>),
    /// A list, in the order returned: the fields of each of its items.
    List(Vec<Vec<Field>>),
}

/// One row of a query result.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Row {
    /// The path of the subtree the row was found in.
    pub path: Vec<Vec<u8>>,
    /// The key of the row.
    pub key: Vec<u8>,
    /// The element, as its GroveDB serialization.
    pub element: Vec<u8>,
}

impl Value {
    fn encode(&self, out: &mut Vec<u8>) {
        match self {
            Value::Nothing => out.push(0),
            Value::Element(element) => {
                out.push(1);
                put_bytes(out, element);
            }
            Value::Rows(rows) => {
                out.push(2);
                put_rows(out, rows);
            }
            Value::Record(kind, fields) => {
                out.push(3);
                put_bytes(out, kind.as_bytes());
                put_len(out, fields.len());
                for (_name, field) in fields {
                    field.encode(out);
                }
            }
        }
    }

    fn detail(&self, lines: &mut Vec<String>) {
        match self {
            Value::Nothing => {}
            Value::Element(element) => lines.push(format!("element {}", hex::encode(element))),
            Value::Rows(rows) => rows_detail("rows", rows, lines),
            Value::Record(kind, fields) => {
                lines.push(format!("result {kind}"));
                for (name, field) in fields {
                    match field {
                        Field::Rows(rows) => rows_detail(name, rows, lines),
                        Field::List(items) => {
                            lines.push(format!("{name} {}", items.len()));
                            lines.extend(items.iter().map(|item| format!("item {}", tuple(item))));
                        }
                        field => lines.push(format!("{name} {}", field.text())),
                    }
                }
            }
        }
    }

    fn payload_len(&self) -> usize {
        match self {
            Value::Nothing => 0,
            Value::Element(element) => element.len(),
            Value::Rows(rows) => rows_len(rows),
            Value::Record(_, fields) => fields.iter().map(|(_, field)| field.payload_len()).sum(),
        }
    }
}

impl Field {
    /// The bytes of the field: a tag, then the value in the conventions of
    /// [`Step::encode`]. A number is 16 bytes, whatever width the engine
    /// returned it in.
    fn encode(&self, out: &mut Vec<u8>) {
        match self {
            Field::Number(number) => {
                out.push(0);
                out.extend_from_slice(&number.to_le_bytes());
            }
            Field::Bytes(bytes) => {
                out.push(1);
                put_bytes(out, bytes);
            }
            Field::Flag(flag) => {
                out.push(2);
                out.push(u8::from(*flag));
            }
            Field::Absent => out.push(3),
            Field::Word(word) => {
                out.push(4);
                put_bytes(out, word.as_bytes());
            }
            Field::Cost(cost) => {
                out.push(5);
                put_cost(out, cost);
            }
            Field::Rows(rows) => {
                out.push(6);
                put_rows(out, rows);
            }
            Field::List(items) => {
                out.push(7);
                put_len(out, items.len());
                for item in items {
                    put_len(out, item.len());
                    for field in item {
                        field.encode(out);
                    }
                }
            }
        }
    }

    /// The field on one line. Bytes are `0x` and hex, so they are never
    /// taken for a number, and a list is its items between brackets.
    fn text(&self) -> String {
        match self {
            Field::Number(number) => number.to_string(),
            Field::Bytes(bytes) => format!("0x{}", hex::encode(bytes)),
            Field::Flag(flag) => flag.to_string(),
            Field::Absent => "none".to_string(),
            Field::Word(word) => (*word).to_string(),
            Field::Cost(cost) => cost_text(cost),
            Field::Rows(rows) => bracketed(rows.iter().map(row_text)),
            Field::List(items) => bracketed(items.iter().map(|item| tuple(item))),
        }
    }

    fn payload_len(&self) -> usize {
        match self {
            Field::Number(_) => size_of::<u64>(),
            Field::Bytes(bytes) => bytes.len(),
            Field::Flag(_) | Field::Absent | Field::Word(_) | Field::Cost(_) => 0,
            Field::Rows(rows) => rows_len(rows),
            Field::List(items) => items.iter().flatten().map(Field::payload_len).sum(),
        }
    }
}

/// The fields of one item of a list, on one line.
fn tuple(item: &[Field]) -> String {
    let fields: Vec<String> = item.iter().map(Field::text).collect();
    fields.join(" ")
}

fn bracketed(items: impl Iterator<Item = String>) -> String {
    let items: Vec<String> = items.collect();
    format!("[{}]", items.join("; "))
}

/// Rows in the long form: how many under `name`, then one line each.
fn rows_detail(name: &str, rows: &[Row], lines: &mut Vec<String>) {
    lines.push(format!("{name} {}", rows.len()));
    lines.extend(rows.iter().map(|row| format!("row {}", row_text(row))));
}

fn row_text(row: &Row) -> String {
    let path: Vec<String> = row
        .path
        .iter()
        .map(|segment| hex_or_dash(segment))
        .collect();
    format!(
        "{} {} {}",
        if path.is_empty() {
            "-".to_string()
        } else {
            path.join("/")
        },
        hex_or_dash(&row.key),
        hex::encode(&row.element)
    )
}

fn rows_len(rows: &[Row]) -> usize {
    rows.iter()
        .map(|row| row.path.iter().map(Vec::len).sum::<usize>() + row.key.len() + row.element.len())
        .sum()
}

fn put_rows(out: &mut Vec<u8>, rows: &[Row]) {
    put_len(out, rows.len());
    for row in rows {
        put_len(out, row.path.len());
        for segment in &row.path {
            put_bytes(out, segment);
        }
        put_bytes(out, &row.key);
        put_bytes(out, &row.element);
    }
}

/// Bytes as hex, with `-` standing for none, so a field is never empty.
fn hex_or_dash(bytes: &[u8]) -> String {
    if bytes.is_empty() {
        "-".to_string()
    } else {
        hex::encode(bytes)
    }
}

/// The proof of a query against committed state.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Proof {
    /// The cost proving reported, whether or not it succeeded.
    pub cost: OperationCost,
    /// What proving returned.
    pub proved: Proved,
}

/// What proving a query returned.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Proved {
    /// The proof, and what verifying it against the query gave.
    Bytes(Vec<u8>, Verification),
    /// Proving failed with the error of this name.
    Failed(String),
}

/// What verifying a proof against its query gave.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Verification {
    /// The proof verifies to the root hash of the committed state.
    Verified,
    /// The proof verifies, to another root hash.
    OtherRoot,
    /// The verifier refused the proof with the error of this name.
    Refused(String),
}

/// The part of a step a field of its short line stands for.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Part {
    /// The `OperationCost` of the operation.
    Cost,
    /// The value the operation returned.
    Result,
    /// The error the operation failed with.
    Error,
    /// The root hash after the operation.
    RootHash,
    /// The `OperationCost` of proving the query.
    ProofCost,
    /// The proof bytes, or the error proving failed with, and what the
    /// verifier made of the proof.
    Proof,
}

impl Part {
    const ALL: [Part; 6] = [
        Part::Cost,
        Part::Result,
        Part::Error,
        Part::RootHash,
        Part::ProofCost,
        Part::Proof,
    ];

    /// The letter that introduces the part in a step line.
    pub fn tag(self) -> char {
        match self {
            Part::Cost => 'c',
            Part::Result => 'v',
            Part::Error => 'e',
            Part::RootHash => 'r',
            Part::ProofCost => 'q',
            Part::Proof => 'p',
        }
    }

    /// The name of the part in a report.
    pub fn name(self) -> &'static str {
        match self {
            Part::Cost => "cost",
            Part::Result => "result",
            Part::Error => "error",
            Part::RootHash => "root hash",
            Part::ProofCost => "proof cost",
            Part::Proof => "proof",
        }
    }

    fn of_tag(tag: char) -> Option<Part> {
        Part::ALL.into_iter().find(|part| part.tag() == tag)
    }
}

impl Step {
    /// The canonical bytes of the step, which [`TraceDigest`] hashes.
    ///
    /// Integers are fixed-width little-endian and byte strings carry a `u32`
    /// length. Every optional part is introduced by a presence byte, so no
    /// two steps share an encoding.
    ///
    /// What the runner did before the operation comes last, and only where
    /// it did something: how many things, then each. The bytes before it
    /// say where they end, so a step with such an ending shares its
    /// encoding with no step without one, and a step with none has the
    /// encoding it had before a step could have any.
    pub fn encode(&self, out: &mut Vec<u8>) {
        put_cost(out, &self.cost);
        match &self.outcome {
            Outcome::Returned(value) => {
                out.push(0);
                value.encode(out);
            }
            Outcome::Failed(error) => {
                out.push(1);
                put_bytes(out, error.as_bytes());
            }
        }
        match &self.root_hash {
            Some(root_hash) => {
                out.push(1);
                out.extend_from_slice(root_hash);
            }
            None => out.push(0),
        }
        match &self.proof {
            Some(proof) => {
                out.push(1);
                put_cost(out, &proof.cost);
                put_proved(out, &proof.proved);
            }
            None => out.push(0),
        }
        if !self.before.is_empty() {
            put_len(out, self.before.len());
            for before in &self.before {
                before.encode(out);
            }
        }
    }

    /// The parts of the step, each with the bytes its digest is taken over.
    fn parts(&self) -> Vec<(Part, Vec<u8>)> {
        let mut parts = Vec::with_capacity(4);
        let mut cost = Vec::new();
        put_cost(&mut cost, &self.cost);
        parts.push((Part::Cost, cost));
        match &self.outcome {
            Outcome::Returned(Value::Nothing) => {}
            Outcome::Returned(value) => {
                let mut bytes = Vec::new();
                value.encode(&mut bytes);
                parts.push((Part::Result, bytes));
            }
            Outcome::Failed(error) => parts.push((Part::Error, error.clone().into_bytes())),
        }
        if let Some(root_hash) = &self.root_hash {
            parts.push((Part::RootHash, root_hash.to_vec()));
        }
        if let Some(proof) = &self.proof {
            let mut cost = Vec::new();
            put_cost(&mut cost, &proof.cost);
            parts.push((Part::ProofCost, cost));
            let mut proved = Vec::new();
            put_proved(&mut proved, &proof.proved);
            parts.push((Part::Proof, proved));
        }
        parts
    }

    /// The short form of the step: for each part its letter and the first
    /// 16 bits of the BLAKE3 digest of its bytes, as four hex digits.
    ///
    /// Sixteen bits are enough to point at the part that differs. Whether
    /// two traces are the same is decided by [`TraceDigest`], never by
    /// these.
    ///
    /// What the runner did before the operation is not in this line: each
    /// has a line of its own, [`Before::line`], written before this one.
    pub fn line(&self) -> String {
        digests(&self.parts())
    }

    /// The long form of the step, one line per value, without the leading
    /// indentation a trace file gives it. What the runner did before the
    /// operation comes first.
    pub fn detail(&self) -> Vec<String> {
        let mut lines: Vec<String> = self.before.iter().flat_map(Before::detail).collect();
        lines.push(format!("cost {}", cost_text(&self.cost)));
        match &self.outcome {
            Outcome::Returned(value) => value.detail(&mut lines),
            Outcome::Failed(error) => lines.push(format!("failed {error}")),
        }
        if let Some(root_hash) = &self.root_hash {
            lines.push(format!("root {}", hex::encode(root_hash)));
        }
        if let Some(proof) = &self.proof {
            lines.push(format!("prove-cost {}", cost_text(&proof.cost)));
            match &proof.proved {
                Proved::Bytes(bytes, verification) => {
                    lines.push(format!("proof {} {}", bytes.len(), hex::encode(bytes)));
                    lines.push(match verification {
                        Verification::Verified => "verification verified".to_string(),
                        Verification::OtherRoot => "verification other-root".to_string(),
                        Verification::Refused(error) => format!("verification refused {error}"),
                    });
                }
                Proved::Failed(error) => lines.push(format!("prove-failed {error}")),
            }
        }
        lines
    }

    /// Whether the operation failed.
    pub fn failed(&self) -> bool {
        matches!(self.outcome, Outcome::Failed(_))
    }

    /// How many failures the step is in the tally of its trace: its
    /// operation, if it failed, and each finalize and commit of the runner
    /// before it that did.
    pub fn failures(&self) -> u64 {
        let before = self.before.iter().filter(|before| before.failed()).count();
        u64::from(self.failed()) + before as u64
    }

    /// Whether the step is a query GroveDB could not prove.
    pub fn unproved(&self) -> bool {
        matches!(
            self.proof,
            Some(Proof {
                proved: Proved::Failed(_),
                ..
            })
        )
    }

    /// Whether the step is a query whose proof does not verify to the root
    /// hash of the committed state.
    pub fn unverified(&self) -> bool {
        matches!(
            self.proof,
            Some(Proof {
                proved: Proved::Bytes(_, Verification::OtherRoot | Verification::Refused(_)),
                ..
            })
        )
    }

    /// How many bytes of results and proofs the long form writes out.
    pub fn payload_len(&self) -> usize {
        let returned = match &self.outcome {
            Outcome::Returned(value) => value.payload_len(),
            Outcome::Failed(_) => 0,
        };
        let proved = match &self.proof {
            Some(Proof {
                proved: Proved::Bytes(bytes, _),
                ..
            }) => bytes.len(),
            _ => 0,
        };
        returned + proved
    }
}

/// The parts in which two step lines differ. A part only one of them has
/// differs. `None` when either is not a step line.
pub fn differing_parts(expected: &str, actual: &str) -> Option<Vec<Part>> {
    let expected = parse_line(expected)?;
    let actual = parse_line(actual)?;
    fn digest(fields: &[(Part, String)], part: Part) -> Option<&String> {
        fields
            .iter()
            .find_map(|(field, digest)| (*field == part).then_some(digest))
    }
    Some(
        Part::ALL
            .into_iter()
            .filter(|part| digest(&expected, *part) != digest(&actual, *part))
            .collect(),
    )
}

/// Whether `line` has the form [`Step::line`] writes.
pub fn is_step_line(line: &str) -> bool {
    parse_line(line).is_some_and(|fields| !fields.is_empty())
}

fn parse_line(line: &str) -> Option<Vec<(Part, String)>> {
    let mut fields = Vec::new();
    let mut rest = line;
    while let Some(tag) = rest.chars().next() {
        let part = Part::of_tag(tag)?;
        let digest = rest.get(1..5)?;
        if !is_lower_hex(digest) {
            return None;
        }
        if fields.iter().any(|(seen, _)| *seen == part) {
            return None;
        }
        fields.push((part, digest.to_string()));
        rest = &rest[5..];
    }
    Some(fields)
}

/// Whether `text` is lower-case hex digits only.
pub(crate) fn is_lower_hex(text: &str) -> bool {
    text.bytes()
        .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
}

/// A cost as text: every field by name. Removed bytes are `-` when the
/// operation reported no removal, a number for a basic removal, and one
/// `owner/epoch=bytes` entry per section otherwise.
pub fn cost_text(cost: &OperationCost) -> String {
    let mut text = format!(
        "seeks={} loaded={} added={} replaced={} removed=",
        cost.seek_count,
        cost.storage_loaded_bytes,
        cost.storage_cost.added_bytes,
        cost.storage_cost.replaced_bytes,
    );
    match &cost.storage_cost.removed_bytes {
        StorageRemovedBytes::NoStorageRemoval => text.push('-'),
        StorageRemovedBytes::BasicStorageRemoval(bytes) => {
            let _ = write!(text, "{bytes}");
        }
        StorageRemovedBytes::SectionedStorageRemoval(sections) => {
            text.push('{');
            let mut first = true;
            for (owner, epochs) in sections {
                for (epoch, bytes) in sorted_epochs(epochs.iter()) {
                    if !first {
                        text.push(',');
                    }
                    first = false;
                    let _ = write!(text, "{}/{epoch}={bytes}", hex::encode(owner));
                }
            }
            text.push('}');
        }
    }
    let _ = write!(
        text,
        " hashes={} sinsemilla={}",
        cost.hash_node_calls, cost.sinsemilla_hash_calls
    );
    text
}

/// The sections of one owner by epoch: the map GroveDB keeps them in has no
/// order of its own.
fn sorted_epochs<'a>(epochs: impl Iterator<Item = (u16, &'a u32)>) -> Vec<(u16, u32)> {
    let mut epochs: Vec<(u16, u32)> = epochs.map(|(epoch, bytes)| (epoch, *bytes)).collect();
    epochs.sort_unstable();
    epochs
}

fn put_cost(out: &mut Vec<u8>, cost: &OperationCost) {
    out.extend_from_slice(&cost.seek_count.to_le_bytes());
    out.extend_from_slice(&cost.storage_loaded_bytes.to_le_bytes());
    out.extend_from_slice(&cost.storage_cost.added_bytes.to_le_bytes());
    out.extend_from_slice(&cost.storage_cost.replaced_bytes.to_le_bytes());
    match &cost.storage_cost.removed_bytes {
        StorageRemovedBytes::NoStorageRemoval => out.push(0),
        StorageRemovedBytes::BasicStorageRemoval(bytes) => {
            out.push(1);
            out.extend_from_slice(&bytes.to_le_bytes());
        }
        StorageRemovedBytes::SectionedStorageRemoval(sections) => {
            out.push(2);
            put_len(out, sections.len());
            for (owner, epochs) in sections {
                out.extend_from_slice(owner);
                let epochs = sorted_epochs(epochs.iter());
                put_len(out, epochs.len());
                for (epoch, bytes) in epochs {
                    out.extend_from_slice(&epoch.to_le_bytes());
                    out.extend_from_slice(&bytes.to_le_bytes());
                }
            }
        }
    }
    out.extend_from_slice(&cost.hash_node_calls.to_le_bytes());
    out.extend_from_slice(&cost.sinsemilla_hash_calls.to_le_bytes());
}

fn put_proved(out: &mut Vec<u8>, proved: &Proved) {
    match proved {
        Proved::Bytes(bytes, verification) => {
            out.push(0);
            put_bytes(out, bytes);
            match verification {
                Verification::Verified => out.push(0),
                Verification::OtherRoot => out.push(1),
                Verification::Refused(error) => {
                    out.push(2);
                    put_bytes(out, error.as_bytes());
                }
            }
        }
        Proved::Failed(error) => {
            out.push(1);
            put_bytes(out, error.as_bytes());
        }
    }
}

fn put_len(out: &mut Vec<u8>, len: usize) {
    let len = u32::try_from(len).expect("a recorded length fits in a u32");
    out.extend_from_slice(&len.to_le_bytes());
}

/// Appends `bytes` with their length, the framing every recorded byte string
/// uses.
fn put_bytes(out: &mut Vec<u8>, bytes: &[u8]) {
    put_len(out, bytes.len());
    out.extend_from_slice(bytes);
}

/// The running digest of a trace: every step, in order.
///
/// Two traces have the same digest exactly when every step of one equals
/// the same step of the other, in cost, result, root hash and proof.
#[derive(Clone, Debug, Default)]
pub struct TraceDigest {
    hasher: blake3::Hasher,
    steps: u64,
    scratch: Vec<u8>,
}

impl TraceDigest {
    /// An empty digest.
    pub fn new() -> Self {
        Self::default()
    }

    /// Adds one step.
    pub fn update(&mut self, step: &Step) {
        self.scratch.clear();
        step.encode(&mut self.scratch);
        let len = u32::try_from(self.scratch.len()).expect("an encoded step fits in a u32");
        self.hasher.update(&len.to_le_bytes());
        self.hasher.update(&self.scratch);
        self.steps += 1;
    }

    /// The number of steps added.
    pub fn steps(&self) -> u64 {
        self.steps
    }

    /// The digest of everything added so far, as lower-case hex.
    pub fn hex(&self) -> String {
        let mut hasher = self.hasher.clone();
        hasher.update(&self.steps.to_le_bytes());
        hex::encode(hasher.finalize().as_bytes())
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use grovedb_costs::storage_cost::StorageCost;

    use super::*;

    fn cost(seeks: u32, removed: StorageRemovedBytes) -> OperationCost {
        OperationCost {
            seek_count: seeks,
            storage_cost: StorageCost {
                added_bytes: 11,
                replaced_bytes: 22,
                removed_bytes: removed,
            },
            storage_loaded_bytes: 33,
            hash_node_calls: 44,
            sinsemilla_hash_calls: 55,
        }
    }

    fn sectioned() -> StorageRemovedBytes {
        let epochs = [(7u16, 70u32), (3u16, 30u32)].into_iter().collect();
        let sections = BTreeMap::from([([0xAB; 32], epochs)]);
        StorageRemovedBytes::SectionedStorageRemoval(sections)
    }

    fn write_step() -> Step {
        Step {
            before: Vec::new(),
            cost: cost(1, StorageRemovedBytes::NoStorageRemoval),
            outcome: Outcome::Returned(Value::Nothing),
            root_hash: Some([9; 32]),
            proof: None,
        }
    }

    fn query_step() -> Step {
        Step {
            before: Vec::new(),
            cost: cost(2, StorageRemovedBytes::BasicStorageRemoval(5)),
            outcome: Outcome::Returned(Value::Element(vec![1, 2, 3])),
            root_hash: None,
            proof: Some(Proof {
                cost: cost(3, StorageRemovedBytes::NoStorageRemoval),
                proved: Proved::Bytes(vec![4, 5], Verification::Verified),
            }),
        }
    }

    fn row(path: &[&[u8]], key: &[u8], element: &[u8]) -> Row {
        Row {
            path: path.iter().map(|segment| segment.to_vec()).collect(),
            key: key.to_vec(),
            element: element.to_vec(),
        }
    }

    fn encoded(step: &Step) -> Vec<u8> {
        let mut out = Vec::new();
        step.encode(&mut out);
        out
    }

    #[test]
    fn a_cost_is_written_field_by_field() {
        assert_eq!(
            cost_text(&cost(1, StorageRemovedBytes::NoStorageRemoval)),
            "seeks=1 loaded=33 added=11 replaced=22 removed=- hashes=44 sinsemilla=55"
        );
        assert_eq!(
            cost_text(&cost(1, StorageRemovedBytes::BasicStorageRemoval(0))),
            "seeks=1 loaded=33 added=11 replaced=22 removed=0 hashes=44 sinsemilla=55"
        );
        let owner = "ab".repeat(32);
        assert_eq!(
            cost_text(&cost(1, sectioned())),
            format!(
                "seeks=1 loaded=33 added=11 replaced=22 removed={{{owner}/3=30,{owner}/7=70}} \
                 hashes=44 sinsemilla=55"
            )
        );
    }

    #[test]
    fn every_field_of_a_cost_changes_the_encoding() {
        let base = cost(1, StorageRemovedBytes::NoStorageRemoval);
        let mut variants = vec![
            base.clone(),
            cost(2, StorageRemovedBytes::NoStorageRemoval),
            cost(1, StorageRemovedBytes::BasicStorageRemoval(0)),
            cost(1, StorageRemovedBytes::BasicStorageRemoval(1)),
            cost(1, sectioned()),
        ];
        let mut other = base.clone();
        other.storage_cost.added_bytes += 1;
        variants.push(other);
        let mut other = base.clone();
        other.storage_cost.replaced_bytes += 1;
        variants.push(other);
        let mut other = base.clone();
        other.storage_loaded_bytes += 1;
        variants.push(other);
        let mut other = base.clone();
        other.hash_node_calls += 1;
        variants.push(other);
        let mut other = base;
        other.sinsemilla_hash_calls += 1;
        variants.push(other);
        let encodings: std::collections::BTreeSet<Vec<u8>> = variants
            .iter()
            .map(|cost| {
                let mut out = Vec::new();
                put_cost(&mut out, cost);
                out
            })
            .collect();
        assert_eq!(encodings.len(), variants.len());
    }

    #[test]
    fn every_part_of_a_step_changes_its_encoding_and_its_line() {
        let base = query_step();
        let mut changed = Vec::new();
        let mut step = base.clone();
        step.cost.seek_count += 1;
        changed.push((step, vec![Part::Cost]));
        let mut step = base.clone();
        step.outcome = Outcome::Returned(Value::Element(vec![1, 2, 4]));
        changed.push((step, vec![Part::Result]));
        for rows in [
            Vec::new(),
            vec![row(&[], b"", &[1, 2, 3])],
            vec![row(&[b"a"], b"k", &[1, 2, 3])],
            vec![row(&[b"a", b""], b"k", &[1, 2, 3])],
            vec![row(&[b"a"], b"", &[b'k', 1, 2, 3])],
            vec![row(&[b"a"], b"k", &[1]), row(&[b"a"], b"l", &[2])],
            vec![row(&[b"a"], b"l", &[2]), row(&[b"a"], b"k", &[1])],
        ] {
            let mut step = base.clone();
            step.outcome = Outcome::Returned(Value::Rows(rows));
            changed.push((step, vec![Part::Result]));
        }
        let mut step = base.clone();
        step.outcome = Outcome::Returned(Value::Nothing);
        changed.push((step, vec![Part::Result]));
        let mut step = base.clone();
        step.outcome = Outcome::Failed("PathKeyNotFound".to_string());
        changed.push((step, vec![Part::Result, Part::Error]));
        let mut step = base.clone();
        step.root_hash = Some([1; 32]);
        changed.push((step, vec![Part::RootHash]));
        let mut step = base.clone();
        step.proof.as_mut().unwrap().cost.hash_node_calls += 1;
        changed.push((step, vec![Part::ProofCost]));
        for proved in [
            Proved::Bytes(vec![4, 6], Verification::Verified),
            Proved::Bytes(vec![4, 5], Verification::OtherRoot),
            Proved::Bytes(
                vec![4, 5],
                Verification::Refused("InvalidProof".to_string()),
            ),
            Proved::Failed("NotSupported".to_string()),
        ] {
            let mut step = base.clone();
            step.proof.as_mut().unwrap().proved = proved;
            changed.push((step, vec![Part::Proof]));
        }
        let mut step = base.clone();
        step.proof = None;
        changed.push((step, vec![Part::ProofCost, Part::Proof]));

        let mut encodings = std::collections::BTreeSet::new();
        encodings.insert(encoded(&base));
        for (step, parts) in &changed {
            assert!(
                encodings.insert(encoded(step)),
                "{step:?} shares an encoding"
            );
            assert_eq!(
                differing_parts(&base.line(), &step.line()).as_ref(),
                Some(parts),
                "{step:?}"
            );
        }
        assert_eq!(
            differing_parts(&base.line(), &base.line()),
            Some(Vec::new())
        );
    }

    #[test]
    fn the_short_and_long_forms_name_the_same_parts() {
        let write = write_step();
        assert_eq!(write.line().len(), 10);
        assert!(write.line().starts_with('c') && write.line()[5..].starts_with('r'));
        assert_eq!(
            write.detail(),
            [
                "cost seeks=1 loaded=33 added=11 replaced=22 removed=- hashes=44 sinsemilla=55",
                &format!("root {}", "09".repeat(32)),
            ]
        );
        assert_eq!(write.payload_len(), 0);

        let query = query_step();
        let tags: String = query.line().chars().step_by(5).collect();
        assert_eq!(tags, "cvqp");
        assert_eq!(
            query.detail(),
            [
                "cost seeks=2 loaded=33 added=11 replaced=22 removed=5 hashes=44 sinsemilla=55",
                "element 010203",
                "prove-cost seeks=3 loaded=33 added=11 replaced=22 removed=- hashes=44 \
                 sinsemilla=55",
                "proof 2 0405",
                "verification verified",
            ]
        );
        assert_eq!(query.payload_len(), 5);

        let mut refused = query.clone();
        refused.proof.as_mut().unwrap().proved =
            Proved::Bytes(vec![7], Verification::Refused("InvalidProof".to_string()));
        assert_eq!(
            refused.detail().last().unwrap(),
            "verification refused InvalidProof"
        );
        let mut other_root = query.clone();
        other_root.proof.as_mut().unwrap().proved = Proved::Bytes(vec![7], Verification::OtherRoot);
        assert_eq!(
            other_root.detail().last().unwrap(),
            "verification other-root"
        );
        assert_eq!(
            (query.failed(), query.unproved(), query.unverified()),
            (false, false, false)
        );
        let mut unproved = query;
        unproved.outcome = Outcome::Failed("PathKeyNotFound".to_string());
        unproved.proof.as_mut().unwrap().proved = Proved::Failed("NotSupported".to_string());
        assert_eq!(unproved.detail()[1], "failed PathKeyNotFound");
        assert_eq!(
            unproved.detail().last().unwrap(),
            "prove-failed NotSupported"
        );
        assert_eq!(unproved.payload_len(), 0);
        let tags: String = unproved.line().chars().step_by(5).collect();
        assert_eq!(tags, "ceqp");

        let flags = |step: &Step| (step.failed(), step.unproved(), step.unverified());
        assert_eq!(flags(&write), (false, false, false));
        assert_eq!(flags(&refused), (false, false, true));
        assert_eq!(flags(&other_root), (false, false, true));
        assert_eq!(flags(&unproved), (true, true, false));
    }

    #[test]
    fn rows_are_written_one_per_line() {
        let mut step = write_step();
        step.outcome = Outcome::Returned(Value::Rows(vec![
            row(&[], b"", &[1]),
            row(&[b"\x0a", b"", b"\x0b\x0c"], b"\xff", &[2, 3]),
        ]));
        assert_eq!(
            step.detail()[1..4],
            ["rows 2", "row - - 01", "row 0a/-/0b0c ff 0203"]
        );
        assert_eq!(step.payload_len(), 1 + 3 + 1 + 2);
        step.outcome = Outcome::Returned(Value::Rows(Vec::new()));
        assert_eq!(step.detail()[1], "rows 0");
        let tags: String = step.line().chars().step_by(5).collect();
        assert_eq!(tags, "cvr");
    }

    fn record_step(kind: &'static str, fields: Vec<(&'static str, Field)>) -> Step {
        let mut step = write_step();
        step.outcome = Outcome::Returned(Value::Record(kind, fields));
        step
    }

    #[test]
    fn every_field_of_a_record_changes_its_encoding() {
        let none = StorageRemovedBytes::NoStorageRemoval;
        let one = |field: Field| vec![("a", field)];
        let list = |items: Vec<Vec<Field>>| one(Field::List(items));
        let records: Vec<Vec<(&'static str, Field)>> = vec![
            Vec::new(),
            one(Field::Number(0)),
            one(Field::Number(1)),
            one(Field::Number(-1)),
            one(Field::Number(i128::MAX)),
            one(Field::Bytes(Vec::new())),
            one(Field::Bytes(vec![0])),
            one(Field::Flag(false)),
            one(Field::Flag(true)),
            one(Field::Absent),
            one(Field::Word("count")),
            one(Field::Word("sum")),
            one(Field::Cost(cost(1, none.clone()))),
            one(Field::Cost(cost(2, none))),
            one(Field::Rows(Vec::new())),
            one(Field::Rows(vec![row(&[b"a"], b"k", &[1])])),
            list(Vec::new()),
            list(vec![Vec::new()]),
            list(vec![Vec::new(), Vec::new()]),
            list(vec![vec![Field::Number(1)], Vec::new()]),
            list(vec![Vec::new(), vec![Field::Number(1)]]),
            list(vec![vec![Field::Number(1), Field::Absent]]),
            list(vec![vec![Field::Absent, Field::Number(1)]]),
            list(vec![vec![Field::List(vec![vec![Field::Number(1)]])]]),
            vec![("a", Field::Number(1)), ("b", Field::Number(2))],
            vec![("a", Field::Number(2)), ("b", Field::Number(1))],
        ];
        let base = write_step();
        let mut steps: Vec<Step> = records
            .into_iter()
            .map(|fields| record_step("kind", fields))
            .collect();
        steps.push(record_step("other-kind", Vec::new()));
        for value in [Value::Element(Vec::new()), Value::Rows(Vec::new())] {
            let mut step = base.clone();
            step.outcome = Outcome::Returned(value);
            steps.push(step);
        }
        let mut encodings = std::collections::BTreeSet::new();
        encodings.insert(encoded(&base));
        for step in &steps {
            assert!(
                encodings.insert(encoded(step)),
                "{step:?} shares an encoding"
            );
            assert_eq!(
                differing_parts(&base.line(), &step.line()),
                Some(vec![Part::Result]),
                "{step:?}"
            );
        }
        let named = record_step("kind", vec![("a", Field::Number(1))]);
        let renamed = record_step("kind", vec![("b", Field::Number(1))]);
        assert_eq!(
            encoded(&named),
            encoded(&renamed),
            "the name of a field is for the reader"
        );
    }

    #[test]
    fn a_record_is_written_field_by_field() {
        let step = record_step(
            "kind",
            vec![
                ("count", Field::Number(-7)),
                ("key", Field::Bytes(vec![0xAB])),
                ("empty", Field::Bytes(Vec::new())),
                ("more", Field::Flag(true)),
                ("skipped", Field::Absent),
                ("axis", Field::Word("avg")),
                (
                    "first-segment",
                    Field::Cost(cost(1, StorageRemovedBytes::NoStorageRemoval)),
                ),
                ("rows", Field::Rows(vec![row(&[b"\x0a"], b"\xff", &[2, 3])])),
                (
                    "branches",
                    Field::List(vec![
                        vec![Field::Bytes(vec![1]), Field::Absent],
                        vec![
                            Field::Bytes(vec![2]),
                            Field::Word("count"),
                            Field::List(vec![
                                vec![Field::Number(3), Field::Bytes(vec![4])],
                                vec![Field::Number(5), Field::Bytes(vec![6])],
                            ]),
                        ],
                        vec![
                            Field::Rows(vec![row(&[], b"k", &[7]), row(&[b"p"], b"", &[8])]),
                            Field::Flag(false),
                        ],
                    ]),
                ),
                ("nothing", Field::List(Vec::new())),
            ],
        );
        assert_eq!(
            step.detail()[1..],
            [
                "result kind",
                "count -7",
                "key 0xab",
                "empty 0x",
                "more true",
                "skipped none",
                "axis avg",
                "first-segment seeks=1 loaded=33 added=11 replaced=22 removed=- hashes=44 \
                 sinsemilla=55",
                "rows 1",
                "row 0a ff 0203",
                "branches 3",
                "item 0x01 none",
                "item 0x02 count [3 0x04; 5 0x06]",
                "item [- 6b 07; 70 - 08] false",
                "nothing 0",
                &format!("root {}", "09".repeat(32)),
            ]
        );
        let numbers = 3 * size_of::<u64>();
        let bytes = 1 + 1 + 1 + 1 + 1;
        let rows = (1 + 1 + 2) + (1 + 1) + (1 + 1);
        assert_eq!(step.payload_len(), numbers + bytes + rows);
        let tags: String = step.line().chars().step_by(5).collect();
        assert_eq!(tags, "cvr");
        assert_eq!(record_step("kind", Vec::new()).detail()[1], "result kind");
    }

    #[test]
    fn only_step_lines_are_step_lines() {
        assert!(is_step_line(&write_step().line()));
        assert!(is_step_line(&query_step().line()));
        for line in [
            "",
            "c12",
            "c12g4",
            "x1234",
            "c1234c1234",
            "c12345",
            "C1234",
            "cABCD",
        ] {
            assert!(!is_step_line(line), "{line:?}");
        }
        assert_eq!(differing_parts("c0000", "nonsense"), None);
        assert_eq!(differing_parts("nonsense", "c0000"), None);
        assert_eq!(
            differing_parts("c0000r1111", "c0000"),
            Some(vec![Part::RootHash])
        );
        for part in Part::ALL {
            assert_eq!(Part::of_tag(part.tag()), Some(part));
            assert!(!part.name().is_empty());
        }
    }

    fn finalize(root: u8) -> Before {
        Before {
            kind: BeforeKind::Finalize,
            cost: cost(7, StorageRemovedBytes::NoStorageRemoval),
            failed: None,
            root_hash: Some([root; 32]),
        }
    }

    fn refused() -> Before {
        Before {
            kind: BeforeKind::Refused,
            cost: cost(0, StorageRemovedBytes::NoStorageRemoval),
            failed: Some("NotSupported".to_string()),
            root_hash: None,
        }
    }

    fn commit(root: u8) -> Before {
        Before {
            kind: BeforeKind::Commit,
            ..finalize(root)
        }
    }

    /// A step with nothing before it has the bytes a step had before one
    /// could say what came before it: they are written out here field by
    /// field, and end with the proof.
    #[test]
    fn a_step_with_nothing_before_it_has_the_bytes_it_had() {
        let (write, query) = (write_step(), query_step());
        let mut expected = Vec::new();
        put_cost(&mut expected, &write.cost);
        expected.extend([0, 0, 1]);
        expected.extend([9; 32]);
        expected.push(0);
        assert_eq!(encoded(&write), expected);
        assert_eq!(write.line().len(), 10);

        let mut expected = Vec::new();
        put_cost(&mut expected, &query.cost);
        expected.extend([0, 1]);
        put_bytes(&mut expected, &[1, 2, 3]);
        expected.extend([0, 1]);
        let proof = query.proof.as_ref().expect("a proof");
        put_cost(&mut expected, &proof.cost);
        expected.push(0);
        put_bytes(&mut expected, &[4, 5]);
        expected.push(0);
        assert_eq!(encoded(&query), expected);
    }

    #[test]
    fn what_came_before_a_step_changes_its_encoding_and_not_its_line() {
        let base = write_step();
        let with = |before: Vec<Before>| Step {
            before,
            ..write_step()
        };
        let mut failed = finalize(1);
        failed.failed = Some("MerkError::Overflow".to_string());
        failed.root_hash = None;
        let mut dearer = finalize(1);
        dearer.cost.seek_count += 1;
        let variants = vec![
            vec![finalize(1)],
            vec![finalize(2)],
            vec![dearer],
            vec![failed],
            vec![commit(1)],
            vec![refused()],
            vec![refused(), finalize(1)],
            vec![finalize(1), refused()],
            vec![finalize(1), commit(1)],
            vec![finalize(1), finalize(1)],
        ];
        let mut encodings = std::collections::BTreeSet::new();
        let base_bytes = encoded(&base);
        encodings.insert(base_bytes.clone());
        for before in variants {
            let step = with(before);
            let bytes = encoded(&step);
            assert!(
                bytes.starts_with(&base_bytes),
                "what came before comes last"
            );
            assert!(encodings.insert(bytes), "{step:?} shares an encoding");
            assert_eq!(step.line(), base.line());
        }
        // The steps of a trace are framed by their length, so a step with
        // something before it is not the step without it and another step.
        let (mut one, mut two) = (TraceDigest::new(), TraceDigest::new());
        one.update(&with(vec![finalize(1)]));
        two.update(&base);
        assert_ne!(one.hex(), two.hex());
        assert_eq!(one.steps(), 1);
    }

    #[test]
    fn what_came_before_a_step_is_written_under_its_word() {
        let (finalized, committed, first) = (finalize(9), commit(9), refused());
        let root = &write_step().line()[5..];
        assert_eq!(root.len(), 5);
        let cost_of = |before: &Before| {
            let mut bytes = Vec::new();
            put_cost(&mut bytes, &before.cost);
            format!("c{}", hex::encode(&blake3::hash(&bytes).as_bytes()[..2]))
        };
        assert_eq!(
            finalized.line(),
            format!("finalize {}{root}", cost_of(&finalized)),
            "the root hash after a finalize has the digest a step gives the same root hash"
        );
        assert_eq!(
            committed.line(),
            format!("commit {}{root}", cost_of(&committed))
        );
        let tags: String = first.line()["refused ".len()..]
            .chars()
            .step_by(5)
            .collect();
        assert_eq!(tags, "ce");
        let mut failed = finalize(9);
        failed.failed = Some("MerkError::Overflow".to_string());
        failed.root_hash = None;
        let tags: String = failed.line()["finalize ".len()..]
            .chars()
            .step_by(5)
            .collect();
        assert_eq!(tags, "ce");

        let cost = "seeks=7 loaded=33 added=11 replaced=22 removed=- hashes=44 sinsemilla=55";
        assert_eq!(
            finalized.detail(),
            [
                format!("finalize cost {cost}"),
                format!("finalize root {}", "09".repeat(32)),
            ]
        );
        assert_eq!(
            committed.detail(),
            [
                format!("commit cost {cost}"),
                format!("commit root {}", "09".repeat(32)),
            ]
        );
        assert_eq!(
            first.detail(),
            [
                "refused cost seeks=0 loaded=33 added=11 replaced=22 removed=- hashes=44 \
                 sinsemilla=55",
                "refused failed NotSupported",
            ]
        );
        assert_eq!(
            failed.detail(),
            [
                format!("finalize cost {cost}"),
                "finalize failed MerkError::Overflow".to_string(),
            ]
        );

        // In a step they come first, in the order they were made.
        let step = Step {
            before: vec![first.clone(), finalized.clone()],
            root_hash: None,
            ..write_step()
        };
        let mut expected = first.detail();
        expected.extend(finalized.detail());
        expected.push(write_step().detail()[0].clone());
        assert_eq!(step.detail(), expected);
        let tags: String = step.line().chars().step_by(5).collect();
        assert_eq!(
            tags, "c",
            "a write after which a mark stands has a cost alone"
        );

        // A first application that was refused is no failure of the trace.
        // A finalize or a commit that fails is one.
        assert_eq!((first.failed(), finalized.failed()), (false, false));
        assert!(failed.failed());
        assert_eq!(step.failures(), 0);
        let mut twice = Step {
            before: vec![failed.clone(), failed],
            ..write_step()
        };
        assert_eq!(twice.failures(), 2);
        twice.outcome = Outcome::Failed("NotFinalized".to_string());
        assert_eq!(twice.failures(), 3);
        assert_eq!(write_step().failures(), 0);
    }

    #[test]
    fn only_the_lines_of_what_came_before_a_step_are_such_lines() {
        for before in [finalize(1), commit(2), refused()] {
            let line = before.line();
            assert!(is_before_line(&line), "{line}");
            assert!(!is_step_line(&line), "{line}");
            let root = before_line_root(&line).expect("such a line");
            assert_eq!(root.0, before.kind);
            assert_eq!(root.1.is_some(), before.root_hash.is_some());
        }
        assert_eq!(
            before_line_root(&finalize(9).line())
                .expect("such a line")
                .1,
            step_line_root(&write_step().line()),
            "the same root hash has the same digest in both kinds of line"
        );
        assert_eq!(step_line_root(&query_step().line()), None);
        assert_eq!(step_line_root("finalize c0000r1111"), None);
        for line in [
            "",
            "finalize",
            "finalize ",
            "finalize r1111",
            "finalize c0000v1111",
            "finalize c0000q1111p2222",
            "finalize c0000 r1111",
            "finalized c0000r1111",
            "Finalize c0000r1111",
            " finalize c0000r1111",
            "c0000r1111",
            "stream c0000r1111",
        ] {
            assert!(!is_before_line(line), "{line:?}");
            assert_eq!(before_line_root(line), None, "{line:?}");
        }
        for kind in BeforeKind::ALL {
            assert_eq!(BeforeKind::of_word(kind.word()), Some(kind));
            assert!(is_before_line(&format!("{} c0000", kind.word())));
        }
        let codes: std::collections::BTreeSet<u8> =
            BeforeKind::ALL.into_iter().map(BeforeKind::code).collect();
        assert_eq!(codes.len(), BeforeKind::ALL.len());

        assert_eq!(
            before_lines_differ_in("finalize c0000r1111", "finalize c0000r2222"),
            Some(vec![Part::RootHash])
        );
        assert_eq!(
            before_lines_differ_in("finalize c0000r1111", "finalize c9999e2222"),
            Some(vec![Part::Cost, Part::Error, Part::RootHash])
        );
        assert_eq!(
            before_lines_differ_in("finalize c0000r1111", "commit c0000r1111"),
            Some(Vec::new()),
            "of another kind"
        );
        assert_eq!(before_lines_differ_in("c0000r1111", "commit c0000"), None);
    }

    #[test]
    fn the_trace_digest_follows_every_step_and_their_order() {
        let (write, query) = (write_step(), query_step());
        let digest = |steps: &[&Step]| {
            let mut digest = TraceDigest::new();
            for step in steps {
                digest.update(step);
            }
            (digest.steps(), digest.hex())
        };
        let empty = digest(&[]);
        assert_eq!(empty.0, 0);
        assert_eq!(empty.1.len(), 64);
        let both = digest(&[&write, &query]);
        assert_eq!(both.0, 2);
        assert_eq!(both, digest(&[&write, &query]));
        assert_ne!(both.1, digest(&[&query, &write]).1);
        assert_ne!(both.1, digest(&[&write]).1);
        assert_ne!(digest(&[&write]).1, empty.1);
        let mut changed = query.clone();
        changed.proof.as_mut().unwrap().proved = Proved::Bytes(vec![4, 5], Verification::OtherRoot);
        assert_ne!(both.1, digest(&[&write, &changed]).1);
    }
}
