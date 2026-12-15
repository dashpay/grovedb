# Quantum Cryptography — Post-Quantum Threat Analysis

This chapter analyzes how quantum computers would affect the cryptographic
primitives used in GroveDB and the shielded transaction protocols built on top
of it (Orchard, Dash Platform). It covers which components are vulnerable, which
are safe, what "harvest now, decrypt later" means for stored data, and what
mitigation strategies exist — including hybrid KEM designs.

## Two Quantum Algorithms That Matter

Only two quantum algorithms are relevant to cryptography in practice:

**Shor's algorithm** solves the discrete logarithm problem (and integer
factoring) in polynomial time. For a 255-bit elliptic curve like Pallas, this
requires roughly 510 logical qubits — but with error correction overhead, the
real requirement is approximately 4 million physical qubits. Shor's algorithm
**completely breaks** all elliptic curve cryptography regardless of key size.

**Grover's algorithm** provides a quadratic speedup for brute-force search.
A 256-bit symmetric key effectively becomes 128-bit. However, the circuit depth
for Grover's on a 128-bit key space is still 2^64 quantum operations — many
cryptographers believe this will never be practical on real hardware due to
decoherence limits. Grover's reduces security margins but does not break
well-parameterized symmetric cryptography.

| Algorithm | Targets | Speedup | Practical impact |
|-----------|---------|---------|------------------|
| **Shor's** | ECC discrete log, RSA factoring | Polynomial time (exponential speedup over classical) | **Total break** of ECC |
| **Grover's** | Symmetric key search, hash preimage | Quadratic (halves key bits) | 256-bit → 128-bit (still safe) |

## GroveDB's Cryptographic Primitives

GroveDB and the Orchard-based shielded protocol use a mix of elliptic curve
and symmetric/hash-based primitives. The table below classifies every primitive
by its quantum vulnerability:

### Quantum-Vulnerable (Shor's algorithm — 0 bits post-quantum)

| Primitive | Where used | What breaks |
|-----------|-----------|-------------|
| **Pallas ECDLP** | Note commitments (cmx), ephemeral keys (epk/esk), viewing keys (ivk), payment keys (pk_d), nullifier derivation | Recover any private key from its public counterpart |
| **ECDH key agreement** (Pallas) | Deriving symmetric encryption keys for note ciphertexts | Recover the incoming viewing key from a known address → decrypt every note sent to that account |
| **Sinsemilla hash** | Commitment tree Merkle paths, in-circuit hashing | Collision resistance depends on ECDLP; degrades when Pallas breaks |
| **Halo 2 IPA** | ZK proof system (polynomial commitment over Pasta curves) | Forge proofs for false statements (counterfeit, unauthorized spends) |
| **Pedersen commitments** | Value commitments (cv_net) hiding transaction amounts | Open a commitment to a different value (forge balance proofs). Amounts stay hidden: the commitment is perfectly hiding |

### Quantum-Safe (Grover's algorithm — 128+ bits post-quantum)

| Primitive | Where used | Post-quantum security |
|-----------|-----------|----------------------|
| **Blake3** | Merk tree node hashes, MMR nodes, BulkAppendTree state roots, subtree path prefixes | 128-bit preimage, 128-bit second-preimage |
| **BLAKE2b-256** | KDF for symmetric key derivation, outgoing cipher key, PRF^expand | 128-bit preimage |
| **ChaCha20-Poly1305** | Encrypts enc_ciphertext and out_ciphertext (256-bit keys) | 128-bit key search (safe, but key derivation path through ECDH is not) |
| **PRF^expand** (BLAKE2b-512) | Derives esk, rcm, psi from rseed | 128-bit PRF security |

### GroveDB Infrastructure: Believed Quantum-Safe Under Current Assumptions

All of GroveDB's own data structures rely exclusively on Blake3 hashing, which
is believed to be quantum-resistant under current cryptographic assumptions:

- **Merk AVL trees** — node hashes, combined_value_hash, child hash propagation
- **MMR trees** — internal node hashes, peak computation, root derivation
- **BulkAppendTree** — buffer hash chains, dense Merkle roots, epoch MMR
- **CommitmentTree state root** — `blake3("ct_state" || sinsemilla_root || bulk_state_root)`
- **Subtree path prefixes** — Blake3 hashing of path segments
- **V1 proofs** — authentication chains through Merk hierarchy

**No changes needed based on known attacks.** GroveDB's Merk tree proofs, MMR
consistency checks, BulkAppendTree epoch roots, and all V1 proof authentication
chains are believed to remain secure against quantum computers. Hash-based
infrastructure is the strongest part of the system post-quantum, though
assessments may evolve with new cryptanalytic techniques.

## Retroactive vs Real-Time Threats

This distinction is critical for prioritizing what to fix and when.

