# Security model

KeyLease escrows funds on Stellar. This page states exactly what the Soroban
contract guarantees, what it assumes, and what is not yet hardened. For
reporting a vulnerability, see
[SECURITY.md](https://github.com/KeyLease-Security/keylease-core/blob/main/SECURITY.md).

No mainnet deployment may begin until the maintainer-approved
[mainnet runbook](mainnet-runbook.md) audit gate is complete. The runbook
requires independent audit evidence, an exact release/Wasm hash, multisig
custody, verification, monitoring, upgrade, and rollback records.

## Trust assumptions

| Assumption | Consequence if violated |
| --- | --- |
| The admin configures a well-behaved SEP-41 token. | A malicious token contract could revert transfers and stall settlement. It cannot be paid twice: `settled` is persisted before the transfer, and a re-entrant token is rejected (`LeaseAlreadySettled`). |
| The admin does not upgrade to a malicious Wasm. | An upgrade can change the contract logic. The admin key should be cold or multisig. Upgrades now require a 24h on-ledger delay and emit `upgrade_proposed` with the hash and execution ledger, so consumers can exit; execution emits `contract_upgraded`. |
| The provider reports `verified_calls` honestly, or the consumer and admin can correct it. | It can under-report (it gets paid less) and can over-report up to `allocated_calls`; the consumer has 24h to challenge the report, and the admin resolves the dispute. |
| The admin adjudicates challenges honestly. | A compromised admin can zero a legitimate payout by upholding a challenge, or refuse to resolve one. It cannot redirect funds to itself. Use a cold or multisig admin. |
| Soroban ledger time is monotonic and honest. | Validity windows would be unreliable. |
| Consumers keep their own key safe. | Anyone with the consumer key can create leases that spend its balance. |
| The admin configures a suitable protocol fee recipient. | Fees are paid to the configured address on provider-earned settlement amounts. |

The provider is explicitly **untrusted** in the direction that matters: it cannot
take more than it is owed, and it cannot prevent the consumer's refund.

## Guarantees

1. **The provider is paid at most `allocated_calls × rate_per_call`.** The payout
   is computed from the stored `rate_per_call` and the lease allotment; an
   over-claim reverts with `InvalidCalls`.
2. **Only the owning provider can settle.** `settle_lease` checks
   `service.provider == provider` after authenticating `provider`
   (`Unauthorized`).
3. **Only the consumer can revoke, and only after the grace window.** Combined
   checks for ownership, expiry and elapsed grace (`Unauthorized`,
   `LeaseNotExpired`, `RevokeWindowNotElapsed`).
4. **Early cancellation needs the provider's consent.** Only the consumer can
   request or withdraw, only the owning provider can approve or reject, and only
   approval moves funds (`Unauthorized`, `CancellationNotRequested`). A request
   never blocks use, settlement or revocation and expires with the lease.
5. **A lease releases funds once.** A settlement is proposed once (`settled` is
   persisted at proposal time), its state is persisted as `Finalized` before any
   token call, and every payout path rejects an already-finalized settlement
   (`LeaseAlreadySettled`, `SettlementFinalized`). Checks-effects-interactions is
   enforced by `test_reentrant_token_cannot_settle_a_lease_twice`; the service's
   running totals are written before the transfers, so a re-entrant token cannot
   inflate them either.
6. **The payout is locked during a dispute.** A pending settlement cannot be
   finalized before `challengeable_until`, and a challenged one cannot be
   finalized at all until the admin resolves it (`ChallengeWindowStillOpen`,
   `SettlementChallenged`).
7. **Overflow aborts.** Deposit, payout, refund and expiry arithmetic use
   `checked_mul`/`checked_add`/`checked_sub` and revert with `Overflow`.
8. **Lease durations are storage-safe.** Durations above
   `MAX_LEASE_DURATION_SECS` (30 days) revert with `DurationTooLong`, and the
   persistent entry is extended for the term plus the grace window, so escrow
   cannot be evicted while it is claimable.
9. **A single lease cannot escrow an unbounded amount.** A deposit that fits
   `i128` but exceeds `MAX_LEASE_DEPOSIT` reverts with `DepositTooLarge`, before
   the lease id is allocated and before the token is called. Checked arithmetic
   alone cannot catch this: a product can be perfectly representable and still
   be three orders of magnitude more than the consumer meant to lock.
10. **Listed prices are leasable.** `register_service` rejects `rate_per_call`
    above `MAX_RATE_PER_CALL`, which equals `MAX_LEASE_DEPOSIT`. A service can
    therefore never be listed at a price that cannot fund even the smallest
    (one-call) lease, and the worst legal `rate × calls` product stays far inside
    `i128`, so a consumer's quote is always the amount that moves.
11. **The admin cannot redirect user funds beyond the capped protocol fee.** It
    can call `set_token`, `set_protocol_fee` (capped at 1,000 bps and charged only
    on provider earnings at settlement), the upgrade entry points, the
    admin-rotation entry points and `resolve_challenge`. Resolution only chooses
    between the provider's proposal and a full consumer refund; apart from the
    configured fee recipient and the split already recorded on chain, there is no
    path that pays an arbitrary recipient.
12. **Every mutation is authenticated.** No state-changing entry point trusts its
    caller without `require_auth()`. `finalize_settlement` is permissionless by
    design: it can only release the exact split already recorded on chain.
13. **A sponsor cannot spend your balance.** `create_lease_for` calls
    `require_auth()` on the delegate *and* the consumer, and the deposit is
    transferred from the consumer; the refund and revoke paths stay bound to the
    consumer alone. Missing either signature reverts before any state changes.
14. **Revocation is not settlement.** A reclaimed lease reports
    `LeaseStatus::Revoked`, keeps `used_calls == 0`, pays the provider nothing,
    and is excluded from `service_stats`, so revenue reporting cannot be
    confused with a refund. An approved early cancellation is the opposite case:
    the provider was paid for served calls, so it is counted like any other
    settlement.
15. **Every mutation is observable.** Each transition emits a typed Soroban event
    with no secret material in it.
16. **Only the current consumer can transfer, and never after settlement.**
    `transfer_lease` rewrites the single `Lease.consumer` field, so access and the
    refund path always belong to the same address (`Unauthorized`,
    `LeaseNotTransferable`, `InvalidConsumer`). A pending early-cancellation
    request is cleared so the previous owner cannot trigger a payout.
17. **The admin role changes hands only with both signatures.** `propose_admin`
    needs the current admin, `accept_admin` needs the proposed address, and a
    proposal expires after `ADMIN_TRANSFER_WINDOW_SECS` (7 days).

## Re-entrancy hardening: checks-effects-interactions

> Design note for issue #7. **Pending maintainer approval.**

The escrow token is a cross-contract call, so every money path is written as
**checks → effects → interactions**, and the ordering is the security property,
not a style preference:

1. **Checks.** Authenticate the actor, then validate ownership, lease state,
timestamps and arithmetic. Nothing has been written and no external contract has
been called, so a rejected call moves no value.
2. **Effects.** Persist the complete post-state in one write: for a settlement
`used_calls` and `settled`, for a revocation `settled`, and for a creation the
lease row itself (with `used_calls = 0` and the locked deposit already recorded)
before the id counter and TTLs are bumped. A re-entrant call re-reads this
committed state.
3. **Interactions.** Only then call `transfer` on the SEP-41 token.

| Entry point | Checks | Effects persisted first | Interaction |
| --- | --- | --- | --- |
| `create_lease` | auth, calls ≠ 0, duration bounds, service active, checked deposit, `MAX_LEASE_DEPOSIT`, token configured, checked expiry | `Lease { used_calls: 0, settled: false, locked_deposit }` | `transfer(consumer → registry)` |
| `settle_lease` | auth, not settled, `verified_calls ≤ allocated_calls`, stored provider, expired or fully consumed, checked payout/refund | `used_calls = verified_calls`, `settled = true` | `transfer(registry → provider)` then `transfer(registry → consumer)` |
| `revoke_expired_lease` | auth, consumer owns lease, not settled, expired, grace elapsed | `settled = true` | `transfer(registry → consumer)` |

**What a hostile token can and cannot do.**

- It cannot reach the registry while the registry is still executing: Soroban
  rejects a call into a contract that is already on the call stack. The two
  adversarial tokens
  (`test_reentrant_token_cannot_settle_a_lease_twice`,
  `test_reentrant_token_cannot_revoke_a_lease_twice`) attempt exactly that from
  inside `transfer`, and the attempt is rejected. That is a host guarantee this
  contract does not control, which is why it is not the only layer.
- The layer the ordering *does* guarantee: the `settled` flag is already
  persisted when the token runs. If a callback does arrive — on a host that
  permits re-entry — `settle_lease` and `revoke_expired_lease` read `settled`
  first and return `LeaseAlreadySettled` before any token call, so the second
  release is rejected and the outer call still completes once. That is pinned
  directly by `test_persisted_settled_flag_blocks_a_second_release`, which shows
  a settled lease rejecting both money paths and a revoked lease rejecting a
  later settlement.
- It can re-enter `create_lease` and mint an additional, separately funded
  lease. That is not a double spend: each lease has its own deposit and its own
  single release, and the re-entrant creation must fund itself through the same
  token.
- It can revert its own transfer, which reverts the whole registry call and every
  state write with it, including the lease id it had already allocated —
  `test_failed_escrow_transfer_rolls_back_the_creation` pins that. That is a
  liveness stall, not a theft: the lease stays unsettled and the consumer's
  revoke path remains open. It is why the admin is trusted to configure a
  well-behaved token.
- Value is released by two transfers in `settle_lease` (payout, then refund).
  The state effect is written before the first one, and the second transfer runs
  after the first has already moved value out of an escrow this contract reports
  as released, so no transfer can run before the lease is settled.

No new storage key, no lock and no unbounded loop is involved: the ordering adds
a single storage write per money path that was already written to, so
per-ledger work stays constant.

## Invariants

Asserted in `contracts/registry/src/test.rs`. The
[contract reference](contract-reference.md) lists the exact error code for each
violation.

- `payout + refund == locked_deposit` for every settlement and every approved
  early cancellation.
- A settled lease never transitions again.
- `settled` is true on-chain before any value leaves the contract.
- A settlement is `Finalized` on-chain before any value leaves the contract.
- No settlement can release more value than was escrowed.
- A challenged settlement moves no value until the admin resolves it.
- Every lease has a consumer path to a full refund, for its entire TTL.
- `service_stats` advances only on provider settlement, and only by exactly
  `verified_calls` and the payout the transfers performed.
- A revoked lease and a settled lease are distinguishable through
  `lease_status` alone.
- Every lease has exactly one consumer, and it owns both access and the refund
  path for its entire TTL; a proposed settlement freezes that ownership.

## Design decisions: token transfers and protocol fees

These are the selected designs for issues #129 and #131.

### #129 — fee-on-transfer token behavior

Two strategies were considered:

- **Balance-delta accounting** would accept fee-on-transfer tokens and record
  only the amount received. It changes the lease's funded value from the
  advertised `rate_per_call × requested_calls`, complicates call pricing and
  refund expectations, and still requires checks on outgoing transfers to
  avoid spending more than escrow holds.
- **Reject non-exact transfers** preserves the current price and lease model.
  The registry measures both sender and recipient balances before and after
  each transfer and requires an exact debit and credit. Unexpected deltas
  return `InvalidTokenBehavior`; Soroban transaction atomicity rolls back the
  token call and all registry state, so no underfunded lease is created and no
  settlement or refund is partially recorded.

The registry uses the second strategy. Checks run on every inbound and
outbound transfer, rather than only when `set_token` is called: configuration
cannot safely probe a token without moving user funds, and a token's behavior
could change after configuration. Fee-on-transfer tokens are therefore not
supported; administrators must choose a token with exact transfer semantics.
The guarantee depends on the token's `balance` implementation being truthful
and stable during the check. It cannot defend against arbitrary malicious
tokens that lie, rebase outside transfers, or otherwise break SEP-41 behavior.

### #131 — capped protocol fee

The fee is an unsigned integer in basis points (10,000 basis points = 100%),
with a contract-enforced hard cap of 1,000 basis points (10%). Only the
authenticated registry admin can set the fee and recipient together. A zero
fee is valid and may have no recipient; a positive fee requires a recipient
that is not the registry itself. New configuration keys are appended and
default to zero fee / no recipient when absent, preserving existing instance
storage and in-flight leases on upgrade.

At settlement, the fee is floored to whole token units from the gross amount
earned for `verified_calls` (`rate_per_call × verified_calls`). The provider
receives gross earned amount minus the fee, and the consumer receives
`locked_deposit - gross earned amount`. Thus rounding always favors the
provider/consumer side rather than increasing the fee, and the unused consumer
refund is never reduced by the fee. The amount is computed with checked,
overflow-safe quotient/remainder arithmetic. The fee rate and recipient are read
and locked when `settle_lease` proposes the split, so they apply even if the
configuration changes before the challenge window closes; each change is
observable through `protocol_fee_set` and the rate cannot exceed the hard cap.

Revoked leases pay **no** protocol fee: the provider earned nothing through
settlement, and the consumer's escape hatch returns the entire deposit. An upheld
challenge likewise returns the full deposit, including any fee withheld by the
proposal. For a finalized settlement,
`provider_payment + protocol_fee + consumer_refund` must equal the recorded
deposit. For revocation or an upheld challenge, `consumer_refund` equals that
full deposit. The `lease_settled` event reports provider payment, fee, and
refund separately.

## Threats considered

| Threat | Mitigation |
| --- | --- |
| Provider claims more calls than allocated | `InvalidCalls` |
| Provider over-reports within the allotment | Consumer challenges inside the 24h window; admin can uphold a full refund |
| Provider settles a lease twice | `settled` flag persisted before transfers + `LeaseAlreadySettled` |
| Payout released while a challenge is open | `SettlementChallenged`; only the admin can resolve |
| Finalize races the challenge deadline | `now < challengeable_until` → `ChallengeWindowStillOpen`; at the boundary challenges are closed |
| Admin upholds every challenge to deny payouts | On-chain `lease_challenge_resolved` events; admin should be cold/multisig; consumer and provider can both observe |
| Attacker settles someone else's lease | `service.provider == provider` check |
| Attacker transfers a service they do not own | `transfer_service` owner check → `Unauthorized` |
| A provider transfer strands in-flight escrow | leases bind to `service_id`; new owner settles, consumer still revokes |
| Attacker revokes someone else's lease | `lease.consumer == consumer` check |
| Attacker transfers someone else's lease | `lease.consumer == consumer` check + `require_auth` on the current consumer |
| Consumer transfers, then revokes as the old owner | Ownership is one field; the revoke/refund path reads the new consumer |
| Lease changes hands after payout | `settled` check in `transfer_lease` (`LeaseNotTransferable`) |
| Consumer cancels early without paying for served calls | Provider approval reports `verified_calls`; no unilateral path reduces the payout |
| Provider approves a cancellation that was never requested | `CancellationNotRequested` |
| Cancellation bypasses the grace window at expiry | Requests are rejected at/after `expires_at` (`LeaseExpired`) |
| Re-entrant token pays a lease twice | checks-effects-interactions; adversarial test |
| Provider strands funds by never settling | 24h grace, then full consumer refund |
| Consumer races the provider at expiry | 24h grace window reserved for the provider |
| Rate overflow creates a cheap lease | `checked_mul` → `Overflow`, and `RateTooHigh` blocks the price before it can ever be leased |
| Typo locks a consumer into an enormous deposit | `MAX_LEASE_DEPOSIT` → `DepositTooLarge` |
| Escrow token has more decimals than assumed | `MAX_LEASE_DEPOSIT` is in base units, so the ceiling tightens as the scale grows |
| Provider lists a price no consumer can rent | `MAX_RATE_PER_CALL = MAX_LEASE_DEPOSIT`, so the cheapest lease of any listed service is fundable |
| Duration overflow wraps expiry | `checked_add` → `Overflow` |
| Delegate locks a consumer's deposit unilaterally | `create_lease_for` requires the consumer's `require_auth()` as well; no state changes without both |
| Delegate claims a refund it sponsored | refunds and revocation are keyed to `lease.consumer`, and the delegate is never stored on the lease |
| Provider inflates reported revenue | revoked leases are excluded from `service_stats`; totals use `checked_add` and revert on overflow |
| Long lease is evicted from storage | `DurationTooLong` + duration-aware TTL extension |
| Fake "KeyLease" contract id | Only ids in [Deployments](deployments.md) are ours |
| Third party takes over the admin role | `accept_admin` requires the proposed address's auth and a proposal made by the sitting admin; adversarial tests with real auth |
| Admin role handed to a mistyped or unreachable address | Two-step hand-over: nothing changes until the successor signs `accept_admin` |
| Forgotten proposal accepted months later | Proposals expire after 7 days (`AdminTransferExpired`); the admin can cancel at any time |
| Silent logic change on upgrade | 24h delay + admin-only execution, emits `upgrade_proposed`/`contract_upgraded`, `contractmeta!` exposes the version |
| Upgrade installs code that misreads the stored layout | Storage schema stamp; state-changing calls stop (`SchemaMigrationRequired`) until an explicit, bounded `migrate` |
| Downgrade to code that cannot read newer data | Stopped with `SchemaVersionUnsupported`; `migrate` refuses, only re-upgrading resumes |

## Running with a multisig admin

KeyLease stores the admin as a standard Soroban `Address`. In production, operators
should avoid using a single hot keypair for the admin role. Instead, the admin
can be a native Stellar multi-signature account (`G...`) or a multisig smart contract.

### Host-enforced authentication

When `admin.require_auth()` is called inside `set_token` or `upgrade`:

- If `admin` is a Stellar account, Soroban's runtime delegates authentication to
  Stellar's native account signing engine.
- If the account is configured with multi-signature weights and operation thresholds
  (e.g., medium threshold for contract invocations), the Stellar host requires
  signatures that satisfy the threshold before the invocation transaction can execute.
- The contract does not need special multisig code; multi-signature security is
  enforced natively at the protocol host layer.

### What the contract can and cannot enforce

| Scope | Contract capability | Details |
| --- | --- | --- |
| **Can enforce** | Execution authority (`require_auth`) | Ensures that the admin account legitimately approved the call based on Stellar's consensus rules |
| **Cannot enforce** | Signer composition | The contract cannot inspect individual signers, public keys, or individual weights |
| **Cannot enforce** | Minimum threshold | The contract cannot verify whether the admin account is 1-of-1, 2-of-3, or 3-of-5 |
| **Cannot enforce** | Signer set immutability | Signers and thresholds can be modified on the Stellar account via standard `SetOptions` operations without contract interaction |

## Audit status

**No external audit of this contract has been performed.** As of v0.2.1 no third
party has reviewed, formally verified or signed off on `contracts/registry`. No
firm is engaged and no report exists. Everything on this page is the project's own
claim about its own code: read [Guarantees](#guarantees) as a specification of
what the authors intended, not as an independent finding.

### Coverage that exists

| What | How much | Where |
| --- | --- | --- |
| Contract tests | 63 | `contracts/registry/src/test.rs`, run by `cargo test --all` |
| Documented guarantees | 10 | [Guarantees](#guarantees) |
| Invariants asserted in tests | 5 | [Invariants](#invariants) |
| Threats modelled | 14 | [Threats considered](#threats-considered) |
| CI gates | 9 | `Format`, `Clippy`, `Test`, `Build (wasm32v1-none)`, `Secret Scan` (gitleaks), `Spell Check`, `Markdown Lint`, `Dependency Policy` (cargo-deny) and `Malware Scan` (ClamAV) in [`.github/workflows/ci.yml`](https://github.com/KeyLease-Security/keylease-core/blob/main/.github/workflows/ci.yml) |

The counts are as of the revision this page is written against; each one is
mechanically checkable from the file it names.

Two of the 63 tests matter more than the rest, because they attack the contract
instead of exercising it:

- `test_reentrant_token_cannot_settle_a_lease_twice` registers a hostile token
  whose `transfer` calls back into `settle_lease` while the first settlement is
  still paying out. The attack is attempted once, and the test asserts the
  re-entrant call errored and the lease ended up settled exactly once. This is
  the only executable proof of the checks-effects-interactions ordering, and it
  is the property that makes a malicious token non-exploitable rather than merely
  inconvenient.
- the full lifecycle test escrowed with the **real Stellar Asset Contract**
  (`env.register_stellar_asset_contract_v2`) rather than `contracts/mock_token`,
  so the money paths are checked against a token this project does not control.

### What that coverage does not establish

A green suite is easy to over-read, so the limits are stated explicitly.

- **The threat model may be incomplete.** The 14 rows are the threats the authors
  thought of. The main value of an audit is the rows it adds, and by definition
  none of those are here yet.
- **Arbitrary tokens are out of scope.** `set_token` accepts any SEP-41 address.
  The suite proves the registry survives a re-entrant token; it cannot prove
  anything about a token that deviates from the interface in ways the registry
  does not expect.
- **Only simulated-ledger behaviour is tested.** The tests run against the
  `soroban-sdk` `Env`, not a deployed network, so instruction-footprint limits,
  eviction under real storage pressure, and consensus-timing edges are not
  covered here. The `soroban-sdk` test host does not enforce `maxEntryTtl` on
  `extend_ttl` at all, so the TTL clamp is asserted from the policy value rather
  than demonstrated as a host rejection. Read the TTL rules in the
  [contract reference](contract-reference.md#storage-classes-and-ttl-policies) as
  analysis, not as measurement.
- **State growth is bounded per call, not in aggregate.** `bump_service` and
  `bump_lease` are permissionless and each one charges its rent to the caller,
  which is what makes them safe to expose — but nothing here bounds how many
  entries may be kept alive or by whom. Persistent state that outlives its
  usefulness is an operational cost, and the suite does not price it.
- **Client code and provider middleware are not this contract.** Anything
  integrating per [Integration](integration.md) is outside the audited surface,
  and outside the surface these guarantees describe.
- **The documentation itself is unaudited.** A page that describes behaviour the
  code does not have is precisely the defect an audit catches and a test suite
  cannot.

### What a mainnet deployment would require

[Deployments](deployments.md#mainnet) records Mainnet as ⛔ not deployed, and
[Deployment → Mainnet](deployment.md#mainnet) gives the reason: deployment is
deferred until the contract is audited. Audited is a process, not a badge, so the
gate list a mainnet launch would have to clear first is:

1. **An independent audit** by a contract-security firm, with the report
   published and linked from the release notes and
   [SECURITY.md](https://github.com/KeyLease-Security/keylease-core/blob/main/SECURITY.md).
   A private report that stays private does not count as clearing this.
2. **Findings fixed and re-proved.** Every High and Medium with a code fix and a
   test in `contracts/registry/src/test.rs` that fails without the fix. Per
   [the developer guide](developer-guide.md), each security-sensitive change gets
   an adversarial case, not just a happy path.
3. **Upgrade trust bounded.** Today a single admin key can swap the Wasm and
   rewrite the escrow rules. Before mainnet value is in range, that key should be
   multisig or timelocked, and the timelock itself reviewed (see
   [Known limitations](#known-limitations)).
4. **A live operation path.** Someone watching the event stream, a named owner
   for the deployment, and a written response procedure. There is no
   protocol-wide pause: `set_service_active(provider, service_id, false)` blocks
   *new* leases on one service and leaves in-flight leases valid, and `upgrade` is
   admin-only. That is a throttle, not a kill switch.
5. **A staged value ramp.** Deploy, cap total escrow to something you would
   accept losing, run real lease cycles against the cap, and only then raise it.
6. **A verifiable record.** The mainnet contract id, Wasm hash and version in
   [`docs/deployments.md`](deployments.md), each confirmed on-chain through
   `version()`, `get_admin()` and `get_token()` rather than taken from the page.

Until 1 through 4 are done, this contract is for Testnet and for limited-value
evaluation. On Testnet every failure mode above costs an afternoon of redeploying
fake XLM; on Mainnet it costs someone's deposit.

## Known limitations

These remaining limitations are stated rather than hidden.

- **Upgrade trust.** The admin can replace the contract Wasm. While using a multisig
  admin prevents a single compromised key from executing an unauthorized upgrade,
  adding an on-chain timelock to upgrades remains future work.
- **No provider key rotation.** A service is bound to the address that registered
  it. Transferring a service is a `wave-medium` issue.
- **No rate updates.** Changing `rate_per_call` requires registering a new
  service; in-flight leases keep their original escrow.
- **Settlement disputes are adjudicated, not proven.** The contract trusts the
  provider's `verified_calls` unless the consumer challenges it. The challenge is
  a 32-byte evidence commitment, and the admin decides off chain; the contract
  cannot verify usage or evidence. Consumers are still protected by the fixed
  allotment and the refund path.
- **Resolution depends on the admin.** A challenged settlement stays locked until
  the admin acts. Settlement entries live for the standard ~30-day persistent TTL,
  so disputes should be resolved well inside that horizon.
- **Early cancellation depends on the provider.** A consumer cannot exit early
  unilaterally; if the provider never approves or rejects, the lease runs to
  expiry and the normal revoke path applies. There is no penalty scheme yet.
- **Transfers are final.** `transfer_lease` is a direct assignment: the recipient
  does not accept, and there is no protocol-level reversal. A mistyped address
  hands the lease (and its refund right) to an unreachable account.
- **Settlement is a single report.** The contract trusts the provider's
  `verified_calls`; it cannot independently observe HTTP usage. Consumers are
  protected by the fixed allotment and the refund path, not by proof of
  non-delivery.
- **Not audited, and nothing on this page substitutes for it.** See
  [Audit status](#audit-status).

## Secret scanning

Pull requests are scanned for committed secrets with
[gitleaks](https://github.com/gitleaks/gitleaks) in CI (`Secret Scan` job). The
scan uses a pinned gitleaks version, fails on findings, and reads allowlist
entries only from `.gitleaks.toml`. Add allowlist entries only for documented
false positives and include a comment explaining why the match is not a secret.

Run locally before opening a PR:

```bash
gitleaks detect --source . --redact --verbose --config .gitleaks.toml
```

## Deployment hygiene

- Only trust contract ids in [`docs/deployments.md`](deployments.md).
- The admin key should be a cold or multisig Stellar account. It can change the
  escrow token and propose/cancel upgrades, but execution waits 24h on-ledger.
  Rotate it with `propose_admin` followed by `accept_admin` from the new
  account; a key that is already lost cannot propose, so rotate *before*
  retiring a key, and prefer a multisig admin whose signers can be replaced at
  the account level.
- Verify the deployed metadata and configuration after deploy:

```bash
stellar contract invoke --id $REGISTRY --source-account admin --network testnet -- version
stellar contract invoke --id $REGISTRY --source-account admin --network testnet -- get_admin
stellar contract invoke --id $REGISTRY --source-account admin --network testnet -- get_token
stellar contract invoke --id $REGISTRY --source-account admin --network testnet -- get_service --service_id 1
```

> Testnet resets (2–4 times a year, at 17:00 UTC) wipe all ledger entries and
> change the contract id. Redeploy after a reset. See [Networks](networks.md).

## Disclosure

Report vulnerabilities privately per
[SECURITY.md](https://github.com/KeyLease-Security/keylease-core/blob/main/SECURITY.md).
We will credit reporters in the release notes unless asked not to.
