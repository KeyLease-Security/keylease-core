# ADR: Single escrow token and capped protocol fee (#286)

- **Status:** Accepted
- **Issue:** [#286 — Add an architecture decision record for the single escrow token and fee model](https://github.com/KeyLease-Security/keylease-core/issues/286)
- **Touches:** `contracts/registry/src/lib.rs`, `contracts/registry/src/storage.rs`,
  `contracts/registry/src/types.rs`, `contracts/registry/src/errors.rs`,
  `contracts/registry/src/events.rs`, `contracts/registry/src/test.rs`,
  `docs/architecture.md`, `docs/security.md`

## Context

A deployment of `KeyLeaseRegistry` can host many providers and services. Every
lease escrows a deposit, and settlement splits that deposit into a provider
payout and a consumer refund. The protocol also charges an optional admin-set
fee on provider earnings. Two questions follow:

1. Which asset does a lease escrow when a deployment lists many services?
2. Which amount is the fee charged on, and how is the split kept honest?

The contract answers both with one asset per deployment and a capped fee that
is withheld only from the provider's earned amount. This record captures that
decision, the alternatives rejected, and the limits that come with it.

## Decision

### One escrow token per deployment

`KeyLeaseRegistry` stores exactly one token address under `DataKey::Token` in
instance storage. The admin configures it once with `set_token`, and every
deposit, payout, refund and fee transfer in the deployment uses that token.
Services do not select an asset: a service's `rate_per_call` is always an
integer amount in the configured token's smallest unit.

`set_token` is admin-only and idempotent. Calling it with the token already
configured returns `Ok(())` without writing storage, extending the TTL or
emitting `escrow_token_set`. Replacing a configured token with another token is
a migration: the admin must settle or revoke in-flight leases first because
existing deposits are denominated in the old asset.

The configured token must be a standard SEP-41 contract with truthful, stable
`balance` values and exact `transfer` semantics. The registry checks sender and
recipient balance deltas on every inbound and outbound transfer. A non-exact
transfer returns `InvalidTokenBehavior` (45), and Soroban transaction
atomicity rolls back the token call and every registry write.

### Capped protocol fee on provider earnings only

The admin configures the fee with `set_protocol_fee(admin, fee_bps,
fee_recipient)`:

- `fee_bps` is an unsigned basis-point rate. `MAX_PROTOCOL_FEE_BPS` is `1_000`,
  which is 10% (10,000 basis points = 100%).
- A zero fee is valid and may have no recipient. A positive fee requires a
  recipient, and the registry itself cannot be the recipient.
- The configuration is stored as `ProtocolFeeBps` and `FeeRecipient` in
  instance storage. Both keys are additive and default to zero fee and no
  recipient when absent, so existing deployments upgrade without a rewrite.
- The fee and recipient are read and locked into `SettlementFee(lease_id)`
  when `settle_lease` proposes a split. A later `set_protocol_fee` cannot change
  a settlement already inside its challenge window.

At settlement, the gross earned amount is `rate_per_call × verified_calls`,
using the rate recovered from `locked_deposit / allocated_calls` so a later
service rate update cannot change an existing lease. The split is:

```text
earned        = rate_per_call × verified_calls
protocol_fee  = floor(earned × fee_bps / 10_000)   // capped by MAX_PROTOCOL_FEE_BPS
payout        = earned − protocol_fee
refund        = locked_deposit − earned
```

The fee is computed with checked, overflow-safe whole/fraction arithmetic. The
floor rounding leaves any remainder with the provider and never increases the
fee. The unused consumer refund is protected: `refund` is derived from the
unused calls, not from the post-fee payout.

Revoked leases pay **no** protocol fee. The provider earned nothing through
settlement, and `revoke_expired_lease` returns the full `locked_deposit` to the
consumer. An upheld challenge also returns the full deposit, including any fee
withheld by the proposal. For every finalized settlement,
`payout + protocol_fee + refund == locked_deposit`.

## Alternatives considered

### Multi-token escrow

A deployment could let each service, or each lease, choose its own SEP-41
escrow token. That was rejected for this protocol revision because it would:

- add a token address to `Service` or `Lease`, widening stored layouts that are
  part of the upgrade and decoding ABI;
- require per-token accounting, balance checks and fee transfers on every money
  path;
- make a service's price meaningful only together with a token, so a provider
  could not quote one `rate_per_call` for a deployment;
- complicate settlement and fee collection when a single lease or service
  touches more than one asset.

A deployment that needs another asset can point the registry at it with
`set_token` after draining in-flight leases, or deploy a separate registry. The
single-token rule keeps the escrow invariant local: the contract's token balance
is the sum of the deposits and pending settlements it records.

### Fee on deposit

A fee could be charged when `create_lease` locks the deposit. That was rejected
because the consumer would pay it before any service was delivered. If the
provider never settled, the consumer's 24-hour revocation refund would either
have to absorb the fee (breaking the "full deposit returns" guarantee) or the
contract would have to track a separate fee liability for every lease. It also
charges a consumer for a lease the provider later cancels or cannot serve.

### Fee on refund

A fee could be charged on the consumer refund instead of on provider earnings.
That was rejected because it would reduce the value of unused calls that were
never served, and it would make the consumer pay twice for an unused balance.
The refund is the consumer's exit path; it stays equal to
`locked_deposit − earned` with no protocol deduction.

### Fee-on-transfer token accounting

Instead of rejecting a token that skims value during transfers, the registry
could record only the balance delta actually received. That was rejected because
it changes the advertised lease value from `rate_per_call × requested_calls`,
breaks refund expectations, and still needs outgoing-transfer checks. The
registry instead requires exact transfers and fails with
`InvalidTokenBehavior` (45).

## Consequences and limits

- **One asset per deployment.** Every service in a registry shares the escrow
  token and its decimals. `MAX_LEASE_DEPOSIT` and `MAX_RATE_PER_CALL` are
  denominated in that token's base units, so a token with more decimals has a
  lower real-world ceiling.
- **Token migration is an operational hazard.** `set_token` changes the asset
  for the whole deployment. The admin must settle or revoke in-flight leases
  before changing it; this decision does not provide an automatic conversion.
- **Admin trust is bounded but present.** The admin chooses the token, the fee
  up to 10%, the fee recipient, and upgrades. The admin cannot move escrowed
  funds, redirect the consumer refund, or charge a fee above the cap. The fee
  recipient is a public address returned by `get_protocol_fee` and announced by
  `protocol_fee_set`.
- **Token behaviour is checked on every transfer.** Rebasing tokens,
  fee-on-transfer tokens and tokens with lying balances are unsupported. The
  check depends on the token's `balance` being truthful and stable during the
  transfer callback.
- **Fees are predictable and committed.** Floor rounding never overcharges, the
  fee is locked at proposal time, and revoked or upheld-challenge settlements
  pay no fee. The `lease_settled` event carries `protocol_fee` alongside
  `payout` and `refund`.
- **Fee collection is explicit.** A positive fee requires a recipient that is
  not the registry. If the recipient is later unset or invalid, a settlement
  that needs to pay a fee fails closed with `FeeRecipientNotSet` (47) rather
  than silently keeping the fee or sending it to the wrong address.

## References

### Fee and token functions

| Symbol | Source |
| --- | --- |
| `set_token` | [`lib.rs` line 386](https://github.com/KeyLease-Security/keylease-core/blob/main/contracts/registry/src/lib.rs#L386) |
| `set_protocol_fee` | [`lib.rs` line 417](https://github.com/KeyLease-Security/keylease-core/blob/main/contracts/registry/src/lib.rs#L417) |
| `get_token` | [`lib.rs` line 1886](https://github.com/KeyLease-Security/keylease-core/blob/main/contracts/registry/src/lib.rs#L1886) |
| `get_protocol_fee` | [`lib.rs` line 1893](https://github.com/KeyLease-Security/keylease-core/blob/main/contracts/registry/src/lib.rs#L1893) |
| `_settle_lease_body` | [`lib.rs` line 1514](https://github.com/KeyLease-Security/keylease-core/blob/main/contracts/registry/src/lib.rs#L1514) |
| `calculate_protocol_fee` | [`lib.rs` line 2910](https://github.com/KeyLease-Security/keylease-core/blob/main/contracts/registry/src/lib.rs#L2910) |
| `finalize_settlement` | [`lib.rs` line 1585](https://github.com/KeyLease-Security/keylease-core/blob/main/contracts/registry/src/lib.rs#L1585) |
| `resolve_challenge` | [`lib.rs` line 1718](https://github.com/KeyLease-Security/keylease-core/blob/main/contracts/registry/src/lib.rs#L1718) |
| `revoke_expired_lease` | [`lib.rs` line 1774](https://github.com/KeyLease-Security/keylease-core/blob/main/contracts/registry/src/lib.rs#L1774) |
| `get_settlement` | [`lib.rs` line 2155](https://github.com/KeyLease-Security/keylease-core/blob/main/contracts/registry/src/lib.rs#L2155) |
| `locked_balance` | [`lib.rs` line 2181](https://github.com/KeyLease-Security/keylease-core/blob/main/contracts/registry/src/lib.rs#L2181) |

The public behavior of these entry points is documented in the
[contract reference](../contract-reference.md#set_token) and
[contract reference — `set_protocol_fee`](../contract-reference.md#set_protocol_fee).
The fee and token storage keys are `Token`, `ProtocolFeeBps`, `FeeRecipient`
and `SettlementFee(u64)` in
[`storage.rs`](https://github.com/KeyLease-Security/keylease-core/blob/main/contracts/registry/src/storage.rs).
The locked fee record is `SettlementFee` in
[`types.rs`](https://github.com/KeyLease-Security/keylease-core/blob/main/contracts/registry/src/types.rs).

### Fee and token errors

| Code | Error | Source |
| --- | --- | --- |
| 14 | `TokenNotSet` | [`errors.rs` line 39](https://github.com/KeyLease-Security/keylease-core/blob/main/contracts/registry/src/errors.rs#L39) |
| 45 | `InvalidTokenBehavior` | [`errors.rs` line 118](https://github.com/KeyLease-Security/keylease-core/blob/main/contracts/registry/src/errors.rs#L118) |
| 46 | `FeeTooHigh` | [`errors.rs` line 120](https://github.com/KeyLease-Security/keylease-core/blob/main/contracts/registry/src/errors.rs#L120) |
| 47 | `FeeRecipientNotSet` | [`errors.rs` line 122](https://github.com/KeyLease-Security/keylease-core/blob/main/contracts/registry/src/errors.rs#L122) |
| 48 | `InvalidFeeRecipient` | [`errors.rs` line 124](https://github.com/KeyLease-Security/keylease-core/blob/main/contracts/registry/src/errors.rs#L124) |

Error codes are append-only. The full list is in the
[contract reference — error codes](../contract-reference.md#error-codes).

### Tests

| Test | Covers |
| --- | --- |
| [`test_init_configures_admin_and_token`](https://github.com/KeyLease-Security/keylease-core/blob/main/contracts/registry/src/test.rs#L506) | Initialization and token configuration. |
| [`test_set_token_is_admin_only`](https://github.com/KeyLease-Security/keylease-core/blob/main/contracts/registry/src/test.rs#L529) | Unauthorized `set_token`. |
| [`test_set_token_first_time_and_change_are_recorded`](https://github.com/KeyLease-Security/keylease-core/blob/main/contracts/registry/src/test.rs#L545) | First configuration, real token change and `escrow_token_set`. |
| [`test_set_token_is_a_noop_when_unchanged`](https://github.com/KeyLease-Security/keylease-core/blob/main/contracts/registry/src/test.rs#L585) | Idempotent repeat call: no write, TTL extension or event. |
| [`test_create_lease_requires_configured_token`](https://github.com/KeyLease-Security/keylease-core/blob/main/contracts/registry/src/test.rs#L1781) | `TokenNotSet` on lease creation. |
| [`test_quote_lease_requires_configured_token`](https://github.com/KeyLease-Security/keylease-core/blob/main/contracts/registry/src/test.rs#L1993) | `TokenNotSet` on quoting. |
| [`test_fee_on_transfer_deposit_is_rejected_atomically`](https://github.com/KeyLease-Security/keylease-core/blob/main/contracts/registry/src/test.rs#L1186) | Non-exact inbound transfer is rolled back. |
| [`test_fee_on_transfer_payout_is_rejected_atomically`](https://github.com/KeyLease-Security/keylease-core/blob/main/contracts/registry/src/test.rs#L1202) | Non-exact payout is rolled back. |
| [`test_fee_on_transfer_refund_is_rejected_atomically`](https://github.com/KeyLease-Security/keylease-core/blob/main/contracts/registry/src/test.rs#L1231) | Non-exact refund is rolled back. |
| [`test_fee_on_transfer_revocation_refund_is_rejected_atomically`](https://github.com/KeyLease-Security/keylease-core/blob/main/contracts/registry/src/test.rs#L1258) | Non-exact revocation refund is rolled back. |
| [`test_calculate_protocol_fee_boundaries`](https://github.com/KeyLease-Security/keylease-core/blob/main/contracts/registry/src/test.rs#L1279) | Fee cap and edge inputs. |
| [`test_calculate_protocol_fee_matches_wide_integer_floor`](https://github.com/KeyLease-Security/keylease-core/blob/main/contracts/registry/src/test.rs#L1302) | Overflow-safe floor arithmetic. |
| [`test_protocol_fee_splits_the_provider_payout`](https://github.com/KeyLease-Security/keylease-core/blob/main/contracts/registry/src/test.rs#L1346) | Provider payout, fee recipient and protected refund. |
| [`test_protocol_fee_is_capped_at_ten_percent`](https://github.com/KeyLease-Security/keylease-core/blob/main/contracts/registry/src/test.rs#L1390) | Maximum 1,000 bps fee. |
| [`test_protocol_fee_rounds_down_to_zero`](https://github.com/KeyLease-Security/keylease-core/blob/main/contracts/registry/src/test.rs#L1411) | Floor rounding leaves the remainder with the provider. |
| [`test_set_protocol_fee_rejects_invalid_configuration`](https://github.com/KeyLease-Security/keylease-core/blob/main/contracts/registry/src/test.rs#L1434) | `FeeTooHigh`, `FeeRecipientNotSet`, `InvalidFeeRecipient` and `Unauthorized`. |
| [`test_set_protocol_fee_emits_event_and_can_be_cleared`](https://github.com/KeyLease-Security/keylease-core/blob/main/contracts/registry/src/test.rs#L1467) | `protocol_fee_set` and clearing to zero. |
| [`test_protocol_fee_is_locked_when_settlement_is_proposed`](https://github.com/KeyLease-Security/keylease-core/blob/main/contracts/registry/src/test.rs#L1494) | Fee is fixed at proposal time. |
| [`test_protocol_fee_change_after_proposal_keeps_locked_fee_and_applies_to_new_settlements`](https://github.com/KeyLease-Security/keylease-core/blob/main/contracts/registry/src/test.rs#L1522) | Old proposal keeps its fee; new proposals use the new rate. |
| [`test_fee_recipient_change_after_proposal_keeps_locked_recipient`](https://github.com/KeyLease-Security/keylease-core/blob/main/contracts/registry/src/test.rs#L1598) | Recipient is fixed at proposal time. |
| [`test_revoked_lease_pays_no_protocol_fee`](https://github.com/KeyLease-Security/keylease-core/blob/main/contracts/registry/src/test.rs#L1638) | Revocation returns the full deposit. |
| [`test_upheld_challenge_refunds_the_withheld_fee`](https://github.com/KeyLease-Security/keylease-core/blob/main/contracts/registry/src/test.rs#L1658) | Upheld challenge returns the full deposit. |
| [`test_rejected_challenge_pays_the_locked_fee`](https://github.com/KeyLease-Security/keylease-core/blob/main/contracts/registry/src/test.rs#L1690) | Rejected challenge releases the locked fee. |
| [`test_set_token_emits_event`](https://github.com/KeyLease-Security/keylease-core/blob/main/contracts/registry/src/test.rs#L3922) | `escrow_token_set` payload. |
| [`test_reentrant_token_cannot_settle_a_lease_twice`](https://github.com/KeyLease-Security/keylease-core/blob/main/contracts/registry/src/test.rs#L4607) | Re-entrancy is rejected despite a hostile token. |
| [`test_reentrant_token_cannot_finalize_settlement_twice`](https://github.com/KeyLease-Security/keylease-core/blob/main/contracts/registry/src/test.rs#L4638) | Finalization cannot pay twice. |
| [`test_reentrant_token_cannot_revoke_expired_lease_twice`](https://github.com/KeyLease-Security/keylease-core/blob/main/contracts/registry/src/test.rs#L4702) | Revocation refund cannot run twice. |
| [`test_reentrant_token_cannot_approve_early_cancel_twice`](https://github.com/KeyLease-Security/keylease-core/blob/main/contracts/registry/src/test.rs#L4729) | Early-cancel payout cannot run twice. |
| [`test_lease_bundle_never_bumps_pending_settlement_or_fee_ttl`](https://github.com/KeyLease-Security/keylease-core/blob/main/contracts/registry/src/test.rs#L5153) | `SettlementFee` TTL behavior. |
| [`test_accepted_admin_holds_pause_and_protocol_fee_rights`](https://github.com/KeyLease-Security/keylease-core/blob/main/contracts/registry/src/test.rs#L8075) | New admin can configure the fee. |
| [`test_lifecycle_matrix_across_6_7_and_18_decimal_sep41_tokens`](https://github.com/KeyLease-Security/keylease-core/blob/main/contracts/registry/src/test.rs#L10133) | Token decimals only change scale, not accounting. |
| [`test_same_lease_shapes_match_between_native_sac_and_sep41_tokens`](https://github.com/KeyLease-Security/keylease-core/blob/main/contracts/registry/src/test.rs#L10177) | Native SAC and custom SEP-41 behave the same. |
| [`test_attested_settlement_matches_plain_settlement_payout_fee_and_refund`](https://github.com/KeyLease-Security/keylease-core/blob/main/contracts/registry/src/test.rs#L11071) | Attested settlement uses the same fee split. |
| [`test_preview_settlement_with_nonzero_fee_matches_saved_proposal`](https://github.com/KeyLease-Security/keylease-core/blob/main/contracts/registry/src/test.rs#L11508) | Fee preview matches the saved proposal. |

## Related records

- [Architecture — SEP-41 token](../architecture.md#sep-41-token)
- [Security model — Design decisions: token transfers and protocol fees](../security.md#design-decisions-token-transfers-and-protocol-fees)
- [How the protocol works — Challenged settlement with a protocol fee](../protocol.md#challenged-settlement-with-a-protocol-fee-worked-example)
- [Contract reference — `set_protocol_fee`](../contract-reference.md#set_protocol_fee)