**Retroactive threats** compromise data that is already stored. An adversary
records data today and decrypts it when quantum computers become available. These
threats **cannot be mitigated after the fact** — once the data is on-chain, it
cannot be re-encrypted or recalled.

**Real-time threats** only affect transactions created in the future. An
adversary with a quantum computer could forge signatures or proofs, but only for
new transactions. Old transactions were already validated and confirmed by the
network.

| Threat | Type | What's exposed | Urgency |
|--------|------|---------------|---------|
| **Note decryption** (enc_ciphertext) | **Retroactive** | Every note sent to an account one of whose addresses the adversary knows: which address, amount, memo, rseed | **High** — stored forever |
| Value commitments (cv_net) | Not retroactive | Nothing. The commitment is perfectly hiding, so amounts stay hidden; only its binding breaks (see binding signature forgery) | None |
| Sender recovery data (out_ciphertext) | Not retroactive | Nothing while the outgoing viewing key stays secret: its key is a BLAKE2b PRF of `ovk`, not a key agreement | None |
| Spend authorization forgery | Real-time | Could forge new spend signatures | Low — upgrade before QC arrives |
| Halo 2 proof forgery | Real-time | Could forge new proofs (counterfeit) | Low — upgrade before QC arrives |
| Sinsemilla collision | Real-time | Could forge new Merkle paths | Low — subsumed by proof forgery |
| Binding signature forgery | Real-time | Could forge new balance proofs | Low — upgrade before QC arrives |

### What Exactly Gets Revealed?

**If note encryption is broken** (the primary HNDL threat):

The attack starts from a payment address, not from the chain. An address is
`(d, pk_d)` with `pk_d = [ivk] * g_d` and `g_d = DiversifyHash(d)`. A quantum
adversary who holds one address of an account solves that equation for the
incoming viewing key `ivk` with Shor's algorithm. With `ivk` it does what the
owner's wallet does: for every stored note it computes `[ivk] * epk`, derives
the symmetric key and tries to decrypt `enc_ciphertext`. Every note sent to
**any** address of that account opens, because all diversified addresses of an
account share one `ivk`. This reveals the full note plaintext:

| Field | Size | What it reveals |
|-------|------|----------------|
| version | 1 byte | Protocol version (not sensitive) |
| diversifier | 11 bytes | Which of the account's addresses was paid |
| value | 8 bytes | Exact transaction amount |
| rseed | 32 bytes | The note's randomness (`esk`, `rcm`, `psi`) |
| memo | 36 bytes (DashMemo) | Application data, potentially identifying |

Without an address of the recipient's account the stored record gives the
adversary nothing to solve: `epk = [esk] * g_d` has two unknowns, because
neither `g_d` nor `pk_d` is stored, and the note commitment hides both.

The exposure is therefore per account, and it depends on who knows one of the
account's addresses:

- **A published address**, such as the shielded address of a public profile.
  Anyone can run the attack against that account.
- **An address given to a counterparty**: an exchange, a merchant, a contact.
  That counterparty, and anyone it passed the address to, can run it.
- **An address that travelled under a classical key agreement**, such as an
  address inside a message encrypted with an elliptic curve key exchange. The
  same adversary breaks that key agreement first and reads the address.

For such an account the adversary learns every incoming payment: its amount,
its memo and the address it was sent to. It does not learn from this alone when
a note is spent. The nullifier of a note also depends on the nullifier deriving
key `nk`, which cannot be recovered from an address or from `ivk`. (Change that
a wallet sends to an address under the same `ivk` is exposed like any other
incoming note, and it marks the transaction that produced it as the account's
own.)

**Value commitments are not a retroactive threat.**

`cv_net = [v]*V + [rcv]*R` is a Pedersen commitment with a fresh random `rcv`.
It is perfectly hiding: for every candidate amount there is an `rcv` that gives
the same point, so solving discrete logarithms yields one equation in two
unknowns and tells the adversary nothing about `v`. What Shor's algorithm breaks
is the commitment's **binding**: the adversary can open a commitment to another
amount, which is the real-time balance forgery listed above.

**Sender recovery data is not a retroactive threat either.**

`out_ciphertext` is encrypted under a key derived with BLAKE2b from the
sender's outgoing viewing key `ovk`, the value commitment, the note commitment
and `epk`. No key agreement is involved, and `ovk` has no public counterpart,
so Shor's algorithm has nothing to attack. It opens only for someone who holds
`ovk`.

## The "Harvest Now, Decrypt Later" Attack

This is the most urgent and practical quantum threat.

**Attack model:** A state-level adversary (or any party with sufficient storage)
records all on-chain shielded transaction data today. This data is publicly
available on the blockchain and immutable. The adversary also collects payment
addresses wherever they appear. It waits for a cryptographically relevant
quantum computer (CRQC), then, for each account it holds an address of:

