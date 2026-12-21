# Design note — M-of-N threshold attestation for services (#311)

> **Status:** Shipped in v0.3.0. See the [v0.3.0 release notes](../releases/v0.3.0.md).
>
> **Issue:** [#311 — Support M-of-N threshold attestation for services](https://github.com/KeyLease-Security/keylease-core/issues/311)
> **Touches:** `contracts/registry/src/lib.rs`, `types.rs`, `storage.rs`,
> `events.rs`, `errors.rs`, `test.rs`, `test_abi.rs`, `abi_snapshot.json`,
> `docs/contract-reference.md`, `README.md`

## 1. Problem

`set_service_attestor` and `settle_lease_attested` bind a service's settlement
attestation to a single provider-chosen Ed25519 public key. That single key is
both a single point of compromise and a single point of failure:

- If that one attestor key is compromised, the attacker can sign inflated
  `verified_calls` counts (up to `allocated_calls`) for any unsettled lease of
  the service.
- If that one attestor goes offline or loses its signing key, the provider
  cannot settle leases through the attested path until it rotates or clears
  the attestor on-chain.

An M-of-N threshold attestation option lets a service require independent
co-signing from at least `M` distinct attestors out of a registered set of `N`
keys, while keeping existing single-attestor and no-attestor services untouched.

## 2. Invariants

1. **Escrow conservation:** `payout + refund + protocol_fee == locked_deposit`
   for every settlement, unchanged.
2. **Checks-effects-interactions:** `lease.settled = true` and `Settlement`
   state are persisted before any token transfer; all attestation checks run
   before any state mutation.
3. **Backward compatibility:** Services with no attestor or a single attestor
   (`set_service_attestor`) keep their exact behavior, storage keys
   (`DataKey::ServiceAttestor`), events (`ServiceAttestorSet`), and entry-point
   ABI (`settle_lease`, `settle_lease_attested`).
4. **Threshold quorum:** When a service opts into an M-of-N `AttestorSet`,
   plain `settle_lease` and single-key `settle_lease_attested` are rejected
   with `Error::AttestationRequired`, and `settle_lease_threshold_attested`
   accepts settlement only when at least `M` distinct, valid Ed25519 signatures
   from the registered `N`-key set are supplied.
5. **Distinct rejection reasons:** Insufficient signature count, duplicate
   signer keys, unknown signer keys, out-of-order signatures, and invalid
   threshold configurations each fail with distinct `Error` variants.
6. **Consumer exit preserved:** `revoke_expired_lease` never checks
   attestation, so an unavailable or rotated attestor set can never trap
   escrowed consumer funds.
7. **Bounded computation:** Attestor set size and signature list length are
   bounded by `MAX_ATTESTOR_SET_SIZE` (`16`) so verification cannot hit
   unbounded loops.

## 3. Approach

### Storage and TTL

All storage changes are purely additive (`DataKey::ServiceAttestorSet(u64)`), so
existing `Service`, `Lease`, and `ServiceAttestor(u64)` entries keep their
wire encoding and `SCHEMA_VERSION` remains `1`.

```rust
/// M-of-N threshold attestor configuration for a service.
#[contracttype]
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct AttestorSet {
    /// Distinct Ed25519 public keys authorized to sign usage attestations.
    pub attestors: Vec<BytesN<32>>,
    /// Minimum number of distinct valid signatures required to settle.
    pub threshold: u32,
}
```

- **Key:** `DataKey::ServiceAttestorSet(u64)` in persistent storage, holding
  `AttestorSet`.
- **Mode exclusivity:** A service is always in one of three modes:
  1. **No attestor:** neither `ServiceAttestor` nor `ServiceAttestorSet` is
     present.
  2. **Single attestor:** `ServiceAttestor(service_id)` is present.
  3. **Threshold attestors:** `ServiceAttestorSet(service_id)` is present.
  Calling `set_service_attestors(provider, service_id, Some(config))` writes
  `ServiceAttestorSet` and removes any `ServiceAttestor`. Calling
  `set_service_attestor(provider, service_id, Some(key))` writes
  `ServiceAttestor` and removes any `ServiceAttestorSet`. Calling
  `set_service_attestor(..., None)` clears both keys; calling
  `set_service_attestors(..., None)` clears `ServiceAttestorSet`.
- **TTL policy:** Writing `ServiceAttestorSet` extends its TTL to
  `LEDGER_BUMP_EXTEND.min(ttl_ceiling(env))` (same 30-day horizon as
  `Service` and `ServiceAttestor`). `storage::extend_service_ttl` (called by
  `mint_lease` and `bump_service`) extends `ServiceAttestorSet` alongside
  `Service` whenever present, so actively leased or bumped services never lose
  their attestor set to eviction. Read views (`get_service_attestor`,
  `get_service_attestors`) are pure lookups and extend no TTL.
- **Configuration bounds (`InvalidAttestorConfig`):**
  - `1 <= attestors.len() <= MAX_ATTESTOR_SET_SIZE` (`16`).
  - `1 <= threshold <= attestors.len()`.
  - Every key in `attestors` must be distinct (duplicates rejected).

### Message binding

Threshold attestations reuse the canonical domain-separated message produced by
`usage_attestation_message` (`contracts/registry/src/lib.rs`):

```text
b"keylease/usage-attestation/v1"
  || lease_id (u64, big-endian)
  || service_id (u64, big-endian)
  || verified_calls (u32, big-endian)
  || valid_until (u64, big-endian)
```

Every attestor in the quorum signs the exact same `usage_attestation_message`
bytes directly with Ed25519 (no pre-hashing, matching Soroban's
`env.crypto().ed25519_verify`). Reusing the `v1` message format lets existing
attestor services participate in M-of-N quorums without changing their signing
protocol, while binding every signature to the exact `lease_id`, `service_id`,
`verified_calls`, and `valid_until`.

*Trust note on cross-deployment replay:* `usage_attestation_message` (`v1`)
does not encode the registry contract address or network passphrase. Operators
must use distinct Ed25519 attestor keypairs across deployments/networks so a
signature issued for Testnet cannot collide with a Mainnet service sharing the
same `(service_id, lease_id)`.

### Signature ordering rules

`ThresholdUsageAttestation` carries `signatures: Vec<AttestorSignature>`, where
each element is `{ signer: BytesN<32>, signature: BytesN<64> }`.

- **Canonical order:** `signatures` MUST be sorted in **strictly ascending
  lexicographical byte order by `signer`** (`signatures[i - 1].signer < signatures[i].signer`).
- **Why strict ascending order:** It eliminates signature-list permutation
  malleability, makes canonical transaction payloads deterministic for off-chain
  aggregators, and guarantees every signer appears at most once.
- **Validation sequence in `verify_threshold_attestation`:**
  1. `now > attestation.valid_until` → `AttestationStale`.
  2. `lease_id`, `service_id`, or `verified_calls` mismatch →
     `AttestationMismatch`.
  3. Missing `ServiceAttestorSet(service_id)` → `AttestorNotConfigured`.
  4. `signatures.len() > MAX_ATTESTOR_SET_SIZE` → `InvalidAttestorConfig`
     (boundedness guard before looping).
  5. Duplicate `signer` anywhere in `signatures` →
     `DuplicateAttestorSignature` (checked across all pairs first so an
     unsorted duplicate like `[A, B, A]` still reports
     `DuplicateAttestorSignature` rather than `InvalidAttestorOrder`).
  6. `signatures.len() < config.threshold` → `InsufficientAttestations`.
  7. Any `sig.signer` absent from `config.attestors` → `UnknownAttestor`.
  8. Non-ascending order (`prev.signer >= curr.signer`) →
     `InvalidAttestorOrder`.
  9. `env.crypto().ed25519_verify(&sig.signer, &message, &sig.signature)` for
     each entry (host aborts on a forged/corrupted signature).

### Rotation impact on unsettled leases

Consistent with single-attestor `set_service_attestor`, `ServiceAttestorSet`
is stored **per service**, not snapshotted per lease. Rotating the set via
`set_service_attestors` affects all unsettled leases of that service
immediately:

- **Key removal / replacement:** Signatures from removed keys are immediately
  rejected with `UnknownAttestor` on any subsequent settlement of an unsettled
  lease, and replacement keys take effect immediately.
- **Threshold change:** Raising or lowering `threshold` applies immediately to
  unsettled leases.
- **Opt-out (`None`):** Clearing the threshold set immediately allows unsettled
  leases to settle via `settle_lease`.

*Trade-off:* Service-level rotation lets a provider revoke a compromised
attestor key before an attacker can use it to settle in-flight leases, and
prevents permanent stranding if a majority of attestors lose keys. The consumer
remains protected against provider misreporting by the 24-hour challenge window
(`challenge_settlement`) and against liveness failures by
`revoke_expired_lease`.

### Entry points, events, and errors

New additive entry points on `KeyLeaseRegistry`:

| Entry point | Auth | Purpose |
| --- | --- | --- |
| `set_service_attestors(provider, service_id, config: Option<AttestorSet>)` | `provider` | Configure, rotate, or clear an M-of-N attestor set. |
| `settle_lease_threshold_attested(provider, lease_id, verified_calls, attestation: ThresholdUsageAttestation)` | `provider` | Settle using at least `M` distinct valid Ed25519 signatures. |
| `get_service_attestor(service_id) -> Option<BytesN<32>>` | — | Pure read of the single-attestor key, if configured. |
| `get_service_attestors(service_id) -> Option<AttestorSet>` | — | Pure read of the M-of-N threshold attestor set, if configured. |

New additive event (`ServiceAttestorsSet`, topic `service_id`):

- Fields: `schema_version`, `provider`, `config: Option<AttestorSet>`.

Appended `Error` variants (codes `49..=53`, never renumbering `1..=48`):

| Code | Variant | Meaning |
| --- | --- | --- |
| `49` | `InvalidAttestorConfig` | Empty set, exceeds `MAX_ATTESTOR_SET_SIZE`, `threshold == 0` or `> len`, or duplicate key in set |
| `50` | `InsufficientAttestations` | Fewer than `threshold` signatures submitted |
| `51` | `DuplicateAttestorSignature` | Same `signer` public key appears more than once in `signatures` |
| `52` | `UnknownAttestor` | `signer` is not in the service's registered `AttestorSet` |
| `53` | `InvalidAttestorOrder` | `signatures` are not in strictly ascending order by `signer` |

### Rejected alternatives

- **Modifying `set_service_attestor` / `settle_lease_attested` signatures:**
  Breaks the ABI for single-attestor clients. Kept untouched; threshold mode
  uses additive entry points.
- **Bitmask/index-based signature list without `signer` field:** Ties
  signatures to array positions, which breaks silently if a provider reorders
  or rotates `attestors` while a settlement payload is in flight. Explicit
  `signer` keys fail deterministically with `UnknownAttestor`.
- **On-chain sorting of `signatures`:** Wastes Soroban CPU/memory and weakens
  canonical payload checking; requiring sorted input is standard and cheap.
- **Per-lease snapshot of `AttestorSet`:** Would copy up to 16×32 bytes onto
  every lease write and prevent rotating out a compromised key for in-flight
  leases.

## 4. Threat model

| Attack / failure | Handling |
| --- | --- |
| Provider bypasses threshold via `settle_lease` or `settle_lease_attested` | Both reject with `AttestationRequired` when `ServiceAttestorSet` is set |
| Same attestor signs twice to meet `M` | `DuplicateAttestorSignature` before signature verification |
| `[sig_A, sig_B, sig_A]` submitted to evade ordered-neighbor dup check | Pairwise duplicate check runs before order check → `DuplicateAttestorSignature` |
| Signature from key outside registered set | `UnknownAttestor` |
| Only `M - 1` valid signatures supplied | `InsufficientAttestations` |
| Unsorted valid signatures `[sig_B, sig_A]` | `InvalidAttestorOrder` |
| Valid `M`-of-`N` signatures with forged bytes on one entry | Host `ed25519_verify` aborts; no state written, no funds moved |
| Compromised key rotated out mid-lease | Rotated key fails `UnknownAttestor` immediately on unsettled leases |
| Replay across leases, services, or different `verified_calls` | `AttestationMismatch` |
| Replay after `valid_until` | `AttestationStale` |
| Unbounded vector passed in `config` or `signatures` | Bounded by `MAX_ATTESTOR_SET_SIZE` (`InvalidAttestorConfig`) |
| Quorum goes offline permanently | Consumer exits via `revoke_expired_lease` after expiry + 24h grace |

## 5. Test plan

All tests in `contracts/registry/src/test.rs`, using real Ed25519 keypairs and
signatures verified by the Soroban test host:

1. **Configuration & views:**
   - Provider sets a 2-of-3 `AttestorSet`, emits `ServiceAttestorsSet`, and
     reads it back via `get_service_attestors`.
   - Non-provider is rejected with `Unauthorized`.
   - Invalid configs (empty list, `threshold == 0`, `threshold > len`,
     duplicate key in set, `len > MAX_ATTESTOR_SET_SIZE`) fail with
     `InvalidAttestorConfig`.
2. **Valid M-of-N settlement:**
   - 2-of-3 settlement with any 2 distinct sorted signatures (e.g. `(K1, K2)`
     or `(K1, K3)` or `(K2, K3)`) succeeds, enters challenge window, and
     finalizes exact payout/refund.
   - 3-of-3 (more than `M` signatures, `K > M`) also succeeds.
3. **Distinct rejection cases:**
   - Plain `settle_lease` and single-key `settle_lease_attested` on a threshold
     service fail with `AttestationRequired`.
   - `settle_lease_threshold_attested` on a non-threshold or single-attestor
     service fails with `AttestorNotConfigured`.
   - Fewer than `M` signatures fail with `InsufficientAttestations`.
   - Duplicate signer (`[sig_A, sig_A]` and `[sig_A, sig_B, sig_A]`) fails with
     `DuplicateAttestorSignature`.
   - Unknown signer key fails with `UnknownAttestor`.
   - Out-of-order valid signatures (`[sig_B, sig_A]`) fail with
     `InvalidAttestorOrder`.
   - Stale `valid_until` (`AttestationStale`), mismatched lease/service/calls
     (`AttestationMismatch`), and invalid signature bytes (host abort) all
     fail without mutating state.
4. **Rotation on unsettled leases:**
   - Mint a lease under `{K1, K2, K3}` (`M=2`), rotate to `{K2, K3, K4}`
     (`M=2`): `(K1, K2)` is rejected with `UnknownAttestor`, while `(K2, K4)`
     settles the unsettled lease.
   - Clearing via `None` restores plain `settle_lease` for unsettled leases.
   - Consumer `revoke_expired_lease` still succeeds regardless of threshold
     config.
5. **Backward compatibility:**
   - Existing single-attestor (`set_service_attestor` + `settle_lease_attested`)
     end-to-end happy path and failure path still work identically.
   - `ERROR_ABI` and `abi_snapshot` verify codes `1..=48` and existing ABI are
     unchanged.
