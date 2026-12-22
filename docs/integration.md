# Integration

KeyLease has no privileged off-chain service and no bespoke credential format.
A provider integrates with the Stellar ledger directly: it verifies the lease on
chain, checks the owner or usage delegate with Stellar account
authentication, and settles through the contract.

This page describes the supported pattern. Any implementation that follows it is
compatible with the protocol.

## Sharing access

A consumer can call `set_usage_delegate(consumer, lease_id, Some(address))`
to let another account present the lease. Passing `None` revokes access.
Both callers share one quota keyed by lease id. Invalidate cached decisions
on `usage_delegate_changed` and `lease_transferred`. A transfer removes the
delegate. A co-signer of `create_lease_for` gains no access by signing.
Keep the consumer as the refund recipient and the party entitled to dispute
settlement, even when the delegate made every call.

## What the credential is

The **lease is the credential**. `get_lease(lease_id)` returns the authoritative
terms: `allocated_calls`, `used_calls`, `expires_at`, `settled`, and the
`consumer` who owns the refund path. A provider admits a request only when that
on-chain record says it is allowed.

There is nothing else to issue: no API key, no session JWT, no signing secret.
The consumer's identity is its Stellar address (`G…` or `C…`).

## The verification pipeline

A provider should implement these steps, in order, and fail closed at every one:

1. **Authenticate the caller with Stellar.** Use a challenge–response flow with
   the caller's Stellar key; [SEP-10 Stellar Web Authentication][sep10] is the
   standard way to prove account ownership to an off-chain service. The result is
   a trusted `Address` for the request — not a password.
2. **Resolve the lease on chain.** Call `get_lease(lease_id)` over Soroban RPC
   and cache the result briefly (a few seconds is usually enough for a busy
   provider). An unreachable RPC is a **503**, never an allow.