```text
Step 1: Take one payment address of the account, (d, pk_d): published, received
        as a counterparty, or read from a classically encrypted message.

Step 2: Solve ECDLP on Pallas via Shor's algorithm:
        pk_d = [ivk] * g_d,  g_d = DiversifyHash(d)  →  recover ivk

Step 3: Read every stored record from the CommitmentTree BulkAppendTree:
        cmx (32) || rho (32) || cv_net (32) || epk (32) || enc_ciphertext (104) || out_ciphertext (80)

Step 4: Compute the shared secret as the recipient's wallet would:
        shared_secret = [ivk] * epk

Step 5: Derive symmetric key (BLAKE2b is quantum-safe, but input is compromised):
        K_enc = BLAKE2b-256("Zcash_OrchardKDF", shared_secret || epk)

Step 6: Try to decrypt enc_ciphertext using ChaCha20-Poly1305. It opens for
        every note sent to any address of the account:
        → version || diversifier || value || rseed || memo
```

One Shor run per account is enough. Steps 3 to 6 are the ordinary trial
decryption a wallet performs, and need no quantum computer.

**Key insight:** The symmetric encryption (ChaCha20-Poly1305) is perfectly
quantum-safe. The vulnerability is entirely in the **key derivation path** —
the symmetric key is derived from an ECDH shared secret, and ECDH is broken
by Shor's algorithm. The attacker doesn't break the encryption; they recover
the key.

**Retroactivity:** This attack is **fully retroactive**. Every note already
stored for an account becomes readable once a CRQC exists and one of the
account's addresses is known to its operator, including an address that only
becomes known later. The data cannot be re-encrypted or protected after the
fact. This is why it must be addressed before data is stored, not after.

## Mitigation: Hybrid KEM (ML-KEM + ECDH)

The defense against HNDL is to derive the symmetric encryption key from
**two independent key agreement mechanisms**, such that breaking only one is
insufficient. This is called a hybrid KEM.

### ML-KEM-768 (CRYSTALS-Kyber)

ML-KEM is the NIST-standardized (FIPS 203, August 2024) post-quantum key
encapsulation mechanism based on the Module Learning With Errors (MLWE) problem.

| Parameter | ML-KEM-512 | ML-KEM-768 | ML-KEM-1024 |
|-----------|-----------|-----------|------------|
| Public key (ek) | 800 bytes | **1,184 bytes** | 1,568 bytes |
| Ciphertext (ct) | 768 bytes | **1,088 bytes** | 1,568 bytes |
| Shared secret | 32 bytes | 32 bytes | 32 bytes |
| NIST Category | 1 (128-bit) | **3 (192-bit)** | 5 (256-bit) |

**ML-KEM-768** is the recommended choice — it is the parameter set used by
X-Wing, Signal's PQXDH, and Chrome/Firefox TLS hybrid key exchange. Category 3
provides a comfortable margin against future lattice cryptanalysis advances.

### How the Hybrid Scheme Works

**Current flow (vulnerable):**

```text
Sender:
  esk = PRF(rseed, rho)                    // deterministic from note
  epk = [esk] * g_d                         // Pallas curve point
  shared_secret = [esk] * pk_d              // ECDH (broken by Shor's)
  K_enc = BLAKE2b("Zcash_OrchardKDF", shared_secret || epk)
  enc_ciphertext = ChaCha20(K_enc, note_plaintext)
```

**Hybrid flow (quantum-resistant):**

```text
Sender:
  esk = PRF(rseed, rho)                    // unchanged
  epk = [esk] * g_d                         // unchanged
  ss_ecdh = [esk] * pk_d                    // same ECDH

  (ct_pq, ss_pq) = ML-KEM-768.Encaps(ek_pq)  // NEW: lattice-based KEM
                                                // ek_pq from recipient's address

  K_enc = BLAKE2b(                          // MODIFIED: combines both secrets
      "DashPlatform_HybridKDF",
      ss_ecdh || ss_pq || ct_pq || epk
  )

  enc_ciphertext = ChaCha20(K_enc, note_plaintext)  // unchanged
```

**Recipient decryption:**

```text
Recipient:
  ss_ecdh = [ivk] * epk                    // same ECDH (using incoming viewing key)
  ss_pq = ML-KEM-768.Decaps(dk_pq, ct_pq)  // NEW: KEM decapsulation
  K_enc = BLAKE2b("DashPlatform_HybridKDF", ss_ecdh || ss_pq || ct_pq || epk)
  note_plaintext = ChaCha20.Decrypt(K_enc, enc_ciphertext)
```

### Security Guarantee

