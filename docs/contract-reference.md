# Contract reference

`KeyLeaseRegistry` — the Soroban escrow and accounting contract for KeyLease.
Prose sections are maintained from `contracts/registry/src/`; the exported entry
points, events, and error-code tables below are synced from
`contracts/registry/abi_snapshot.json` via
`./scripts/sync-contract-reference.sh --update`.

- **Package:** `keylease-registry`
- **Wasm:** `target/wasm32v1-none/release/keylease_registry.wasm`
- **Network target:** Stellar (`wasm32v1-none`), `soroban-sdk 26`
- **Constants:** `SETTLE_GRACE_PERIOD_SECS = 86_400` (24 hours),
  `MAX_LEASE_DURATION_SECS = 2_592_000` (30 days),
  `MAX_BATCH_SETTLE = 20`, `USAGE_RECEIPT_DOMAIN = "KeyLease/usage-receipt/v1"`
- **Storage TTL:** `LEDGER_BUMP_THRESHOLD = 17_280`, `LEDGER_BUMP_EXTEND = 518_400`;
  leases extend to term + 24h grace + a 1-day buffer
- **Constants:** eight of them, all tabulated in [Constants](#constants)
- **Constants:** nine of them, all tabulated in [Constants](#constants), including
  `SETTLE_GRACE_PERIOD_SECS = 86_400` and `CHALLENGE_WINDOW_SECS = 86_400` (24 hours each)
- **Storage TTL:** leases extend to term + 24h grace + a 1-day buffer, clamped to
  `MAX_ENTRY_TTL_LEDGERS` and to the network's live `maxEntryTtl` (values in the
  table). Only writes and the two `bump_*` entry points extend a TTL; reads never do.
- **On-chain metadata:** `name = KeyLeaseRegistry`, `version`,
  `eventSchemaVersion`, `description`, `repository`, embedded with `contractmeta!`

Every state-changing entry point calls `require_auth()` on the actor it
represents. Errors are returned as `Result<_, Error>`; codes are stable and never
renumbered. Every money-moving path persists its effect before calling the SEP-41
token (checks-effects-interactions).

---

## Rate units and stroops

`rate_per_call`, `locked_deposit`, `payout` and `refund` are `i128` amounts in
the escrow token's **smallest unit** — base units, never whole tokens and never
XLM. The contract does not convert, scale or round: it multiplies and adds
integers. A lease therefore locks `rate_per_call x allocated_calls` base units,
and reading that integer as XLM is the most common integration mistake.

### Native SAC (XLM)

The native Stellar Asset Contract fixes the asset at 7 decimals, so one base
unit is one stroop:

```text
1 XLM    = 10,000,000 stroops
1 stroop = 0.0000001 XLM
```

The demo service on Testnet is registered at `rate_per_call = 1_000_000`. The
worked conversion is:

```text
rate_per_call = 1,000,000 stroops
             = 1,000,000 / 10,000,000 XLM
             = 0.1 XLM per call

500 calls -> locked_deposit = 1,000,000 x 500
                            = 500,000,000 stroops
                            = 50 XLM
```

Those are the numbers in
[How the protocol works — Worked economics](protocol.md#worked-economics);
[Deployments](deployments.md) records the same `1000000` rate on the live
Testnet service.

### Custom SEP-41 tokens

Any SEP-41 token with exact transfer semantics can be configured with
`set_token`. Its `decimals()` sets the scale, and the registry never reads it:
the same integer `rate_per_call` means a different human price per token.

| Token decimals | `rate_per_call = 1,000,000` means |
| --- | --- |
| 7 — native XLM, classic wrapped assets | 0.1 token per call |
| 6 — USDC-style tokens | 1.0 token per call |
| 18 — EVM-style tokens | 0.000000000001 token per call |

Convert with `human_amount = base_units / 10^decimals`. Read `decimals()` from
the token contract, or the issuer's documentation, before pricing a lease: a
deployment that assumes 7 decimals for a 6-decimal token overcharges by 10x, and
one that assumes 7 for an 18-decimal token undercharges by 10^11. The demo rate
`1000000` is 0.1 XLM only because the native asset has 7 decimals.

The two amount caps, [`MAX_RATE_PER_CALL`](#constants) and
[`MAX_LEASE_DEPOSIT`](#constants), are also denominated in base units, so a
token with more decimals has a lower real-world ceiling. The escrow token is
therefore part of the deployment's pricing decision, not just its plumbing.

---

## Challenged settlement with a protocol fee (worked example)

A 500-call lease at `rate_per_call = 1_000_000` locks `500_000_000` stroops.
With a 10% protocol fee configured, a proposal for 320 verified calls splits as
`payout = 320_000_000`, `protocol_fee = 32_000_000`, `provider net = 288_000_000`,
`refund = 180_000_000`. `payout + refund == locked_deposit` at proposal time.

- No challenge: `finalize_settlement` releases 288_000_000 to the provider,
  32_000_000 to the fee recipient and 180_000_000 to the consumer.
- Challenge upheld (`resolve_challenge(..., upheld = true)`): the consumer receives
  the full 500_000_000; the provider and fee recipient receive 0.
- Challenge rejected (`resolve_challenge(..., upheld = false)`): the original
  proposal is released unchanged.

See [protocol.md — Challenged settlement with a protocol fee](protocol.md#challenged-settlement-with-a-protocol-fee-worked-example)
for the full tables and error codes.

### Protocol fee rounding

`calculate_protocol_fee` computes the fee on the gross earned amount
(`rate_per_call x verified_calls`) in basis points and rounds **down** to a
whole token unit:

```text
fee = floor(earned x fee_bps / 10_000)
```

- `fee_bps` is capped at `MAX_PROTOCOL_FEE_BPS` (1,000 bps = 10%); higher
  values return `FeeTooHigh`.
- Rounding favors the provider and the consumer: the fee only shrinks, and the
  consumer refund is never reduced by the fee.
- Small earned amounts can round to a zero fee.
- Revoked leases and upheld challenges pay no fee.

| Earned (base units) | fee_bps | Fee | Provider receives | Consumer refund |
| --- | --- | --- | --- | --- |
| 0 | 1_000 | 0 | 0 | locked_deposit |
| 1 | 1_000 | 0 | 1 | locked_deposit − 1 |
| 10_000 | 1 | 1 | 9_999 | locked_deposit − 10_000 |
| 320_000_000 | 1_000 | 32_000_000 | 288_000_000 | 180_000_000 |

## Constants

Eleven values decide how much money a lease may lock, how much a service may
charge per call, how much of the provider's earnings the protocol may withhold,
for how long, how long the ledger is paid to remember it, and
what revision of the event payload an indexer is decoding. They live in three source files: the amount and timing
bounds in `contracts/registry/src/lib.rs`, the storage lifetime policy in
`contracts/registry/src/storage.rs`, and the payload version in
`contracts/registry/src/events.rs`. This is the single table for all of them —
the source stays authoritative.

| Constant | Value | Unit | Defined in | What it constrains |
| --- | --- | --- | --- | --- |
| `MAX_LEASE_DURATION_SECS` | `2_592_000` | seconds of lease term (= 30 days) | `lib.rs` | **caller input**: `create_lease.duration_secs` |
| `MAX_LEASE_DEPOSIT` | `1_000_000_000_000` | escrow-token base units (= 100,000 of a 7-decimal token) | `lib.rs` | **caller input**: the `rate_per_call x requested_calls` product |
| `MAX_RATE_PER_CALL` | `1_000_000_000_000` | escrow-token base units per call | `lib.rs` | **caller input**: `register_service.rate_per_call` |
| `MAX_PROTOCOL_FEE_BPS` | `1_000` | basis points (= 10%) | `lib.rs` | **admin input**: `set_protocol_fee.fee_bps` |
| `BASIS_POINTS_DENOMINATOR` | `10_000` | basis points (= 100%) | `lib.rs` | nothing directly: the fee-rate denominator |
| `SETTLE_GRACE_PERIOD_SECS` | `86_400` | seconds after expiry (= 24 hours) | `lib.rs` | **who may act**: provider-only settlement window, then consumer revoke |
| `LEDGER_CLOSE_SECS` | `5` | seconds per ledger | `storage.rs` | nothing directly: a conversion factor |
| `LEDGER_BUMP_THRESHOLD` | `17_280` | ledgers remaining (≈ 1 day) | `storage.rs` | **storage only**: when an entry is worth extending |
| `LEDGER_BUMP_EXTEND` | `518_400` | ledgers to extend to (≈ 30 days) | `storage.rs` | **storage only**: how far instance and service entries are pushed out |
| `MAX_ENTRY_TTL_LEDGERS` | `1_555_200` | ledgers (≈ 90 days) | `storage.rs` | **storage only**: the ceiling on any single extension, whatever `expires_at` says |
| `EVENT_SCHEMA_VERSION` | `2` | payload revision (not a release) | `events.rs` | **indexers decode by it**: the first key of every event payload |

**Which of these bound input?** Exactly four, and they bound different things.
Three bound caller input: `MAX_LEASE_DURATION_SECS` is compared against a number
the caller types; `MAX_RATE_PER_CALL` against the single per-call price a
provider publishes; and `MAX_LEASE_DEPOSIT` against a number two of the caller's
arguments produce together. Each earns its own code, `DurationTooLong` (16),
`RateTooHigh` (37) and `DepositTooLarge` (17), and 17 is deliberately not 15:
`Overflow` means the product does not fit `i128`, `DepositTooLarge` means it fits
and is still more than one lease is allowed to lock. Because the rate bound and
the deposit cap are the same number, an `i128`-overflowing rate can no longer be
listed at all. The fourth, `MAX_PROTOCOL_FEE_BPS`, bounds admin input and earns
`FeeTooHigh` (46).
`SETTLE_GRACE_PERIOD_SECS` is never supplied — it is added to `expires_at`, which
the contract computes itself, so it changes *when* an action becomes legal rather
than *what* a caller may pass (`RevokeWindowNotElapsed`, 10 is a consequence of
the ledger clock, not of an argument). `BASIS_POINTS_DENOMINATOR` is the constant
the fee cap is expressed against; together they cap what one fee configuration
can withhold. The four storage constants — the three
`LEDGER_*` values plus `MAX_ENTRY_TTL_LEDGERS` — appear in no signature, no event
and no error: they only decide how much Soroban rent the contract pays, which is
why changing them is a storage decision, not an interface decision.
`EVENT_SCHEMA_VERSION` is the odd one out: it bounds nothing, but unlike the
storage values it is *read by every consumer of the stream*, because it is the
first key of every payload. Changing it is an interface decision.

### `MAX_LEASE_DURATION_SECS = 2_592_000` — seconds

**Why it exists:** `save_lease` extends the lease's persistent entry to cover its
remaining term plus the grace window plus a one-day read buffer
(`lease_ttl_extend`). Bounding the term bounds that extension, so a locked
deposit can never outlive the entry that records it. At thirty days the largest
extension the policy can ask for is 552,960 ledgers, which sits under both
`MAX_ENTRY_TTL_LEDGERS` (1,555,200) and the network's own `maxEntryTtl`
(6,312,000 ledgers on Pubnet and Testnet) — see
[architecture.md — What extends a TTL, and what does not](architecture.md#what-extends-a-ttl-and-what-does-not).

**Bounded range:** `duration_secs` must be in `1..=2_592_000` — `InvalidDuration`
(12) below, `DurationTooLong` (16) above.

**Entry points:** [`create_lease`](#create_lease) enforces it; every later path
inherits it from `expires_at`.
**Tests:** `test_max_duration_is_accepted`, `test_duration_above_max_is_rejected`.
**If you change it:** a larger value is only safe if the TTL math and the host's
maximum entry lifetime still cover term + grace; existing leases are never
invalidated, but callers may legitimately rely on thirty days being the ceiling.
See [protocol.md — Storage and lifetime](protocol.md#storage-and-lifetime).

### `MAX_LEASE_DEPOSIT = 1_000_000_000_000` — escrow-token base units

**Why it exists:** `required_deposit` is `rate_per_call x requested_calls`, so one
extra zero in either argument multiplies straight into an escrow transfer.
Checked arithmetic only refuses a product that does not fit `i128`; it cannot
tell a deliberate wholesale lease from a fat-fingered one, and it cannot see a
token-scale change — a deployment pointed at a token with more decimals than the
native asset turns the same lease into a larger real amount. This bound is the
second guard, and because it is denominated in base units rather than whole
tokens, that higher-decimals deployment gets a *tighter* ceiling in real terms,
which is the direction a guard should fail in.

**How far above ordinary use:** one trillion base units is 100,000 of a
seven-decimal token — XLM in every documented deployment — which is 2,000 times
the 500,000,000 base units in the worked example under
[Protocol — Worked economics](protocol.md#worked-economics). No documented lease
shape reaches it, so the bound is invisible in normal use.

**Bounded range:** `required_deposit ≤ 1_000_000_000_000`; above it,
`DepositTooLarge` (17). A product that overflows `i128` is `Overflow` (15)
instead, and the two are checked in that order — multiply, then bound — which is
why `DepositTooLarge` is only ever reachable for a deposit that fits.

**Entry points:** [`create_lease`](#create_lease) enforces it. The bound is a
`u64`-input guard on an `i128` amount, and it is the only one of the nine whose
unit depends on the escrow token: [`set_token`](#set_token) does not move it, so
switching token changes what the ceiling is *worth*. `settle_lease` and
`revoke_expired_lease` inherit it from `locked_deposit` and never re-check it.
**Tests:** `test_deposit_exactly_at_max_is_accepted`,
`test_deposit_one_above_max_is_rejected`,
`test_deposit_bound_applies_to_the_product_not_the_rate`,
`test_the_two_bounds_fire_at_different_entry_points`.
**If you change it:** raising it costs a Wasm upgrade and a release note, which
is the point — the guard protects consumers from the contract's own arithmetic,
so it is a compile-time constant instead of admin storage that one unsigned
transaction could widen. It never retroactively invalidates an open lease, but
lowering it would reject leases that were legal at the old rate.

### `MAX_RATE_PER_CALL = 1_000_000_000_000` — escrow-token base units per call

**Why it exists:** before it, any positive `i128` was a publishable price, so the
only ceiling on a listing was `checked_mul` failing later, inside `create_lease`,
with an `Overflow` a consumer could not predict from the service record. A rate
above `MAX_LEASE_DEPOSIT` also describes a service nobody can rent: its cheapest
one-call lease is already past the deposit cap.

**Bounded range:** `0 < rate_per_call ≤ 1_000_000_000_000`; above it,
`RateTooHigh` (37). The value is `MAX_LEASE_DEPOSIT` itself, which buys two
properties at once — every listed service can fund at least its smallest lease,
and the worst legal `rate_per_call x requested_calls` is
`1_000_000_000_000 x u32::MAX` ≈ 4.3 x 10^21, below 2^72 and so inside `i128` by
roughly 10^17.

**Entry points:** [`register_service`](#register_service) enforces it at the
listing, so no service row is ever stored with an unleaseable price.
`update_service` re-checks the new rate through the same guard; the lease-time
paths inherit it and keep their own `checked_mul` for the deposit cap.
**Tests:** `test_rate_above_max_is_rejected_at_registration`,
`test_max_rate_is_accepted_and_leasable`,
`test_rate_bound_keeps_deposit_math_inside_i128`,
`test_the_two_bounds_fire_at_different_entry_points`,
`test_quote_lease_overflow_survives_the_rate_bound`.
**If you change it:** a bound above `MAX_LEASE_DEPOSIT` reopens the
unpredictable-`Overflow` case this constant closes; a bound below it makes some
legal deposits unreachably large. Either way it is a compile-time constant, so
the change ships as a Wasm upgrade, and already-listed services keep the rate
they were accepted with.

### `SETTLE_GRACE_PERIOD_SECS = 86_400` — seconds after expiry

**Why it exists:** after a lease expires there is a 24-hour window in which only
the provider can settle. Without it, a provider that was briefly offline at
expiry would lose a legitimate payout to a consumer racing to revoke. The
consumer's exit is still bounded: after the window it reclaims the whole deposit.

**What it gates:** it is added to `expires_at` to compute the revoke deadline,
and it is added to the lease's remaining lifetime in `lease_ttl_extend` — the
same number that protects the provider's payout also keeps the entry alive long
enough for the consumer to claim it.

**Entry points:** [`settle_lease`](#settle_lease) (allowed for the whole window)
and [`revoke_expired_lease`](#revoke_expired_lease) (returns
`RevokeWindowNotElapsed`, 10 inside it). A lease that is neither settled nor yet
revocable sits in this window as `Expired` — see
[`lease_status`](#read-only-views).
**Tests:** `test_provider_can_settle_within_grace_window`,
`test_revoke_during_grace_window_is_rejected`,
`test_expired_unsettled_lease_is_fully_reclaimed`.
**If you change it:** you change the consumer's maximum wait for a refund and the
storage rent of every lease. Because the deadline is derived from `expires_at`
rather than stored per lease, changing the constant moves the revoke line for
leases that are already open. The window is drawn in
[protocol.md — The 24-hour grace window](protocol.md#the-24-hour-grace-window).

### `LEDGER_CLOSE_SECS = 5` — seconds per ledger

**Why it exists:** Soroban TTLs are counted in ledgers, lease durations in
seconds. This constant converts one to the other
(`ledgers = remaining_secs / LEDGER_CLOSE_SECS`).

**Bounds nothing.** No caller sees it, no error depends on it.

**If it drifts from reality:** the estimate is wrong in whichever direction the
network's actual close time moved. An over-estimate pays rent for storage time
nobody uses; an under-estimate shortens the guaranteed lifetime, and nothing else
re-derives it — the contract converts seconds to ledgers itself rather than
reading a network cadence setting. Each extension is separately clamped by
`ttl_ceiling`, the minimum of `MAX_ENTRY_TTL_LEDGERS` and the live
`env.storage().max_ttl()`, so a network that lowers its own cap is followed
rather than contradicted.
**Entry points:** every path that writes a lease, through `save_lease`,
`extend_lease_ttl` and `bump_lease`; see [Storage layout](#storage-layout).

### `LEDGER_BUMP_THRESHOLD = 17_280` — ledgers remaining (≈ 1 day)

**Why it exists:** `extend_ttl(threshold, extend_to)` only rewrites an entry when
its remaining lifetime has already fallen below `threshold`. At 17_280 ledgers
that is a roughly one-day tripwire, so an entry that was just written has a month
of runway before any extension is due — the contract pays for a rent rewrite only
once an entry is genuinely close to expiring. Since reads stopped extending
anything, the runway is measured against the gap between *writes*, which is why a
lease's own term bound is what has to cover it.

**Bounds nothing.** It is a storage-rent parameter.

**Two roles:** for instance and service entries it is the tripwire; for leases it
is *also* the one-day read buffer, because `lease_ttl_extend` adds it on top of
the computed term. Any value here must exceed the longest gap in which an entry
is never *written* — reads no longer close that gap, since every view is pure —
otherwise an entry can lapse while its escrow is still claimable. That is the
hole `bump_service` and `bump_lease` exist to fill, and why a service an indexer
only reads has to be kept alive on purpose; see
[Storage maintenance](#storage-maintenance).
**Entry points:** `extend_instance_ttl` (called by `init`, `set_token`,
`upgrade`, `register_service`, `set_service_active`, `create_lease`,
`settle_lease` and `revoke_expired_lease`) and the save path plus the matching
`bump_*` call for each persistent key.

### `LEDGER_BUMP_EXTEND = 518_400` — ledgers to extend to (≈ 30 days)

**Why it exists:** how far the contract pushes an entry out once it has decided
to pay for an extension. It applies to instance entries (`Admin`, `Token`,
`ServiceCount`, `LeaseCount`) and to `Service(u64)` — not to leases, which use
their own duration-aware extension instead of this generic month.

**Bounds nothing.** It is a storage-rent parameter.

**Entry points:** [`init`](#init), [`set_token`](#set_token),
[`register_service`](#register_service), [`create_lease`](#create_lease) and the
two maintenance calls [`bump_service`](#bump_service) and
[`bump_lease`](#bump_lease) — never a read-only view. The resulting per-key
policy table is in [Storage layout](#storage-layout).

### `MAX_ENTRY_TTL_LEDGERS = 1_555_200` — ledgers (≈ 90 days)

**Why it exists:** every lease's TTL ask is derived from its own `expires_at`, so
if `MAX_LEASE_DURATION_SECS` is ever raised — or an entry is migrated in by an
upgrade with an `expires_at` no `create_lease` would produce today — that ask
would grow without limit. This is the ceiling that stops it, and it is a policy
bound rather than a workaround: it caps how much rent one call can create and how
long a stale entry can squat in the ledger, independent of what `expires_at`
says.

**Where it bites:** `ttl_ceiling` takes the minimum of this constant and the
network's live `env.storage().max_ttl()`, and every extension in `storage.rs`
goes through it. Three bounds nest: the longest valid lease asks for 552,960
ledgers, this ceiling is 1,555,200, and the network publishes 6,312,000 — so a
real lease is never truncated, and the ceiling only ever catches an unreachable
horizon. The ladder is tabulated in
[architecture.md — What extends a TTL, and what does not](architecture.md#what-extends-a-ttl-and-what-does-not).

**Bounds nothing a caller types.** It appears in no signature and raises no error.

**Entry points:** no public call — reached through `save_lease`,
`extend_service_ttl`, `extend_instance_ttl` and both `bump_*` calls.
**Tests:** `test_ttl_ceiling_is_named_and_below_the_network_limit`,
`test_lease_ttl_ask_is_clamped_for_an_unreachable_horizon`,
`test_lease_ttl_ask_floors_once_the_grace_window_is_past`,
`test_lease_ttl_ask_follows_a_lowered_network_max_entry_ttl`.
**If you change it:** raising it lets one write bill more rent; lowering it below
552,960 ledgers starts truncating legitimate thirty-day leases. Note the trap in
proving either: `soroban-test` does not enforce `maxEntryTtl` on `extend_ttl` —
it accepts an over-cap extension, even `u32::MAX`, and never evicts — so the
assertable behaviour here is the clamped value, not a host rejection.

### `EVENT_SCHEMA_VERSION = 2` — payload revision

**Why it exists:** an indexer reading a stream that spans a contract upgrade needs
to know which revision produced a record. The contract's `version` metadata says
which Wasm is deployed *now*; an event recorded six months ago was emitted by
whatever schema was running *then*. This number answers the second question, and
it moves only when an event gains or loses a field, not on every deploy.

**What it is stamped on:** the first map key of every payload, on all eight
events, plus the `eventSchemaVersion` contract-metadata entry. Topics never carry
it — topics are positional and indexers hard-code them as filter keys.

**The rules that make a bump safe:** fields are added, never removed, renamed or
retyped, because the payload is a symbol-keyed map and a decoder that already
reads the old key would break. So a version bump means exactly one thing: this
payload may contain keys you do not know. Absent key means revision `0`, the
pre-versioning contract. The branching table indexers implement lives in
[Integration — Event schema version](integration.md#event-schema-version).

**Bounded range:** nothing is compared against it; consumers branch on it.

**Entry points:** every publishing path — `init`, `set_token`, `upgrade`,
`register_service`, `set_service_active`, `create_lease`, `settle_lease`,
`revoke_expired_lease`.
**Tests:** `test_init_event_is_versioned_on_the_wire`,
`test_service_and_lease_events_are_versioned`,
`test_revoke_event_is_versioned`,
`test_schema_version_is_payload_only_topics_stay_put`.
**If you change it:** this is the one constant whose change is an interface
decision, and it is two edits — the metadata entry is written as a literal
`val = "2"`, and no test compares it to the constant, so bumping one without the
other silently publishes a lie about the stream.

---

## Exported entry points

Generated from `contracts/registry/abi_snapshot.json` via
`./scripts/sync-contract-reference.sh --update`.

<!-- BEGIN ABI_FUNCTIONS -->
| Entry point | Signature | Summary |
| --- | --- | --- |
| `init` | `(admin: Address) -> Result<(), Error>` | Initialize the registry and appoint `admin`. |
| `pause` | `(admin: Address) -> Result<(), Error>` | Trigger an emergency pause. |
| `unpause` | `(admin: Address) -> Result<(), Error>` | Resume normal operations after an emergency pause. |
| `set_token` | `(admin: Address, token: Address) -> Result<(), Error>` | Configure the SEP-41 token used to escrow deposits. |
| `set_protocol_fee` | `(admin: Address, fee_bps: u32, fee_recipient: Option<Address>) -> Result<(), Error>` | Propose a protocol fee change. |
| `propose_protocol_fee` | `(admin: Address, fee_bps: u32, fee_recipient: Option<Address>) -> Result<(), Error>` | Queue a protocol fee and recipient change behind a 24-hour delay. |
| `cancel_protocol_fee` | `(admin: Address) -> Result<(), Error>` | Cancel a pending protocol fee change. |
| `execute_protocol_fee` | `(admin: Address) -> Result<(), Error>` | Execute a protocol fee change after the mandatory delay. |
| `propose_upgrade` | `(admin: Address, new_wasm_hash: BytesN<32>) -> Result<(), Error>` | Queue a Wasm upgrade behind the mandatory `UPGRADE_DELAY_SECS` delay. |
| `cancel_upgrade` | `(admin: Address) -> Result<(), Error>` | Drop a pending upgrade so it can never be executed. |
| `execute_upgrade` | `(admin: Address) -> Result<(), Error>` | Install the pending Wasm, but only once the delay has elapsed. |
| `migrate` | `(admin: Address) -> Result<u32, Error>` | Migrate stored data to `SCHEMA_VERSION` and lift the post-upgrade stop. |
| `propose_admin` | `(admin: Address, new_admin: Address) -> Result<u64, Error>` | Propose `new_admin` as the next registry admin and return the ledger timestamp at which the proposal expires. |
| `cancel_admin_transfer` | `(admin: Address) -> Result<(), Error>` | Withdraw the pending admin transfer. |
| `accept_admin` | `(new_admin: Address) -> Result<(), Error>` | Accept a pending admin transfer and become the registry admin. |
| `register_service` | `(provider: Address, rate_per_call: i128, endpoint_hash: BytesN<32>) -> Result<u64, Error>` | Publish a new leasable service and return its `service_id`. |
| `set_service_active` | `(provider: Address, service_id: u64, is_active: bool) -> Result<(), Error>` | Activate or deactivate a service. |
| `retire_service` | `(provider: Address, service_id: u64) -> Result<(), Error>` | Permanently retire a service. |
| `update_service` | `(provider: Address, service_id: u64, rate_per_call: i128, endpoint_hash: BytesN<32>) -> Result<(), Error>` | Update the rate_per_call and/or endpoint_hash for a service. |
| `set_service_attestor` | `(provider: Address, service_id: u64, attestor: Option<BytesN<32>>) -> Result<(), Error>` | Opt a service into, out of, or onto a different settlement attestor. |
| `set_service_attestors` | `(provider: Address, service_id: u64, config: Option<AttestorSet>) -> Result<(), Error>` | Configure, rotate, or clear an M-of-N threshold attestor set for a service. |
| `create_lease` | `(consumer: Address, service_id: u64, requested_calls: u32, duration_secs: u64) -> Result<u64, Error>` | Lock a deposit and mint a time-bound lease. |
| `create_lease_for` | `(delegate: Address, consumer: Address, service_id: u64, requested_calls: u32, duration_secs: u64) -> Result<u64, Error>` | Mint a lease for `consumer`, submitted and co-signed by `delegate`. |
| `create_lease_with_reference` | `(consumer: Address, service_id: u64, requested_calls: u32, duration_secs: u64, reference_hash: BytesN<32>) -> Result<u64, Error>` | Lock a deposit and mint a lease carrying a consumer-chosen reference hash for reconciliation (for example a digest of an invoice or order id), so the lease can be bound to an off-chain record without a separate mapping. |
| `create_lease_for_with_reference` | `(delegate: Address, consumer: Address, service_id: u64, requested_calls: u32, duration_secs: u64, reference_hash: BytesN<32>) -> Result<u64, Error>` | Mint a lease for `consumer` carrying a reference hash, submitted and co-signed by `delegate`. |
| `request_early_cancel` | `(consumer: Address, lease_id: u64) -> Result<(), Error>` | Request an early cancellation of an active lease. |
| `withdraw_early_cancel` | `(consumer: Address, lease_id: u64) -> Result<(), Error>` | Withdraw a pending early-cancellation request. |
| `reject_early_cancel` | `(provider: Address, lease_id: u64) -> Result<(), Error>` | Decline a pending early-cancellation request. |
| `approve_early_cancel` | `(provider: Address, lease_id: u64, verified_calls: u32) -> Result<(), Error>` | Approve an early cancellation and release the refund immediately. |
| `transfer_lease` | `(consumer: Address, lease_id: u64, new_consumer: Address) -> Result<(), Error>` | Transfer a lease directly to a new consumer in one step, moving the access right and the refund path together. |
| `propose_lease_transfer` | `(consumer: Address, lease_id: u64, new_consumer: Address) -> Result<u64, Error>` | Propose a two-step lease transfer and return the ledger timestamp at which the proposal expires. |
| `cancel_lease_transfer` | `(consumer: Address, lease_id: u64) -> Result<(), Error>` | Withdraw the pending lease transfer for `lease_id`. |
| `accept_lease_transfer` | `(new_consumer: Address, lease_id: u64) -> Result<(), Error>` | Accept a pending lease transfer and become the lease's consumer. |
| `settle_lease` | `(provider: Address, lease_id: u64, verified_calls: u32) -> Result<(), Error>` | Propose a settlement and open the consumer challenge window. |
| `settle_lease_attested` | `(provider: Address, lease_id: u64, verified_calls: u32, attestation: UsageAttestation) -> Result<(), Error>` | Settle a lease using a signed usage attestation. |
| `settle_lease_threshold_attested` | `(provider: Address, lease_id: u64, verified_calls: u32, attestation: ThresholdUsageAttestation) -> Result<(), Error>` | Settle a lease using an M-of-N threshold usage attestation. |
| `finalize_settlement` | `(lease_id: u64) -> Result<(), Error>` | Release a proposed settlement after its challenge window has closed. |
| `finalize_settlements` | `(lease_ids: Vec<u64>) -> Result<(), Error>` | Release 1 to `MAX_FINALIZE_BATCH` proposed settlements atomically. |
| `challenge_settlement` | `(consumer: Address, lease_id: u64, evidence_hash: BytesN<32>) -> Result<(), Error>` | Dispute a proposed settlement with an evidence hash. |
| `cancel_challenge` | `(consumer: Address, lease_id: u64) -> Result<(), Error>` | Withdraw an active challenge, returning the settlement to `Pending`. |
| `resolve_challenge` | `(admin: Address, lease_id: u64, upheld: bool) -> Result<(), Error>` | Resolve an active challenge. |
| `revoke_expired_lease` | `(consumer: Address, lease_id: u64) -> Result<(), Error>` | Reclaim the full deposit for a lease the provider never settled. |
| `bump_service` | `(service_id: u64) -> Result<(), Error>` | Extend the storage entry of a registered service to its standard horizon. |
| `bump_lease` | `(lease_id: u64) -> Result<(), Error>` | Extend the storage entry of a live lease using the existing lease TTL policy. |
| `get_admin` | `() -> Result<Address, Error>` | Return the configured admin, or `NotInitialized` before `init`. |
| `get_token` | `() -> Result<Address, Error>` | Return the configured escrow token, or `TokenNotSet`. |
| `get_protocol_fee` | `() -> (u32, Option<Address>)` | Return the configured protocol fee in basis points and its recipient. |
| `get_pending_upgrade` | `() -> Option<PendingUpgrade>` | Pending upgrade waiting out its delay, if one has been proposed. |
| `get_pending_protocol_fee` | `() -> Option<PendingProtocolFee>` | Pending protocol fee change waiting out its delay, if one has been proposed. |
| `get_pending_admin` | `() -> Option<PendingAdminTransfer>` | The pending admin transfer, if any. |
| `get_pending_lease_transfer` | `(lease_id: u64) -> Option<PendingLeaseTransfer>` | The pending lease transfer for `lease_id`, if any. |
| `version` | `() -> String` | Version string embedded in the Wasm by `contractmeta!`. |
| `schema_version` | `() -> Result<u32, Error>` | Storage schema the stored data conforms to. |
| `code_schema_version` | `() -> u32` | Storage schema the running Wasm was built for (`SCHEMA_VERSION`). |
| `get_protocol_constants` | `() -> ProtocolConstants` | Return every public timing, bound and fee constant compiled into the running Wasm. |
| `service_count` | `() -> u64` | Total number of services registered. |
| `lease_count` | `() -> u64` | Total number of leases ever created. |
| `get_service` | `(service_id: u64) -> Result<Service, Error>` | Fetch a registered service. |
| `get_service_attestor` | `(service_id: u64) -> Result<Option<BytesN<32>>, Error>` | Fetch the single-key settlement attestor configured for `service_id`, if any. |
| `get_service_attestors` | `(service_id: u64) -> Option<AttestorSet>` | Fetch the M-of-N threshold attestor configuration for `service_id`, if any. |
| `services_for_provider` | `(provider: Address, after: u32, limit: u32) -> Result<ProviderServicePage, Error>` | List the services `provider` owns, oldest first, one bounded page at a time. |
| `is_service_retired` | `(service_id: u64) -> Result<bool, Error>` | Whether the service has been permanently retired. |
| `leases_for_consumer` | `(consumer: Address, after: u32, limit: u32) -> Result<ConsumerLeasePage, Error>` | List lease ids currently owned by `consumer`, in ascending creation order. |
| `get_lease` | `(lease_id: u64) -> Result<Lease, Error>` | Fetch a lease. |
| `get_lease_bundle` | `(lease_id: u64) -> Result<LeaseBundle, Error>` | Fetch a lease and its derived admission state in a single read. |
| `quote_lease` | `(service_id: u64, requested_calls: u32, duration_secs: u64) -> Result<LeaseQuote, Error>` | Predict what `KeyLeaseRegistry::create_lease` would lock, without auth or a transfer. |
| `preview_settlement` | `(lease_id: u64, verified_calls: u32) -> Result<SettlementPreview, Error>` | Predict the split `KeyLeaseRegistry::settle_lease` would propose, without auth and without proposing anything. |
| `preview_early_cancel` | `(lease_id: u64, verified_calls: u32) -> Result<EarlyCancelPreview, Error>` | Predict the split `KeyLeaseRegistry::approve_early_cancel` would release, without auth and without cancelling anything. |
| `lease_status` | `(lease_id: u64) -> Result<LeaseStatus, Error>` | Derive the lifecycle status of a lease at the current ledger time. |
| `is_lease_settleable` | `(lease_id: u64) -> Result<bool, Error>` | Return whether a lease can be settled at the current ledger time. |
| `service_stats` | `(service_id: u64) -> Result<ServiceStats, Error>` | Lifetime settlement totals for a service: leases settled, calls billed and tokens paid out. |
| `remaining_calls` | `(lease_id: u64) -> Result<u32, Error>` | Number of calls still available on a lease (zero once settled/expired). |
| `locked_balance` | `(lease_id: u64) -> Result<i128, Error>` | Escrow balance owed to a lease, in token stroops, at the current ledger time. |
| `get_settlement` | `(lease_id: u64) -> Result<Settlement, Error>` | Fetch the settlement proposed for a lease. |
| `is_paused` | `() -> bool` | Return whether the registry is currently paused. |
| `get_pause_state` | `() -> PauseState` | Return the current emergency pause state and when the pause began. |
| `get_services` | `(start: u64, limit: u32) -> Result<ServicePage, Error>` | One bounded page of the service catalogue, ascending by id. |
| `get_leases` | `(start: u64, limit: u32) -> Result<LeasePage, Error>` | One bounded page of the lease record, ascending by id. |
| `set_usage_delegate` | `(consumer: Address, lease_id: u64, delegate: Option<Address>) -> Result<(), Error>` | Grant service access to one presenter, or pass None to revoke access. |
| `get_usage_delegate` | `(lease_id: u64) -> Result<Option<Address>, Error>` | Read the authorized presenter of a usable lease without extending TTL. |
| `get_active_services` | `(after: u64, limit: u32) -> Result<ServicePage, Error>` | Read active services from a bounded range, passing next_start as after. |
| `get_challenged_leases` | `(after: u64, limit: u32) -> Result<ChallengePage, Error>` | List open challenges by ascending lease id, strictly after the cursor. |
| `revoke_expired_leases` | `(consumer: Address, lease_ids: Vec<u64>) -> Result<(), Error>` | Revoke 1 to 12 distinct expired leases and refund their owner atomically. |
| `bump_services` | `(service_ids: Vec<u64>) -> Result<(), Error>` | Extend the storage entries of 1 to 20 distinct registered services atomically. |
| `set_service_limits` | `(provider: Address, service_id: u64, max_calls: u32, max_duration_secs: u64) -> Result<(), Error>` | Configure or clear per-service maximum calls and duration for new leases. |
| `get_service_limits` | `(service_id: u64) -> Result<ServiceLimits, Error>` | Read a service's configured lease limits (zeros mean unset / protocol default). |
| `set_service_open_lease_limit` | `(provider: Address, service_id: u64, max_open_leases: Option<u32>) -> Result<(), Error>` | Set or clear the per-consumer cap on simultaneously unsettled leases for a service. |
| `get_service_open_lease_limit` | `(service_id: u64) -> Result<Option<u32>, Error>` | Read a service's per-consumer open-lease cap (`None` means no cap). |
| `approve_early_cancel_attested` | `(provider: Address, lease_id: u64, verified_calls: u32, attestation: UsageAttestation) -> Result<(), Error>` | Approve an early cancellation with a signed usage attestation. |
| `approve_early_cancel_threshold` | `(provider: Address, lease_id: u64, verified_calls: u32, attestation: ThresholdUsageAttestation) -> Result<(), Error>` | Approve an early cancellation with an M-of-N threshold usage attestation. |
| `set_escrow_cap` | `(admin: Address, cap: Option<i128>) -> Result<(), Error>` | Set or clear the cap on the total value held in escrow. |
| `total_locked` | `() -> i128` | Query whether the registry is currently paused by admin emergency action. |
| `get_escrow_cap` | `() -> (Option<i128>, i128)` | The configured escrow cap (`None` when uncapped) and the current `KeyLeaseRegistry::total_locked`. |
<!-- END ABI_FUNCTIONS -->

---

## Administration

### `init`

```rust
pub fn init(env: Env, admin: Address) -> Result<(), Error>
```

Initialize the registry and appoint `admin`.

- **Caller / auth:** `admin` must authorize.
- **Trigger:** once, immediately after deploy.
- **Preconditions:** the registry must not already be initialized.
- **State:** sets `Admin` and `SchemaVersion = SCHEMA_VERSION`; extends instance TTL.
- **Events:** `registry_initialized { admin }`.
- **Errors:** `AlreadyInitialized`, also returned when a `SchemaVersion`
  entry already exists without an admin (state this contract did not write).
- **Notes:** the admin can only call `set_token`, manage upgrades through the
  propose/execute/cancel flow below and use the admin-rotation entry points. It
  cannot move user funds.

### `set_token`

```rust
pub fn set_token(env: Env, admin: Address, token: Address) -> Result<(), Error>
```

Point the registry at the SEP-41 token used for every deposit and payout.

- **Caller / auth:** `admin`, and `admin` must match the stored admin.
- **Trigger:** once at setup; again only to migrate the escrow asset.
- **Preconditions:** `token` is not the registry's own address; a new token
  answers a read-only SEP-41 `balance(registry)` probe, and no lease is active
  or unsettled.
- **State:** sets `Token`; extends instance TTL.
- **Events:** `escrow_token_set { admin, token }` — only when the token actually
  changes.
- **Errors:** `NotInitialized`, `Unauthorized`, `InvalidToken`,
  `InvalidTokenInterface`, `EscrowTokenLocked`, `SchemaMigrationRequired`,
  `SchemaVersionUnsupported`.
- **Notes:** the native Stellar Asset Contract (SAC) is the usual value. Changing
  the token is locked while any lease is live or has a pending/challenged
  settlement. Settled or revoked leases no longer hold escrow and do not block
  a migration. The
  registry's own address is rejected with `InvalidToken` before any storage
  write, so escrow calls can never re-enter the registry through the token
  interface. Before a new token is stored, `set_token` calls
  `balance(registry)` as a read-only probe and rejects an address that does not
  answer with `InvalidTokenInterface`; the failed probe writes nothing and emits
  no event. The probe is only an interface check: it moves no tokens, proves
  only that `balance(Address) -> i128` is exported and callable, and cannot
  prove that `transfer` exists, behaves exactly, or stays compatible later.
  Every deposit, payout and refund therefore still verifies exact balance deltas
  at transfer time (`InvalidTokenBehavior`).
- **Idempotent:** calling `set_token` with the token that is already configured
  returns `Ok(())` and does nothing — no storage write, no TTL extension, no
  probe and no event — so a repeated call cannot be mistaken for a migration.
  Auth and the stored-admin check still run first, so an unauthorized caller
  receives `Unauthorized` either way.

### `set_protocol_fee`

```rust
pub fn set_protocol_fee(
    env: Env,
    admin: Address,
    fee_bps: u32,
    fee_recipient: Option<Address>,
) -> Result<(), Error>
```

Deprecated compatibility entry point. It is retained for migration; new
integrations should use `propose_protocol_fee` so a fee change has a public
24-hour warning period.

- **Caller / auth:** `admin`, and `admin` must match the stored admin.
- **Preconditions:** `fee_bps ≤ MAX_PROTOCOL_FEE_BPS` (1,000 bps = 10%). A
  non-zero fee requires `fee_recipient`; the recipient cannot be the registry
  itself.
- **State:** sets `ProtocolFeeBps` and `FeeRecipient`; extends instance TTL.
- **Events:** `protocol_fee_set { schema_version, admin, fee_bps, fee_recipient }`.
- **Errors:** `NotInitialized`, `Unauthorized`, `FeeTooHigh`,
  `FeeRecipientNotSet`, `InvalidFeeRecipient`, `SchemaMigrationRequired`,
  `SchemaVersionUnsupported`.
- **Notes:** a zero fee may clear the recipient. The configuration is read and
  locked when `settle_lease` proposes a split, so changing it later does not
  alter a settlement already inside its challenge window. The fee is never
  charged on a revoked lease or on the unused consumer refund.

### `propose_protocol_fee`

```rust
pub fn propose_protocol_fee(env: Env, admin: Address, fee_bps: u32,
                            fee_recipient: Option<Address>) -> Result<(), Error>
```

Queues a fee and recipient change for 24 hours. A new proposal replaces the
pending proposal and restarts the delay.

- **State:** stores `PendingProtocolFee` with `fee_bps`, `fee_recipient`, and
  `execute_after`.
- **Events:** `protocol_fee_proposed { schema_version, admin, fee_bps,
  fee_recipient, execute_after }`.
- **Errors:** the same validation errors as `set_protocol_fee`,
  plus `SchemaMigrationRequired` / `SchemaVersionUnsupported`.

### `cancel_protocol_fee`

Cancels the pending fee proposal. It emits `protocol_fee_canceled` and fails
with `NoPendingProtocolFee` when no proposal exists.

### `execute_protocol_fee`

Applies a pending fee proposal only at or after `execute_after`. Execution
before the delay fails with `ProtocolFeeDelayNotElapsed`; execution emits
`protocol_fee_executed`.

### `set_escrow_cap`

```rust
pub fn set_escrow_cap(env: Env, admin: Address, cap: Option<i128>) -> Result<(), Error>
```

Set or clear the cap on the total value held in escrow, for a staged mainnet
value ramp.

- **Caller / auth:** `admin`, and `admin` must match the stored admin.
- **Preconditions:** `Some(cap)` must be positive and at least the current
  `total_locked`. The cap cannot be lowered below the value already locked; to
  stop new leases entirely, use `pause`. `None` removes the cap.
- **State:** sets or removes `EscrowCap`; extends instance TTL.
- **Effects:** while a cap is set, every lease-creation path rejects a lease
  whose deposit would push `total_locked` above it with `EscrowCapExceeded`,
  before any state write or token transfer. Existing leases are unaffected.
- **Events:** `escrow_cap_set { schema_version, admin, cap }`.
- **Errors:** `NotInitialized`, `Unauthorized`, `InvalidEscrowCap`,
  `SchemaMigrationRequired`, `SchemaVersionUnsupported`.

### Escrow total (`total_locked`)

`TotalLocked` (instance storage) is the sum of `locked_deposit` still held in
escrow. It rises in `create_lease` (and every other creation path) and falls,
with checked arithmetic, when funds leave escrow: `approve_early_cancel` (and
its attested variants), `revoke_expired_lease(s)`, `finalize_settlement(s)` and
`resolve_challenge` (payout + protocol fee + refund). Proposing a settlement
(`settle_lease*`) leaves it unchanged because the funds stay in escrow during
the challenge window. At any time it equals the sum of `locked_balance` over all
leases created since the counter was introduced; leases created before it are
not counted, and releasing them lowers the counter no further than zero.

### `propose_upgrade`

```rust
pub fn propose_upgrade(
    env: Env,
    admin: Address,
    new_wasm_hash: BytesN<32>,
) -> Result<(), Error>
```

Queue a Wasm upgrade behind the mandatory `UPGRADE_DELAY_SECS` (24h) delay.

- **Caller / auth:** `admin`, and `admin` must match the stored admin.
- **Trigger:** a released bug fix or feature, after uploading the Wasm with
  `stellar contract upload`.
- **State:** writes `PendingUpgrade { new_wasm_hash, execute_after }`; a new
  proposal replaces the old one and restarts the delay.
- **Events:** `upgrade_proposed { schema_version, admin, new_wasm_hash, execute_after }`.
- **Errors:** `NotInitialized`, `Unauthorized`, `InvalidWasmHash`, `Overflow`.
- **Notes:** an all-zero `new_wasm_hash` is rejected with `InvalidWasmHash`
  before anything is stored or published, because it names no uploaded artifact
  and would only fail after the 24-hour delay while blocking the pending slot.
  `execute_after` is a ledger timestamp. Consumers can read it with
  `get_pending_upgrade` and exit before it is reached.

### `cancel_upgrade`

```rust
pub fn cancel_upgrade(env: Env, admin: Address) -> Result<(), Error>
```

Drop a pending proposal without installing any code.

- **Caller / auth:** `admin`, and `admin` must match the stored admin.
- **Effects:** removes `PendingUpgrade`.
- **Events:** `upgrade_cancelled { schema_version, admin, new_wasm_hash }`.
- **Errors:** `NotInitialized`, `Unauthorized`, `NoPendingUpgrade`.

### `execute_upgrade`

```rust
pub fn execute_upgrade(env: Env, admin: Address) -> Result<(), Error>
```

Install the proposed Wasm through `env.deployer().update_current_contract_wasm`.

- **Caller / auth:** `admin`, and `admin` must match the stored admin.
- **Preconditions:** a proposal exists and `ledger.timestamp() >= execute_after`.
- **Effects:** removes `PendingUpgrade` and installs the proposed hash.
- **Events:** `contract_upgraded { schema_version, admin, new_wasm_hash, execute_after }`.
- **Errors:** `NotInitialized`, `Unauthorized`, `NoPendingUpgrade`,
  `UpgradeDelayNotElapsed`.
- **Notes:** the contract id, storage and balances are preserved, so an upgrade
  must never change the `DataKey` layout or the meaning of stored values without
  bumping the storage schema. See [Deployment](deployment.md#upgrading).
- **Schema:** not gated on the schema check, so it stays callable while the
  registry is stopped and a bad upgrade can always be reverted. An upgrade to a
  Wasm with a higher `storageSchemaVersion` stops every state-changing entry
  point until `migrate` runs.

### `migrate`

```rust
pub fn migrate(env: Env, admin: Address) -> Result<u32, Error>
```

Migrate stored data to the running Wasm's storage schema (`SCHEMA_VERSION`) and
return the version now in force.

- **Caller / auth:** `admin`, and `admin` must match the stored admin.
- **Trigger:** immediately after every `execute_upgrade`.
- **Effects:** applies each bounded `storage::migrate_step` from the stored
  version up to `SCHEMA_VERSION`, writes the new `SchemaVersion` and extends
  the instance TTL, all atomically. When the schema is already current, nothing
  is written and no event is published.
- **Events:** `schema_migrated { admin, from_version, to_version }`.
- **Errors:** `NotInitialized`, `Unauthorized`, `SchemaVersionUnsupported`
  (the stored schema is newer than this Wasm, or has no migration path).
- **Notes:** see [Storage schema migrations](deployment.md#storage-schema-migrations)
  for how a migration is proposed, reviewed and executed.

### Schema gate

Every state-changing entry point other than the ones listed below — `set_token`,
`propose_admin`, `cancel_admin_transfer`, `accept_admin`,
`register_service`, `set_service_active`, `update_service`,
`set_service_attestor`, `set_service_attestors`, `create_lease`, `create_lease_for`,
`request_early_cancel`, `withdraw_early_cancel`, `reject_early_cancel`,
`approve_early_cancel`, `settle_lease`, `settle_lease_attested`,
`settle_lease_threshold_attested` and `revoke_expired_lease` — first checks that the stored schema equals
`SCHEMA_VERSION`. Otherwise it returns `SchemaMigrationRequired` (data older than
the code) or `SchemaVersionUnsupported` (data newer than the code). `init`,
`propose_upgrade`, `cancel_upgrade`, `execute_upgrade`, `migrate`,
`bump_service`, `bump_lease` and every view are not gated.

### Storage schema migrations

See [Deployment — Storage schema migrations](deployment.md#storage-schema-migrations)
and the [Developer guide migration playbook](developer-guide.md#storage-schema-migration-playbook).
A migration bumps `SCHEMA_VERSION`, adds a bounded `migrate_step` arm, preserves
legacy decoding, and is executed as propose → wait 24 h → execute → migrate →
verify `schema_version`. A downgrade leaves the registry stopped with
`SchemaVersionUnsupported` (39).

### `propose_admin`

```rust
pub fn propose_admin(env: Env, admin: Address, new_admin: Address) -> Result<u64, Error>
```

Start a two-step admin hand-over to `new_admin` and return `expires_at`.

- **Caller / auth:** `admin`, and `admin` must match the stored admin.
- **Preconditions:** `new_admin != admin`.
- **State:** stores `PendingAdmin { proposed_by, new_admin, proposed_at,
  expires_at }` with `expires_at = now + ADMIN_TRANSFER_WINDOW_SECS` (7 days),
  replacing any earlier proposal; extends instance TTL. The admin does **not**
  change yet.
- **Events:** `admin_transfer_proposed { admin, new_admin, expires_at }`.
- **Errors:** `NotInitialized`, `Unauthorized`, `InvalidAdmin`, `Overflow`.

### `cancel_admin_transfer`

```rust
pub fn cancel_admin_transfer(env: Env, admin: Address) -> Result<(), Error>
```

Withdraw the pending proposal, whether or not it has expired.

- **Caller / auth:** `admin`, and `admin` must match the stored admin.
- **State:** removes `PendingAdmin`; extends instance TTL.
- **Events:** `admin_transfer_canceled { admin, new_admin }`.
- **Errors:** `NotInitialized`, `Unauthorized`, `NoPendingAdminTransfer`.

### `accept_admin`

```rust
pub fn accept_admin(env: Env, new_admin: Address) -> Result<(), Error>
```

Complete the hand-over and become the admin.

- **Caller / auth:** `new_admin`, which must be the proposed address.
- **Preconditions:** a proposal is pending, names `new_admin`, was made by the
  admin still in office, and `now < expires_at`.
- **State:** sets `Admin = new_admin`; removes `PendingAdmin`; extends instance
  TTL. The previous admin loses every admin right in the same transaction.
- **Events:** `admin_transfer_accepted { previous_admin, new_admin }`.
- **Errors:** `NotInitialized`, `NoPendingAdminTransfer`, `Unauthorized`,
  `AdminTransferExpired`.
- **Notes:** `propose_admin` carries the outgoing admin's authorization and
  `accept_admin` the incoming one's, so the hand-over as a whole needs both and
  no third party can complete it.

### `pause`

```rust
pub fn pause(env: Env, admin: Address) -> Result<(), Error>
```

Block new commitments during an incident. Admin only.

- **Caller / auth:** `admin`, and `admin` must match the stored admin.
- **State:** sets `DataKey::Paused = true` and records the current ledger
  timestamp in `DataKey::PausedAt`, both in instance storage; extends instance
  TTL. A repeated `pause` is a no-op that keeps the original timestamp.
- **Events:** `emergency_paused { schema_version, admin }`.
- **Errors:** `NotInitialized`, `Unauthorized`.
- **Notes:** blocks `register_service`, `set_service_active`, `create_lease` and
  `create_lease_for`. It never blocks `settle_lease` / `finalize_settlement`,
  consumer revocation, or their refunds: escrow must stay releasable. An absent
  flag means unpaused, so an upgrade needs no migration. A registry paused by an
  older Wasm has no `PausedAt` key and reports `paused_at: None` from
  `get_pause_state`.

#### Pause coverage for every entry point

The pause is a new-commitment gate, not a general write lock. Every exported
entry point is accounted for below. `ContractPaused` is error **44**; it is
returned by the four blocked calls before they can create a service, change its
active flag, or transfer a lease deposit.

| Pause behavior | Entry points | Token movement while paused | Pause-specific error |
| --- | --- | --- | --- |
| Blocked — new commitments | `register_service`, `create_lease`, `create_lease_with_reference`, `create_lease_for`, `create_lease_for_with_reference` | None; lease creation is rejected before token transfer. | `ContractPaused` (44) |
| Blocked — service and ownership changes | `set_service_active`, `update_service`, `set_service_attestor`, `set_service_attestors`, `transfer_lease`, `propose_lease_transfer`, `accept_lease_transfer` | None. Pending transfer cancellation remains available. | `ContractPaused` (44) |
| Emergency control | `pause`, `unpause` | None. | None |
| Registry and upgrade administration | `init`, `set_token`, `set_protocol_fee`, `propose_upgrade`, `cancel_upgrade`, `execute_upgrade`, `migrate`, `propose_admin`, `cancel_admin_transfer`, `accept_admin` | None. | None |
| Service changes allowed | `set_service_limits`, `set_usage_delegate`, `retire_service` | None. | None |
| Lease requests and records allowed | `cancel_lease_transfer`, `request_early_cancel`, `withdraw_early_cancel`, `reject_early_cancel`, `settle_lease`, `settle_lease_attested`, `settle_lease_threshold_attested`, `challenge_settlement`, `cancel_challenge` | None. Settlement calls only propose a split; no funds move until a release call. | None |
| Settlement and refund releases | `approve_early_cancel`, `finalize_settlement`, `resolve_challenge`, `revoke_expired_lease`, `revoke_expired_leases` | Yes, only the amount dictated by the stored lease and settlement rules; no arbitrary recipient can be supplied. | None |
| Storage maintenance | `bump_service`, `bump_lease` | None; the caller pays the storage rent for an eligible TTL extension. | None |
| Read-only views | `get_usage_delegate`, `get_active_services`, `get_challenged_leases`, `get_admin`, `get_pending_admin`, `get_token`, `get_protocol_fee`, `get_protocol_constants`, `get_pending_upgrade`, `version`, `schema_version`, `code_schema_version`, `service_count`, `lease_count`, `get_service`, `services_for_provider`, `get_lease`, `get_lease_bundle`, `quote_lease`, `preview_settlement`, `preview_early_cancel`, `lease_status`, `is_lease_settleable`, `service_stats`, `remaining_calls`, `locked_balance`, `get_settlement`, `is_paused`, `get_pause_state`, `get_services`, `get_leases` | None; the bundle never extends TTLs. Legacy settlement reads may refresh settlement and fee TTLs. | None |

All unblocked entry points still enforce their ordinary authorization,
preconditions, schema checks, and errors. In particular, the admin can still
change configuration while paused; `update_service` and `set_service_attestor`
remain available; and consumers, providers, or keepers can complete settlement
and refund paths. These operations do not clear the pause flag.

### `unpause`

```rust
pub fn unpause(env: Env, admin: Address) -> Result<(), Error>
```

Resume normal operations after an emergency pause. Admin only.

- **Caller / auth:** `admin`, and `admin` must match the stored admin.
- **State:** sets `DataKey::Paused = false` and removes `DataKey::PausedAt` in
  instance storage; extends instance TTL. Calling it while already unpaused
  succeeds and leaves the flag clear with no timestamp.
- **Events:** `emergency_unpaused { schema_version, admin }`.
- **Errors:** `NotInitialized`, `Unauthorized`.

---

## Services

### `register_service`

```rust
pub fn register_service(
    env: Env,
    provider: Address,
    rate_per_call: i128,
    endpoint_hash: BytesN<32>,
) -> Result<u64, Error>
```

Publish a new leasable service.

- **Caller / auth:** `provider` must authorize.
- **Trigger:** when a provider lists an API or RPC endpoint.
- **Parameters:**
  - `rate_per_call` — price per metered call in the escrow token's smallest
    unit (stroops for the native SAC); must satisfy
    `0 < rate_per_call ≤ MAX_RATE_PER_CALL`. See
    [Rate units and stroops](#rate-units-and-stroops).
  - `endpoint_hash` — 32-byte commitment to the off-chain descriptor.
- **Returns:** the new `service_id` (monotonic, starts at `1`).
- **State:** writes `Service(service_id)` and appends it to
  `ProviderServices(provider)`, increments `ServiceCount`, extends instance TTL.
  Both persistent entries are extended to the same clamped horizon, in the same
  call.
- **Events:** `service_registered { service_id, provider, rate_per_call, endpoint_hash }`.
- **Errors:** `InvalidRate`, `RateTooHigh`, `InvalidEndpointHash`, `Overflow`.
- **Notes:** the rate bound is enforced where the price is published, not where
  it is spent, so no consumer can ever be quoted a `rate_per_call` whose
  deposit (`rate x allocated_calls`) is not representable in `i128`. Because
  `MAX_RATE_PER_CALL` equals `MAX_LEASE_DEPOSIT` and a lease is at least one
  call, a service can also never be listed at a price no lease can fund.

### `set_service_active`

```rust
pub fn set_service_active(
    env: Env,
    provider: Address,
    service_id: u64,
    is_active: bool,
) -> Result<(), Error>
```

Pause or resume **new** leases for a service.

- **Caller / auth:** `provider`, and it must own the service.
- **Trigger:** maintenance, incident response, or retirement.
- **State:** updates `Service(service_id).is_active`. Because this goes through
  `save_service`, it also re-extends that provider's `ProviderServices` index
  without appending to it — the only way to keep a catalogue discoverable without
  registering anything new.
- **Events:** `service_status_changed { service_id, provider, is_active }`.
- **Errors:** `ServiceNotFound`, `Unauthorized`, `ServiceRetired`.
- **Notes:** existing leases stay valid and settleable. Deactivation only blocks
  `create_lease` for new allotments; existing leases remain governed by their
  original terms.

### `retire_service`

```rust
pub fn retire_service(env: Env, provider: Address, service_id: u64) -> Result<(), Error>
```

Permanently stop a service while preserving leases already created for it.

- **Caller / auth:** the provider that owns the service.
- **State:** marks the service inactive and writes a separate, one-way retirement
  marker. Existing service and lease storage shapes are unchanged.
- **Events:** `service_retired { service_id, schema_version, provider }`.
- **Errors:** `ServiceNotFound`, `Unauthorized`, `SchemaMigrationRequired`,
  `SchemaVersionUnsupported`.
- **Notes:** repeated calls succeed and emit the event again. Retired services
  reject activation, configuration updates and new leases; existing leases keep
  their settlement, challenge, cancellation and refund paths.

### `update_service`

```rust
pub fn update_service(
    env: Env,
    provider: Address,
    service_id: u64,
    rate_per_call: i128,
    endpoint_hash: BytesN<32>,
) -> Result<(), Error>
```

Update `rate_per_call` and `endpoint_hash` for an existing service.

- **Caller / auth:** `provider`, and it must own the service.
- **Preconditions:** `0 < rate_per_call ≤ MAX_RATE_PER_CALL`, `endpoint_hash` is
  not all zero, schema matches.
- **State:** updates `Service(service_id)` and extends its TTL via
  `save_service`.
- **Events:** `service_rate_updated { schema_version, service_id, provider,
  rate_per_call, endpoint_hash }`.
- **Errors:** `ServiceNotFound`, `Unauthorized`, `ServiceRetired`, `InvalidRate`, `RateTooHigh`,
  `InvalidEndpointHash`, `SchemaMigrationRequired`, `SchemaVersionUnsupported`.
- **Notes:** existing leases keep their original `rate_per_call` and
  `locked_deposit`; only new leases use the updated rate.

### `set_service_attestor`

```rust
pub fn set_service_attestor(
    env: Env,
    provider: Address,
    service_id: u64,
    attestor: Option<BytesN<32>>,
) -> Result<(), Error>
```

Configure or clear the Ed25519 attestor public key required to settle a
service's leases.

- **Caller / auth:** `provider`, and it must own the service.
- **Preconditions:** schema matches; `service_id` exists and belongs to
  `provider`.
- **State:** sets or clears `ServiceAttestor(service_id)`.
- **Events:** `service_attestor_set { schema_version, service_id, provider,
  attestor }`.
- **Errors:** `ServiceNotFound`, `Unauthorized`, `ServiceRetired`,
  `InvalidAttestorKey`, `SchemaMigrationRequired`, `SchemaVersionUnsupported`.
- **Notes:** when `Some(key)` is set, `settle_lease` returns
  `AttestationRequired` and settlements must use `settle_lease_attested`. An
  all-zero 32-byte key fails with `InvalidAttestorKey` because it cannot verify
  any Ed25519 signature. Passing
  `None` disables the requirement for every unsettled lease on the service.

### `set_service_attestors`

```rust
pub fn set_service_attestors(
    env: Env,
    provider: Address,
    service_id: u64,
    config: Option<AttestorSet>,
) -> Result<(), Error>
```

Configure, rotate, or clear an M-of-N threshold Ed25519 attestor set for a
service.

- **Caller / auth:** `provider`, and it must own the service.
- **Preconditions:** when `Some(config)`, `1 <= attestors.len() <=
  MAX_ATTESTOR_SET_SIZE` (`16`), `1 <= threshold <= attestors.len()`, and all
  keys in `attestors` must be distinct.
- **State:** writes `ServiceAttestorSet(service_id)` and removes any
  `ServiceAttestor(service_id)` when `Some`; removes `ServiceAttestorSet` when
  `None`. Takes effect immediately for all unsettled leases of the service.
- **Events:** `service_attestors_set { service_id, provider, config }`.
- **Errors:** `ServiceNotFound`, `Unauthorized`, `ServiceRetired`, `InvalidAttestorConfig`,
  `SchemaMigrationRequired`, `SchemaVersionUnsupported`.
- **Views:** `get_service_attestor(service_id)` and
  `get_service_attestors(service_id)` return the active single or threshold
  configuration without extending TTL.

### `get_service_attestor`

```rust
pub fn get_service_attestor(env: Env, service_id: u64) -> Option<BytesN<32>>
```

Fetch the single-key settlement attestor configured for `service_id`, if any.

### `get_service_attestors`

```rust
pub fn get_service_attestors(env: Env, service_id: u64) -> Option<AttestorSet>
```

Fetch the M-of-N threshold attestor configuration for `service_id`, if any.

### `set_service_limits`

```rust
pub fn set_service_limits(
    env: Env,
    provider: Address,
    service_id: u64,
    max_calls: u32,
    max_duration_secs: u64,
) -> Result<(), Error>
```

Configure or clear per-service maximum calls and duration for new leases.

- **Caller / auth:** `provider` (must own `service_id`).
- **Events:** `service_limits_set`.
- **Errors:** `ServiceNotFound`, `Unauthorized`, `ServiceRetired`, `DurationTooLong` (when
  `max_duration_secs > MAX_LEASE_DURATION_SECS`).
- **Notes:** Stored separately from `Service` under
  `DataKey::ServiceLimits(service_id)`. Passing `0` leaves a dimension unset;
  passing `(0, 0)` removes the entry and restores protocol defaults. Enforced
  identically by `quote_lease`, `create_lease`, and `create_lease_for`
  (`ServiceLimitExceeded`).

### `get_service_limits`

```rust
pub fn get_service_limits(env: Env, service_id: u64) -> Result<ServiceLimits, Error>
```

Read a service's configured lease limits (zeros mean unset / protocol default).

- **Caller / auth:** anyone (pure read).
- **Errors:** `ServiceNotFound`.

### `set_service_open_lease_limit`

```rust
pub fn set_service_open_lease_limit(
    env: Env,
    provider: Address,
    service_id: u64,
    max_open_leases: Option<u32>,
) -> Result<(), Error>
```

Set or clear the per-consumer cap on simultaneously unsettled leases for a
service.

- **Caller / auth:** `provider` (must own `service_id`).
- **Preconditions:** schema matches; `Some(0)` is rejected with
  `InvalidOpenLeaseLimit`; pass `None` to clear the cap.
- **State:** writes or removes
  `DataKey::ServiceOpenLeaseLimit(service_id)`, stored separately from
  `Service`.
- **Events:** `service_open_lease_limit_set { service_id, provider,
  max_open_leases }`.
- **Errors:** `ServiceNotFound`, `Unauthorized`, `ServiceRetired`,
  `InvalidOpenLeaseLimit`, `SchemaMigrationRequired`, `SchemaVersionUnsupported`.
- **Notes:** the cap counts unsettled leases per `(service_id, consumer)`.
  Settling, revoking, cancelling or resolving a lease frees a slot.
  `create_lease` and `create_lease_for` reject a new lease with
  `OpenLeaseLimitExceeded` once the consumer holds the limit. The default when
  unset is no cap, so existing deployments are unchanged.

### `get_service_open_lease_limit`

```rust
pub fn get_service_open_lease_limit(env: Env, service_id: u64) -> Result<Option<u32>, Error>
```

Read a service's per-consumer open-lease cap (`None` means no cap).

- **Caller / auth:** anyone (pure read).
- **Errors:** `ServiceNotFound`.

---

## Leases

### `create_lease`

```rust
pub fn create_lease(
    env: Env,
    consumer: Address,
    service_id: u64,
    requested_calls: u32,
    duration_secs: u64,
) -> Result<u64, Error>
```

Lock a deposit and mint a time-bound lease.

- **Caller / auth:** `consumer` must authorize.
- **Trigger:** a developer purchases metered access.
- **Preconditions:** `requested_calls > 0`, `0 < duration_secs ≤
  MAX_LEASE_DURATION_SECS`, `rate_per_call x requested_calls ≤
  MAX_LEASE_DEPOSIT`, the service exists and `is_active`, and `Token` is
  set.
- **Effects:** `transfer(consumer → contract, rate_per_call x requested_calls)`,
  all in the escrow token's smallest unit (see
  [Rate units and stroops](#rate-units-and-stroops)).
- **Returns:** the new `lease_id` (monotonic, starts at `1`).
- **State:** writes `Lease(lease_id)` with `expires_at = ledger.timestamp() +
  duration_secs` and a TTL covering the term plus grace; increments `LeaseCount`.
- **Events:** `lease_created { lease_id, service_id, consumer, allocated_calls,
  expires_at, locked_deposit, rate_per_call, reference_hash }` (event schema
  version 2). `rate_per_call` is a snapshot
  taken at creation, so indexers can interpret `locked_deposit` without reading
  the service at the event's ledger.
- **Errors:** `InvalidCalls`, `InvalidDuration`, `DurationTooLong`,
  `ServiceNotFound`, `ServiceInactive`, `ServiceRetired`, `InvalidRate`,
  `TokenNotSet`, `Overflow`, `DepositTooLarge`.

`create_lease_with_reference(consumer, service_id, requested_calls,
duration_secs, reference_hash)` is identical except the consumer-chosen
32-byte `reference_hash` is stored on the lease, returned by `get_lease`, and
emitted in `lease_created`, binding the lease to an off-chain invoice or order
without a separate mapping. All zeroes means no reference — the value plain
`create_lease` leases and leases stored before the field existed report.
`create_lease_for_with_reference` is the delegated equivalent. Existing call
signatures are unchanged.

### `create_lease_for_with_reference`

```rust
pub fn create_lease_for_with_reference(
    env: Env,
    delegate: Address,
    consumer: Address,
    service_id: u64,
    requested_calls: u32,
    duration_secs: u64,
    reference_hash: BytesN<32>,
) -> Result<u64, Error>
```

Create a referenced lease for a consumer when the caller is an authorized
usage delegate. The delegate and consumer both authorize the call; lease
validation, escrow and reference handling match `create_lease_with_reference`.

### `create_lease_with_reference`

```rust
pub fn create_lease_with_reference(
    env: Env,
    consumer: Address,
    service_id: u64,
    requested_calls: u32,
    duration_secs: u64,
    reference_hash: BytesN<32>,
) -> Result<u64, Error>
```

Create a lease with a consumer-chosen 32-byte reconciliation reference. It has
the same authorization and validation rules as `create_lease`; the reference is
stored on the lease and included in `lease_created`.

The deposit is bounded twice, and the two rejections mean different things.
`Overflow` says `rate_per_call x requested_calls` does not fit `i128`.
`DepositTooLarge` says it fits and is still more than one lease may lock. The
bound is checked after the multiplication and before the lease id is allocated
or the token is called, so a rejected lease moves nothing and consumes no id.

### `create_lease_with_reference` — contract interface

```rust
pub fn create_lease_with_reference(
    env: Env,
    consumer: Address,
    service_id: u64,
    requested_calls: u32,
    duration_secs: u64,
    reference_hash: BytesN<32>,
) -> Result<u64, Error>
```

Identical to `create_lease` except the consumer-chosen 32-byte
`reference_hash` is stored on the lease and emitted in `lease_created`.

### `request_early_cancel`

```rust
pub fn request_early_cancel(
    env: Env,
    consumer: Address,
    lease_id: u64,
) -> Result<(), Error>
```

Ask the provider to end an active lease early and release its unused balance.

- **Caller / auth:** the lease's `consumer` must authorize.
- **Trigger:** the consumer stops using a service and wants funds back before
  expiry.
- **Preconditions:** the lease exists, `lease.consumer == consumer`,
  `!settled`, `now < expires_at`, and no request is pending.
- **Effects:** stores a `CancelRequest(lease_id)` entry. No balances change.
- **Events:** `lease_cancellation_requested { lease_id, consumer }`.
- **Errors:** `LeaseNotFound`, `Unauthorized`, `LeaseAlreadySettled`,
  `LeaseExpired`, `CancellationAlreadyRequested`.
- **Notes:** the lease stays fully usable while the request is pending. The
  provider approves or rejects it; the consumer may withdraw it.

### `withdraw_early_cancel`

```rust
pub fn withdraw_early_cancel(
    env: Env,
    consumer: Address,
    lease_id: u64,
) -> Result<(), Error>
```

Withdraw a pending early-cancellation request.

- **Caller / auth:** the lease's `consumer` must authorize.
- **Preconditions:** a request is pending.
- **Effects:** removes the request. The lease is untouched.
- **Events:** `lease_cancellation_withdrawn { lease_id, consumer }`.
- **Errors:** `LeaseNotFound`, `Unauthorized`, `CancellationNotRequested`.

### `reject_early_cancel`

```rust
pub fn reject_early_cancel(
    env: Env,
    provider: Address,
    lease_id: u64,
) -> Result<(), Error>
```

Decline a pending early-cancellation request.

- **Caller / auth:** `provider`, and it must own the lease's service.
- **Preconditions:** a request is pending.
- **Effects:** removes the request. The lease keeps running unchanged.
- **Events:** `lease_cancellation_rejected { lease_id, provider }`.
- **Errors:** `LeaseNotFound`, `Unauthorized`, `CancellationNotRequested`.

### `approve_early_cancel`

```rust
pub fn approve_early_cancel(
    env: Env,
    provider: Address,
    lease_id: u64,
    verified_calls: u32,
) -> Result<(), Error>
```

Consent to an early cancellation, pay for served calls and refund the unused
balance immediately.

- **Caller / auth:** `provider`, and it must own the lease's service.
- **Preconditions:** a request is pending, the lease is not settled, and
  `verified_calls ≤ allocated_calls`.
- **Effects:** `payout = rate_per_call x verified_calls`, `refund = rate_per_call
  x (allocated_calls − verified_calls)`, both checked; `payout + refund` must
  equal `locked_deposit`. Persists `used_calls`, `settled = true`, removes the
  request, then transfers the payout and refund.
- **Events:** `lease_cancelled { lease_id, provider, consumer, verified_calls,
  payout, refund }`.
- **Errors:** `LeaseNotFound`, `AttestationRequired`, `Unauthorized`,
  `LeaseAlreadySettled`, `CancellationNotRequested`, `InvalidCalls`,
  `TokenNotSet`, `Overflow`.
- **Attestation:** on a service with a single attestor or an attestor set, this
  plain path returns `AttestationRequired` before any state change, so a
  provider cannot bypass attestation by routing the payout through an early
  cancellation. Use `approve_early_cancel_attested` or
  `approve_early_cancel_threshold` instead. Services without an attestor are
  unaffected.
- **Escrow total:** lowers `total_locked` by `locked_deposit`.
- **Notes:** there is no rounding: the rate is a per-call integer and the refund
  is the exact value of whole unused calls. Approval is allowed after expiry when
  the request was filed before it. After expiry the consumer may still revoke the
  lease once the 24-hour grace window has elapsed, so whichever path resolves
  first settles the lease and the other is rejected with `LeaseAlreadySettled`.
  The lease cannot be settled or revoked again once approved.

### `approve_early_cancel_attested`

```rust
pub fn approve_early_cancel_attested(
    env: Env,
    provider: Address,
    lease_id: u64,
    verified_calls: u32,
    attestation: UsageAttestation,
) -> Result<(), Error>
```

Approve an early cancellation on a single-attestor service. The attestation is
checked exactly as in `settle_lease_attested` (`AttestationStale`,
`AttestationValidityTooLong`,
`AttestationMismatch`, `AttestorNotConfigured`, `AttestationRequired` when the
service uses a threshold set, host signature failure) before any state change;
every rule of `approve_early_cancel` then applies.

### `approve_early_cancel_threshold`

```rust
pub fn approve_early_cancel_threshold(
    env: Env,
    provider: Address,
    lease_id: u64,
    verified_calls: u32,
    attestation: ThresholdUsageAttestation,
) -> Result<(), Error>
```

Approve an early cancellation on a threshold-attested service. The attestation
is checked exactly as in `settle_lease_threshold_attested` before any state
change; every rule of `approve_early_cancel` then applies.

### `create_lease_for`

```rust
pub fn create_lease_for(
    env: Env,
    delegate: Address,
    consumer: Address,
    service_id: u64,
    requested_calls: u32,
    duration_secs: u64,
) -> Result<u64, Error>
```

Mint the same lease as `create_lease`, but sponsored by a third party (an
employer, a treasury, or a build system paying for a team member).

- **Caller / auth:** **both** `delegate` and `consumer` must authorize; the
  consumer's signature is what permits the debit, so a delegate cannot lock
  someone's deposit unilaterally. A smart-wallet (multisig) consumer satisfies
  the requirement with its own `__check_auth`.
- **Trigger:** a sponsor pays for a consumer's access.
- **Preconditions:** identical to `create_lease` — same service checks, same
  bounds, same escrow math.
- **Effects:** `transfer(consumer → contract, rate_per_call x requested_calls)`.
  The **consumer's** balance is debited, exactly as in `create_lease`; the
  delegate pays only the transaction fee and holds no claim on the lease.
- **Returns:** the new `lease_id` (same counter as `create_lease`).
- **State:** writes `Lease(lease_id)` with `consumer` recorded as the owner; the
  delegate is **not** stored on the lease.
- **Events:** `lease_created { … }` (unchanged shape) followed by
  `lease_delegated { lease_id, delegate, consumer }`.
- **Errors:** the same set as `create_lease`, plus `Unauthorized` if either
  signature is missing.
- **Notes:** settlement and revocation are unchanged — the provider settles
  against the lease, and the **consumer** owns the refund path, including for a
  lease they never paid the fee for.

### `create_lease_for_with_reference` — contract interface

```rust
pub fn create_lease_for_with_reference(
    env: Env,
    delegate: Address,
    consumer: Address,
    service_id: u64,
    requested_calls: u32,
    duration_secs: u64,
    reference_hash: BytesN<32>,
) -> Result<u64, Error>
```

Delegated equivalent of `create_lease_with_reference`.

### `set_usage_delegate`

The current consumer authenticates and supplies a lease id and
`Some(address)` to grant or replace access on a live lease, or `None` to
clear it. Each change emits `usage_delegate_changed`. A transfer clears the
delegate before ownership changes. The delegate cannot transfer, cancel,
settle, dispute or collect funds by virtue of this grant.

Providers must authenticate the presenter and compare the address with
the current consumer or `get_usage_delegate(lease_id)` at the same ledger.
Check the service, expiry, settlement and shared quota on every request.
The view returns `None` for an unusable lease and `LeaseNotFound` for an
unknown id. See [Sharing access](integration.md#sharing-access).

### `propose_lease_transfer`

```rust
pub fn propose_lease_transfer(
    env: Env,
    consumer: Address,
    lease_id: u64,
    new_consumer: Address,
) -> Result<u64, Error>
```

Propose a two-step lease transfer and return the ledger timestamp at which the
proposal expires (`now + LEASE_TRANSFER_WINDOW_SECS`, 7 days).

- **Caller / auth:** the current `consumer` must authorize.
- **Preconditions:** the lease exists, `lease.consumer == consumer`,
  `!settled`, and `new_consumer != consumer`.
- **Effects:** stores `PendingLeaseTransfer(lease_id) { lease_id, from,
  new_consumer, proposed_at, expires_at }` and extends its TTL. Ownership does
  **not** move: the lease stays owned and usable by the current consumer until
  acceptance. A new proposal replaces any previous proposal for the lease and
  restarts the window.
- **Events:** `lease_transfer_proposed { lease_id, from, to, expires_at }`.
- **Errors:** `LeaseNotFound`, `Unauthorized`, `LeaseNotTransferable`,
  `InvalidConsumer`, `Overflow`, `SchemaMigrationRequired`,
  `SchemaVersionUnsupported`.
- **Notes:** only `new_consumer` can accept, before `expires_at`. Settlement or
  early-cancellation approval clears the pending proposal; revocation marks the
  lease settled and leaves the proposal inert (`accept_lease_transfer` returns
  `LeaseNotTransferable`); a direct `transfer_lease` or `cancel_lease_transfer`
  clears it.

### `cancel_lease_transfer`

```rust
pub fn cancel_lease_transfer(env: Env, consumer: Address, lease_id: u64) -> Result<(), Error>
```

Withdraw the pending lease transfer for `lease_id`. The current consumer may
cancel whether or not the proposal has expired; the lease itself is unchanged.

- **Caller / auth:** the current `consumer` must authorize.
- **Preconditions:** a transfer proposal is pending for the lease.
- **Effects:** removes `PendingLeaseTransfer(lease_id)`.
- **Events:** `lease_transfer_canceled { lease_id, from, to }`.
- **Errors:** `LeaseNotFound`, `Unauthorized`, `NoPendingLeaseTransfer`,
  `SchemaMigrationRequired`, `SchemaVersionUnsupported`.

### `accept_lease_transfer`

```rust
pub fn accept_lease_transfer(env: Env, new_consumer: Address, lease_id: u64) -> Result<(), Error>
```

Accept a pending lease transfer and become the lease's consumer.

- **Caller / auth:** `new_consumer`, which must be the proposed recipient.
- **Preconditions:** a proposal is pending, it names `new_consumer` and the
  current consumer as proposer, the lease is unsettled, and `now < expires_at`.
- **Effects:** sets `lease.consumer = new_consumer`, clears the pending
  proposal, any pending early-cancellation request, and any usage delegate,
  then extends the lease TTL by saving it.
- **Events:** `lease_transfer_accepted { lease_id, from, to }` (and
  `usage_delegate_changed` if a delegate was cleared).
- **Errors:** `LeaseNotFound`, `NoPendingLeaseTransfer`, `Unauthorized`,
  `LeaseNotTransferable`, `LeaseTransferExpired`, `SchemaMigrationRequired`,
  `SchemaVersionUnsupported`.
- **Notes:** an accepted proposal is consumed, so replaying it fails with
  `NoPendingLeaseTransfer`. A wrong accepter gets `Unauthorized` and leaves the
  proposal pending. At or after `expires_at` acceptance fails with
  `LeaseTransferExpired`; the proposal stays visible until cancelled or
  replaced.

### `transfer_lease`

```rust
pub fn transfer_lease(
    env: Env,
    consumer: Address,
    lease_id: u64,
    new_consumer: Address,
) -> Result<(), Error>
```

Hand an unsettled lease to another consumer, moving access and the refund path
together in one step.

- **Caller / auth:** the current `consumer` must authorize.
- **Preconditions:** the lease exists, `lease.consumer == consumer`,
  `!settled`, and `new_consumer != consumer`.
- **Effects:** sets `lease.consumer = new_consumer` and clears any pending
  early-cancellation request and pending transfer proposal. The provider check,
  the refund at settlement and the revoke path all read that field, so
  ownership moves atomically.
- **Events:** `lease_transferred { lease_id, from, to }`.
- **Errors:** `LeaseNotFound`, `Unauthorized`, `LeaseNotTransferable`,
  `InvalidConsumer`.
- **Notes:** this is a direct assignment and remains available as the immediate
  alternative to `propose_lease_transfer` / `accept_lease_transfer`; the
  recipient does not accept or sign, so a mistyped address permanently receives
  the lease. Prefer the two-step flow. An expired but unsettled lease can be
  transferred, which moves the refund claim even though access has lapsed. A
  lease proposed for settlement is already `settled`, so it cannot be
  transferred during the challenge window.

### `settle_lease`

```rust
pub fn settle_lease(
    env: Env,
    provider: Address,
    lease_id: u64,
    verified_calls: u32,
) -> Result<(), Error>
```

Propose a settlement and open the consumer challenge window. No funds move yet.

- **Caller / auth:** `provider`, and it must own the lease's service.
- **Trigger:** at or after expiry, or as soon as every allocated call is consumed.
- **Preconditions:** lease exists, is not settled, `verified_calls ≤
  allocated_calls`, the caller owns the service, the lease has expired **or**
  `verified_calls == allocated_calls`, and the service has no attestor.
- **Effects:** persists `used_calls` and `settled = true`, then writes a
  `Settlement(lease_id)` entry with `state = Pending`, a gross earned amount of
  `verified_calls x rate_per_call`, `payout = gross − protocol_fee`,
  `refund = locked_deposit − gross` and
  `challengeable_until = now + CHALLENGE_WINDOW_SECS`. The rate is derived from
  `locked_deposit / allocated_calls`, so a later `update_service` cannot change
  an existing lease's economics. The fee rate and recipient are read here and
  locked into a `SettlementFee(lease_id)` entry. No token transfer happens.
- **Events:** `lease_settlement_proposed { lease_id, provider, verified_calls,
  payout, refund, challengeable_until }`.
- **Errors:** `LeaseNotFound`, `LeaseAlreadySettled`, `InvalidCalls`,
  `Unauthorized`, `LeaseNotSettleable`, `AttestationRequired`, `Overflow`,
  `FeeTooHigh`, `FeeRecipientNotSet`.
- **Notes:** the lease can no longer be settled again or revoked once a proposal
  exists. The payout stays locked until the challenge window closes and
  `finalize_settlement` (or `resolve_challenge`) releases it. Settling with
  `verified_calls = 0` proposes a full consumer refund. The fee never reduces
  that refund, and a revoked lease pays no fee. The service's cumulative totals
  are written only when funds actually leave escrow, so a challenged or
  still-pending proposal never inflates reported revenue.

### `settle_lease_attested`

```rust
pub fn settle_lease_attested(
    env: Env,
    provider: Address,
    lease_id: u64,
    verified_calls: u32,
    attestation: UsageAttestation,
) -> Result<(), Error>
```

Propose a settlement using an Ed25519 usage attestation signed by the service's
configured attestor.

- **Caller / auth:** `provider`, and it must own the lease's service.
- **Preconditions:** schema matches; `now <= attestation.valid_until <= now +
  MAX_ATTESTATION_VALIDITY_SECS`; `attestation` names `lease_id`, `service_id`
  and `verified_calls`;
  `ServiceAttestor(service_id)` is configured; `ed25519_verify` succeeds over
  `usage_attestation_message`; and all `settle_lease` preconditions hold.
- **Effects:** identical to `settle_lease` — writes `Settlement(lease_id)` and
  opens the 24-hour challenge window without moving funds yet.
- **Events:** `lease_settlement_proposed { schema_version, lease_id, provider,
  verified_calls, payout, refund, challengeable_until }`.
- **Errors:** `LeaseNotFound`, `AttestationStale`, `AttestationValidityTooLong`,
  `AttestationMismatch`, `AttestorNotConfigured`, `LeaseAlreadySettled`, `InvalidCalls`, `Unauthorized`,
  `LeaseNotSettleable`, `Overflow`, `FeeTooHigh`, `FeeRecipientNotSet`,
  `SchemaMigrationRequired`, `SchemaVersionUnsupported`.
- **Notes:** an invalid Ed25519 signature aborts inside the Soroban host crypto
  primitive before any state writes or token transfers.

### `settle_lease_threshold_attested`

```rust
pub fn settle_lease_threshold_attested(
    env: Env,
    provider: Address,
    lease_id: u64,
    verified_calls: u32,
    attestation: ThresholdUsageAttestation,
) -> Result<(), Error>
```

Propose a settlement using at least `M` distinct valid Ed25519 signatures from
the service's registered `AttestorSet`.

- **Caller / auth:** `provider`, and it must own the lease's service.
- **Preconditions:** `now <= attestation.valid_until <= now +
  MAX_ATTESTATION_VALIDITY_SECS`, `attestation` matches `lease_id`,
  `service_id`, and `verified_calls`, the service has an
  `AttestorSet`, at least `threshold` distinct signatures from `attestors` are
  present in strictly ascending lexicographical order by `signer`, and every
  Ed25519 signature verifies over `usage_attestation_message`.
- **Effects:** same settlement proposal state transitions and challenge window
  as `settle_lease`.
- **Events:** `lease_settlement_proposed { lease_id, provider, verified_calls,
  payout, refund, challengeable_until }`.
- **Errors:** `AttestationStale`, `AttestationValidityTooLong`,
  `AttestationMismatch`, `AttestorNotConfigured`, `InsufficientAttestations`,
  `DuplicateAttestorSignature`, `UnknownAttestor`, `InvalidAttestorOrder`,
  `InvalidAttestorConfig`, plus the `settle_lease` settlement errors.

### `finalize_settlements` — batch interface

```rust
pub fn finalize_settlements(env: Env, lease_ids: Vec<u64>) -> Result<(), Error>
```

Release 1 to `MAX_FINALIZE_BATCH` pending proposals atomically. See
`finalize_settlement` for the per-lease effects.

### `finalize_settlement`

```rust
pub fn finalize_settlement(env: Env, lease_id: u64) -> Result<(), Error>
```

Release a pending proposal once its challenge window has closed.

- **Caller / auth:** none — permissionless. The provider, consumer or any keeper
  can finalize.
- **Preconditions:** a settlement exists, `state == Pending`, and
  `now ≥ challengeable_until`.
- **Effects:** persists `state = Finalized`, then calls
  `transfer(contract → provider, payout)`, `transfer(contract → fee recipient,
  locked fee)` and `transfer(contract → consumer, refund)` (zero-value transfers
  are skipped). Each transfer is checked for an exact balance delta.
- **Events:** `lease_settled { lease_id, provider, verified_calls, payout,
  protocol_fee, refund }`.
- **Errors:** `SettlementNotFound`, `SettlementFinalized`,
  `SettlementChallenged`, `ChallengeWindowStillOpen`, `TokenNotSet`,
  `InvalidTokenBehavior`, `FeeRecipientNotSet`, `Overflow`.
- **Notes:** `lease_settled` is emitted only when funds actually move. The
  finalized split is added to the service's `ServiceStats` before the transfers,
  so an overflow in the running totals aborts before any funds move. A token that
  does not debit and credit the exact amount makes the whole call revert with
  `InvalidTokenBehavior`.

`finalize_settlements(lease_ids)` is the bounded batch form for keepers: 1 to
5 distinct lease ids (`MAX_FINALIZE_BATCH`), permissionless. Every lease is
validated first — settlement exists, still pending, unchallenged, challenge
window closed — before any token transfer, so the batch is all-or-nothing and
one invalid id rejects the whole call with no funds moved. Empty or oversized
batches return `InvalidBatchSize`; duplicates return `DuplicateLeaseId`. Each
finalized lease emits its own `lease_settled` event, in batch order.

### `finalize_settlements`

```rust
pub fn finalize_settlements(env: Env, lease_ids: Vec<u64>) -> Result<(), Error>
```

Finalize 1 to `MAX_FINALIZE_BATCH` distinct pending settlements atomically.
Every lease is validated before transfers begin; failures leave the entire batch
unchanged. The call is permissionless and emits one `lease_settled` event per
finalized lease.

### `challenge_settlement`

```rust
pub fn challenge_settlement(
    env: Env,
    consumer: Address,
    lease_id: u64,
    evidence_hash: BytesN<32>,
) -> Result<(), Error>
```

Dispute a proposed settlement inside the challenge window.

- **Caller / auth:** the lease's `consumer` must authorize.
- **Preconditions:** a settlement exists, is `Pending` (not already challenged
  or finalized), `now < challengeable_until`, and `evidence_hash` is not all
  zeroes.
- **Effects:** stores `challenge_evidence` and `challenged_at`; sets
  `state = Challenged`. Funds remain locked.
- **Events:** `lease_challenged { lease_id, consumer, evidence_hash }`.
- **Errors:** `SettlementNotFound`, `SettlementFinalized`,
  `SettlementChallenged`, `ChallengeWindowClosed`, `InvalidEvidence`,
  `Unauthorized`.
- **Notes:** the evidence itself stays off chain; only its 32-byte commitment is
  stored. The admin resolves the dispute.

### `cancel_challenge`

```rust
pub fn cancel_challenge(env: Env, consumer: Address, lease_id: u64) -> Result<(), Error>
```

Withdraw an active challenge and return the settlement to `Pending`.

- **Caller / auth:** the lease's `consumer` must authorize.
- **Preconditions:** a settlement exists, `state == Challenged`.
- **Effects:** clears the evidence fields and sets `state = Pending`. The
  original `challengeable_until` is unchanged.
- **Events:** `lease_challenge_cancelled { lease_id, consumer }`.
- **Errors:** `SettlementNotFound`, `SettlementFinalized`,
  `NoActiveChallenge`, `Unauthorized`.
- **Notes:** cancellation does not pay out early and does not extend the window.
  While the window is still open the consumer may challenge again.

### `resolve_challenge`

```rust
pub fn resolve_challenge(
    env: Env,
    admin: Address,
    lease_id: u64,
    upheld: bool,
) -> Result<(), Error>
```

Decide an active challenge. Admin only.

- **Caller / auth:** the stored `admin` must authorize.
- **Preconditions:** a settlement exists and `state == Challenged`.
- **Effects:** persists `state = Finalized`, then pays the outcome:
  - `upheld = true` — `payout = 0`, `refund = locked_deposit` (the proposal's
    payout, refund and withheld fee all return to the consumer),
  - `upheld = false` — the proposal's payout, refund and locked fee stand.
- **Events:** `lease_challenge_resolved { lease_id, admin, upheld }` followed by
  `lease_settled { lease_id, provider, verified_calls, payout, protocol_fee,
  refund }`.
- **Errors:** `SettlementNotFound`, `SettlementFinalized`,
  `NoActiveChallenge`, `NotInitialized`, `Unauthorized`, `TokenNotSet`,
  `Overflow`, `InvalidTokenBehavior`, `FeeRecipientNotSet`.
- **Notes:** resolution may happen before or after the window closes. The admin
  can only choose between the proposal and a full refund; it cannot redirect
  funds elsewhere. An upheld challenge pays no revenue and no fee, so nothing is
  added to `ServiceStats`.

### `revoke_expired_leases`

Supply the authenticated consumer and 1–12 distinct lease ids. Empty and
oversized lists raise `InvalidBatchSize`. Repeated ids raise
`DuplicateLeaseId`. Each lease must belong to the consumer, be unsettled,
and have passed the same expiry plus 24-hour grace period as a single
revocation. Validation precedes all writes. The registry marks all leases
revoked, transfers the checked sum once and emits `lease_revoked` for each
id in input order. Any failure rolls back the entire call.

### `revoke_expired_lease`

```rust
pub fn revoke_expired_lease(
    env: Env,
    consumer: Address,
    lease_id: u64,
) -> Result<(), Error>
```

Reclaim the **full** deposit when the provider never settled.

- **Caller / auth:** `consumer`, and it must be the lease's consumer.
- **Trigger:** after `expires_at + SETTLE_GRACE_PERIOD_SECS`.
- **Effects:** persists `settled = true` and credits `locked_deposit` to the
  consumer's claimable balance; the consumer withdraws with `claim`.
- **Effects:** persists `settled = true` **and** the revocation marker
  (`LeaseRevoked(lease_id)`) first, then
  `transfer(contract → consumer, locked_deposit)`.
- **Events:** `lease_revoked { lease_id, consumer, refund }`.
- **Errors:** `LeaseNotFound`, `Unauthorized`, `LeaseAlreadySettled`,
  `LeaseNotExpired`, `RevokeWindowNotElapsed`, `Overflow`.
  `LeaseNotExpired`, `RevokeWindowNotElapsed`, `TokenNotSet`, `Overflow`,
  `InvalidTokenBehavior`.
- **Notes:** this is the consumer's escape hatch, and the reason escrow is safe
  against an unresponsive provider. It is unavailable once a settlement has been
  proposed: the lease is marked settled at proposal time and the challenge
  window is the consumer's remedy from then on. A revoked lease reports
  `LeaseStatus::Revoked`, not `Settled`: `used_calls` stays `0`,
  `remaining_calls` and `locked_balance` read `0`, and the service's
  `service_stats` are untouched, so a client can tell "provider earned nothing"
  from "provider was paid" without replaying events.

---

## Storage maintenance

Reads no longer keep entries alive, so extending a lifetime is an explicit,
metered call of its own. Both entry points are permissionless: the caller pays
for the extension with their own transaction fee, and the horizon comes from the
contract's policy rather than from the caller.

### `bump_service`

```rust
pub fn bump_service(env: Env, service_id: u64) -> Result<(), Error>
```

Extend a service entry to `LEDGER_BUMP_EXTEND` ledgers.

- **Caller / auth:** anyone.
- **Errors:** `ServiceNotFound` — a miss is an error, not a silent no-op, so a
  caller never pays for an extension that kept nothing alive.
- **Notes:** `create_lease` extends the service it leases from, so an actively
  used service does not need this. It exists for a published-but-idle service.

### `bump_services`

```rust
pub fn bump_services(env: Env, service_ids: Vec<u64>) -> Result<(), Error>
```

Extend the storage entries of 1 to `MAX_BUMP_BATCH` (20) distinct registered
services atomically.

- **Caller / auth:** anyone (permissionless).
- **Errors:** `InvalidBatchSize` (empty or `> 20`), `DuplicateServiceId`,
  `ServiceNotFound` — all validated before any TTL extension occurs.

### `bump_lease`

```rust
pub fn bump_lease(env: Env, lease_id: u64) -> Result<(), Error>
```

Extend a lease entry using the lease TTL policy (remaining term + 24h grace + a
1-day buffer, clamped to `MAX_ENTRY_TTL_LEDGERS` and the network's
`maxEntryTtl`).

- **Caller / auth:** anyone.
- **Errors:** `LeaseNotFound`, `LeaseAlreadySettled`.
- **Notes:** the extension can only raise the entry's lifetime, never lower it,
  and stops once the remaining term is exhausted: a long-expired lease is bumped
  by about two days at a time, not by its original term. A settled lease is
  rejected because its funds have already moved.

---

## `LeaseStatus` and the `settled` flag

`LeaseStatus::of` (`contracts/registry/src/types.rs`) reads two fields off the
lease plus one marker off storage:

```rust
if lease.settled {
    if revoked { LeaseStatus::Revoked } else { LeaseStatus::Settled }
} else if now >= lease.expires_at { LeaseStatus::Expired }
else { LeaseStatus::Active }
```

`revoked` is `LeaseRevoked(lease_id)`, a marker `revoke_expired_lease` writes
before the refund. It exists because `settled` is the **escrow-release flag**,
not the reason the funds left: `settle_lease` sets it after a provider payout
and `revoke_expired_lease` sets it after a full refund. Recording the reason in
a separate key instead of a new `Lease` field keeps the stored struct byte-for-byte
compatible with leases already on Testnet — see
[Upgrade safety](deployment.md#upgrading-safety-checklist) — and the marker is
extended for the same horizon as the lease, so it cannot age out while the
status is still readable.

`LeaseAlreadySettled` (`7`) still means "already settled **or** revoked": both
close the escrow, so neither path may run twice. It is the state that is shared,
not the reason.

### Telling the two paths apart

`lease_status` answers it on its own: `Settled` (`2`) means the provider was
paid for `used_calls`, `Revoked` (`3`) means the consumer reclaimed the whole
deposit and the provider earned nothing.

| Status | `used_calls` | Provider earned | In `service_stats` |
| --- | --- | --- | --- |
| `Settled` | whatever `settle_lease` reported | yes, `payout` | yes |
| `Revoked` | always `0` | no | no |

The one case `lease_status` deliberately does not separate is a settle reported
with `verified_calls = 0`: it reads `Settled` with `used_calls == 0`, so it pays
nothing and looks like a revoke in the lease fields. The status keeps them
apart — `Revoked` versus `Settled` — and the payout in `lease_settled` confirms
it, so an indexer still has both signals for provider-reliability reporting:
see [Topics, payloads and filters](integration.md#topics-payloads-and-filters).

### Status by lifecycle event

Worked terms: `rate_per_call = 1_000_000`, `allocated_calls = 500`,
`duration_secs = 3600`, so `locked_deposit = 500_000_000`.

| Lifecycle point | `settled` | `used_calls` | `lease_status` | `remaining_calls` | `locked_balance` |
| --- | --- | --- | --- | --- | --- |
| `create_lease` | `false` | `0` | `Active` | `500` | `500_000_000` |
| 120 calls served, not yet expired | `false` | `0` | `Active` | `500` | `500_000_000` |
| `settle_lease(320)` before expiry | *rejected* — `LeaseNotSettleable` | `0` | `Active` | `500` | `500_000_000` |
| expiry reached, nobody acted | `false` | `0` | `Expired` | `0` | `500_000_000` |
| `settle_lease(320)` inside the 24h grace | `true` | `320` | `Settled` | `0` | `0` |
| `settle_lease(500)` (all calls used) | `true` | `500` | `Settled` | `0` | `0` |
| `settle_lease(0)` inside the 24h grace | `true` | `0` | `Settled` | `0` | `0` |
| `revoke_expired_lease` after the grace | `true` | `0` | `Revoked` | `0` | `0` |

Three things to read off that table:

- `used_calls` and `remaining_calls` describe the **settled** allotment, not live
  usage. Providers report call counts at settlement, so mid-term rows keep
  `used_calls = 0`; per-request enforcement is the provider's own counter,
  bounded on chain by `allocated_calls` (see
  [the verification pipeline](integration.md#the-verification-pipeline)).
- `lease_status` separates the last row from the three above it: a reclaimed
  lease is `Revoked`, a settled one is `Settled`, whatever was reported.
- The three `Settled` rows still need `used_calls` to tell a fully-consumed
  lease from a partial payout from a zero payout. The status code is not the
  place that distinction lives.

---

## Read-only views

These require no authorization. Most do not extend a TTL; the legacy
`get_settlement` and settled-lease `locked_balance` reads may refresh settlement
and fee TTLs. Use `get_lease_bundle` when a combined read must never charge rent.

| View | Signature | Returns |
| --- | --- | --- |
| `get_admin` | `(env) -> Result<Address, Error>` | stored admin, else `NotInitialized` |
| `get_pending_admin` | `(env) -> Option<PendingAdminTransfer>` | pending hand-over, including an expired one, else `None` |
| `get_pending_lease_transfer` | `(env, lease_id: u64) -> Option<PendingLeaseTransfer>` | pending lease transfer, including an expired one, else `None` |
| `get_token` | `(env) -> Result<Address, Error>` | escrow token, else `TokenNotSet` |
| `get_protocol_fee` | `(env) -> (u32, Option<Address>)` | configured fee in basis points and its recipient; absent configuration reads `(0, None)` |
| `get_pending_protocol_fee` | `(env) -> Option<PendingProtocolFee>` | pending protocol fee change, including an expired one, else `None` |
| `get_protocol_constants` | `(env) -> ProtocolConstants` | all public timing, bound and fee constants compiled into the running Wasm |
| `get_pending_upgrade` | `(env) -> Option<PendingUpgrade>` | queued hash and execution ledger, if any |
| `version` | `(env) -> String` | version embedded by `contractmeta!` |
| `schema_version` | `(env) -> Result<u32, Error>` | storage schema of the stored data (`0` = pre-versioning), else `NotInitialized` |
| `code_schema_version` | `(env) -> u32` | storage schema the running Wasm was built for |
| `service_count` | `(env) -> u64` | total services ever registered |
| `lease_count` | `(env) -> u64` | total leases ever created |
| `get_service` | `(env, service_id: u64) -> Result<Service, Error>` | the `Service`, else `ServiceNotFound` |
| `services_for_provider` | `(env, provider: Address, after: u32, limit: u32) -> Result<ProviderServicePage, Error>` | one bounded page of the provider's service ids, else `InvalidLimit` |
| `is_service_retired` | `(env, service_id: u64) -> Result<bool, Error>` | permanent retirement state, else `ServiceNotFound` |
| `leases_for_consumer` | `(env, consumer: Address, after: u32, limit: u32) -> Result<ConsumerLeasePage, Error>` | current lease ids in ascending order; transfer-stale ids are skipped; else `InvalidLimit` |
| `get_lease` | `(env, lease_id: u64) -> Result<Lease, Error>` | the `Lease`, else `LeaseNotFound` |
| `get_lease_bundle` | `(env, lease_id: u64) -> Result<LeaseBundle, Error>` | lease, status, remaining calls, locked balance and optional settlement; else `LeaseNotFound` |
| `quote_lease` | `(env, service_id: u64, requested_calls: u32, duration_secs: u64) -> Result<LeaseQuote, Error>` | the `locked_deposit` and `expires_at` `create_lease` would produce |
| `preview_settlement` | `(env, lease_id: u64, verified_calls: u32) -> Result<SettlementPreview, Error>` | the earned, fee, payout, refund and `challengeable_until` `settle_lease` would propose |
| `preview_early_cancel` | `(env, lease_id: u64, verified_calls: u32) -> Result<EarlyCancelPreview, Error>` | the payout and refund `approve_early_cancel` would release |
| `lease_status` | `(env, lease_id: u64) -> Result<LeaseStatus, Error>` | derived status at current ledger time |
| `is_lease_settleable` | `(env, lease_id: u64) -> Result<bool, Error>` | `true` when an unsettled lease is expired or fully consumed at the current ledger time; pure read, extends no TTL |
| `remaining_calls` | `(env, lease_id: u64) -> Result<u32, Error>` | calls left; `0` once settled **or** expired |
| `locked_balance` | `(env, lease_id: u64) -> Result<i128, Error>` | `locked_deposit`; `0` once settled |
| `locked_balance` | `(env, lease_id: u64) -> Result<i128, Error>` | `locked_deposit`; stays at `locked_deposit` while a settlement is pending or challenged; `0` once finalized or revoked |
| `get_settlement` | `(env, lease_id: u64) -> Result<Settlement, Error>` | the `Settlement`, else `SettlementNotFound` |
| `is_paused` | `(env) -> bool` | `true` while admin emergency pause blocks new commitments; absent flag reads `false` |
| `get_pause_state` | `(env) -> PauseState` | `paused` flag and ledger timestamp when the current pause began (`None` when unpaused or unknown on older paused deployments); never extends a TTL |
| `total_locked` | `(env) -> i128` | total value held in escrow for leases; never extends a TTL |
| `get_escrow_cap` | `(env) -> (Option<i128>, i128)` | configured escrow cap (`None` when uncapped) and the current `total_locked` |
| `service_stats` | `(env, service_id: u64) -> Result<ServiceStats, Error>` | cumulative settled leases / calls / payout, else `ServiceNotFound` |
| `get_usage_delegate` | `(env, lease_id: u64) -> Result<Option<Address>, Error>` | current presenter, if any |
| `get_challenged_leases` | `(env, after: u64, limit: u32) -> Result<ChallengePage, Error>` | open challenges in ascending order |
| `get_active_services` | `(env, after: u64, limit: u32) -> Result<ServicePage, Error>` | active services only |
| `get_services` | `(env, start: u64, limit: u32) -> Result<ServicePage, Error>` | up to `limit` services, ascending from `start` |
| `get_leases` | `(env, start: u64, limit: u32) -> Result<LeasePage, Error>` | up to `limit` leases, ascending from `start` |

### Paging active services and challenges

Start both views at zero with a limit from 1 to 100. Stop only at `done`.

- `get_active_services` examines up to `limit` consecutive ids from the
  same inclusive start as `get_services`. Pass `next_start` as `after`
  even if the whole range was inactive or missing.
- `get_challenged_leases` examines up to `limit` indexed candidates strictly
  after the cursor. Read `lease_ids` and resume with `next`. Cancellation
  and resolution remove ids. Missing or closed settlements consume a slot
  and are omitted without writing to storage. A page may end early after
  80 index and settlement reads to stay within the transaction footprint.

### Read-only views and storage TTL

| View | Keys read | Extends TTL? |
| --- | --- | --- |
| `get_admin` | `Admin` (instance) | no |
| `get_pending_admin` | `PendingAdmin` (instance) | no |
| `get_pending_lease_transfer` | `PendingLeaseTransfer(u64)` (persistent) | no |
| `get_token` | `Token` (instance) | no |
| `get_protocol_fee` | `ProtocolFeeBps`, `FeeRecipient` (instance) | no |
| `get_protocol_constants` | none (compiled constants) | no |
| `get_pending_upgrade` | `PendingUpgrade` (instance) | no |
| `version` | contract metadata only | no |
| `schema_version` | `SchemaVersion` (instance) | no |
| `code_schema_version` | none (compiled constant) | no |
| `service_count` | `ServiceCount` (instance) | no |
| `lease_count` | `LeaseCount` (instance) | no |
| `get_service` | `Service(u64)` (persistent) | no |
| `services_for_provider` | `ProviderServices(Address)` plus each `Service(u64)` it lists | no |
| `get_usage_delegate` | lease and delegate | no |
| `get_challenged_leases` | challenge index and settlements | no |
| `get_active_services` | services in range | no |
| `get_services` | `Service(u64)` entries in range | no |
| `get_lease` | `Lease(u64)` (persistent) | no |
| `get_leases` | `Lease(u64)` entries in range | no |
| `quote_lease` | `Service(u64)`, `Token` | no |
| `preview_settlement` | `Lease(u64)`, `Service(u64)`, protocol fee (instance) | no |
| `preview_early_cancel` | `Lease(u64)`, `Service(u64)` | no |
| `lease_status` | `Lease(u64)`, `LeaseRevoked(u64)` | no |
| `is_lease_settleable` | `Lease(u64)` | no |
| `remaining_calls` | `Lease(u64)` | no |
| `locked_balance` | `Lease(u64)`, and `Settlement(u64)` plus `SettlementFee(u64)` when settled | no |
| `get_settlement` | `Settlement(u64)`, `SettlementFee(u64)` | **yes** (settlement and fee entries) |
| `is_paused` | `Paused` (instance) | no |
| `get_pause_state` | `Paused`, `PausedAt` (instance) | no |
| `service_stats` | `ServiceStats(u64)` (persistent) | no |

`bump_service` and `bump_lease` are the only entry points that extend a TTL on
purpose; every other write extends only the entries it rewrites. `bump_lease`
rejects a settled lease with `LeaseAlreadySettled` (7).

> `remaining_calls` returns `0` as soon as the lease expires, even if calls were
> never consumed. A caller that wants the raw allotment should read
> `get_lease().allocated_calls`.
>
> `quote_lease` repeats `create_lease`'s validation in the same order, so the
> error it returns is the error `create_lease` would return for the same
> arguments — the `test_quote_lease_reports_the_same_errors_as_create_lease` test
> asserts that parity. It needs no authorization and moves no funds, but two
> things are still not guaranteed: `expires_at` is derived from the current
> ledger time, so it drifts by one ledger per close, and the registry never reads
> the consumer's balance, so a quote you can read is not a quote you can afford.
>
> `preview_settlement` and `preview_early_cancel` run the same split
> arithmetic and validation as `settle_lease` and `approve_early_cancel`
> (shared code, not a reimplementation), so the amounts match the proposal
> or `LeaseCancelled` event for the same inputs. Neither requires auth or
> extends a TTL. A settlement preview does not enforce a service's
> attestation requirement — the split is the same either way, but actually
> settling still needs the attested entry point — and an early-cancel
> preview does not require a pending cancellation request, since seeing the
> split is what the request decision is based on. `challengeable_until` is
> derived from the current ledger time and drifts as the ledger advances.
>
> `services_for_provider` walks a per-provider index of service ids, oldest
> first. `limit` must be in `1..=MAX_PAGE_SIZE` (`100`); each entry consumed
> costs a ledger read, which is why an unbounded page is an error rather than a
> slow call. Page by passing `next` back as `after` until `done` is `true`.
> `next` counts index entries consumed, not ids returned, so a page can be short
> without being final: an id whose `Service` record now names a different
> provider is skipped, because `Service.provider` is the authority and the index
> is derived state. A provider that has never registered gets an empty page with
> `next == 0` and `done == true`, not an error. This is a pure read: it extends no
> TTL at all, neither the listed `Service` records nor the provider's own index
> entry — see [protocol.md](protocol.md#the-provider-index).

`get_protocol_constants` returns the public timing, bound and fee constants
compiled into the running Wasm as a `ProtocolConstants` struct, so integrators
read the live values instead of hardcoding numbers from documentation. It
reads no storage and extends no TTL.

`get_pause_state` returns `PauseState { paused, paused_at }`. `paused_at` is
the ledger timestamp stored when `pause` moved the registry from unpaused to
paused; a repeated `pause` keeps the original value and `unpause` clears it. A
registry paused by an older Wasm before `PausedAt` existed reports
`paused: true, paused_at: None`; it never invents a start time. `Some(0)` is a
genuine ledger timestamp and is distinct from `None`. The view reads only the
instance keys `Paused` and `PausedAt`, and never extends a TTL, writes storage,
initializes missing keys, or emits events. `is_paused` keeps its boolean
signature and behavior.

`get_lease_bundle` reads one lease and returns a `LeaseBundle` struct:
`lease`, `status`, `remaining_calls`, `locked_balance`, and `settlement`.
The last field is the typed `BundleSettlement` union: `None` for no proposal,
or `Some(Settlement)` for a pending, challenged or finalized proposal.
Pending and challenged settlements report `LeaseStatus::Settled`, exactly like
the individual status view. The locked balance matches the existing view
(net payout plus refund for an unfinalized settlement, excluding the separate
fee); zero after finalization or revocation. The bundle makes no writes,
requires no authorization, and extends neither the lease nor any related TTL.

### Paging the catalogue

`get_services` and `get_leases` exist so a dashboard does not have to replay the
event history to learn what exists. Ids are monotonic from 1 and are never
reused, so a page is a window over `1..=service_count` (or `1..=lease_count`):

- `limit` is at most `MAX_PAGE_SIZE` (`100`), because the page reads one ledger
  entry per id it walks over. `0` or anything above the cap is `InvalidLimit`,
  not a silent clamp.
- `done`, not the page length, ends the walk. `next_start` is the first id the
  call did not read, so the next request is `get_services(next_start, limit)`.
- An id whose entry has been evicted is skipped rather than reported, which is
  why a page can be short while `done` is still `false`. `service_count` and
  `lease_count` still count those ids, and `get_service`/`get_lease` on them
  still return `ServiceNotFound`/`LeaseNotFound`.
- Like every other view, a page extends no TTL — not its own counters and not
  the entries it reads. Use `bump_service`/`bump_lease` to keep something alive.

## Events

Events are part of the ABI. Each event name is a `Symbol` topic, followed by the
`#[topic]` fields; the payload is a map keyed by field name.

Every payload carries `schema_version` (`EVENT_SCHEMA_VERSION`, currently `2`) as
its first map key. Topics are frozen: a version is never added as a topic,
because topics are positional and indexers filter on them.

<!-- BEGIN ABI_EVENTS -->
| Event | Topics | Payload fields |
| --- | --- | --- |
| `registry_initialized` | — | `schema_version`, `admin` |
| `escrow_token_set` | — | `schema_version`, `admin`, `token` |
| `protocol_fee_set` | — | `schema_version`, `admin`, `fee_bps`, `fee_recipient` |
| `protocol_fee_proposed` | — | `schema_version`, `admin`, `fee_bps`, `fee_recipient`, `execute_after` |
| `protocol_fee_canceled` | — | `schema_version`, `admin`, `fee_bps`, `fee_recipient` |
| `protocol_fee_executed` | — | `schema_version`, `admin`, `fee_bps`, `fee_recipient` |
| `escrow_cap_set` | — | `schema_version`, `admin`, `cap` |
| `service_registered` | `service_id` | `schema_version`, `provider`, `rate_per_call`, `endpoint_hash` |
| `service_status_changed` | `service_id` | `schema_version`, `provider`, `is_active` |
| `service_retired` | `service_id` | `schema_version`, `provider` |
| `service_rate_updated` | `service_id` | `schema_version`, `provider`, `rate_per_call`, `endpoint_hash` |
| `service_attestor_set` | `service_id` | `schema_version`, `provider`, `attestor` |
| `service_attestors_set` | `service_id` | `schema_version`, `provider`, `config` |
| `lease_created` | `lease_id` | `schema_version`, `service_id`, `consumer`, `allocated_calls`, `expires_at`, `locked_deposit`, `rate_per_call`, `reference_hash` |
| `lease_transferred` | `lease_id` | `schema_version`, `from`, `to` |
| `lease_transfer_proposed` | `lease_id` | `schema_version`, `from`, `to`, `expires_at` |
| `lease_transfer_canceled` | `lease_id` | `schema_version`, `from`, `to` |
| `lease_transfer_accepted` | `lease_id` | `schema_version`, `from`, `to` |
| `lease_settlement_proposed` | `lease_id` | `schema_version`, `provider`, `verified_calls`, `payout`, `refund`, `challengeable_until` |
| `lease_challenged` | `lease_id` | `schema_version`, `consumer`, `evidence_hash` |
| `lease_challenge_cancelled` | `lease_id` | `schema_version`, `consumer` |
| `lease_challenge_resolved` | `lease_id` | `schema_version`, `admin`, `upheld` |
| `lease_settled` | `lease_id` | `schema_version`, `provider`, `verified_calls`, `payout`, `protocol_fee`, `refund` |
| `lease_revoked` | `lease_id` | `schema_version`, `consumer`, `refund` |
| `upgrade_proposed` | — | `schema_version`, `admin`, `new_wasm_hash`, `execute_after` |
| `upgrade_cancelled` | — | `schema_version`, `admin`, `new_wasm_hash` |
| `contract_upgraded` | — | `schema_version`, `admin`, `new_wasm_hash`, `execute_after` |
| `schema_migrated` | — | `schema_version`, `admin`, `from_version`, `to_version` |
| `admin_transfer_proposed` | — | `schema_version`, `admin`, `new_admin`, `expires_at` |
| `admin_transfer_canceled` | — | `schema_version`, `admin`, `new_admin` |
| `admin_transfer_accepted` | — | `schema_version`, `previous_admin`, `new_admin` |
| `emergency_paused` | — | `schema_version`, `admin` |
| `emergency_unpaused` | — | `schema_version`, `admin` |
| `usage_delegate_changed` | `lease_id` | `schema_version`, `consumer`, `delegate` |
| `service_limits_set` | `service_id` | `schema_version`, `provider`, `max_calls`, `max_duration_secs` |
| `service_open_lease_limit_set` | `service_id` | `schema_version`, `provider`, `max_open_leases` |
<!-- END ABI_EVENTS -->

Additional lifecycle events emitted by `contracts/registry/src/events.rs` (not yet
listed in `contracts/registry/src/test_abi.rs`):

| Event | Topics | Payload fields |
| --- | --- | --- |
| `lease_delegated` | `lease_id` | `schema_version`, `delegate`, `consumer` |
| `lease_cancellation_requested` | `lease_id` | `schema_version`, `consumer` |
| `lease_cancellation_rejected` | `lease_id` | `schema_version`, `provider` |
| `lease_cancellation_withdrawn` | `lease_id` | `schema_version`, `consumer` |
| `lease_cancelled` | `lease_id` | `schema_version`, `provider`, `consumer`, `verified_calls`, `payout`, `refund` |

See [integration.md](./integration.md#event-schema-version) for how to branch on
the version.

`lease_delegated` is emitted **in addition to** `lease_created`, by
`create_lease_for` only, and adds no secret material: both addresses already
appear in the transaction's authorizations. Consumers that index
`lease_created` need no change.

```bash
stellar events --id $REGISTRY --network testnet --start-ledger 123456
```

## Types

```rust
pub struct Service {
    pub service_id: u64,
    pub provider: Address,
    pub rate_per_call: i128,
    pub is_active: bool,
    pub endpoint_hash: BytesN<32>,
}

pub struct PendingUpgrade {
    pub new_wasm_hash: BytesN<32>,
    pub execute_after: u64, // ledger timestamp
}

pub struct Lease {
    pub lease_id: u64,
    pub service_id: u64,
    pub consumer: Address,
    pub allocated_calls: u32,
    pub used_calls: u32,
    pub created_at: u64,       // ledger timestamp of create_lease
    pub expires_at: u64,       // created_at + duration_secs
    pub locked_deposit: i128,
    pub settled: bool,
}

// `Settled` means no further lease transition is possible (revoked, or a
// settlement was proposed); use `get_settlement` for the payout state.
pub enum LeaseStatus { Active = 0, Expired = 1, Settled = 2 }

/// Returned by `quote_lease`; the two fields mirror the `Lease` they predict.
pub struct LeaseQuote {
    pub locked_deposit: i128,
    pub expires_at: u64,
}

/// Returned by `preview_settlement`; the split `settle_lease` would propose.
pub struct SettlementPreview {
    pub lease_id: u64,
    pub verified_calls: u32,
    pub earned: i128,          // locked rate * verified_calls
    pub protocol_fee: i128,    // withheld from `earned`
    pub payout: i128,          // earned - protocol_fee, to the provider
    pub refund: i128,          // locked_deposit - earned, to the consumer
    pub challengeable_until: u64,
}

/// Returned by `preview_early_cancel`; the split approval would release.
pub struct EarlyCancelPreview {
    pub lease_id: u64,
    pub verified_calls: u32,
    pub payout: i128,          // served calls, to the provider
    pub refund: i128,          // unused calls, to the consumer
}

/// Returned by `get_protocol_constants`; every public timing, bound and fee
/// constant compiled into the running Wasm.
pub struct ProtocolConstants {
    pub settle_grace_period_secs: u64,
    pub challenge_window_secs: u64,
    pub upgrade_delay_secs: u64,
    pub admin_transfer_window_secs: u64,
    pub max_lease_duration_secs: u64,
    pub max_lease_deposit: i128,
    pub max_rate_per_call: i128,
    pub max_protocol_fee_bps: u32,
    pub basis_points_denominator: u32,
    pub max_page_size: u32,
    pub max_revoke_batch: u32,
    pub max_bump_batch: u32,
    pub max_finalize_batch: u32,
    pub max_attestor_set_size: u32,
}

/// Returned by `services_for_provider`.
pub struct ProviderServicePage {
    pub service_ids: Vec<u64>,
    /// Index entries consumed; pass back as `after`.
    pub next: u32,
    /// `true` once the index is exhausted.
    pub done: bool,
}

pub enum SettlementState { Pending = 0, Challenged = 1, Finalized = 2 }

pub struct Settlement {
    pub lease_id: u64,
    pub consumer: Address,
    pub provider: Address,
    pub verified_calls: u32,
    pub payout: i128,
    pub refund: i128,
    pub proposed_at: u64,
    pub challengeable_until: u64,
    pub state: SettlementState,
    pub challenge_evidence: BytesN<32>, // all zeroes when no challenge is active
    pub challenged_at: u64,            // 0 when no challenge is active
}

pub struct CancelRequest {
    pub lease_id: u64,
    pub requested_at: u64,
}

pub struct ServicePage {
    pub services: Vec<Service>,
    pub next_start: u64,
    pub done: bool,
}

pub struct LeasePage {
    pub leases: Vec<Lease>,
    pub next_start: u64,
    pub done: bool,
}

pub struct PendingAdminTransfer {
    pub proposed_by: Address,
    pub new_admin: Address,
    pub proposed_at: u64,
    pub expires_at: u64,
}

pub struct PendingLeaseTransfer {
    pub lease_id: u64,
    pub from: Address,
    pub new_consumer: Address,
    pub proposed_at: u64,
    pub expires_at: u64,
}

pub struct AttestorSet {
    pub attestors: Vec<BytesN<32>>,
    pub threshold: u32,
}

pub struct AttestorSignature {
    pub signer: BytesN<32>,
    pub signature: BytesN<64>,
}

pub struct ThresholdUsageAttestation {
    pub lease_id: u64,
    pub service_id: u64,
    pub verified_calls: u32,
    pub valid_until: u64,
    pub signatures: Vec<AttestorSignature>,
}
```

`Lease` is stored on-chain and its field layout is frozen — appending a field
breaks decoding of leases written by an older version. `Revoked` therefore
derives from a separate `LeaseRevoked(lease_id)` marker rather than a
`revoked: bool` on the struct, and `ServiceStats` lives under its own key for
the same reason.

### `created_at` and upgrade compatibility

`created_at` was appended to `Lease` after the type had already been published,
so a lease written by an earlier release is stored without it. `get_lease` reads
such an entry through a legacy shape and reports `created_at = 0`, meaning the
creation time is unknown. The lease can still be settled or revoked, and the
next write stores the current shape.

### Signed message format

`usage_attestation_message` returns the exact bytes an attestor signs with
Ed25519 (no pre-hashing). `ATTESTATION_MESSAGE_LEN` is
`ATTESTATION_DOMAIN.len() + 32 + 8 + 8 + 4 + 8 = 89`:

```text
b"keylease/usage-attestation/v2" || contract_id (32 bytes) || lease_id (u64) || service_id (u64) || verified_calls (u32) || valid_until (u64)
```

`contract_id` is the 32-byte id of the registry contract the attestation is
for — the payload of its `C...` strkey (strkey-decode it and drop the version
byte and checksum). The contract verifies against
`env.current_contract_address()`, so a signature for one deployment is rejected
by any other deployment that uses the same attestor key. The domain moved from
`v1` to `v2` with this change; `v1` signatures are no longer accepted.

Every integer is fixed-width big-endian: zero and maximum-width values keep the
same length and position.

Pinned vector for contract
`CDAMBQGAYDAMBQGAYDAMBQGAYDAMBQGAYDAMBQGAYDAMBQGAYDAMBKN4` (id `c0` × 32),
`lease_id = 1`, `service_id = 0x0102030405060708`,
`verified_calls = 0x0a0b0c0d` and `valid_until = 0x1112131415161718`:

```text
keylease/usage-attestation/v2   29 bytes of ASCII domain separator
c0 c0 … c0                      contract_id     (32 bytes)
00 00 00 00 00 00 00 01         lease_id        (u64, big-endian)
01 02 03 04 05 06 07 08         service_id      (u64, big-endian)
0a 0b 0c 0d                     verified_calls  (u32, big-endian)
11 12 13 14 15 16 17 18         valid_until     (u64, big-endian)
```

The test `test_usage_attestation_message_matches_documented_canonical_vector`
pins these 89 bytes.

## Storage layout

```rust
pub enum DataKey {
    Admin,                 // instance
    Token,                 // instance
    ServiceCount,          // instance
    LeaseCount,            // instance
    Service(u64),          // persistent
    Lease(u64),            // persistent
    ServiceReceiptKey(u64),// persistent
    Claimable(Address),    // persistent
    Admin,                     // instance
    Token,                     // instance
    ServiceCount,              // instance
    LeaseCount,                // instance
    Service(u64),              // persistent
    Lease(u64),                // persistent
    ServiceAttestor(u64),      // persistent: optional attestor key per service
    PendingUpgrade,            // instance (appended)
    ProviderServices(Address), // persistent: service ids, oldest first
    Settlement(u64),           // persistent: proposed split, keyed by lease id
    CancelRequest(u64),        // persistent: pending early-cancellation request
    SchemaVersion,             // instance, u32: see SCHEMA_VERSION
    PendingAdmin,              // instance: proposed admin hand-over
    Paused,                    // instance: emergency pause flag
    ProtocolFeeBps,            // instance: u32 fee in basis points
    FeeRecipient,              // instance: optional fee recipient
    SettlementFee(u64),        // persistent: fee locked into a proposal
    ServiceAttestorSet(u64),   // persistent: optional M-of-N threshold attestor set
    UsageDelegate(u64),        // persistent: presenter, lease TTL at grant
    Challenges(u32, u64),      // persistent: bitmap level and prefix, settlement TTL on write
    ServiceLimits(u64),        // persistent: per-service lease limits
    PendingLeaseTransfer(u64), // persistent: proposed two-step lease transfer
    PausedAt,                  // instance: ledger timestamp when the current pause began (appended)
}
```

TTL policy for appended keys: none is user-controlled, and each stays
readable at least as long as the entity it describes. Writes extend them;
`get_service` and `get_lease` never do. The settlement pair is the exception:
`get_settlement` extends `Settlement(id)` and, when present,
`SettlementFee(id)`, and `finalize_settlement` / `resolve_challenge` extend the
locked fee through `get_settlement_fee`, so a pending proposal and its fee age
out together. `ServiceStats(id)` is bumped with the same
`LEDGER_BUMP_THRESHOLD` / `LEDGER_BUMP_EXTEND` policy as `Service(id)` and is
rewritten (and re-extended) on every settlement; an entry that sees no
settlement for that horizon ages out and reads back as `ServiceStats::zero()`.
`LeaseRevoked(id)` is written when the lease closes and given the same horizon
the lease entry itself receives in that transaction, so any ledger view that can
still read a lease can read its revocation marker — and `lease_status` never
pays rent to keep either one alive.
`SettlementFee(id)` follows the same policy as `Settlement(id)`: it is written
and extended when the split is proposed, and a read of the proposal extends both
entries, so it stays readable for at least as long as the proposal it belongs
to. The instance keys (`Paused`, `PausedAt`, `ProtocolFeeBps`, `FeeRecipient`)
are small, admin-controlled, and ride on the instance entry that every admin
and settlement path extends. `PausedAt` is written with the pause flag and
removed on unpause; an absent key on a legacy paused registry reads as `None`.

`#[contracttype]` enums encode as a `SCV_VEC` whose first element is an
`SCV_SYMBOL` variant name — so `DataKey::Lease(7)` is the wire key
`Vec[Symbol("Lease"), u64(7)]`. This matters if you read contract data directly
with `getContractData`; see the [developer guide](developer-guide.md#reading-contract-state-and-events).

### Storage classes and TTL policies

Soroban expires storage: every key below has a lifetime, and when it runs out the
host deletes the entry. Two operations keep an entry alive — a **save** on a
write path (`save_service`, `save_lease`, the instance writes) and an **explicit
bump** (`bump_service`, `bump_lease`, documented under
[Storage maintenance](#storage-maintenance)). Reads do neither. That split is
deliberate and it is priced: an extension bills the caller for rent across the
whole extended horizon, so a view that bumped what it read would turn a free
lookup into a large fee. `test_bump_lease_is_where_the_rent_lives` pins the
difference — the pure read costs 113 stroops, `bump_lease` costs 48,798, of
which 48,684 is the rent for the horizon it just bought.

The numbers come from `contracts/registry/src/storage.rs`:

| Constant | Ledgers | Wall clock at 5s blocks |
| --- | --- | --- |
| `LEDGER_CLOSE_SECS` | — | 5 seconds |
| `LEDGER_BUMP_THRESHOLD` | `17_280` | 1 day — below this remaining life, a save or a bump extends the entry |
| `LEDGER_BUMP_EXTEND` | `518_400` | 30 days — the horizon instance and `Service` entries are extended to |
| `MAX_ENTRY_TTL_LEDGERS` | `1_555_200` | 90 days — the ceiling every extension in this module is clamped to |

The last row is a policy bound rather than a network constant. `ttl_ceiling`
returns `min(MAX_ENTRY_TTL_LEDGERS, env.storage().max_ttl())`, so no call can ask
for more than 90 days of lifetime and no call can contradict a network that
publishes a smaller `maxEntryTtl` (6,312,000 ledgers on Pubnet and Testnet).
Because `create_lease` caps a lease at 30 days, the clamp never truncates a
well-formed lease; what it bounds is an entry whose `expires_at` says something
else — one migrated in by an upgrade, or created after a future raise of
`MAX_LEASE_DURATION_SECS`.

| Key | Class | Holds | Extended by | TTL policy | If it is never extended |
| --- | --- | --- | --- | --- | --- |
| `Admin` | Instance | `Address` of the protocol admin | `init`, `set_token` (only when the token actually changes; a repeat call is a no-op), `set_protocol_fee`, `register_service`, `create_lease` — each via `extend_instance_ttl` | extend to 30 days, clamped, when less than 1 day is left | The whole contract instance entry is evicted: the id stops resolving, and admin, token, fee configuration and both counters are gone with it. |
| `Token` | Instance | SEP-41 escrow token `Address` | as `Admin` | as `Admin` | as `Admin`. Reads answer `TokenNotSet`, writes answer `NotInitialized` long before eviction, so a missing value is a bug report, not a normal state. |
| `ServiceCount` | Instance | `u64`, next service id | as `Admin` | as `Admin` | as `Admin`. It resets to `0` on a fresh instance, which is why id monotonicity is only guaranteed within one live instance. |
| `LeaseCount` | Instance | `u64`, next lease id | as `Admin` | as `Admin` | as `ServiceCount`. |
| `Service(u64)` | Persistent | `Service` struct (provider, rate, endpoint hash, active) | `save_service` — so `register_service` and `set_service_active`; `create_lease` via `extend_service_ttl`; and `bump_service`. **Not** `get_service`, `settle_lease` (which reads the service), or any view | extend to 30 days, clamped, when less than 1 day is left | The entry is dropped and every call naming that id answers `ServiceNotFound` (4) — including `settle_lease` on leases that are still live. Nothing resurrects it: re-registering mints a **new** id, so the old leases are orphaned. The defence is `bump_service`, which needs no authorisation and is paid for by whoever calls it. |
| `Lease(u64)` | Persistent | `Lease` struct (allotted and used calls, `expires_at`, `locked_deposit`, `settled`) | `save_lease` — so `create_lease`, `settle_lease`, `revoke_expired_lease`; and `bump_lease`. **Not** the `get_lease`, `lease_status`, `remaining_calls`, `locked_balance` views | lease-specific: see the next section | The entry is dropped and `get_lease` answers `LeaseNotFound` (6). Settlement and the consumer's refund path both begin by reading the lease, so an evicted lease can be neither settled nor refunded. `bump_lease` prevents that while the entry still exists and can do nothing after it is gone. |

A registry that is deployed and then left unused is not kept alive by reads:
`settle_lease`, `revoke_expired_lease`, `upgrade`, `bump_service`, `bump_lease`
and every view leave the instance horizon alone. Instance eviction is a redeploy
event, and [Networks](networks.md#after-a-testnet-reset) treats it as one.

### The lease-specific extension

`save_lease` and `extend_lease_ttl` (the body of `bump_lease`) do not use the
generic 30-day horizon. Both call `storage::lease_ttl_extend`, which sizes the
entry to the time the lease can actually be acted on:

```text
ledgers = (remaining_term_secs + SETTLE_GRACE_PERIOD_SECS) / LEDGER_CLOSE_SECS
          + LEDGER_BUMP_THRESHOLD
          then clamped to ttl_ceiling
```

`remaining_term_secs` is `expires_at - now`, saturating at zero, so the result
covers the lease term, then the 24-hour provider settlement window, then one
extra day of buffer for the consumer's `revoke_expired_lease` call. Worked
examples:

| Lease | Extension | Entry lives |
| --- | --- | --- |
| 1 hour, fresh | `35_280` ledgers | ~2 days |
| 7 days, fresh | `155_520` ledgers | ~9 days |
| 30 days (`MAX_LEASE_DURATION_SECS`), fresh | `552_960` ledgers | ~32 days |
| already expired | `34_560` ledgers | 2 days — the grace window plus the buffer |
| `expires_at` far past any legitimate term | `1_555_200` ledgers | 90 days — the clamp, not the term |

The fourth row is why `bump_lease` is safe to expose permissionlessly: once a
lease's horizon is in the past the ask stops shrinking. An expired lease is
extended about two days at a time, never by its original term, so bumping the
tail of a lease is a small explicit payment rather than an accidental re-buy of
months of rent.

Three properties make this safe rather than merely cheap:

- **Bounded.** `create_lease` rejects durations above
  `MAX_LEASE_DURATION_SECS` (`DurationTooLong`, 16) and every ask passes through
  `ttl_ceiling`, so a caller cannot inflate the extension and rent stays
  predictable. `bump_lease` takes only a `lease_id`: the horizon comes from the
  lease's own `expires_at`, never from the caller.
- **Never shorter than the money is locked.** The entry outlives
  `expires_at + SETTLE_GRACE_PERIOD_SECS`, which is the last moment anyone can
  claim against the lease. A deposit cannot outlive the record that authorises
  paying it — the invariant `docs/security.md` states as "every lease has a
  consumer path to a full refund, for its entire TTL".
- **Only ever forward.** Soroban's `extend_ttl` raises `liveUntilLedgerSeq` and
  cannot lower it, so a bump can never shorten a lease somebody already paid for
  (`test_bump_lease_cannot_shorten_a_live_lease`).

One asymmetry is worth stating plainly: keeping an entry alive is not the same as
being able to read it. `bump_lease` refuses a settled lease with
`LeaseAlreadySettled` (7) because its funds have already moved and extending it
would only grow state, and `bump_service` answers `ServiceNotFound` (4) for an
unknown id so that nobody pays rent for an entry that was never there.

The old behaviour — extending every lease to the generic 30-day horizon on every
read — charged a one-hour lease thirty days of Soroban rent, and made the read
path expensive. That is why the calculation is per-lease, and why reads no longer
do it.

## Error codes

Codes are part of the ABI. New variants are **appended**; existing numbers are
never reused.

This table is pinned by `ERROR_ABI` in `contracts/registry/src/test.rs` and
checked against `contracts/registry/abi_snapshot.json` by
`error_docs_match_abi_snapshot` in `contracts/registry/src/test_abi.rs`:
inserting a variant in the middle, renumbering one, or appending one without
recording it in all three places fails `cargo test`. Add a new code by
appending it to `Error`, to `ERROR_ABI`, to `abi_snapshot.json` and to this
table together.

<!-- BEGIN ABI_ERRORS -->
| Code | Variant | Meaning |
| --- | --- | --- |
| 1 | `AlreadyInitialized` | `init` was called on an already-initialized registry. |
| 2 | `NotInitialized` | The registry has not been initialized. |
| 3 | `Unauthorized` | The caller is not authorized for this operation. |
| 4 | `ServiceNotFound` | No service exists for the given `service_id`. |
| 5 | `ServiceInactive` | The service is deactivated and cannot be leased. |
| 6 | `LeaseNotFound` | No lease exists for the given `lease_id`. |
| 7 | `LeaseAlreadySettled` | The lease has already been settled or revoked. |
| 8 | `LeaseNotSettleable` | The lease cannot be settled yet: it has not expired and is not fully used. |
| 9 | `LeaseNotExpired` | The lease has not reached its expiry timestamp. |
| 10 | `RevokeWindowNotElapsed` | The 24-hour post-expiry grace window for provider settlement has not elapsed. |
| 11 | `InvalidCalls` | Invalid call count (zero, or greater than the allocated allotment). |
| 12 | `InvalidDuration` | Invalid lease duration (must be greater than zero). |
| 13 | `InvalidRate` | Invalid per-call rate (must be greater than zero). |
| 14 | `TokenNotSet` | The escrow token address has not been configured. |
| 15 | `Overflow` | Arithmetic overflow during rate or deposit math. |
| 16 | `DurationTooLong` | Lease duration exceeds `MAX_LEASE_DURATION_SECS`, so its storage entry could not be kept alive for the whole term. |
| 17 | `DepositTooLarge` | Deposit exceeds `MAX_LEASE_DEPOSIT`. |
| 18 | `AttestorNotConfigured` | The service has no attestor configured, so `settle_lease_attested` is the wrong entry point for it. |
| 19 | `AttestationRequired` | The service requires an attestation, and plain `settle_lease` or `approve_early_cancel` cannot supply one. |
| 20 | `AttestationMismatch` | The attestation is for a different lease, service or call count than the settlement it is presented with. |
| 21 | `AttestationStale` | The attestation's `valid_until` has already passed. |
| 22 | `NoPendingUpgrade` | There is no pending upgrade to execute or cancel. |
| 23 | `UpgradeDelayNotElapsed` | The proposed upgrade is still inside its mandatory delay window. |
| 24 | `InvalidLimit` | A page size outside `1..=MAX_PAGE_SIZE`, so serving it would read an unbounded number of ledger entries in one transaction. |
| 25 | `CancellationNotRequested` | No early-cancellation request exists for the lease. |
| 26 | `CancellationAlreadyRequested` | The lease already has a pending early-cancellation request. |
| 27 | `LeaseExpired` | Early cancellation is only available before the lease expires. |
| 28 | `SettlementNotFound` | No settlement has been proposed for the given `lease_id`. |
| 29 | `SettlementFinalized` | The settlement has already been finalized; funds have been released. |
| 30 | `ChallengeWindowClosed` | The consumer challenge window has closed (or was never open). |
| 31 | `SettlementChallenged` | The settlement is already under an active consumer challenge. |
| 32 | `NoActiveChallenge` | There is no active challenge to cancel or resolve. |
| 33 | `ChallengeWindowStillOpen` | The challenge window has not closed yet, so the payout stays locked. |
| 34 | `InvalidEvidence` | The challenge evidence hash is all zeroes. |
| 35 | `LeaseNotTransferable` | The lease is already settled or revoked and cannot change hands. |
| 36 | `InvalidConsumer` | The transfer target is the current consumer. |
| 37 | `RateTooHigh` | Published `rate_per_call` exceeds `MAX_RATE_PER_CALL`. |
| 38 | `SchemaMigrationRequired` | Stored data predates the schema this Wasm was built for. |
| 39 | `SchemaVersionUnsupported` | Stored data was written by a newer schema than this Wasm understands (a downgrade), or no migration path exists. |
| 40 | `NoPendingAdminTransfer` | No admin transfer is pending, so there is nothing to accept or cancel. |
| 41 | `AdminTransferExpired` | The pending admin transfer is past its `expires_at` and can no longer be accepted. |
| 42 | `InvalidAdmin` | The proposed admin is the current admin; a transfer must change hands. |
| 43 | `InvalidEndpointHash` | `register_service` or `update_service` was called with an all-zero `endpoint_hash`, which commits to nothing and is treated as a placeholder. |
| 44 | `ContractPaused` | The contract is currently paused by admin emergency action. |
| 45 | `InvalidTokenBehavior` | A token transfer did not debit and credit the requested amount exactly. |
| 46 | `FeeTooHigh` | The configured protocol fee exceeds `MAX_PROTOCOL_FEE_BPS`. |
| 47 | `FeeRecipientNotSet` | A non-zero protocol fee requires a configured recipient. |
| 48 | `InvalidFeeRecipient` | The registry itself cannot receive protocol fees. |
| 49 | `InvalidAttestorConfig` | Invalid threshold attestor configuration (empty set, exceeds `MAX_ATTESTOR_SET_SIZE`, `threshold == 0` or `> attestors.len()`, or duplicate key in set). |
| 50 | `InsufficientAttestations` | Fewer than `threshold` signatures were supplied for threshold attestation. |
| 51 | `DuplicateAttestorSignature` | More than one signature from the same attestor key was supplied. |
| 52 | `UnknownAttestor` | A signature's signer public key is not in the service's attestor set. |
| 53 | `InvalidAttestorOrder` | Signatures are not in strictly ascending lexicographical order by signer. |
| 54 | `InvalidBatchSize` | No ids supplied or batch exceeds its maximum allowed size. |
| 55 | `DuplicateLeaseId` | A refund batch contains a repeated id. |
| 56 | `DuplicateServiceId` | A service batch contains a repeated id. |
| 57 | `ServiceLimitExceeded` | Requested calls or duration exceeds the service's configured lease limits. |
| 58 | `InvalidAttestorKey` | The single-key attestor public key is all zeroes, which cannot verify any Ed25519 signature and would block every attested settlement. |
| 59 | `InvalidWasmHash` | `propose_upgrade` was called with an all-zero Wasm hash, which names no uploaded artifact and could only fail after the upgrade delay. |
| 60 | `InvalidToken` | The registry contract's own address cannot be configured as the escrow token. |
| 61 | `InvalidTokenInterface` | The address passed to `set_token` did not answer the read-only SEP-41 `balance` probe. |
| 62 | `NoPendingLeaseTransfer` | No lease transfer proposal is pending for the lease. |
| 63 | `LeaseTransferExpired` | The pending lease transfer is past its `expires_at` and can no longer be accepted. |
| 64 | `ServiceRetired` | The provider retired the service, so it can no longer be used for new leases. |
| 65 | `EscrowCapExceeded` | Creating the lease would push the total escrowed value above the admin-configured cap set with `set_escrow_cap`. |
| 66 | `InvalidEscrowCap` | `set_escrow_cap` was given a non-positive cap, or one below the value already locked in escrow. |
| 67 | `EscrowTokenLocked` | The escrow token cannot be changed while any lease is unsettled or a settlement remains pending. |
| 68 | `NoPendingProtocolFee` | No protocol fee change is pending. |
| 69 | `ProtocolFeeDelayNotElapsed` | A pending protocol fee change cannot execute before its delay elapses. |
| 70 | `InvalidOpenLeaseLimit` | The open-lease limit must be positive when set. |
| 71 | `OpenLeaseLimitExceeded` | The consumer already holds the configured open-lease limit. |
| 72 | `AttestationValidityTooLong` | An attestation's validity window exceeds the maximum allowed duration. |
<!-- END ABI_ERRORS -->

## Invoking with the Stellar CLI

```bash
# register a service
stellar contract invoke --id $REGISTRY --source-account provider --network testnet \
  -- register_service \
     --provider $PROVIDER \
     --rate_per_call 1000000 \
     --endpoint_hash 0707070707070707070707070707070707070707070707070707070707070707

# list a provider's services, one page at a time (read-only)
# pass `next` back as --after until the response reports done: true
stellar contract invoke --id $REGISTRY --source-account consumer --network testnet \
  -- services_for_provider \
     --provider $PROVIDER \
     --after 0 \
     --limit 100

# quote before you buy (read-only: no auth, no transfer)
stellar contract invoke --id $REGISTRY --source-account consumer --network testnet \
  -- quote_lease \
     --service_id 1 \
     --requested_calls 500 \
     --duration_secs 3600

# create a lease
stellar contract invoke --id $REGISTRY --source-account consumer --network testnet \
  -- create_lease \
     --consumer $CONSUMER \
     --service_id 1 \
     --requested_calls 500 \
     --duration_secs 3600

# early cancellation: consumer asks, provider consents
stellar contract invoke --id $REGISTRY --source-account consumer --network testnet \
  -- request_early_cancel --consumer $CONSUMER --lease_id 1
stellar contract invoke --id $REGISTRY --source-account provider --network testnet \
  -- approve_early_cancel --provider $PROVIDER --lease_id 1 --verified_calls 320
# create a lease for someone else: the delegate pays the fee, the consumer's
# balance is debited, and both must sign
stellar contract invoke --id $REGISTRY --source-account delegate --network testnet \
  --sign $CONSUMER_SECRET_KEY \
  -- create_lease_for \
     --delegate $DELEGATE \
     --consumer $CONSUMER \
     --service_id 1 \
     --requested_calls 500 \
     --duration_secs 3600

# lifetime revenue reported for one service
stellar contract invoke --id $REGISTRY --network testnet \
  -- service_stats --service_id 1

# propose a settlement (opens the 24h challenge window)
stellar contract invoke --id $REGISTRY --source-account provider --network testnet \
  -- settle_lease --provider $PROVIDER --lease_id 1 --verified_calls 320

# finalize after the 24h challenge window (anyone may call this)
stellar contract invoke --id $REGISTRY --source-account provider --network testnet \
  -- finalize_settlement --lease_id 1

# the consumer can dispute inside the window
stellar contract invoke --id $REGISTRY --source-account consumer --network testnet \
  -- challenge_settlement --consumer $CONSUMER --lease_id 1 --evidence_hash <64_HEX_CHARS>

# the admin resolves the dispute
stellar contract invoke --id $REGISTRY --source-account admin --network testnet \
  -- resolve_challenge --admin $ADMIN --lease_id 1 --upheld true

# upgrade (after `stellar contract upload` and the 24h delay)
stellar contract invoke --id $REGISTRY --source-account admin --network testnet \
  -- propose_upgrade --admin $ADMIN --new_wasm_hash <64_HEX_CHARS>
stellar contract invoke --id $REGISTRY --source-account admin --network testnet \
  -- execute_upgrade --admin $ADMIN

# page the catalogue (a read view, but the CLI still needs a fee payer)
stellar contract invoke --id $REGISTRY --source-account reader --network testnet \
  -- get_services --start 1 --limit 100
```

## MockToken (test only)

`contracts/mock_token` implements a minimal SEP-41 surface — `init`, `mint`,
`transfer`, `transfer_from`, `approve`, `allowance`, `balance`, `decimals` (7),
`name`, `symbol`, `admin` — with an **unlimited mint**: the admin chooses every
amount, and the only ceiling is `i128`, where a mint or a recipient credit
returns `Overflow` (7) instead of trapping.

It exists so local sandboxes do not depend on a live SAC, but it must **never**
be deployed to a network holding value. The registry's own tests escrow against
the real Stellar Asset Contract (`register_stellar_asset_contract_v2`).