3. **Check the lease, at ledger time.** The lease must exist, must not be
   `settled`, and must not be expired. Compare `expires_at` against **ledger**
   time, not your server's clock: `expires_at` was produced by
   `env.ledger().timestamp()` inside the contract, so the two are different
   instruments. `lease_status(lease_id)` and `remaining_calls(lease_id)` make
   that comparison on-chain for you. Reject a settled or expired lease with
   `403`, and reject *before* the request goes upstream — see
   [Reject before you serve](#reject-before-you-serve).
4. **Check the presenter and service.** Match the authenticated address to
   `lease.consumer` or the current `Some(address)` from
   `get_usage_delegate(lease_id)`. Read both at the same ledger state and
   reject any mismatch. Recheck before each admission because the owner can
   revoke access or transfer the lease. Always match `lease.service_id` to
   the service this endpoint sells.
5. **Enforce the quota.** Use `max(lease.used_calls, local_counter)` against
   `lease.allocated_calls`; reject with `429` when exhausted, and increment the
   counter only for admitted requests.
6. **Serve the request**, adding the remaining-calls header if you want the
   client to see its budget.
7. **Settle** with `settle_lease` when the lease expires or when the allotment is
   fully consumed, then **finalize** with `finalize_settlement` after the
   24-hour challenge window. Settlement only proposes the split; funds move at
   finalization. If the consumer asks to end the lease early
   (`request_early_cancel`), decide with `approve_early_cancel` (report served
   calls and release the unused balance) or `reject_early_cancel` (leave the
   lease running).

Step 5's local counter is an optimisation, not the source of truth. On-chain
`allocated_calls x rate_per_call` bounds what the provider can ever be paid, so a
tampered counter can only make the provider charge **less**. It can never
over-charge the consumer.

### Reject before you serve

Steps 3–5 are the last point at which a call can be refused at no cost. Once the
request has been forwarded you cannot un-spend it, and the two states that should
have blocked it are precisely the two that make being paid for it impossible:

- A **settled** lease has already released its escrow — `payout + refund`
  emptied `locked_deposit` — and a second `settle_lease` for it reverts with
  `LeaseAlreadySettled` (7). Every call you serve against it is unpaid,
  permanently.
- An **expired** lease can still be settled by you, but the consumer can reclaim
  the entire deposit once the 24-hour grace window elapses, and a revoked lease
  is settled too: `settle` and `revoke` cannot both happen for one lease. Calls
  you serve after a revocation can never be reported.

So the order in your handler is: authenticate, read, check, count — *then*
forward. Make it testable as a property of the whole path rather than of the
response: assert the upstream mock received **zero** calls for a settled lease
and for an expired one, not merely that the client saw a `403`.

### Ledger time, not clock time

`expires_at` is a ledger timestamp. `env.ledger().timestamp()` is the network's
own clock, advanced by consensus roughly every five seconds, and it is not your
server's wall clock. Skew cuts both ways:

| Skew | Symptom | Who loses |
| --- | --- | --- |
| Your clock runs **ahead** of ledger time | nothing — you are early, you reject a lease still valid on-chain | consumer availability, your revenue |
| Your clock runs **behind** | you keep serving a lease that has already expired on-chain, and cannot settle for it | you |

Two rules follow:

1. **Never let a client-supplied time be an input.** A countdown in your UI may
   use the browser clock; the admission decision may not. If a caller can send a
   timestamp that changes whether you serve, you have replaced an on-chain
   check with a guess.
2. **Do not cache past the boundary.** A cached lease must be re-read before its
   `expires_at`, and any lease within a tolerance window of expiry (a minute is
   plenty) should be re-read rather than trusted from cache. If you would rather
   not compare clocks at all, ask the contract: `lease_status(lease_id)` and
   `remaining_calls(lease_id)` evaluate expiry at ledger time for you, and a read
   costs one simulation with no signing key involved — and no rent, because reads
   never extend an entry's lifetime. Only writes and the two `bump_*` calls do;
   see [Storage lifetime](#storage-lifetime).

Keep SEP-10's own `timeout` separate from lease expiry. The challenge is valid
for minutes and is measured against *your* server clock; the lease is measured
against the ledger. A fresh SEP-10 session against an expired lease is still a
rejected request.

Testable: build a fixture whose `expires_at` falls between two wall-clock values
and assert your decision is the same with the container clock offset by ±5
minutes. A check that only passes when the host clock happens to be right is
testing the host, not your code.

### Settlement must be safe to retry

The contract already makes it so: `settled` is persisted before any token
transfer, so a replayed `settle_lease` reverts with `LeaseAlreadySettled` (7)
and a re-entrant token cannot settle a lease twice
(`test_reentrant_token_cannot_settle_a_lease_twice`). Your side of the protocol
has to be built to the same standard:

- **Treat revert-with-7 as success.** If your settler broadcasts, the
  transaction lands, and the response never reaches you, the retry is the
  correct recovery — and if you log it as a failure you will page someone for a
  settlement that paid out fine.
- **Reconcile from the event, not from your input.** Record `payout` and
  `refund` from `lease_settled`, whose `lease_id` is a topic you can filter on.
  The contract's numbers are the ones that moved tokens; yours are the ones you
  asked for.
- **Dedupe by `lease_id`.** Nothing else identifies a settlement. Your counter,
  your queue and your revenue ledger all key on it, so a duplicate
  `lease_created` replay cannot make you settle twice or book the income twice.

Testable, as two cases: replay the same settlement against a fixture and assert
exactly one `lease_settled` event for that lease with the second attempt reverting
with 7; then kill the settler between broadcast and confirmation and restart it,
asserting the lease ends settled and your ledger holds one payout for it.

[sep10]: https://developers.stellar.org/docs/learn/encyclopedia/security/authentication

## Soroban RPC read cookbook

The views above are plain Soroban contract calls, so any Soroban RPC client can
simulate them without a signing key. The examples below use `get_lease`,
`get_service`, `get_settlement` and the `ServiceAttestor(u64)` storage key; the
same shape applies to every other read view.

All responses are trimmed to the fields a provider actually branches on. Ledger
time comes from the `latestLedger` / `ledgerCloseTime` of the response, never from
the host clock.

### `get_lease`

Request:

```json
{
  "jsonrpc": "2.0",
  "id": 1,
  "method": "simulateTransaction",
  "params": {
    "transaction": "<base64-encoded simulation tx calling get_lease(lease_id=1)>"
  }
}
```

Trimmed response:

```json
{
  "result": {
    "retval": {
      "lease_id": "1",
      "service_id": "1",
      "consumer": "G...",
      "allocated_calls": 500,
      "used_calls": 320,
      "created_at": "1735689600",
      "expires_at": "1735693200",
      "locked_deposit": "500000000",
      "settled": false
    }
  },
  "latestLedger": 5819120,
  "latestLedgerCloseTime": "1735693190"
}
```

Decision: admit only if `settled == false`, `latestLedgerCloseTime < expires_at`,
and `used_calls < allocated_calls` (or your local counter agrees). Compare
`expires_at` against the ledger close time in the response, not the wall clock.

### `get_service`

```json
{
  "result": {
    "retval": {
      "service_id": "1",
      "provider": "G...",
      "rate_per_call": "1000000",
      "is_active": true,
      "endpoint_hash": "0707...0707"
    }
  }
}
```

Reject the lease unless `lease.service_id == service.service_id` and
`service.is_active == true`. A service that was deactivated after the lease was
created still settles, but must not admit new traffic.

### `get_settlement`

```json
{
  "result": {
    "retval": {
      "lease_id": "1",
      "verified_calls": 320,
      "payout": "288000000",
      "refund": "180000000",
      "protocol_fee": "32000000",
      "challengeable_until": "1735776000",
      "state": "Pending"
    }
  }
}
```

`state` is one of `Pending`, `Challenged` or `Finalized`. While it is `Pending`
or `Challenged`, the payout is still locked; only `Finalized` means funds left
escrow. `get_settlement` extends the settlement and fee entries it reads, so
repeated polling keeps a long-pending proposal alive.

### Attestor view (storage key)

There is no dedicated view for an attestor. Read the `ServiceAttestor(u64)`
contract-data entry directly:

```json
{
  "result": {
    "value": "<32-byte ed25519 public key or absent>"
  }
}
```

An absent entry means the service has not opted into attestation and
`settle_lease` is the correct entry point. A present entry means settlements must
use `settle_lease_attested` with a signature from the matching key.

### Missing entries and RPC failures

- A missing lease, service or settlement returns the corresponding `*NotFound`
  error from the simulation. Treat any `*NotFound` as a hard reject (403), never
  as "allow and retry".
- An RPC timeout, transport error or simulation failure is a **503**. Fail
closed: never serve, settle or finalize on an unverified lease.
- Cache reads for only a few seconds and re-read before `expires_at`; a stale
  cache is how a settled or expired lease keeps being served.
- Because reads never extend a TTL except `get_settlement`, a provider that only
  reads a lease is not keeping it alive; bump it with `bump_lease` if the
  projection must outlive the write horizon.

## Reading a lease

With the Stellar CLI:

```bash
stellar contract invoke --id $REGISTRY --source-account keylease-admin \
  --network testnet -- get_lease --lease_id 1
```

With `@stellar/stellar-sdk`, simulate a `get_lease` invocation and decode the
result:

```ts
import {
  Contract, TransactionBuilder, Networks, Account,
  nativeToScVal, scValToNative, rpc,
} from '@stellar/stellar-sdk';

const server = new rpc.Server(process.env.KEYLEASE_RPC_URL!);
const contract = new Contract(process.env.KEYLEASE_CONTRACT_ID!);

export async function readLease(leaseId: bigint) {
  const source = new Account(
    'GAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAWHF',
    '0',
  );
  const tx = new TransactionBuilder(source, {
    fee: '100',
    networkPassphrase: Networks.TESTNET,
  })
    .addOperation(contract.call('get_lease', nativeToScVal(leaseId, { type: 'u64' })))
    .setTimeout(30)
    .build();

  const sim = await server.simulateTransaction(tx);
  if (!rpc.Api.isSimulationSuccess(sim) || !sim.result) {
    throw new Error('get_lease failed');
  }
  return scValToNative(sim.result.retval) as {
    lease_id: bigint;
    service_id: bigint;
    consumer: string;
    allocated_calls: number;
    used_calls: number;
    created_at: bigint;
    expires_at: bigint;
    locked_deposit: bigint;
    settled: boolean;
  };
}
```

The read views require no authorization, so simulation is enough — a provider
never needs a Stellar secret key to verify a lease. That is deliberate:
compromising an enforcement tier does not compromise escrowed funds.

### Verifying a lease in TypeScript

[The `verify-lease.ts` consumer example](
https://github.com/KeyLease-Security/keylease-core/blob/main/examples/consumer/verify-lease.ts
) is a runnable Testnet example. It takes the address your SEP-10 flow proved, reads the
lease and service over Soroban RPC, checks `settled`, `expires_at`, ownership,
`service_id` binding, service status and remaining quota, and fails closed when
the RPC is unreachable. The core check is:

```ts
// `server` and `readLease` come from the snippet above.
// sep10Address is the address proven by SEP-10, never a client-typed field.
export async function verifyLease(
  leaseId: bigint,
  expectedServiceId: bigint,
  sep10Address: string,
) {
  if (!/^[GC][A-Z2-7]{55}$/.test(sep10Address)) {
    return { allowed: false as const, status: 403, reason: 'no SEP-10 address' };
  }
  try {
    const lease = await readLease(leaseId);
    // Ledger time, not the host clock.
    const latest = await server.getLatestLedger();
    const ledgerTime = BigInt(latest.closeTime);

    if (lease.settled) {
      return { allowed: false as const, status: 403, reason: 'settled' };
    }
    if (ledgerTime >= lease.expires_at) {
      return { allowed: false as const, status: 403, reason: 'expired' };
    }
    if (lease.consumer !== sep10Address) {
      return { allowed: false as const, status: 403, reason: 'not owner' };
    }
    if (lease.service_id !== expectedServiceId) {
      return { allowed: false as const, status: 403, reason: 'wrong service' };
    }
    return { allowed: true as const, lease };
  } catch {
    // An unreachable RPC or missing lease is a deny, never an allow.
    return { allowed: false as const, status: 503, reason: 'rpc unavailable' };
  }
}
```

Run the full example against Testnet:

```bash
npm install @stellar/stellar-sdk tsx
KEYLEASE_CONTRACT_ID=<C...> \
KEYLEASE_SERVICE_ID=<service id this endpoint sells> \
KEYLEASE_LEASE_ID=<lease id> \
SEP10_AUTHENTICATED_ADDRESS=<address proven by SEP-10> \
npx tsx examples/consumer/verify-lease.ts
```

The full example also reads `get_service`. If your deployment supports usage
delegates, accept the current `get_usage_delegate(lease_id)` address at the same
ledger state as the owner; the delegate has access but never the refund path.

## Following the event stream

For accounting, dashboards and settlement automation, subscribe to the contract's
events instead of polling every lease:

```bash
stellar events --id $REGISTRY --network testnet --start-ledger <ledger>
```

| Event | Use |
| --- | --- |
| `lease_created` | Build a work queue of leases to settle; alert on new demand. |
| `lease_delegated` | Attribute a sponsored lease to the account that paid its fee; the lease itself is unchanged. |
| `lease_settled` | Reconcile payouts and refunds; close the lease in your ledger. |
| `lease_revoked` | A consumer reclaimed an expired lease; the provider earned nothing. |
| `service_registered` / `service_status_changed` | Keep a service catalogue in sync. |
| `contract_upgraded` | Detect a new Wasm version (`version()` also changes). |

An event's **first topic is always the event name** as a symbol; the fields
marked `#[topic]` in `contracts/registry/src/events.rs` follow it, and every
remaining field is carried in the payload map. Topics are what a subscriber
filters on, so which side of that line a field falls on decides whether you can
act on it without decoding.

| Event | Use |
| --- | --- |
| `lease_created` | Build a work queue of leases to settle; alert on new demand. |
| `lease_settlement_proposed` | A settlement is waiting out the challenge window; schedule a finalize at `challengeable_until`. |
| `lease_challenged` / `lease_challenge_cancelled` | The consumer disputed (or withdrew a dispute of) the reported calls; the payout is frozen until resolved. |
| `lease_challenge_resolved` | The admin decided a dispute (`upheld`), immediately followed by the payout event. |
| `lease_settled` | Funds actually left escrow: reconcile payouts and refunds; close the lease in your ledger. |
| `lease_cancellation_requested` | A consumer wants to exit early; route the decision to the provider. |
| `lease_cancellation_rejected` / `lease_cancellation_withdrawn` | No cancellation: the lease continues and must still be settled. |
| `lease_cancelled` | Early exit paid out; reconcile `payout` and `refund` like `lease_settled`. |
| `lease_settled` | Reconcile payouts and refunds; close the lease in your ledger. |
| `lease_revoked` | A consumer reclaimed an expired lease; the provider earned nothing. |
| `service_registered` / `service_status_changed` | Keep a service catalogue in sync. |
| `contract_upgraded` | Detect a new Wasm version (`version()` also changes). |

### Topics, payloads and filters

The `--topic` filter takes base64-encoded `ScVal` segments, one per topic
position, and matches only events with **exactly** that many topics unless the
last segment is the `**` wildcard. A `*` segment matches any single topic.

| Event | Topics (in order) | Payload-only fields | Filter |
| --- | --- | --- | --- |
| `lease_created` | name, `lease_id` | `service_id`, `consumer`, `allocated_calls`, `expires_at`, `locked_deposit` | `--topic "AAAADwAAAA1sZWFzZV9jcmVhdGVkAAAA,*"` |
| `lease_settled` | name, `lease_id` | `provider`, `verified_calls`, `payout`, `protocol_fee`, `refund` | `--topic "AAAADwAAAA1sZWFzZV9zZXR0bGVkAAAA,*"` |
| `lease_revoked` | name, `lease_id` | `consumer`, `refund` | `--topic "AAAADwAAAA1sZWFzZV9yZXZva2VkAAAA,*"` |
| `service_registered` | name, `service_id` | `provider`, `rate_per_call`, `endpoint_hash` | `--topic "AAAADwAAABJzZXJ2aWNlX3JlZ2lzdGVyZWQAAA==,*"` |
| `service_status_changed` | name, `service_id` | `provider`, `is_active` | `--topic "AAAADwAAABZzZXJ2aWNlX3N0YXR1c19jaGFuZ2VkAAA=,*"` |
| `contract_upgraded` | name only | `admin`, `new_wasm_hash` | `--topic "AAAADwAAABFjb250cmFjdF91cGdyYWRlZAAAAA=="` |
| `registry_initialized` | name only | `admin` | `--topic "AAAADwAAABRyZWdpc3RyeV9pbml0aWFsaXplZA=="` |
| `escrow_token_set` | name only | `admin`, `token` | `--topic "AAAADwAAABBlc2Nyb3dfdG9rZW5fc2V0"` |

Note that only five of the eight events carry an id topic at all:
`contract_upgraded`, `registry_initialized` and `escrow_token_set` have **no**
id topics, so they can only be narrowed by contract id, and a lease's
`service_id` is payload-only — a per-service queue must decode the payload
rather than filter. Regenerate any of these strings yourself when you need a
different id, e.g. for lease 1:

```bash
printf '{"symbol":"lease_created"}' | stellar xdr encode --type ScVal
# AAAADwAAAA1sZWFzZV9jcmVhdGVkAAAA
printf '{"u64":"1"}' | stellar xdr encode --type ScVal
# AAAABQAAAAAAAAAB
stellar events --id $REGISTRY --network testnet --start-ledger <ledger> \
  --topic "AAAADwAAAA1sZWFzZV9jcmVhdGVkAAAA,AAAABQAAAAAAAAAB"
```

`--output json` and `--output pretty` decode names and fields for you, which is
usually enough for a one-off check; the encoded filters matter when a subscriber
needs the server to narrow the stream.

### Checking a filter against the live contract

The table above is read out of this repository's source. The deployment is the
other half of the ABI, and an upgrade can move a field from one side of the
topics line to the other, so confirm the layout you are about to hard-code:

```bash
stellar contract info interface --id $REGISTRY --network testnet
```

The spec comes back as the `#[contractevent]` structs the SDK reconstructed from
it, and `#[topic]` marks exactly the fields that occupy a topic position:

```rust
#[soroban_sdk::contractevent(topics = ["lease_created"])]
pub struct LeaseCreated {
    #[topic]
    pub lease_id: u64,
    pub service_id: u64,
    // remaining fields are payload-only
}
```

A field printed without `#[topic]` cannot be narrowed on at any ledger range;
decode it instead. Run this after an upgrade that touched an event, and treat
the printed struct as the ABI your subscribers see rather than the Rust source
you merged — the two can disagree for one release.

### Filtering from your own code

A subscriber that calls the RPC itself puts the same segments in a filter's
`topics` field, which is an array of arrays: one inner array per topic position,
with the same arity and `*` rules as `--topic`.

```json
{
  "startLedger": 5819050,
  "filters": [
    {
      "type": "contract",
      "contractIds": ["CCEZYHUJUICXVPLH6UC2OFZL2RG23QQ7EMZOWE32WVQPT25DCTIAFH62"],
      "topics": [["AAAADwAAAA1sZWFzZV9jcmVhdGVkAAAA", "*"]]
    }
  ]
}
```

`@stellar/stellar-sdk` types it identically, and its request union keeps the two
resume modes apart: `startLedger` (with optional `endLedger` and `limit`) or
`cursor` (with `limit`), never both.

```ts
// `persistedLedger` is your own resume point, not a value the RPC owes you
const { events, cursor, oldestLedger } = await server.getEvents({
  startLedger: persistedLedger,
  filters: [
    {
      type: "contract",
      contractIds: [process.env.KEYLEASE_CONTRACT_ID!],
      topics: [["AAAADwAAAA1sZWFzZV9jcmVhdGVkAAAA", "*"]],
    },
  ],
});
```

### Recipes

- **`lease_created`** — open (or upsert) a lease record keyed by `lease_id`,
  storing `service_id`, `consumer`, `allocated_calls`, `expires_at` and
  `locked_deposit` from the payload, and push it onto the settlement queue
  ordered by `expires_at`. This is the only event that tells you escrow exists,
  so anything you do not record here must be re-read with `get_lease`.
- **`lease_settled`** — close the lease in your ledger and reconcile: assert
  `payout + refund == locked_deposit` from the create event, and credit the
  provider `payout`. A `payout` of `0` means the provider refunded a lease it
  could not serve, which is worth alerting on.
- **`lease_revoked`** — mark the lease closed with **no** revenue and record it
  against the provider's reliability. `refund` here is always the full
  `locked_deposit`. This event is also the only way to tell a revocation apart
  from a zero-call settlement, because both leave `settled = true`: see
  [LeaseStatus and the `settled` flag](contract-reference.md#leasestatus-and-the-settled-flag).
- **`service_status_changed`** — update the catalogue entry for `service_id`.
  `is_active = false` blocks *new* `create_lease` calls only, so stop quoting the
  service to new consumers while still serving and settling leases you already
  hold.
- **`contract_upgraded`** — the running logic changed. Take `new_wasm_hash` from
  the payload, confirm `version()` reports the release you expected, and re-run
  the post-upgrade checks in
  [Upgrading](deployment.md#upgrading-safety-checklist) before trusting new
  leases. Reconcile any in-flight lease counters your indexer holds, because the
  payload carries no ids to scope this to.
- **`service_registered`** — add the service to the catalogue with its
  `rate_per_call` and `endpoint_hash`; the hash is the commitment your enforcement
  layer compares the real endpoint against.
- **`registry_initialized` / `escrow_token_set`** — deployment-lifecycle events.
  Treat `escrow_token_set` as a hard stop: the escrow asset changed, so the unit
  of every `payout` and `refund` you have been accumulating changed with it.

Every id you can filter on is in the table above; event names, topics and payload
fields are part of the ABI and are listed in the
[contract reference](contract-reference.md#events).

<!-- markdownlint-disable MD033 -->
<a id="event-schema-version"></a>
<!-- markdownlint-enable MD033 -->

### Event schema evolution and deprecation policy

Every payload includes a `schema_version` key (`u32`), and the contract also
publishes it as on-chain metadata under `eventSchemaVersion`. The number
describes the **event schema**, not the release: `version()` moves on every
deploy, while `schema_version` moves only when an existing event payload
changes. The current contract constant is `EVENT_SCHEMA_VERSION = 2` in
`contracts/registry/src/events.rs`, matching `eventSchemaVersion = "2"` in
`contracts/registry/src/lib.rs`.

#### When the schema version must change

| Change | `EVENT_SCHEMA_VERSION` | Rule |
| --- | --- | --- |
| Add a field to an existing event payload | **Must bump** | Append the field to the `#[contractevent]` struct. Update `eventSchemaVersion` metadata, the contract reference, release notes and indexer constants in the same change. Example: v1 to v2 appended `reference_hash` to `lease_created`. |
| Add a new event type | **Must not bump** | Existing payloads are unchanged. Emit the new event alongside the old one where needed. Example: `service_attestor_set`, `lease_delegated` and `protocol_fee_set` did not bump the version when they were added. |
| Remove a payload field | **Forbidden in place** | Old decoders still read the field. Introduce a replacement event or deprecation path instead; never remove a field from an event that is still emitted. |
| Rename or retype a payload field | **Forbidden in place** | A decoder reads the old symbol key and type. Add a new field with a new key and deprecate the old one. |
| Change a topic name, position or count | **Forbidden** | Topics are the filter key indexers hard-code. `topics` are frozen for the life of the event name; add a new event if the filter shape must change. |
| Rename an event | **Forbidden in place** | Keep the old event name for at least one minor release, emit the new event alongside it, mark the old one deprecated in docs, and announce the change in `CHANGELOG.md` and the release notes. Never reuse the old name or its topic positions for another meaning. |
| Change internal logic, error codes, storage or release version | **Must not bump** | These do not change the event payload shape. |

A version bump therefore means exactly one thing: an existing payload may
contain keys you do not know. Fields are added, never removed, renamed or
retyped, and topics never move, so an old decoder keeps working on new events.

#### Support window and deprecation

- `schema_version` is monotonic. It never goes down, and a release must not
  emit an older version after a newer one has shipped.
- Old schema versions stay supported for read indefinitely: events already on
  the ledger keep their original version, and a decoder must accept every
  version from `0` through its supported maximum. There is no end-of-support
  date for reading recorded history.
- A deprecated **event name** is marked deprecated in this page and the
  contract reference, and stays published for at least one minor release after
  its replacement ships. It may stop being emitted in a later release, with the
  removal called out in `CHANGELOG.md` and the release notes.
- New event names are additive. An indexer that sees an event name it does not
  know should ignore it for projections but record it as unhandled, so a
  deprecation cycle cannot silently drop escrow data.

Branch on the payload key, not on the contract's `version`:

| Payload says | What to do |
| --- | --- |
| no `schema_version` key | Revision 0: an event from before versioning was introduced. Its fields are today's fields minus `schema_version`, so decode it with the current parser and ignore the missing key. |
| `0 < schema_version <= 2` | Decode the keys you know and ignore any extra key. A payload newer than your build within the same major revision stays readable by design. |
| `schema_version > 2` | Your decoder is behind the deployment. Store the event verbatim, surface it as unhandled, and alert — do not guess at the shape of an escrow record. |

```python
version = payload.get("schema_version", 0)   # absent means pre-versioning
if version > SUPPORTED_SCHEMA_VERSION:
    quarantine(event)                        # never silently drop escrow
```

Prefer the payload key over the `eventSchemaVersion` metadata when decoding
history: metadata describes the Wasm running *now*, while an event from an old
ledger was emitted by the schema that was running *then*. Read the metadata once
at startup to learn the current version, and index from there.

#### Indexer branching example: `lease_created` v1 and v2

Schema version 2 added `reference_hash` to `lease_created`. Version 0 and 1
payloads omit `reference_hash`, and version 0 may also omit `rate_per_call`.
Branch on the payload's `schema_version` so both versions land in the same
projection:

```ts
const SUPPORTED_SCHEMA_VERSION = 2;

function decodeLeaseCreated(payload: Record<string, unknown>) {
  const version = Number(payload.schema_version ?? 0);
  if (version > SUPPORTED_SCHEMA_VERSION) {
    return { kind: 'quarantine' as const, version, payload };
  }

  const lease = {
    lease_id: BigInt(payload.lease_id as string),
    service_id: BigInt(payload.service_id as string),
    consumer: payload.consumer as string,
    allocated_calls: Number(payload.allocated_calls),
    expires_at: BigInt(payload.expires_at as string),
    locked_deposit: BigInt(payload.locked_deposit as string),
    rate_per_call:
      payload.rate_per_call == null ? null : BigInt(payload.rate_per_call as string),
    // v2 adds this field; v0 and v1 omit it.
    reference_hash: version >= 2 ? (payload.reference_hash as string) : null,
  };
  return { kind: 'lease_created' as const, version, lease };
}
```

### Resuming where you left off

`stellar events` takes `--start-ledger` or `--cursor`, and a JSON-RPC subscriber
takes the same pair. Persist whichever you used. Delivery is at-least-once after
a restart, so key every projection row by `lease_id` or `service_id` and make
the writes idempotent.

Retention is the endpoint's, not yours, and it is a rolling window, so a resume
from too far back is refused rather than answered with an empty list. The deploy
ledger recorded in [Deployments](deployments.md) is `5382788`; asking the public
Testnet endpoint for it today returns:

```text
startLedger must be within the ledger range: 5698139 - 5819098
```

Every response states the window it is serving, as `oldestLedger` and
`latestLedger` with their close times, so an indexer does not have to guess when
it is about to lose history. Measured on that same endpoint: `5698126` to
`5819085`, which is 120,959 ledgers spanning 604,791 seconds — seven days at
five seconds a ledger.

Three consequences:

- **Watch `oldestLedger` against your own cursor.** The gap closes while you are
  still healthy, so alert on the trend rather than on the rejection you get once
  it has already lapped you.
- **A week of downtime is not backfillable from the ledger.** Rebuild from the
  counters (`service_count`, `lease_count`) and the read views, continue from
  `oldestLedger`, and mark the range you cannot replay instead of treating it as
  empty.
- **Anything older than the window needs the explorer.** The recorded history in
  [Deployments](deployments.md) is provable by transaction link, not by
  `stellar events` — and not by a read, either, once the entry's lifetime has
  run out; see [Storage lifetime](#storage-lifetime).

## Storage lifetime

Lease and service entries are persistent entries with a bounded lifetime, and
reading one no longer extends it. If you keep a long-lived projection of leases,
you may want to keep the on-chain record alive alongside it:

```bash
stellar contract invoke --id $REGISTRY --source-account indexer --network testnet \
  -- bump_lease --lease_id 1
```

`bump_lease` and `bump_service` are permissionless; whoever calls them pays the
rent for the extension. A bump can only lengthen a lifetime, never shorten it, and
`bump_lease` rejects a settled lease, so there is nothing to grief with an entry
whose funds have already moved. Settlement itself and `create_lease` keep the
entries they touch alive on their own; you only need an explicit bump for state
that is being read and not written for the length of its horizon.

### Runnable Event Indexer Example

An example event indexer is provided in [`examples/indexer`](../examples/indexer).
It polls Soroban RPC `getEvents` across every contract lifecycle event in
`contracts/registry/src/events.rs`, maintains a local file-based projection
(`lease_ledger.json`) of leases, services, admin/upgrade state, and emergency
pause status, and reconciles proposals, challenges, transfers, early
cancellations, settlements, and revocations.

Because indexing relies purely on reading historical and live RPC event logs,
**no secret keys or transaction signing are required**—any read-only identity or anonymous client
can run the indexer.

#### Running against Testnet

```bash
# Build the indexer
cargo build --manifest-path examples/indexer/Cargo.toml

# Run against Stellar Testnet starting from a recent ledger
cargo run --manifest-path examples/indexer/Cargo.toml -- \
  --rpc-url https://soroban-testnet.stellar.org \
  --contract-id <REGISTRY_CONTRACT_ID> \
  --start-ledger <LEDGER_SEQUENCE> \
  --ledger-file lease_ledger.json
```

Options:

- `--rpc-url <URL>`: Soroban RPC endpoint (default: `https://soroban-testnet.stellar.org`).
- `--contract-id <ID>`: The KeyLease registry contract address (`C...`).
- `--start-ledger <N>`: Ledger sequence number to start indexing from (overrides the stored cursor).
- `--ledger-file <PATH>`: Path to persist the JSON checkpoint and lease ledger (default: `lease_ledger.json`).
- `--poll-interval <SECS>`: Interval between RPC polls in seconds (default: 5).
- `--once`: Run a single poll cycle and exit.
- `--reset`: Ignore any existing checkpoint file and start from scratch.
- `--fixture <PATH>`: Offline mode: replay a JSON array of `getEvents` event
  responses without network access.

#### Checkpoint Format, Resuming and Resetting State

The indexer persists its projection and cursor atomically (write-to-temp-file plus
rename) to `--ledger-file` (or `KEYLEASE_LEDGER_PATH`, default `lease_ledger.json`):

```json
{
  "checkpoint_version": 1,
  "leases": {
    "42": {
      "lease_id": 42,
      "service_id": 1,
      "consumer": "G...",
      "allocated_calls": 100,
      "used_calls": 80,
      "expires_at": 1735689600,
      "locked_deposit": 100000000,
      "settled": true,
      "provider": "G...",
      "payout": 80000000,
      "refund": 20000000,
      "created_ledger": 5819000,
      "settled_ledger": 5819120
    }
  },
  "last_indexed_ledger": 5819120
}
```

- **Missing file:** on first run, a missing checkpoint starts an empty ledger at
  `--start-ledger` (default `0`).
- **Resuming:** when `--start-ledger` is omitted and `last_indexed_ledger > 0`,
  the indexer automatically resumes from `last_indexed_ledger + 1` so restarts
  do not reprocess old ledgers.
- **Corrupt or empty file:** the indexer fails closed with an error naming the
  file instead of silently discarding escrow records. Back up or delete the
  file, or pass `--reset` to re-index from scratch.
- **Resetting state:** delete `lease_ledger.json` (or run with `--reset` and an
  explicit `--start-ledger <LEDGER_SEQUENCE>`).

#### Topic Layout and Filtering

The indexer matches on the contract's real event structure:

- **Topic 0**: Event name symbol (all 29 contract events: admin/configuration,
  pause/unpause, upgrade/migration, service lifecycle/attestor, lease creation/
  delegation/transfer, early cancellation, settlement proposal, challenges,
  final settlement, and revocation).
- **Topic 1**: `lease_id` or `service_id` (`u64`) for lease and service events;
  admin, upgrade, and pause events carry no secondary topic.
- **Value**: Event data map carrying `schema_version` (`0` when absent, up to
  `1`) plus the event's typed fields.

Each parsed event updates the in-memory `LeaseLedger` projection deterministically:
`lease_transferred` updates `consumer` and clears any pending cancellation
request, `lease_settlement_proposed` and `lease_challenged` record pending and
disputed state without marking funds finalized, and `lease_settled`,
`lease_cancelled`, and `lease_revoked` close the lease and record final payouts
and refunds.

## Archival and retention expectations

Lease, settlement and event history are not permanent. Every entry has a
bounded lifetime on the ledger, and the RPC only serves a rolling window of
ledgers. A provider or indexer that assumes the chain remembers everything
will silently lose state. This section states what must be kept locally, what
can disappear, and how to rebuild.

### TTL horizons by entry type

The horizons below are the same as the storage table in
[Architecture](architecture.md#storage). They are the maximum time an entry
stays readable without another state-changing call.

| Entry | Storage | Lifetime | Who keeps it alive |
| --- | --- | --- | --- |
| `Admin`, `Token`, `SchemaVersion`, counters | instance | about 30 days, extended on every state change | any mutating call |
| `Service(u64)` | persistent | about 30 days | `register_service`, `set_service_active`, `bump_service` |
| `Lease(u64)` | persistent | remaining term plus the 24-hour grace window and a one-day read buffer | `create_lease`, `settle_lease`, `revoke_expired_lease`, `bump_lease` |
| `Settlement(u64)` | persistent | about 30 days | written by `settle_lease`, read to the same horizon |
| `ServiceStats(u64)` | persistent | about 30 days | extended only on settlement |
| `LeaseRevoked(u64)` | persistent | same horizon as its lease | written when a consumer reclaims |
| `CancelRequest(u64)` | persistent | about 30 days | removed on withdraw, reject or approve |

Reading a value never extends its lifetime. `get_lease`, `get_service`,
`get_settlement` and the other views are pure: they cost instructions and no
rent. If state must stay alive while it is only being read, call `bump_lease`
or `bump_service`; those entry points are permissionless and only lengthen a
lifetime, never shorten it. `bump_lease` rejects a settled lease, so a finished
lease cannot be kept alive to grief anyone.

### RPC event-window limitation

A public Soroban RPC endpoint serves `getEvents` only for a rolling window of
ledgers. The window is stated in every response as `oldestLedger` and
`latestLedger` with their close times, so an indexer can read it instead of
guessing. On the public Testnet RPC that window is about seven days at five
seconds a ledger. A `stellar events --start-ledger` call older than
`oldestLedger` is refused rather than answered with an empty list.

Three consequences follow:

- **Watch the trend, not the rejection.** Alert when your cursor approaches
  `oldestLedger`; by the time the request is refused the history is already
  gone.
- **A week of downtime is not backfillable from the ledger.** Rebuild from the
  counters (`service_count`, `lease_count`) and the read views, continue from
  `oldestLedger`, and mark the range you cannot replay instead of treating it
  as empty.
- **Anything older than the window needs the explorer.** The history recorded
  in [Deployments](deployments.md) is provable by transaction link, not by
  `stellar events`, and not by a read once the entry's lifetime has run out.

### What a provider must persist

The contract is the source of truth for money, but it is not an archive. Keep
these locally, keyed by id, and treat them as the recoverable record:

- **Active leases** you are currently serving: lease id, service id, consumer,
  allocated and used calls, expiry and locked deposit, plus the ledger you last
  observed.
- **Settled ids** so a restart does not re-settle or re-finalise a lease.
- **Settlements awaiting finalisation**: lease id, the proposed payout and
  refund, and `challengeable_until`, so the 24-hour window is never missed.
- **The latest processed ledger** (checkpoint), so polling resumes instead of
  replaying from zero.
- **Service definitions** you registered: service id, rate per call and
  endpoint hash, because `get_service` is only readable while its entry lives.

Anything derived, such as counters or dashboards, can be rebuilt. Anything that
moved funds cannot: if a settlement finalised and you lost the record, the
money is still on chain but your books are wrong.

### Checkpointing and resuming safely

1. Persist `last_indexed_ledger` after every successful poll, atomically
   (write to a temporary file, then rename), alongside the projection.
2. On startup, resume from `last_indexed_ledger + 1` when the file exists and
   the field is greater than zero.
3. If the file is missing, start from an explicit `--start-ledger` and record
   it. If it is corrupt, fail closed and name the file; do not silently reset.
4. Before each poll, compare your cursor with `oldestLedger` from the previous
   response. If the gap is closing, catch up before doing anything else.
5. If the cursor has fallen behind the window, rebuild from the counters and
   read views, continue from `oldestLedger`, and mark the missing range.
6. Re-running a range is safe: key every row by `lease_id` or `service_id`
   and make writes idempotent, because delivery is at least once.

Example checkpoint file:

```json
{
  "checkpoint_version": 1,
  "leases": {},
  "last_indexed_ledger": 5819120
}
```

Resume command:

```bash
cargo run --manifest-path examples/indexer/Cargo.toml --   --rpc-url https://soroban-testnet.stellar.org   --contract-id <REGISTRY_CONTRACT_ID>   --ledger-file lease_ledger.json
```

Pass `--start-ledger <N>` to override the stored cursor, or `--reset` to
re-index from scratch. See
[Resuming where you left off](#resuming-where-you-left-off) for the event-side
details.

## Settling

Settlement is two transactions. The provider proposes a split at or after expiry,
or as soon as every allocated call is consumed:

```bash
stellar contract invoke --id $REGISTRY --source-account provider --network testnet \
  --send=yes -- settle_lease \
    --provider $PROVIDER --lease_id 1 --verified_calls 320
```

That transaction moves no funds. It emits `lease_settlement_proposed` and opens a
24-hour consumer challenge window. Once the window closes, anyone can release the
funds:

```bash
stellar contract invoke --id $REGISTRY --source-account provider --network testnet \
  --send=yes -- finalize_settlement --lease_id 1
```

Reporting `verified_calls = 0` proposes a full refund for a lease you could not
serve. Choose a settlement cadence that fits your traffic: one settlement per
lease, not per request.

## The consumer challenge window

The consumer can dispute the provider's reported call count while the window is
open:

```bash
stellar contract invoke --id $REGISTRY --source-account consumer --network testnet \
  --send=yes -- challenge_settlement \
    --consumer $CONSUMER --lease_id 1 \
    --evidence_hash <sha256-of-your-evidence>
```

Only a 32-byte commitment goes on chain; the evidence itself is presented to the
admin off chain. A challenge freezes the payout. The consumer may withdraw it
(`cancel_challenge`) and the settlement returns to pending, with the original
deadline unchanged. The registry admin resolves an active challenge on chain:

```bash
stellar contract invoke --id $REGISTRY --source-account admin --network testnet \
  --send=yes -- resolve_challenge --admin $ADMIN --lease_id 1 --upheld true
```

`upheld = true` refunds the entire deposit to the consumer and pays the provider
nothing. `upheld = false` releases the proposal unchanged. Index `upheld` from
the `lease_challenge_resolved` event and reconcile the following `lease_settled`
event.

## Attested settlement (local sandbox example)

Services that want third-party metering can register an Ed25519 public key with
`set_service_attestor` and require every settlement to go through
`settle_lease_attested`. An end-to-end local script in
`examples/attested-settlement/settle-attested-local.sh`
drives this lifecycle against the disposable local sandbox created by
`scripts/sandbox-local.sh`. It hardcodes
`--network local` on every `stellar` call and refuses any `.env.sandbox` whose
`KEYLEASE_NETWORK` is not `local`.

```bash
# 1. Start the local sandbox and write .env.sandbox
./scripts/sandbox-local.sh

# 2. Preview every command without sending transactions
./examples/attested-settlement/settle-attested-local.sh --dry-run

# 3. Run the attested settlement flow against the local sandbox
./examples/attested-settlement/settle-attested-local.sh
```

If your local container exposes a ledger-time step helper, pass
`--advance-ledger-cmd "<cmd>"` (or `--wait` if advancing ledger time
separately) so the script also runs `finalize_settlement` once
`challengeable_until` is reached.

### Step-by-step walkthrough

1. **Load `.env.sandbox` and check local health.** Verifies
   `KEYLEASE_NETWORK=local` and reads the starting ledger sequence and current
   ledger timestamp (`stellar ledger latest --network local --output json`).
2. **Generate or load the test attestor key.** Reads a 32-byte Ed25519 seed from
   `.stellar/sandbox-attestor.key` (mode `0600`) or generates a fresh test key
   if absent, deriving the 32-byte public key without printing the seed.
3. **Register the attestor (`set_service_attestor`).** Calls
   `set_service_attestor` as `kl-sandbox-provider` with the 64-hex public key
   for `KEYLEASE_SERVICE_ID`. Plain `settle_lease` now rejects with
   `AttestationRequired` (`19`).
4. **Create a lease (`create_lease`).** Purchases a lease as
   `kl-sandbox-consumer` for `CALLS` calls (`100` by default). Reporting all
   allocated calls at settlement makes the lease immediately settleable
   without waiting for `duration_secs` to expire.
5. **Build and sign `usage_attestation_message`.** Encodes the canonical
   89-byte big-endian message:
   `b"keylease/usage-attestation/v2" || contract_id (32 bytes) || lease_id (u64)`
   `|| service_id (u64) || verified_calls (u32) || valid_until (u64)`
   and signs the raw bytes with Ed25519 (no pre-hashing).
6. **Submit `settle_lease_attested`.** Passes the `UsageAttestation` JSON
   payload (`lease_id`, `service_id`, `verified_calls`, `valid_until`,
   `signature`) as `kl-sandbox-provider`. This marks the lease settled and opens
   the 24-hour (`86_400` s) consumer challenge window.
7. **Inspect and finalize (`finalize_settlement`).** Calls `get_settlement` to
   read `challengeable_until`. Once ledger time reaches `challengeable_until`
   (directly, after `--advance-ledger-cmd`, or via `--wait`), calls
   `finalize_settlement` to release escrow and then queries `stellar events`.

### Build, sign and submit an attested settlement

The configured service attestor signs the exact domain-separated bytes described
in the [contract reference](contract-reference.md#settle_lease_attested). This
example uses Python's `cryptography` Ed25519 implementation. Run the signer in a
trusted environment; never commit or print the attestor seed. Set `CONTRACT_ID`
(the registry's `C...` address), `LEASE_ID`, `SERVICE_ID`, `VERIFIED_CALLS` and
`VALID_UNTIL` from the deployment, the lease and current ledger state, and enter the 32-byte seed at the hidden prompt:

```bash
read -rsp 'Attestor seed (hex): ' ATTESTOR_SEED_HEX; echo
export ATTESTOR_SEED_HEX
export CONTRACT_ID LEASE_ID SERVICE_ID VERIFIED_CALLS VALID_UNTIL
ATTESTATION_JSON=$(python3 - <<'PY'
import base64
import json
import os
import struct

from cryptography.hazmat.primitives.asymmetric.ed25519 import Ed25519PrivateKey

lease_id = int(os.environ['LEASE_ID'])
service_id = int(os.environ['SERVICE_ID'])
verified_calls = int(os.environ['VERIFIED_CALLS'])
valid_until = int(os.environ['VALID_UNTIL'])
# 32-byte contract id: strkey payload without version byte and checksum.
contract_id = base64.b32decode(os.environ['CONTRACT_ID'])[1:33]
message = (
    b'keylease/usage-attestation/v2'
    + contract_id
    + struct.pack('>Q', lease_id)
    + struct.pack('>Q', service_id)
    + struct.pack('>I', verified_calls)
    + struct.pack('>Q', valid_until)
)
if len(message) != 89:
    raise SystemExit(f'unexpected attestation message size: {len(message)}')
seed = bytes.fromhex(os.environ['ATTESTOR_SEED_HEX'])
if len(seed) != 32:
    raise SystemExit('ATTESTOR_SEED_HEX must encode exactly 32 bytes')
signature = Ed25519PrivateKey.from_private_bytes(seed).sign(message)
print(json.dumps({
    'lease_id': lease_id,
    'service_id': service_id,
    'verified_calls': verified_calls,
    'valid_until': valid_until,
    'signature': signature.hex(),
}, separators=(',', ':')))
PY
)
unset ATTESTOR_SEED_HEX

stellar contract invoke --id "$REGISTRY" --source-account "$PROVIDER" \
  --network "$NETWORK" --send=yes -- settle_lease_attested \
  --provider "$PROVIDER" --lease_id "$LEASE_ID" \
  --verified_calls "$VERIFIED_CALLS" --attestation "$ATTESTATION_JSON"
unset ATTESTATION_JSON
```

`$PROVIDER` must be the provider identity configured in the Stellar CLI and must
own the lease's service. The contract checks that the signed lease, service,
call count and validity timestamp match the submitted arguments and current
ledger time. Do not reuse signatures across leases or change a signed field.

### Expected events

A completed local run emits four contract events in order (each with
`schema_version: 2` in its payload map):

| Order | Event | Topics | Key payload fields |
| --- | --- | --- | --- |
| 1 | `service_attestor_set` | `service_id` | `provider`, `attestor` (32-byte public key) |
| 2 | `lease_created` | `lease_id` | `service_id`, `consumer`, `allocated_calls`, `expires_at`, `locked_deposit`, `rate_per_call`, `reference_hash` |
| 3 | `lease_settlement_proposed` | `lease_id` | `provider`, `verified_calls`, `payout`, `refund`, `challengeable_until` |
| 4 | `lease_settled` | `lease_id` | `provider`, `verified_calls`, `payout`, `protocol_fee`, `refund` |

If `finalize_settlement` has not yet run because the 24-hour challenge window is
still open, events 1–3 are present immediately and event 4 appears as soon as
`finalize_settlement` succeeds after `challengeable_until`.

## Hardening checklist

- [ ] Verify leases server-side; never trust a `lease_id` supplied by the client
      without checking `consumer` against an authenticated Stellar address.
- [ ] Fail closed on RPC errors, malformed lease data and unknown leases.
- [ ] Cache lease reads briefly (≈5–30 s) but never past the request you are
      authorising; re-read on a cache miss or when close to `expires_at`.
- [ ] Share the per-lease counter if you run more than one instance, or accept
      that each instance can grant the full allotment (the provider only loses
      revenue; the consumer is still bounded on chain).
- [ ] Keep provider signing keys out of the request path where possible: reads
      need no key, only settlement does.
- [ ] Watch `lease_created` so no lease expires unsettled and becomes revocable.
- [ ] Bind the lease to the service it is being redeemed against: reject unless
      `lease.service_id` is the service this endpoint sells.
      **Test:** a lease bought for service A, presented to endpoint B, gets `403`
      and forwards nothing upstream.
- [ ] Take expiry from ledger time, never from the host clock or a client
      timestamp, and re-read any cached lease before its `expires_at`.
      **Test:** the same fixture gives the same verdict with the container clock
      offset by ±5 minutes.
- [ ] Treat settlement as retry-safe: retry on any error, read
      `LeaseAlreadySettled` (7) as success, and book revenue from the
      `lease_settled` event keyed by `lease_id`.
      **Test:** settling the same lease twice leaves exactly one payout in your
      ledger and one event on-chain.
- [ ] Reject `Settled` and `Expired` leases before forwarding the request, not
      after answering it.
      **Test:** the upstream mock records zero calls for a settled lease and for
      an expired one.
- [ ] Never log Stellar secret seeds.

## Read next

- [Networks](networks.md) — RPC endpoints and passphrases.
- [Provider guide](provider-guide.md) — the operational view.
- [Contract reference](contract-reference.md) — the ABI you are calling.
