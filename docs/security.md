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
| The admin configures a well-behaved SEP-41 token. | A malicious token contract could revert claims and stall settlement payouts. It cannot pay a balance twice: `settled` is persisted before crediting, the claimable entry is removed before the transfer, and a re-entrant token is rejected (`NothingToClaim`). |
| The admin does not upgrade to a malicious Wasm. | An upgrade can change the contract logic. The admin key should be cold or multisig; upgrades emit `contract_upgraded`. |
| The provider reports `verified_calls` honestly, unless the service opts into signed receipts. | It can under-report (it gets paid less) but never over-report past `allocated_calls`. With a receipt key configured, the count must be covered by a provider signature bound to the contract, lease, service and call count. |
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
4. **A lease releases funds once.** Every money path checks `settled` first,
   persists `settled = true`, credits pull-payment balances, and `claim`
   removes the balance before calling the token (`LeaseAlreadySettled`,
   `NothingToClaim`). Checks-effects-interactions is enforced by
   `test_reentrant_token_cannot_claim_a_balance_twice`.
5. **Overflow aborts.** Deposit, top-up, payout and expiry arithmetic use
6. **Early cancellation needs the provider's consent.** Only the consumer can
   request or withdraw, only the owning provider can approve or reject, and only
   approval moves funds (`Unauthorized`, `CancellationNotRequested`). A request
   never blocks use, settlement or revocation and expires with the lease.
7. **A lease releases funds once.** A settlement is proposed once (`settled` is
   persisted at proposal time), its state is persisted as `Finalized` before any
   token call, and every payout path rejects an already-finalized settlement
   (`LeaseAlreadySettled`, `SettlementFinalized`). Checks-effects-interactions is
   enforced by `test_reentrant_token_cannot_settle_a_lease_twice`; the service's
   running totals are written before the transfers, so a re-entrant token cannot
   inflate them either.
8. **The payout is locked during a dispute.** A pending settlement cannot be
   finalized before `challengeable_until`, and a challenged one cannot be
   finalized at all until the admin resolves it (`ChallengeWindowStillOpen`,
   `SettlementChallenged`).
9. **Overflow aborts.** Deposit, payout, refund and expiry arithmetic use
   `checked_mul`/`checked_add`/`checked_sub` and revert with `Overflow`.
10. **Lease durations are storage-safe.** Durations above
   `MAX_LEASE_DURATION_SECS` (30 days) revert with `DurationTooLong`, and the
   persistent entry is extended for the term plus the grace window, so escrow
   cannot be evicted while it is claimable.
11. **A single lease cannot escrow an unbounded amount.** A deposit that fits
   `i128` but exceeds `MAX_LEASE_DEPOSIT` reverts with `DepositTooLarge`, before
   the lease id is allocated and before the token is called. Checked arithmetic
   alone cannot catch this: a product can be perfectly representable and still
   be three orders of magnitude more than the consumer meant to lock.
12. **Listed prices are leasable.** `register_service` rejects `rate_per_call`
    above `MAX_RATE_PER_CALL`, which equals `MAX_LEASE_DEPOSIT`. A service can
    therefore never be listed at a price that cannot fund even the smallest
    (one-call) lease, and the worst legal `rate × calls` product stays far inside
    `i128`, so a consumer's quote is always the amount that moves.
13. **The admin cannot redirect user funds beyond the capped protocol fee.** It
    can call `set_token`, `set_protocol_fee` (capped at 1,000 bps and charged only
    on provider earnings at settlement), the upgrade entry points, the
    admin-rotation entry points and `resolve_challenge`. Resolution only chooses
    between the provider's proposal and a full consumer refund; apart from the
    configured fee recipient and the split already recorded on chain, there is no
    path that pays an arbitrary recipient.
14. **Every mutation is authenticated.** No state-changing entry point trusts its
    caller without `require_auth()`. `finalize_settlement` is permissionless by
    design: it can only release the exact split already recorded on chain.
15. **A sponsor cannot spend your balance.** `create_lease_for` calls
    `require_auth()` on the delegate *and* the consumer, and the deposit is
    transferred from the consumer; the refund and revoke paths stay bound to the
    consumer alone. Missing either signature reverts before any state changes.