The combined KEM is IND-CCA2 secure if **either** component KEM is secure.
This is formally proven by [Giacon, Heuer, and Poettering (2018)](https://eprint.iacr.org/2018/024)
for KEM combiners using a PRF (BLAKE2b qualifies), and independently by the
[X-Wing security proof](https://eprint.iacr.org/2024/039).

| Scenario | ECDH | ML-KEM | Combined key | Status |
|----------|------|--------|-------------|--------|
| Classical world | Secure | Secure | **Secure** | Both intact |
| Quantum breaks ECC | **Broken** | Secure | **Secure** | ML-KEM protects |
| Lattice advances break ML-KEM | Secure | **Broken** | **Secure** | ECDH protects (same as today) |
| Both broken | Broken | Broken | **Broken** | Requires two simultaneous breakthroughs |

For the attack described earlier this means that recovering `ivk` from an
address no longer opens anything: `K_enc` also needs `ss_pq`, and that needs the
decapsulation key. Handing out or publishing an address stops being a
retroactive risk to the contents of notes created under the hybrid scheme.

One exposure remains, and it concerns when notes were sent, not what they hold.
An address made for a single counterparty lets whoever obtains it, at any later
time, compute its tags and see which stored notes were sent to it (see
[Addresses, Linkability and Note Detection](#addresses-linkability-and-note-detection)).
A published address does not have this exposure.

Notes stored before the hybrid scheme stay as exposed as they were.

### Size Impact

The hybrid KEM adds the ML-KEM-768 ciphertext (1,088 bytes) to each stored
note and expands the outgoing ciphertext to include the ML-KEM shared secret
for sender recovery. A 16-byte detection tag, explained under
[Addresses, Linkability and Note Detection](#addresses-linkability-and-note-detection),
completes the record:

**Stored record per note:**

```text
┌──────────────────────────────────────────────────────────────────┐
│  Current (312 bytes)         Hybrid (1,448 bytes)                │
│                                                                  │
│  cmx:             32         cmx:              32                │
│  rho:             32         rho:              32                │
│  cv_net:          32         cv_net:           32                │
│  epk:             32         epk:              32                │
│  enc_ciphertext: 104         ct_pq:         1,088  ← NEW         │
│  out_ciphertext:  80         tag:              16  ← NEW         │
│                              enc_ciphertext:  104                │
│                              out_ciphertext:  112  ← +32         │
│  ─────────────────           ──────────────────────              │
│  Total:          312         Total:          1,448  (4.6x)       │
└──────────────────────────────────────────────────────────────────┘
```

**Storage at scale:**

| Notes | Current (312 B) | Hybrid (1,448 B) | Delta |
|-------|----------------|------------------|-------|
| 100,000 | 29.8 MB | 138 MB | +108 MB |
| 1,000,000 | 298 MB | 1.35 GB | +1.06 GB |
| 10,000,000 | 2.91 GB | 13.5 GB | +10.6 GB |

**Address size:**

```text
Current:  diversifier (11) + pk_d (32) = 43 bytes
Hybrid:   diversifier (11) + pk_d (32) + ek_pq (1,184) = 1,227 bytes
```

The 1,184-byte ML-KEM public key must be included in the address so senders
can perform encapsulation. At ~1,960 Bech32m characters, this is large but
still fits in a QR code (max ~2,953 alphanumeric characters). The address also
says whether it is a published or a counterparty address, which decides how its
sender fills the tag.

### Key Management

Every ML-KEM key pair derives deterministically from the spending key, through
one root. An account has more than one key pair; the next section explains why.

```text
SpendingKey (sk) [32 bytes]
  |
  +-> ... (all existing Orchard key derivation unchanged)
  |
  +-> kem_root = PRF^expand(sk, [T_KEM])[0..32]
        |
        +-> account key:       d || z = PRF^expand(kem_root, [0x00])
        +-> counterparty key:  d || z = PRF^expand(kem_root, [0x01] || context)
              |
              +-> (ek_pq, dk_pq) = ML-KEM-768.KeyGen(d, z)
                    ek_pq: 1,184 bytes (public, included in the address)
                    dk_pq: 2,400 bytes (private, rebuilt from d || z when needed)
```

`PRF^expand` returns 64 bytes, which is exactly the seed `d || z` that FIPS 203
key generation takes. `context` is 32 bytes that name one counterparty
relationship. The application chooses it, and it must be something a restored
wallet can compute again from data it can still read.

`T_KEM` is a domain byte that is not assigned yet. It must be one that
`PRF^expand` does not use already. An earlier version of this chapter showed
`0x09` and `0x0A`; `0x09` is taken, it derives `psi` from `rseed`.

**No backup changes needed.** The existing 24-word seed phrase covers every
ML-KEM key because they all derive from the spending key deterministically.
Wallet recovery works as before, provided each `context` can be recomputed.

**Viewing keys.** A device that only watches for payments needs `kem_root`, 32
bytes, next to the incoming viewing key. From `kem_root` the device rebuilds
the account's decapsulation key. For a counterparty key it also needs that
counterparty's `context`: either it can read the data the wallet computes
`context` from, or the wallet hands it the contexts. Without a `context` the
device cannot derive that counterparty's key or tags, and does not see those
payments.

### Addresses, Linkability and Note Detection

#### The problem

Orchard gives one account any number of addresses that cannot be told apart. An
address is `(d, pk_d)` with `pk_d = [ivk] * g_d`: the same secret applied to a
different base point for every diversifier `d`. Nobody without `ivk` can tell
that two such addresses belong together, and the wallet finds payments to all
of them with one trial decryption per note.

ML-KEM has no such operation. A decapsulation key has one encapsulation key. If
every address of an account carried the same `ek_pq`, anyone holding two of the
account's addresses could link them by comparing those 1,184 bytes.

The size of that problem:

- **Nothing appears on chain.** The pool's records hold no addresses, and an
  ML-KEM ciphertext is not expected to identify the key it was made for. That
  property (anonymity, or key privacy) is proven for round 3 Kyber by
  [Maram and Xagawa](https://eprint.iacr.org/2022/1696). We know of no published
  proof for the final FIPS 203 scheme yet.
- **Only people who hold two addresses can link them.** A merchant and an
  exchange comparing the addresses one customer gave them is the typical case.
- **It is a loss against classical adversaries only.** A quantum adversary
  holding two addresses links them today: it recovers `ivk` from one and checks
  `pk_d' = [ivk] * g_d'` on the other.

#### Proposed design: a key per counterparty, found by a tag

An address carries its own ML-KEM key, and the key depends on who the address is
for.

| Kind of address | ML-KEM key | Who may hold it | How the wallet finds its notes |
|-----------------|-----------|-----------------|--------------------------------|
| **Published** | The account's key | Anyone | By trial decryption |
| **Counterparty** | A fresh key pair for this counterparty, from `context` | One counterparty | By the note's tag |

Change goes to an address of the wallet's own under the account's key, and is
found by the same trial decryption.

Two counterparty addresses of one account, made for different contexts, share
nothing that can be compared: their `pk_d` are unlinkable as they are today, and
their `ek_pq` are independent keys. Two addresses made for the same `context`
carry the same `ek_pq`, which is why a `context` names one relationship and is
never reused for another. The address format is the same 1,227 bytes for every
kind. The address type says which kind it is, because a sender treats the tag
differently.

Independent keys have a cost: no single decapsulation key opens every note, so
the wallet has to know which key a note was made for before it tries. That is
what the tag is for.

**The tag.** Every stored note carries a 16-byte tag in the clear.

```text
Counterparty address (sender and recipient both hold ek_pq):
  k_tag = BLAKE2b-256("DashPlatform_TagKey", ek_pq)
  tag_n = BLAKE2b("DashPlatform_NoteTag", k_tag || n)[0..16]     n = 0, 1, 2, ...

Published address, change, and dummy notes:
  tag   = 16 random bytes
```

The sender uses each `n` once and moves on. Both sides work to one window
size `W`, a constant of the protocol:

- The sender never uses an `n` that is `W` or more past the highest `n` of its
  own stored notes. A stored note is the sender's own when its `out_ciphertext`
  opens under the sender's outgoing viewing key; a matching tag is not enough,
  because anyone can copy a tag.
- The recipient keeps, for each counterparty key, the tags up to `W` past the
  highest `n` that decrypted, in a lookup table.

The recipient decrypts every note the sender counts, and possibly more, since
anyone else holding the address can pay it too and the sender does not count
those. The highest `n` the recipient has decrypted is therefore never below the
sender's, so every tag an honest sender can use is in the recipient's table,
provided the recipient reads stored notes in order (see the rules below).

```text
For each stored note:
  ss_ecdh = [ivk] * epk                   // once; it does not depend on the ML-KEM key
  1. Look the tag up. On a hit the table names the counterparty key:
       ss_pq = ML-KEM-768.Decaps(dk_pq of that counterparty, ct_pq)
       decrypt; on success extend that counterparty's window.
  2. With no hit, or if that did not decrypt, try the account's key:
       ss_pq = ML-KEM-768.Decaps(dk_pq of the account, ct_pq)
       decrypt.
```

Rules the design depends on:

- **Every note carries a tag.** A note without one would stand out. A payment
  to a published address, change and dummy notes carry random bytes.
- **A sender uses a tag once.** Two notes with the same tag look related. This
  is an obligation on the sender that nothing enforces, and a counter cannot
  always keep it; the cases are listed below.
- **A hit that does not decrypt changes nothing.** Anyone can copy a tag it
  has seen onto a note of its own, so only a note that decrypts moves the
  window. The table keeps the tags already used, so a note that repeats one is
  still found.
- **A note beyond the window is missed.** That is why the sender's bound and
  the recipient's table use the same `W`.
- **The recipient reads stored notes in the order they were stored.** The
  sender's bound counts only notes already stored, so the note that allows a
  higher `n` is always stored before the note that uses it. A wallet that scans
  in another order, newest first for example, must try again the notes it could
  not open each time a window moves.
- **Wallets match tags locally.** A wallet that asks a server for the notes
  with given tags tells that server which notes are its own.
- **A counterparty address goes to one counterparty.** Whoever holds it can
  compute its tags and so recognise every payment made to it.
- **A counterparty address travels over a post-quantum channel.** Someone who
  reads it in transit learns its tags too.
- **The tag and `ct_pq` are covered by the bundle's signature hash**, as the
  ciphertexts are today, so neither can be changed in transit.

A sender restored from its seed has no record of the `n` it used. It computes
`tag_0, tag_1, ...` for the address and looks for each among the stored notes,
counting a note only when it is its own. The search ends after `W` counters in
a row without one: the sender's bound means no gap between two of its stored
notes can be that long. The sender then continues a fixed margin past the
highest `n` it found. The margin is needed because a transaction sent before
the restore may still be pending, and its tag is not visible yet. The margin is
at most `W - 2`, which keeps the sender inside its bound.

A counter cannot rule out every repeat. The same `n` is chosen twice when:

- two devices of one sender pay the same counterparty while the payment of one
  is still pending, or not yet seen by the other;
- a restored sender had more transactions pending than the margin allows;
- a sender is restored a second time, or on a second device, while a payment
  made since the first restore is still pending. The search finds the same
  highest `n` and the fixed margin leads to the same choice, so one pending
  payment is enough.

A repeated tag does not lose a payment: the recipient finds both notes. To an
observer it suggests that the two notes are related, same sender and same
counterparty, without showing who they are. It is not proof, because anyone can
copy a tag it has seen onto a note of its own. A tag bound to the note,
described under the alternatives, cannot repeat.

The tag is the 16-byte field of the stored record shown under Size Impact.

#### What each party can learn

| Who | What it learns |
|-----|----------------|
| Chain observer | Nothing from a single note: a tag looks random, and the ciphertext does not identify its key (subject to the anonymity proof above). Two notes with the same tag suggest that they are related |
| A counterparty | Which notes were sent to the address it was given: its own payments |
| Someone else who obtains a counterparty address | Which notes were sent to that address, and when. Not their contents |
| Two counterparties comparing their addresses | Nothing, classically. A quantum adversary links them through `ivk`, as it does today |
| Anyone holding the published address | How to pay it. Not which notes went to it |
| A quantum adversary holding any address | `ivk`. By itself that no longer opens any note, because every key also needs `ss_pq` |

#### Scanning cost

These figures apply the per-step estimates of the next section to each design.
They are arithmetic on estimates, not measurements.

| Design | Work per stored note | 100,000 notes |
|--------|---------------------|---------------|
| Today | 1 ECDH | ~10 s |
| One key per account | 1 ECDH + 1 Decaps | ~14 s |
| Key per counterparty with tags | 1 lookup + 1 ECDH + 1 Decaps | ~14 s |
| Key per counterparty without tags, 50 counterparties | 1 ECDH + 50 Decaps | ~3.5 min |
| Account per counterparty without tags, 50 counterparties | 50 ECDH + 50 Decaps | ~12 min |

With tags the number of counterparties does not enter the cost. The row counts
one decapsulation per note. A note that copies a known tag without decrypting
costs one more, about 40 us, because the wallet then tries the account's key as
well; the ECDH is not repeated. Whoever does this pays for a note each time.

#### Alternatives considered

- **One key per account.** The simplest design, and what this chapter proposed
  first. Holders of two addresses can link them. That is acceptable where every
  address of an account is already known to belong to one owner.
- **One account per counterparty.** Nothing is shared, not even `ivk`, so the
  addresses stay unlinkable against a quantum adversary too. It multiplies the
  key material, needs tags or one trial decryption per account, and a payment
  that draws on notes received from two counterparties needs two spending keys
  in one bundle.
- **A tag bound to the note, not to a counter.**
  `tag = BLAKE2b("DashPlatform_NoteTag", k_tag || rho)[0..16]`, with the `rho`
  of the note itself, which is stored next to it. A `rho` is the nullifier
  revealed by the note's action, so it does not repeat as long as the pool
  records the nullifier of every action, including the dummy spends of
  outputs-only bundles (Dash Platform does from protocol version 14). The
  sender then keeps no counter, a tag cannot occur twice, and a tag copied onto
  another note matches nothing. The price is that the recipient can no longer
  look a tag up:
  for every stored note it computes one hash per counterparty key. At the
  ~0.5 us per BLAKE2b that the next section assumes, that is ~25 us per note
  for 50 counterparties and ~500 us for 1,000, against ~141 us for the trial
  decryption. The counter keeps scanning independent of the number of
  counterparties; the note-bound tag keeps the sender stateless and rules out
  repeats.
- **Several encapsulation keys for one decapsulation key.** This would be true
  diversification. ML-KEM as standardized does not offer it, and we found no
  published construction, so the design does not rely on one.

Zcash's Tachyon design takes the same direction: an address is a payment key
plus an ML-KEM encapsulation key, minted fresh for each sender, and notes are
discovered by tags (see the
[Tachyon write-up](https://github.com/tachyon-zcash/tachyon/pull/129)).

#### Example: DashPay

A DashPay contact request already carries a shielded address meant for that
contact alone, derived from the request's unique key. A hash of the same unique
key can serve as `context`, and the request carries the counterparty address
with its ML-KEM key. The request's own encryption then has to be post-quantum,
which the secp256k1 key exchange of DIP-15 is not. The shielded address of a
public profile is a published address.

#### Open questions

- The anonymity of ML-KEM ciphertexts under FIPS 203, as noted above.
- Whether the tag follows a counter or is bound to the note. With a counter:
  how a sender with several devices avoids using one `n` twice.
- The tag size, the window size `W` and the margin after a restore.
- What a watch-only device is given: `kem_root` and the contexts, or only the
  seeds of some keys.
- The domain separators.

None of this has been reviewed by a cryptographer yet.

### Trial Decryption Performance

| Step | Current | Hybrid | Delta |
|------|---------|--------|-------|
| Pallas ECDH | ~100 us | ~100 us | — |
| ML-KEM-768 Decaps | — | ~40 us | +40 us |
| BLAKE2b KDF | ~0.5 us | ~1 us | — |
| ChaCha20 (52 bytes) | ~0.1 us | ~0.1 us | — |
| **Total per note** | **~101 us** | **~141 us** | **+40% overhead** |

Scanning 100,000 notes: ~10.1 sec → ~14.1 sec. The overhead is meaningful but
not prohibitive. ML-KEM decapsulation is constant-time with no batching
advantage (unlike elliptic curve operations), so it scales linearly.

### Impact on ZK Circuits

**None.** The hybrid KEM is entirely in the transport/encryption layer. The
Halo 2 circuit proves note existence, nullifier correctness, and value balance
— it does not prove anything about encryption. No changes to proving keys,
verifying keys, or circuit constraints.

### Comparison with Industry

| System | Approach | Status |
|--------|----------|--------|
| **Signal** (PQXDH) | X25519 + ML-KEM-768, mandatory for all users | **Deployed** (2023) |
| **Chrome/Firefox TLS** | X25519 + ML-KEM-768 hybrid key exchange | **Deployed** (2024) |
| **X-Wing** (IETF draft) | X25519 + ML-KEM-768, purpose-built combiner | Draft standard |
| **Zcash** | [ZIP 2005](https://zips.z.cash/zip-2005): quantum recoverability of funds in a new pool, which does not protect note contents. Tachyon: an address per sender, each with its own ML-KEM key | ZIP 2005 final; Tachyon in design |
| **Dash Platform** | Pallas ECDH + ML-KEM-768 (proposed) | Design phase |

## When to Deploy

### The Timeline Question

- **Current state (2026):** No quantum computer can break 255-bit ECC. Largest
  demonstrated quantum factoring: ~50 bits. Gap: orders of magnitude.
- **Near-term (2030-2035):** Hardware roadmaps from IBM, Google, Quantinuum
  target millions of qubits. ML-KEM implementations and parameter sets will
  have matured.
- **Medium-term (2035-2050):** Most estimates place CRQC arrival in this
  window. HNDL data collected today is at risk.
- **Long-term (2050+):** Consensus among cryptographers: large-scale quantum
  computers are a matter of "when," not "if."

### Recommended Strategy

**1. Design for upgradability now.** Ensure the stored record format, the
`TransmittedNoteCiphertext` struct, and the BulkAppendTree entry layout are
versioned and extensible. This is low-cost and preserves the option to add
the hybrid KEM ciphertext and the detection tag later.

**2. Deploy hybrid KEM when ready, make it mandatory.** Do not offer two pools
(classical and hybrid). Splitting the anonymity set defeats the purpose of
shielded transactions — users hiding among a smaller group are less private,
not more. When deployed, every note uses the hybrid scheme and carries a tag.

**3. Target the 2028-2030 window.** This is well before any realistic quantum
threat but after ML-KEM implementations and parameter sizes have stabilized.
It also allows learning from Zcash's and Signal's deployment experience.

**4. Monitor trigger events:**
- NIST or NSA mandating post-quantum migration deadlines
- Significant advances in quantum hardware (>100,000 physical qubits with
  error correction)
- Cryptanalytic advances against lattice problems (would affect ML-KEM choice)

### What Does Not Need Urgent Action

| Component | Why it can wait |
|-----------|----------------|
| Spend authorization signatures | Forgery is real-time, not retroactive. Upgrade to ML-DSA/SLH-DSA before CRQC arrives. |
| Halo 2 proof system | Proof forgery is real-time. Migrate to STARK-based system when needed. |
| Sinsemilla collision resistance | Only useful for new attacks, not retroactive. Subsumed by proof system migration. |
| Value commitments | Their hiding rests on no hardness assumption, so amounts stay hidden. Only binding breaks, and that is real-time. Subsumed by proof system migration. |
| GroveDB Merk/MMR/Blake3 infrastructure | **Already quantum-safe** under current cryptographic assumptions. No action needed based on known attacks. |

## Post-Quantum Alternatives Reference

### For Encryption (replacing ECDH)

| Scheme | Type | Public key | Ciphertext | NIST Category | Notes |
|--------|------|-----------|-----------|---------------|-------|
| ML-KEM-768 | Lattice (MLWE) | 1,184 B | 1,088 B | 3 (192-bit) | FIPS 203, industry standard |
| ML-KEM-512 | Lattice (MLWE) | 800 B | 768 B | 1 (128-bit) | Smaller, lower margin |
| ML-KEM-1024 | Lattice (MLWE) | 1,568 B | 1,568 B | 5 (256-bit) | Overkill for hybrid |

### For Signatures (replacing RedPallas/Schnorr)

| Scheme | Type | Public key | Signature | NIST Category | Notes |
|--------|------|-----------|----------|---------------|-------|
| ML-DSA-65 (Dilithium) | Lattice | 1,952 B | 3,293 B | 3 | FIPS 204, fast |
| SLH-DSA (SPHINCS+) | Hash-based | 32-64 B | 7,856-49,856 B | 1-5 | FIPS 205, conservative |
| XMSS/LMS | Hash-based (stateful) | 60 B | 2,500 B | varies | Stateful — reuse = break |

### For ZK Proofs (replacing Halo 2)

| System | Assumption | Proof size | Post-quantum | Notes |
|--------|-----------|-----------|-------------|-------|
| STARKs | Hash functions (collision resistance) | ~100-400 KB | **Yes** | Used by StarkNet |
| Plonky3 | FRI (hash-based polynomial commitment) | ~50-200 KB | **Yes** | Active development |
| Halo 2 (current) | ECDLP on Pasta curves | ~5 KB | **No** | Current Orchard system |
| Lattice SNARKs | MLWE | Research | **Yes** | Not production-ready |

### Rust Crate Ecosystem

| Crate | Source | FIPS 203 | Verified | Notes |
|-------|--------|----------|----------|-------|
| `libcrux-ml-kem` | Cryspen | Yes | Formally verified (hax/F*) | Highest assurance |
| `ml-kem` | RustCrypto | Yes | Constant-time, not audited | Ecosystem compatibility |
| `fips203` | integritychain | Yes | Constant-time | Pure Rust, no_std |

## Summary

```text
┌─────────────────────────────────────────────────────────────────────┐
│  QUANTUM THREAT SUMMARY FOR GROVEDB + ORCHARD                      │
│                                                                     │
│  SAFE UNDER CURRENT ASSUMPTIONS (hash-based):                        │
│    ✓ Blake3 Merk trees, MMR, BulkAppendTree                        │
│    ✓ BLAKE2b KDF, PRF^expand                                       │
│    ✓ ChaCha20-Poly1305 symmetric encryption                        │
│    ✓ All GroveDB proof authentication chains                        │
│                                                                     │
│  FIX BEFORE DATA IS STORED (retroactive HNDL):                     │
│    ✗ Note encryption (ECDH key agreement) → Hybrid KEM             │
│      exposed: every account with a known address                    │
│      not exposed: value commitments, out_ciphertext                 │
│                                                                     │
│  FIX BEFORE QUANTUM COMPUTERS ARRIVE (real-time only):              │
│    ~ Spend authorization → ML-DSA / SLH-DSA                        │
│    ~ ZK proofs → STARKs / Plonky3                                  │
│    ~ Sinsemilla → hash-based Merkle tree                            │
│    ~ Value commitment binding → with the proof system               │
│                                                                     │
│  RECOMMENDED TIMELINE:                                              │
│    2026-2028: Design for upgradability, version stored formats      │
│    2028-2030: Deploy mandatory hybrid KEM for note encryption       │
│               with an ML-KEM key per counterparty and tags          │
│    2035+: Migrate signatures and proof system if needed             │
└─────────────────────────────────────────────────────────────────────┘
```

---
