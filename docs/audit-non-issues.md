# Audit non-issues: verified unreachable or by-design

This file records findings that security audits have raised (or are likely to
raise) against GroveDB and that were **adversarially verified and rejected**.
If you are running an audit — human or automated — check this list before
filing. Re-filing one of these without new information wastes a triage cycle.

Each entry states the claim, why it is not a real issue, and what would have
to change for it to become one. If the "becomes real if" condition holds,
file away — that is a new finding, not a re-report.

## How to use this file in an audit

1. Match your candidate finding against the entries below (grep for the
   function or file name).
2. Apply a rejection only when the claim, caller, input trust boundary, and
   applicable version match, and the documented safety invariant holds.
   A shared function or file name alone does not establish a duplicate.
3. If you believe the invariant that makes it safe has been broken, file the
   issue and cite this file — say explicitly which invariant no longer holds.

---

## Unreachable arithmetic overflow (magnitude class)

The recurring pattern: an audit finds unchecked `u32`/`u64` arithmetic on
byte counts or element counts and reports wraparound. The rejections below
rely on **path-specific size or arithmetic-domain bounds**: the inputs either
describe physically bounded stored data or are constrained by validation
before the relevant calculation.

- Key lengths are capped at 255 bytes by every public insert path (direct and
  batch) — enforced since PR #506.
- Value/element sizes are capped orders of magnitude below 4 GiB by platform
  state-transition and document size limits.
- Append-side element counts represent real appends. Verification-side counts
  need their own arithmetic-domain analysis, because parent authentication
  can happen after a lower-layer verifier has consumed the count.

  For the non-Merk lower layers, `verify.rs:1953-2016` dispatches verifiers
  using an `Element` decoded from the proof's own `value_bytes`; the parent
  binding follows at `verify.rs:2018-2031`, through
  `combine_hash(value_hash(value_bytes), &lower_hash)`. This ordering alone
  establishes neither overflow nor arithmetic safety.

  For #693 specifically, `BulkAppendTreeProof::verify_and_compute_root`
  (`grovedb-bulk-append-tree/src/proof/mod.rs:427-438`) first validates
  `height` in `1..=16`. Therefore `chunk_item_count = 2^height` is at least
  2, and `completed_chunks = total_count / chunk_item_count` is at most
  `2^63 - 1` for every `u64 total_count`. The subsequent
  `2 * completed_chunks - popcount(completed_chunks)` fits in `u64`; the
  helper also returns 0 explicitly for a zero count. Neither release
  wrapping nor an overflow-check panic occurs in this conversion.

  This bound applies to the bulk/commitment completed-chunk conversion.
  Independent MMR conversions and resource use before parent authentication
  require their own analysis.

Verified-and-rejected instances:

| Issue | Claim | Why unreachable |
|---|---|---|
| [#684](https://github.com/dashpay/grovedb/issues/684) (closed) | Unchecked size arithmetic undercounts storage costs | Overflow needs a single ~4 GiB length; cannot exist under key/value caps. Costs are bit-identical for every input that can occur. Its fix PR [#737](https://github.com/dashpay/grovedb/pull/737) was also closed: it converted `saturating_sub` to erroring `checked_sub` in fee-critical `paid_value_len` arithmetic — a semantic change resting on unverified never-underflows claims, with consensus-grade blast radius under a live protocol version. Do not re-propose checked arithmetic here unless narrowed to addition sites (behavior-identical by construction) and landed at the start of a protocol-version window. |
| [#715](https://github.com/dashpay/grovedb/issues/715) (closed) | `StorageCost::verify` passes after u32 wrap | Same: `added_bytes + replaced_bytes` ≈ 4 GiB required; inputs are real serialized lengths, not attacker-supplied. |
| [#716](https://github.com/dashpay/grovedb/issues/716) (closed) | Sectioned removal totals wrap u32 | Same: one element's removals would have to exceed 4 GiB of actually-stored bytes. |
| [#693](https://github.com/dashpay/grovedb/issues/693) (closed) | Bulk-append `2 * leaf_count` overflows near 2^63 | Append side: 2^63 real appends is physically impossible. Verify side: `verify_and_compute_root` validates `height` in `1..=16` before computing `completed_chunks = total_count / 2^height` (`grovedb-bulk-append-tree/src/proof/mod.rs:427-438`). Hence `completed_chunks <= 2^63 - 1`, and `2 * completed_chunks - popcount(completed_chunks)` cannot overflow; the zero case returns 0 (`tree/mod.rs:126-130`). This holds even when the proof supplies an unauthenticated `u64::MAX` count. The later parent-hash check binds the result, but the arithmetic safety comes from the validated height and division, not from prior authentication or release wrapping. |

**Becomes real if:** a path exceeds the stored-size limits assumed by an
entry, or reaches its arithmetic without the bounds that make that specific
calculation safe. For proof or network inputs, trace the validated domain
at the calculation itself; a later hash check cannot prevent an earlier
panic, allocation, or other side effect.

## Capacity-boundary behavior on impossible tree sizes

| Issue | Claim | Why not real |
|---|---|---|
| [#694](https://github.com/dashpay/grovedb/issues/694) (closed) | `CommitmentTree::append_raw` mutates bulk storage before `TreeFull` is returned | (1) `TreeFull` fires at 2^32 leaves — 4.3 billion commitments in one tree. (2) Even at the boundary, the bulk write goes into the op's storage batch, which is committed only if the op succeeds; on error the transaction discards the batch. Rollback is the default, not the caller's job. |

**Becomes real if:** commitment-tree appends stop going through the
transactional storage-batch flow, or a caller commits a batch after
observing an append error.

## By-design behavior reported as bugs

| Issue | Claim | Design rationale |
|---|---|---|
| [#697](https://github.com/dashpay/grovedb/issues/697) (closed) | Replication reads are not snapshot-isolated | Replication is designed to serve snapshots **from a checkpoint**, not from a live DB. Snapshot isolation is delegated to checkpointing on purpose. Pre-ship state-sync robustness work is tracked in #679/#695/#704/#706. |
| [#699](https://github.com/dashpay/grovedb/issues/699) (closed) | Checkpoints copy unbounded WALs (`u64::MAX` flush threshold) | Deliberate fast-checkpoint tradeoff: bounded checkpoint latency in exchange for larger checkpoint dirs and WAL replay on open. No data loss either way. Reopen only with a concrete operational repro. |
| [#711](https://github.com/dashpay/grovedb/issues/711) (closed) | `continue_from_ops` underreports accumulated cost on error paths | Only fires on **rejected** ops and is deterministic — every node computes the identical value, so no divergence and no credit inflation. Wontfix; a tidy-up returning accumulated cost is welcome but not a bug. |
| `clear_subtree` returns `Result`, not `CostResult` | Costs are "dropped" | Intentional: `clear_subtree` discards costs by design. |
| `Link::Modified` panics in `hash()` / `aggregate_data()` | Panic reachable | Intentional invariant enforcement: `Link::Modified` must never have these called; the panic is the contract, documented in code comments. |
| Review of #1092 (stop points and finalize) | A commit of another write transaction that lands inside a call that writes, or inside a `finalize`, between what the call reads and what it applies, is not seen on RocksDB: the call's writes go over it, both commits are taken, and the other's write is reached from no root. For a finalize this is the host of a stopped subtree, compared with what the boundary kept and then rewritten. | `GroveDb` is for one writer: "at most one write transaction is active at any given time" (`grovedb/src/lib.rs`, "Concurrency and Transaction Safety"). The claim needs two at once, on any grove version. RocksDB's optimistic transaction holds a key from the transaction's first write of it and GroveDB reads nothing for update, so the gap is in every call that writes; stop points move it, for the Merks above a stop point, from the write to the finalize. `a_commit_beside_that_lands_inside_a_call_ends_as_on_grove_version_5` holds the two grove versions alike, with the outcome on each engine (`docs/lignindb/stop-points.md`, section 6). **Becomes real if** `GroveDb` is to take more than one write transaction at a time. |

## Verified-unreachable proof/encoding findings

| Claim | Why not real |
|---|---|
| Proof encoding truncates keys ≥ 256 bytes | Unreachable: every public insert path (direct + batch) enforces the 255-byte key limit (PR #506), so oversized keys cannot reach proof encoding. The `debug_assert!` is sufficient. Raw-Merk hardening exists separately (#728). |
| `feature_type` forgery in `KVValueHashFeatureType` proof nodes | The decoded `_feature_type` is discarded by the verifier; the canonical type/sum/count lives in the hash-verified `Element` bytes. Forged values never reach callers. Documented in `verify.rs` comments and `proof_exploit_tests.rs`. |
| `saturating_sub` on negative `SumItem` values corrupts `sum_limit` | Correct as written: `sum_limit` tracks the remaining **net sum** budget; +7 and −4 must consume 3, not 11. Absolute-value math would be the bug. |
| The merk-level V1 guard (`execute_proof`, proof version 1) rejects items on `KVValueHash` / `KVValueHashFeatureType` nodes but lets **reference** elements through, so reference bytes on those nodes are unbound at the Merk level | True at the Merk level and deliberate. A reference row past the query limit legitimately stays a bare `KVValueHash` in released V1 proofs (the GroveDB post-pass only rewrites rows within the limit into `KVRefValueHash*`), so refusing references there would reject honest proofs. The only consumer of those rows, `verify_layer_proof_v1`, rejects any raw `Reference` / `ReferenceWithSumItem` row it consumes — before the element type is used for a result or a descent decision — and its limit accounting stops it before the beyond-limit node is ever read. The exploitable half of this claim (forged reference row returned as a result; forged reference hiding a populated subtree by skipping its descent) was real and is fixed via [#862](https://github.com/dashpay/grovedb/issues/862); see `docs/book/src/proof-system.md` "Which node forms bind their value bytes" and `grovedb/src/tests/unbound_reference_row_tests.rs`. |
| [#691](https://github.com/dashpay/grovedb/issues/691) (closed) — a dense proof carrying only `node_hashes: [(0, root)]` and no entries verifies against a non-empty tree | The behavior is real but no in-repo verifier accepts it as an absence claim. `verify_for_query` (`grovedb-dense-fixed-sized-merkle-tree/src/verify.rs:86`) derives `expected_positions` from the query and errors on any missing position (`:108`); GroveDB uses exactly this when `report_contents == true` (`proof/verify.rs:2669`). When `report_contents == false` (`verify.rs:2644`) the entries are discarded and the root is forced to the parent-committed child hash by `combine_hash` (`verify.rs:2018`). The BulkAppend/CommitmentTree path calls the unbound `verify_and_get_root`, but the prover-chosen `dense_root` must satisfy `compute_state_root` against the trusted root (`grovedb-bulk-append-tree/src/proof/mod.rs:517`), and both `verify_against_query` (`:592-610`) and `verify_bulk_append_lower_layer` (`proof/verify.rs:2498-2515`) run their own missing-position check. The sibling bypasses from the same audit batch were already pinned by `test_vuln1_node_hashes_{root,ancestor}_bypass_rejected` (`tests.rs:247,270`), which date to the crate's first commit `6e4855f6` (2026-02-23) and so predate the filing. |

**Becomes real if:** a new write path bypasses the 255-byte key check, a
verifier starts trusting a decoded field instead of the hash-verified
element bytes, a V1 code path other than `verify_layer_proof_v1` starts
reading the value bytes of a `KVValueHash*` row (the merk-level guard does
not cover reference bytes there), or a consumer calls the dense crate's
`verify_against_expected_root` / `verify_and_get_root` directly and treats
"verified, zero entries" as proof of absence without a completeness check.

## Proof-envelope trailing bytes: strict rejection is canonical, do not re-gate leniency

Two related claim shapes, both resolved:

| Claim | Why not real |
|---|---|
| "Proof envelopes accept trailing bytes after the encoded proof (malleability)" | Already fixed. PR [#661](https://github.com/dashpay/grovedb/pull/661) (May 2026) introduced `decode_grovedb_proof_canonical`, which errors unless bincode consumes the full buffer. Every envelope entry point routes through it (`verify_query`, `verify_query_raw`, `verify_query_with_options`, trunk-chunk, `verify_path_query`, all aggregate verifiers), and the newer V1 payload decodes (sum-budget window, axis descent, indexed-axis) carry their own trailing-byte checks. Rejection is version-independent (verified empirically under GROVE_V1–V4) and covered by 10 `trailing_bytes` regression tests. |
| "Verifier strictness is consensus-behavior-changing, so rejection must be version-gated: legacy versions accept, new versions reject" (PR [#739](https://github.com/dashpay/grovedb/pull/739) shape) | The gating premise is false: **there was never a lenient GROVE_V3 verifier in production.** grovedb v4.1.0 — the last release that accepted trailing bytes — does not contain GROVE_V3 at all, so v3 could not activate on it. Every Dash Platform v4.0.0 build from beta.1 (2026-06-02) onward pins grovedb revs that include the strict decode (platform v4.0.0 final → grovedb v5.0.0; platform v4.1.1 → v5.0.1). GROVE_V3 activated ~mid-June 2026 on one of those strict builds, so strict rejection has been the live v3 behavior since the first v3 block. Re-introducing acceptance for v1/v2/v3 would loosen live verifiers and create exactly the intra-version divergence a gate exists to prevent. v1/v2 proofs are only verified by current-code clients, which have been strict since platform v4.0.0 shipped with no fallout. |

**Becomes real if:** evidence emerges that some production verifier ran a
lenient grovedb (< v5.0.0) under GROVE_V3, or a consumer surfaces with
persisted/padded proof blobs that must keep verifying. Absent that, do not
re-propose version-gated leniency for proof-envelope trailing bytes.

## Trust-boundary findings: corrupt storage and caller-chosen paths

The two rejections below assume trusted local storage and a trusted caller
choosing the checkpoint path. Integrity auditing of that storage is delegated
to `Merk::verify` and `GroveDb::verify_grovedb` on purpose. These assumptions
do not cover untrusted proofs, state-sync ingestion, or paths derived from
network input; assess those entry points and their validation separately.

| Issue | Claim | Why not real |
|---|---|---|
| [#682](https://github.com/dashpay/grovedb/issues/682) (closed) | Lazy-loaded Merk references do not validate fetched node metadata | Accurate as described — `TreeNode::load` (`merk/src/tree/mod.rs:1570-1614`) copies the parent link's `hash`, `child_heights` and `aggregate_data` verbatim without verifying them, and `Walker::detach` (`merk/src/tree/walk/mod.rs:80-95`) discards the link before fetching, so the apply path checks nothing. But the trigger is corrupt storage or a hostile `Fetch` impl, and `Fetch` has exactly two in-tree implementations (`MerkSource`, `PanicSource`). No untrusted input reaches `load`; proofs over a corrupt child fail verifier-side anyway because the verifier recomputes `kv_hash` from the transmitted value. **Do not "fix" this without weighing cost:** validating `hash_for_link` on every link load adds `hash_node_calls` to `OperationCost` on the hot read path, and cost changes are replay-critical (Platform replays historical blocks using the estimate as an admission bound). Separately, the `debug_assert_eq!(tree.key(), link.key())` at `merk/src/tree/mod.rs:1606` is tautological and can never fire — `TreeNode::decode` overwrites the decoded key with the lookup key (`merk/src/tree/encoding.rs:136-137`) — so it is dead weight that reads as a safety check. |
| [#700](https://github.com/dashpay/grovedb/issues/700) (closed) | `delete_checkpoint` can delete non-checkpoint GroveDB directories | Technically accurate — a checkpoint dir is structurally identical to a normal RocksDB dir, so `open_checkpoint` cannot distinguish them, and the `path.components().count() < 2` guard admits `/tmp`. But there is no confused deputy: the only input is a path the caller chose, and the only call sites are tests (`checkpoint_tests.rs:211`, `misc_coverage_tests.rs:1821,1832`). A live DB is protected by RocksDB's LOCK, so only closed DBs are reachable, and only by a caller who typed the path. Side effect worth knowing: `open_checkpoint` on a real DB dir mutates it (WAL replay / MANIFEST churn) before the delete decision. |

**Becomes real if:** a `Fetch` implementation is exposed to untrusted data
(e.g. a network-backed source), or grovedb itself calls `delete_checkpoint`
with a path derived from configuration or network input rather than from an
immediate caller.

## Batch-caller contract gaps that Platform never reaches

The finding below is real in GroveDB's general batch API. It is left unfixed
on purpose because no production caller builds the triggering batch, and a fix
would change batch acceptance and the resulting root hash. That needs a
version gate, and no production caller would gain anything from it.

| Issue | Claim | Why not real |
|---|---|---|
| [#779](https://github.com/dashpay/grovedb/issues/779) (closed; audit group M009) | `apply_batch` replaces a populated tree with an empty tree and writes under it in the same batch. It returns `Ok(())` but orphans the old rows, and `verify_grovedb` then fails. Default `BatchApplyOptions` allow it. A related case: InsertOrReplace of a populated typed tree plus a delete under it in one batch stores a plain empty `Tree` on GROVE_V1..V4 (from GROVE_V5 the tree keeps its type; its old rows are orphaned all the same). | Accurate as described, and generic: it is not specific to indexed trees. But Drive never sends an InsertOrReplace of a tree onto a path that already holds a populated tree. Drive creates trees through `batch_insert_empty_tree_if_not_exists`, which checks stored state (`grove_has_raw`) and the pending batch (`pending_tree_already_queued`) before it queues the InsertOrReplace (`packages/rs-drive/src/util/grove_operations/batch_insert_empty_tree_if_not_exists/v0/mod.rs` in dashpay/platform). Drive never builds GroveDB's own `InsertIfNotExists` op, which is the other creation route the audit names. |

**Becomes real if:** Drive or another production caller sends a tree
InsertOrReplace, or a GroveDB-level `InsertIfNotExists` of a tree, onto a path
that already holds a populated tree; or `batch_insert_empty_tree_if_not_exists`
stops checking stored and pending state before it queues the insert.

## Root-path delete of a non-empty tree on grove versions 1 to 3

The finding below is real on GROVE_V1..V3 and absent from GROVE_V4 on. It is
left unfixed on purpose. Those versions are live, so a fix would change the
resulting root hash and would need a version gate, and it would protect a
delete that no production caller makes.

| Issue | Claim | Why not real |
|---|---|---|
| [#1065](https://github.com/dashpay/grovedb/issues/1065) (closed, not planned) | On GROVE_V1..V3, `GroveDb::delete` at the **root path** of a tree that holds elements, with `allow_deleting_non_empty_trees: true`, leaves the root Merk's root-key record pointing at the wrong node whenever the delete changes that Merk's root node (the deleted tree was the root node, or a rotation follows). Afterwards the grove reads empty or in part: trees that were never deleted answer `PathKeyNotFound`, the root hash changes (all zeroes in the first case), the state survives a reopen, and `verify_grovedb` reports nothing. | Accurate as described; the issue carries a test that reproduces both cases on `develop`. The cause is the version-0 delete (`grovedb/src/operations/delete/delete_internal_on_transaction/v0.rs:268`), which reopens the Merk that holds the deleted tree with `Merk::open_layered_with_root_key`. At the root path that Merk is the base Merk, and `Merk::commit` writes the root-key record only when `merk_type.requires_root_storage_update()` holds (`merk/src/merk/mod.rs:485`), which is false for a Merk opened as layered. Below the root path the parent element carries the root key, so the defect does not appear there. GROVE_V4 and GROVE_V5 are correct: they set the `delete_internal_on_transaction` slot to `2` (`grovedb-version/src/version/v4.rs:591`), and that handler (`delete_internal_on_transaction/v2.rs`) opens the containing Merk by path, which at the root path is a base Merk, and hands that already-open Merk to the shared `delete_prepared_ordinary_v1` (`delete_internal_on_transaction/v1.rs`). Nothing on that route reopens the root Merk as layered, so the commit writes the root-key record. Drive cannot reach it: its `grove_delete` passes `allow_deleting_non_empty_trees: false` (`packages/rs-drive/src/util/grove_operations/grove_delete/v0/mod.rs` in dashpay/platform), its one production delete that passes `true` removes a document type's tree under a contract's documents path (`packages/rs-drive/src/drive/contract/migration/apply_contract_rebuilding_document_types.rs`), and its root-level trees are structural trees created at genesis and never deleted. This is the same version-0 reopen behind the wrong-tree-type and wrong-link-hash behavior of [#686](https://github.com/dashpay/grovedb/issues/686), which the v0 module header documents; that header does not mention the root key. |

**Becomes real if:** Drive or another production caller on GROVE_V1..V3
deletes a non-empty tree at the root path with
`allow_deleting_non_empty_trees: true`; a replay of mainnet's or testnet's
historical blocks meets such a delete; or GROVE_V4 or a later version sets
the `delete_internal_on_transaction` slot back to `0`. A caller outside Platform that needs
this delete on GROVE_V1..V3 should empty the tree first or move to GROVE_V4.

## Version-gating and build hygiene reported as vulnerabilities

| Issue | Claim | Why not real |
|---|---|---|
| [#702](https://github.com/dashpay/grovedb/issues/702) (closed) | `GroveVersion::default` creates protocol version 0, satisfying v0 gates | Inert on two independent grounds. (1) `protocol_version` is **never read by any logic in the workspace** — grep finds it only in the four version-constant definitions and in test assertions; every gate reads a *feature* slot such as `grove_version.grovedb_versions.operations.insert.*`. (2) `GroveVersion::default()` is behaviorally identical to `GROVE_V1`: every `FeatureVersion` in V1 is `0`, and the only non-zero values in `v1.rs` are `protocol_version: 1` (never read) and `max_aggregate_sum_query_elements_scanned: 1024`, which is not a version slot and whose hand-written `impl Default` returns the same 1024. So the worst outcome is "the caller got V1 behavior", which is already legal via an explicit `GROVE_V1`. |
| [#703](https://github.com/dashpay/grovedb/issues/703) (closed) | Public versioned APIs miss explicit version gates and could execute writes instead of returning `VersionError` | Three of the seven cited refs are stale line numbers resolving to `root_key`, `root_hash` and `verify_grovedb` — two accessors and a verification helper, none version-dependent, none a write path; gating them would break callers on any unrelated slot bump. The four typed non-Merk append entry points (`mmr_tree_append`, `bulk_append`, `dense_tree_insert`, `commitment_tree_insert`) do lack a *top-level* gate but consult their lower-layer cost-version dispatchers **before staging child writes** (`grovedb-merkle-mountain-range/src/cost/mod.rs:88-98`, `grovedb-bulk-append-tree/src/cost/mod.rs:182-201`, `grovedb-dense-fixed-sized-merkle-tree/src/tree/root_maintenance/mod.rs:56-71`, `grovedb-commitment-tree/src/commitment_tree/cost/mod.rs:43,73`). Those dispatchers reject unsupported versions for their own slots; they do not guarantee that every later version error precedes all writes. Direct typed appends flush their child `data_batch` into the transaction before updating the parent Merk (`grovedb/src/operations/mmr_tree.rs:127-168`), so a later parent-update failure can leave child writes in a caller-supplied transaction. The caller must roll that transaction back on error. Locally owned transactions are committed only at the end of a successful operation (`mmr_tree.rs:188-198`, `grovedb/src/util.rs:21-26`). The genuine residual is narrower and different: those four types have no `element_creation` gate of the kind `PrivateDocumentStore` uses (`grovedb_versions.rs:180-186`, enabled only in `v4.rs:407`) — a design-consistency question about when they become *creatable*, worth filing separately if wanted. |
| [#721](https://github.com/dashpay/grovedb/issues/721) (closed) | `grovedbg` build script downloads a release artifact at build time | Acceptable posture. Gated off by default (`default = ["full", "estimated_costs"]`; with `grovedbg` off, `build.rs` compiles to a literal no-op and these optional `reqwest`/`sha2` build dependencies are not activated, built, or executed through this feature-off build script; Cargo still resolves optional dependencies for the workspace lockfile, as described in the [Cargo resolver documentation](https://doc.rust-lang.org/cargo/reference/resolver.html#features)), and integrity is enforced by a pinned version tag plus a pinned `GROVEDBG_SHA256` asserted at `build.rs:33`. A substituted, tampered, or 404 artifact fails the build — fail-closed. Real but minor DX defect not named in the issue: the `if !grovedbg_zip_path.exists()` guard at `:15` caches a bad download, so every later rebuild fails the SHA assert without re-fetching until `target/` is cleared. |

**Becomes real if:** `protocol_version` gains a reader that dispatches
behavior on it; one of the four append paths bypasses its lower-layer cost
version check or stages child writes before that check; or `grovedbg` is
added to the default feature set or its SHA-256 pin is dropped. Later
parent-update failures remain subject to the caller-rollback contract above.