16. **Revocation is not settlement.** A reclaimed lease reports
    `LeaseStatus::Revoked`, keeps `used_calls == 0`, pays the provider nothing,
    and is excluded from `service_stats`, so revenue reporting cannot be
    confused with a refund. An approved early cancellation is the opposite case:
    the provider was paid for served calls, so it is counted like any other
    settlement.
17. **Every mutation is observable.** Each transition emits a typed Soroban event
    with no secret material in it.
18. **Only the current consumer can transfer, and never after settlement.**
    `propose_lease_transfer` records a recipient and expiry without moving
    ownership; only that recipient can `accept_lease_transfer` before expiry,
    and the current consumer can cancel or replace the proposal. Acceptance and
    the direct `transfer_lease` alternative rewrite the single `Lease.consumer`
    field, so access and the refund path always belong to the same address
    (`Unauthorized`, `LeaseNotTransferable`, `InvalidConsumer`). A pending
    early-cancellation request is cleared so the previous owner cannot trigger a
    payout.
19. **The admin role changes hands only with both signatures.** `propose_admin`
    needs the current admin, `accept_admin` needs the proposed address, and a
    proposal expires after `ADMIN_TRANSFER_WINDOW_SECS` (7 days).

## Emergency pause scope

`pause` blocks new commitments and ownership/attestor changes. While it is set,
`register_service`, all four lease creation variants, `set_service_active`,
`update_service`, both attestor setters, direct/proposed lease transfers and
lease-transfer acceptance return `ContractPaused` (**error 44**). Every other
exported entry point remains subject to its usual authorization and validation
rules; the complete API-by-API coverage is in the
[contract reference](contract-reference.md#pause-coverage-for-every-entry-point).

The pause leaves the consumer exit paths available. `approve_early_cancel`,
`finalize_settlement`, `resolve_challenge`, and `revoke_expired_lease` can still
move escrow according to the recorded lease and settlement amounts. Settlement
proposals, disputes, ordinary service configuration, upgrade administration,
read-only views, and `bump_service` / `bump_lease` also remain usable. Those
operations do not unpause the registry; only the admin's `unpause` call clears
the flag.

`pause` records the ledger timestamp at which the current pause began in the
instance key `PausedAt`, and `unpause` removes it. The read-only
`get_pause_state` view reports both `paused` and `paused_at` without extending
any TTL or writing storage. A registry paused by an older Wasm has no
`PausedAt` entry and reports `paused_at: None` rather than a fabricated time.

## Invariants

Asserted in `contracts/registry/src/test.rs`. The
[contract reference](contract-reference.md) lists the exact error code for each
violation.

1. `payout + refund == locked_deposit` for every lease.
2. `claimable(provider) + claimable(consumer)` equals the sum of every unsettled
  credit and every stroop credited is withdrawable exactly once.
3. `payout + refund == locked_deposit` for every settlement and every approved
  early cancellation.
4. A settled lease never transitions again.
5. `settled` is true on-chain before any balance is credited or value leaves the
  contract.
6. No lease can leave more value than was escrowed.
7. `settled` is true on-chain before any value leaves the contract.
8. A settlement is `Finalized` on-chain before any value leaves the contract.
9. No settlement can release more value than was escrowed.
10. A challenged settlement moves no value until the admin resolves it.
11. Every lease has a consumer path to a full refund, for its entire TTL.
12. `service_stats` advances only on provider settlement, and only by exactly
  `verified_calls` and the payout the transfers performed.
13. A revoked lease and a settled lease are distinguishable through
  `lease_status` alone.
14. Every lease has exactly one consumer, and it owns both access and the refund
  path for its entire TTL; a proposed settlement freezes that ownership.

## Design decisions: token transfers and protocol fees

### Escrow token lock

`set_token` may change the configured SEP-41 token only after every lease is
settled or revoked and no pending settlement remains. It rejects an attempted
change with `EscrowTokenLocked` (67) for an active lease or a pending/challenged
settlement. Finalized settlements and revoked leases no longer hold in-flight
escrow, so the token may then be rotated.

### Timelocked protocol fee

Protocol fee changes use `propose_protocol_fee`, `cancel_protocol_fee`, and
`execute_protocol_fee`. A proposal stores the fee, recipient, and an
`execute_after` timestamp 24 hours after proposal; execution before that
timestamp fails with `ProtocolFeeDelayNotElapsed` (69). Cancellation removes
the proposal, and a replacement proposal restarts the delay. The legacy
`set_protocol_fee` entry point is deprecated and retained for migration
compatibility; integrations should migrate to the timelocked flow.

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
outbound transfer. `set_token` also calls a read-only `balance(registry)` probe
and rejects an address that does not answer its token interface, but that probe
moves no tokens and only proves the read path exists: it cannot establish exact
transfer semantics, and a token's behavior could change after configuration.
Fee-on-transfer tokens are therefore not supported; administrators must choose
a token with exact transfer semantics.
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
| Attacker revokes someone else's lease | `lease.consumer == consumer` check |
| Re-entrant token pays a balance twice | balance removed before transfer; adversarial test |
| A receipt is reused on another lease, service or deployment | receipt binds contract, lease, service and call count |
| Batch settlement partially applies | validate-all pass before any state change; transaction atomicity |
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

## Threat-model matrix (state-changing entry points)

Every state-changing entry point is listed below with the caller it authorizes,
the adversary it is written against, the check that enforces the boundary, and
the test that covers it. Test names link to the source file. Read-only views are
omitted because they move no funds and require no authorization.
Permissionless entry points (`finalize_settlement`, `bump_*`) are listed with
`any caller` as the actor: they can be invoked by anyone, but they only act on
state already recorded on chain.

| Entry point | Authorized actor | Adversary considered | Enforced check | Covering test |
| --- | --- | --- | --- | --- |
| `init` | admin (once) | second initializer / wrong admin | `AlreadyInitialized` + `admin.require_auth()` | [`test_init_configures_admin_and_token`](https://github.com/KeyLease-Security/keylease-core/blob/main/contracts/registry/src/test.rs) |
| `pause` | admin | non-admin pause | `Unauthorized` | [`test_pause_and_unpause_are_admin_only`](https://github.com/KeyLease-Security/keylease-core/blob/main/contracts/registry/src/test.rs) |
| `unpause` | admin | non-admin unpause | `Unauthorized` | [`test_pause_and_unpause_are_admin_only`](https://github.com/KeyLease-Security/keylease-core/blob/main/contracts/registry/src/test.rs) |
| `set_token` | admin | non-admin token swap; self-reference; non-token address | `Unauthorized` / `InvalidToken` / `InvalidTokenInterface` | [`test_set_token_is_admin_only`](https://github.com/KeyLease-Security/keylease-core/blob/main/contracts/registry/src/test.rs), [`test_set_token_rejects_registry_self_reference`](https://github.com/KeyLease-Security/keylease-core/blob/main/contracts/registry/src/test.rs), [`test_set_token_rejects_non_token_contract`](https://github.com/KeyLease-Security/keylease-core/blob/main/contracts/registry/src/test.rs) |
| `set_protocol_fee` | admin | non-admin fee change; over-cap fee; missing recipient | `Unauthorized` / `FeeTooHigh` / `FeeRecipientRequired` | gap — no dedicated unauthorized-caller test |
| `propose_upgrade` | admin | non-admin upgrade | `Unauthorized` | [`test_upgrade_entry_points_are_admin_only`](https://github.com/KeyLease-Security/keylease-core/blob/main/contracts/registry/src/test.rs) |
| `cancel_upgrade` | admin | non-admin cancel | `Unauthorized` | [`test_upgrade_entry_points_are_admin_only`](https://github.com/KeyLease-Security/keylease-core/blob/main/contracts/registry/src/test.rs) |
| `execute_upgrade` | admin | non-admin execute; early execute | `Unauthorized` / `UpgradeDelayNotElapsed` | [`test_upgrade_entry_points_are_admin_only`](https://github.com/KeyLease-Security/keylease-core/blob/main/contracts/registry/src/test.rs) |
| `migrate` | admin | non-admin migrate | `Unauthorized` | [`test_migrate_is_admin_only`](https://github.com/KeyLease-Security/keylease-core/blob/main/contracts/registry/src/test.rs) |
| `propose_admin` | admin | non-admin rotation | `Unauthorized` | [`test_propose_admin_is_admin_only`](https://github.com/KeyLease-Security/keylease-core/blob/main/contracts/registry/src/test.rs) |
| `cancel_admin_transfer` | admin | non-admin cancel | `Unauthorized` | [`test_cancel_admin_transfer_is_admin_only`](https://github.com/KeyLease-Security/keylease-core/blob/main/contracts/registry/src/test.rs) |
| `accept_admin` | proposed admin | wrong successor; expired proposal | `Unauthorized` / `NoPendingAdminTransfer` / `AdminTransferExpired` | [`test_accept_admin_without_proposal_is_rejected`](https://github.com/KeyLease-Security/keylease-core/blob/main/contracts/registry/src/test.rs) |
| `register_service` | provider | non-provider listing; paused registry; bad rate/hash | `provider.require_auth()` / `ContractPaused` / `InvalidRate` / `RateTooHigh` / `InvalidEndpointHash` | gap — no dedicated unauthorized-caller test |
| `set_service_active` | owning provider | other provider toggle | `Unauthorized` | [`test_set_service_active_is_provider_only`](https://github.com/KeyLease-Security/keylease-core/blob/main/contracts/registry/src/test.rs) |
| `update_service` | owning provider | other provider update | `Unauthorized` | [`test_update_service_is_provider_only`](https://github.com/KeyLease-Security/keylease-core/blob/main/contracts/registry/src/test.rs) |
| `set_service_attestor` | owning provider | other provider attestor change | `Unauthorized` | [`test_set_service_attestor_rejects_non_provider_and_unknown_service_without_event`](https://github.com/KeyLease-Security/keylease-core/blob/main/contracts/registry/src/test.rs) |
| `set_service_attestors` | owning provider | other provider threshold change | `Unauthorized` | gap — no dedicated unauthorized-caller test |
| `set_service_limits` | owning provider | other provider limits change | `Unauthorized` | gap — no dedicated unauthorized-caller test |
| `create_lease` | consumer | delegate without consumer auth; paused registry; over-cap deposit | `consumer.require_auth()` / `ContractPaused` / `DepositTooLarge` | [`test_create_lease_locks_deposit_and_records_terms`](https://github.com/KeyLease-Security/keylease-core/blob/main/contracts/registry/src/test.rs) |
| `create_lease_with_reference` | consumer | same as `create_lease` | same as `create_lease` | gap — no dedicated unauthorized-caller test |
| `create_lease_for` | consumer + delegate | delegate alone; consumer alone | both `require_auth()` | gap — no dedicated unauthorized-caller test |
| `create_lease_for_with_reference` | consumer + delegate | same as `create_lease_for` | same as `create_lease_for` | gap — no dedicated unauthorized-caller test |
| `request_early_cancel` | consumer (lease owner) | non-owner request | `Unauthorized` | gap — no dedicated unauthorized-caller test |
| `withdraw_early_cancel` | consumer (lease owner) | non-owner withdraw | `Unauthorized` | [`test_consumer_can_withdraw_early_cancel`](https://github.com/KeyLease-Security/keylease-core/blob/main/contracts/registry/src/test.rs) |
| `reject_early_cancel` | owning provider | non-owner reject | `Unauthorized` | gap — no dedicated unauthorized-caller test |
| `approve_early_cancel` | owning provider | non-owner approve | `Unauthorized` | gap — no dedicated unauthorized-caller test |
| `set_usage_delegate` | consumer (lease owner) | non-owner delegate change | `Unauthorized` | gap — no dedicated unauthorized-caller test |
| `transfer_lease` | current consumer | non-owner transfer; transfer after settle | `Unauthorized` / `LeaseNotTransferable` | gap — no dedicated unauthorized-caller test |
| `settle_lease` | owning provider | other provider settle | `Unauthorized` | [`test_only_owning_provider_can_settle`](https://github.com/KeyLease-Security/keylease-core/blob/main/contracts/registry/src/test.rs) |
| `settle_lease_attested` | owning provider | other provider settle; bad signature | `Unauthorized` / attestation verification | gap — no dedicated unauthorized-caller test |
| `settle_lease_threshold_attested` | owning provider | other provider settle; insufficient signatures | `Unauthorized` / threshold verification | gap — no dedicated unauthorized-caller test |
| `finalize_settlement` | any caller | none (acts on recorded split) | state checks only | [`test_finalize_settlement_after_cancel_challenge_at_window_boundary`](https://github.com/KeyLease-Security/keylease-core/blob/main/contracts/registry/src/test.rs) |
| `finalize_settlements` | any caller | none (acts on recorded split) | state checks only; batch limits | [`test_finalize_settlements_validates_every_id_before_moving_funds`](https://github.com/KeyLease-Security/keylease-core/blob/main/contracts/registry/src/test.rs) |
| `challenge_settlement` | consumer (lease owner) | non-owner challenge | `Unauthorized` | gap — no dedicated unauthorized-caller test |
| `cancel_challenge` | consumer (lease owner) | non-owner cancel | `Unauthorized` | [`test_consumer_can_cancel_challenge`](https://github.com/KeyLease-Security/keylease-core/blob/main/contracts/registry/src/test.rs) |
| `resolve_challenge` | admin | non-admin resolve | `Unauthorized` | [`test_resolution_is_admin_only_and_needs_a_challenge`](https://github.com/KeyLease-Security/keylease-core/blob/main/contracts/registry/src/test.rs) |
| `revoke_expired_lease` | consumer (lease owner) | non-owner revoke; early revoke | `Unauthorized` / `LeaseNotExpired` / `RevokeWindowNotElapsed` | gap — no dedicated unauthorized-caller test |
| `revoke_expired_leases` | consumer (lease owner) | non-owner batch revoke | `Unauthorized` | gap — no dedicated unauthorized-caller test |
| `bump_service` | any caller | none (extends TTL, caller pays rent) | existence check | [`test_bump_service_rejects_an_unknown_service`](https://github.com/KeyLease-Security/keylease-core/blob/main/contracts/registry/src/test.rs) |
| `bump_services` | any caller | none (extends TTL, caller pays rent) | batch limits | [`test_bump_services_extends_all_and_is_atomic_on_error`](https://github.com/KeyLease-Security/keylease-core/blob/main/contracts/registry/src/test.rs) |
| `bump_lease` | any caller | none (extends TTL, caller pays rent) | existence / settled check | [`test_bump_lease_needs_no_authorization`](https://github.com/KeyLease-Security/keylease-core/blob/main/contracts/registry/src/test.rs) |

### Uncovered gaps

The following state-changing entry points have **no dedicated unauthorized-caller
test** in `contracts/registry/src/test.rs`. They are guarded by `require_auth()`
in the contract code, but a regression that dropped the check would not be caught
by the suite today:

- `set_protocol_fee`
- `register_service`
- `set_service_attestors`
- `set_service_limits`
- `create_lease_with_reference`
- `create_lease_for`
- `create_lease_for_with_reference`
- `request_early_cancel`
- `reject_early_cancel`
- `approve_early_cancel`
- `set_usage_delegate`
- `transfer_lease`
- `settle_lease_attested`
- `settle_lease_threshold_attested`
- `challenge_settlement`
- `revoke_expired_lease`
- `revoke_expired_leases`

`accept_admin` is covered by a proposal-state test rather than an
unauthorized-caller test. Adding one adversarial case per gap is tracked as
follow-up work; see [the developer guide](developer-guide.md) for the expected
shape of such a test.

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
| Contract tests | Run `cargo test --all` for the current total | `contracts/registry/src/test.rs` |
| Documented guarantees | 19 | [Guarantees](#guarantees), numbered 1–19 |
| Invariants asserted in tests | 14 | [Invariants](#invariants), numbered 1–14 |
| Threats modelled | 14 | [Threats considered](#threats-considered) |
| CI gates | 9 | `Format`, `Clippy`, `Test`, `Build (wasm32v1-none)`, `Secret Scan` (gitleaks), `Spell Check`, `Markdown Lint`, `Dependency Policy` (cargo-deny) and `Malware Scan` (ClamAV) in [`.github/workflows/ci.yml`](https://github.com/KeyLease-Security/keylease-core/blob/main/.github/workflows/ci.yml) |

Guarantee and invariant counts match the numbered lists on this page. Run the
test command to see the current test total instead of maintaining a copied
number here.

Two tests matter more than the rest, because they attack the contract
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
3. **Upgrade trust bounded.** The contract enforces a 24-hour delay between an
   admin's upgrade proposal and execution; the admin can cancel a proposal, and
   replacing it restarts the delay. The admin still chooses the replacement Wasm,
   so a mainnet deployment should use a reviewed multisig and exercise the
   cancellation procedure (see [Known limitations](#known-limitations)).
4. **A live operation path.** Someone watching the event stream, a named owner
   for the deployment, and a written response procedure. The admin can pause the
   registry to stop new service registrations, service activation changes and
   lease creation. The pause leaves in-flight settlements, challenges and
   revocations available; use the incident-response procedure for pause and
   resume.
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

- **Upgrade authority remains centralized.** [`propose_upgrade`](contract-reference.md#propose_upgrade)
  queues a Wasm hash that cannot be executed until at least 24 hours later. A
  replacement proposal restarts
  that delay, and the admin can cancel a pending proposal. The delay provides an
  exit window; it does not constrain what authorized replacement code can do.
- **Service ownership cannot be transferred.** The provider address that
  registered a service remains its owner. [`transfer_lease`](contract-reference.md#transfer_lease) transfers an
  individual lease, not the service. A provider can update its service rate and
  endpoint commitment, and can rotate or remove its usage attestor with
  `set_service_attestor`; neither operation changes service ownership.
- **Rate updates affect new leases only.** [`update_service`](contract-reference.md#update_service) changes the rate and
  endpoint commitment for future leases. Existing leases retain their stored
  rate and escrow terms.
- **Pause is an emergency stop with defined scope.** The admin can call
  [`pause`](contract-reference.md#pause) and
  [`unpause`](contract-reference.md#unpause). While paused, service registration, service activation changes
  and new lease creation are blocked. Existing settlements, challenge resolution
  and expired-lease revocation remain available so users can finish or recover
  funds.
- **Attestation proves a signed report, not delivery.** A configured Ed25519
  attestor can sign the canonical lease, service, call-count and expiry fields.
  The contract verifies the key and payload, but cannot establish that an HTTP
  request was actually served. Providers can change or remove the configured
  attestor with [`set_service_attestor`](contract-reference.md#set_service_attestor);
  consumers should inspect it before leasing. The provider submits a signed
  report through [`settle_lease_attested`](contract-reference.md#settle_lease_attested).
- **Settlement disputes are adjudicated, not proven.** A challenge commits to a
  32-byte evidence hash; the contract cannot verify the underlying evidence or
  usage. Only the admin can
  [`resolve_challenge`](contract-reference.md#resolve_challenge), including after the
  challenge window closes. A challenged escrow remains locked until resolution,
  so operators must monitor pending challenges and act before persistent storage
  expires.
- **Early cancellation still depends on the provider.** A consumer cannot exit
  early unilaterally; an unanswered request leaves the lease active until expiry
  and the normal revoke path. There is no penalty scheme.
- **Lease transfers are final.** Use the two-step
  `propose_lease_transfer` / `accept_lease_transfer` flow so a mistyped address
  never receives the lease: only the named recipient can accept, before the
  7-day expiry. The direct `transfer_lease` entry point remains as an immediate
  alternative for verified recipients, but it is a final assignment with no
  acceptance step and no reversal path, so a mistyped address there can still
  make the lease and its refund right unreachable. Settlement or revocation
  during a pending proposal makes it unacceptable.
- **The contract has not been audited.** Do not escrow mainnet value you would be
  unhappy to lose.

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
