# Deployments

Only trust contract ids listed on this page. Any other "KeyLease" contract id is
not ours. Addresses are filled in from the output of
[`scripts/deploy-testnet.sh`](https://github.com/KeyLease-Security/keylease-core/blob/main/scripts/deploy-testnet.sh) —
never guess one.

## Testnet

| Field | Value |
| --- | --- |
| Status | ✅ live |
| Network | `testnet` |
| Network passphrase | `Test SDF Network ; September 2015` |
| RPC | `https://soroban-testnet.stellar.org` |
| `KeyLeaseRegistry` | `CCEZYHUJUICXVPLH6UC2OFZL2RG23QQ7EMZOWE32WVQPT25DCTIAFH62` |
| Contract version (`version()`) | `0.2.1` |
| Wasm hash | `5362d4cb866a0405f17d1adfe8179e63afaca8a7dc741df3c3b87ee0ab75146a` |
| Escrow token (native SAC) | `CDLZFC3SYJYDZT7K67VZ75HPJVIEUVNIXF47ZG2FB2RMQQVU2HHGCYSC` |
| Admin / provider | `GBDHDKBXURVBLAJNGBSAH4AHXRI2R3GFCEU5PCP6LI34SCETSBBLMUUT` |
| Demo consumer | `GALF2TZRNCJWY7I2AHI2ORNZMDYFPRDNZXDV2DIALRLGDM6JZT35HPRY` |
| Demo `service_id` | `1` — rate `1000000` stroops/call, endpoint hash `2c119e2f7de1bec4d43b2d6aaf45b1d9f3b1d5405317bc7b395f1d62a1504f23` |
| Contract created | ledger `5382788` — tx [`f598d9a2…f0172`](https://stellar.expert/explorer/testnet/tx/f598d9a2744c4dc87b8a3cfbceca3374008942bbbcdbc950965ca585882f0172) |
| `init` | ledger `5382790` — tx [`fd33b90e…9565c`](https://stellar.expert/explorer/testnet/tx/fd33b90e81ac07953da60dab18483af291b781834b4f69e734be8096e879565c) |
| `set_token` | ledger `5382791` — tx [`cea5662e…3d3c97`](https://stellar.expert/explorer/testnet/tx/cea5662ed365a272035652e6c23e9ad9cb06dcef64f33a9097eceb04233d3c97) |
| `register_service` | ledger `5382792` — tx [`9cfb9050…f9ff5`](https://stellar.expert/explorer/testnet/tx/9cfb9050f86b189855aa377c51430ff1fae436961e6b7b32c3225a83070f9ff5) |
| Deployed from | v0.2.1 release commit (the revision that records this table) |
| Explorer | <https://stellar.expert/explorer/testnet/contract/CCEZYHUJUICXVPLH6UC2OFZL2RG23QQ7EMZOWE32WVQPT25DCTIAFH62> |

### On-chain metadata

`stellar contract info meta --id $REGISTRY --network testnet` returns the
`contractmeta!` embedded in the deployed Wasm:

```text
name:        KeyLeaseRegistry
version:     0.2.1
repository:  https://github.com/KeyLease-Security/keylease-core
description: Time-bound micro-leases for API/RPC access, escrowed with SEP-41 tokens on Stellar.
rssdkver:    26.1.1
```

### Lifecycle verified on-chain

Two real leases were created and settled against the live contract. The escrow
moved through the native Stellar Asset Contract.

| Step | Output |
| --- | --- |
| `create_lease` (lease 1, 100 calls, 1h) | ledger `5382801` — tx [`bea25af0…4b90`](https://stellar.expert/explorer/testnet/tx/bea25af03a45dc830440cd4ee77135a4f1a3c4eb74dc0d403df9a2a7e80a4b90); `locked_deposit = 100000000` |
| `settle_lease` (lease 1, 100 verified) | ledger `5382802` — tx [`f34bff56…bde22`](https://stellar.expert/explorer/testnet/tx/f34bff56afa59e16439f3346c4842465edc2ce3a55280f8060b262658a9bde22); `payout = 100000000`, `refund = 0` |
| `create_lease` (lease 2, 10 calls, 60s) | ledger `5382814` — tx [`ab4f69e2…0ca21`](https://stellar.expert/explorer/testnet/tx/ab4f69e26189fae5f71ece6f0c9b1e8aa1dd29656e109514b920f33df4b0ca21); `locked_deposit = 10000000` |
| `settle_lease` (lease 2, 4 verified after expiry) | ledger `5382835` — tx [`7a6a939d…5a01`](https://stellar.expert/explorer/testnet/tx/7a6a939deb07e6993da544d1e24e755194c783d9e8fef29c2beb7d8cd4975a01); `payout = 4000000`, `refund = 6000000` |

Both settlements emitted `lease_settled`; every create emitted `lease_created`.
Those events are not retrievable, though: a public RPC serves a rolling window
of ledgers, and this deployment predates the window it currently offers. The
command that looks right on the table above is refused today:

```bash
stellar events --id CCEZYHUJUICXVPLH6UC2OFZL2RG23QQ7EMZOWE32WVQPT25DCTIAFH62 \
  --network testnet --start-ledger 5382788
# error: startLedger must be within the ledger range: 5698139 - 5819098
```

The window is stated in every JSON-RPC `getEvents` response as `oldestLedger`
and `latestLedger`, so read it from the endpoint rather than assuming it: on the
public Testnet RPC those two came back as `5698126` and `5819085`, a span of
120,959 ledgers over 604,791 seconds — seven days at five seconds a ledger.

Two things follow for anyone verifying this record. The rows above stay checkable
through the explorer links, and `get_lease 1` still returns them on the deployed
build (`locked_deposit = 100000000`, `used_calls = 100`, `settled = true`) — but
a persistent entry has its own lifetime, and reads only keep it alive for as
long as the deployed Wasm extends on read, so that proof decays too; see
[Storage lifetime](integration.md#storage-lifetime). The event log is gone from
the endpoint already, and re-running the deploy script will not reproduce
either, since it stops after `register_service` and funds no lease. Use
`stellar events` against the window it does serve to prove the contract is still
publishing events. See
[Resuming where you left off](integration.md#resuming-where-you-left-off).

### Deployment economics (Testnet)

The Wasm upload reserves on-chain code rent (~3,557 XLM for this build at the
current Testnet settings). Lease creation pays storage rent as part of the
transaction resource fee: the host enforces a minimum persistent TTL (~7 days on
Testnet), so the first lease (which also funded the contract's own SAC balance
entry) cost ~20 XLM, a following 10-call lease cost ~5.6 XLM, and settlement is
a few thousand stroops. Mainnet rent parameters differ; size allotments against
real fees before quoting per-call prices.

## Archival and retention expectations

The on-chain record is not permanent. Lease and settlement entries have a
bounded lifetime, and a public RPC serves `getEvents` only for a rolling window
of ledgers (about seven days on Testnet). A provider or indexer must keep its
own copy of anything it needs later.

- **Persist locally:** active leases, settled ids, settlements awaiting
  finalisation, service definitions and the latest processed ledger. See
  [Integration - Archival and retention expectations](integration.md#archival-and-retention-expectations).
- **What can disappear:** lease entries after their term plus the grace window,
  settlements and service stats after about 30 days, and every event older than
  the RPC window.
- **Checkpointing:** persist `last_indexed_ledger` atomically after every poll
  and resume from `last_indexed_ledger + 1`. If the cursor has fallen behind
  `oldestLedger`, rebuild from `service_count` and `lease_count` and the read
  views, then continue from `oldestLedger`.

```bash
# Read the window the endpoint is currently serving.
stellar events --id $REGISTRY --network testnet --start-ledger 1 --limit 1

# Keep a lease readable while it is only being read.
stellar contract invoke --id $REGISTRY --source-account indexer --network testnet   -- bump_lease --lease_id 1

# Keep a service readable.
stellar contract invoke --id $REGISTRY --source-account indexer --network testnet   -- bump_service --service_id 1
```

## Mainnet

| Field | Value |
| --- | --- |
| Status | ⛔ not deployed |
| Network | `mainnet` |
| Network passphrase | `Public Global Stellar Network ; September 2015` |
| RPC | third-party only, e.g. `https://mainnet.sorobanrpc.com` |

Mainnet deployment is intentionally deferred until the contract is audited. See
[Security](security.md) and
[SECURITY.md](https://github.com/KeyLease-Security/keylease-core/blob/main/SECURITY.md).

Before any mainnet transaction, follow the maintainer-approved
[Mainnet deployment and key-custody runbook](mainnet-runbook.md). It defines
the audit gate, multisig custody, exact deploy/verify/monitor/upgrade commands,
expected outputs, and rollback procedure.

## Release compatibility matrix

This matrix maps each workspace release to the Wasm hash, storage schema and
event schema it introduced, and the migration needed when upgrading to it. Values
come from the release notes in [`docs/releases/`](releases/) and the Testnet
deployment record on this page. `Not recorded` means no release note or
deployment record lists a hash for that release.

| Release | Workspace version | Wasm hash | Storage schema | Event schema | Migration requirement |
| --- | --- | --- | --- | --- | --- |
| v0.1.0 | `0.1.0` | Not recorded | `0` (legacy, no schema stamp) | None (no events) | None |
| v0.2.0 | `0.2.0` | Not recorded | `0` (legacy, no schema stamp) | `0` (pre-versioning events) | None; v0.3.0 adds the `0 -> 1` migration below |
| v0.2.1 | `0.2.1` | `5362d4cb866a0405f17d1adfe8179e63afaca8a7dc741df3c3b87ee0ab75146a` | `0` (legacy, no schema stamp) | `0` (pre-versioning events) | None; v0.3.0 adds the `0 -> 1` migration below |
| v0.3.0 | `0.3.0` | Not recorded | `1` | `1` | Required from v0.2.x: run `migrate` after the first upgrade (`0 -> 1`); schema-gated calls return `SchemaMigrationRequired` (38) until it succeeds |
| `0.4.0` (unreleased) | `0.4.0` | Not recorded | `1` | `2` | None; storage remains schema `1`, and `lease_created` adds `reference_hash` under event schema `2` |

Notes on the rows:

- **v0.2.1** is the only build with a recorded Wasm hash today. The live Testnet
  deployment in the table above runs v0.2.1 with hash
  `5362d4cb866a0405f17d1adfe8179e63afaca8a7dc741df3c3b87ee0ab75146a`.
- **v0.3.0** is the first release that stamps a storage schema. Existing v0.2.x
  data is legacy schema `0`, and the `0 -> 1` migration writes the stamp without
  rewriting service or lease records. Its release notes state event schema `1`.
- **`0.4.0`** is the current workspace version in `Cargo.toml` and is not yet
  tagged. Its row records the state on `main`: storage schema `1` in
  `contracts/registry/src/storage.rs` and event schema `2` in
  `contracts/registry/src/events.rs`, matching the `[Unreleased]` entry in
  [`CHANGELOG.md`](https://github.com/KeyLease-Security/keylease-core/blob/main/CHANGELOG.md).
  Replace this row when `docs/releases/v0.4.0.md` is written.

## Verifying a listed address

The registry can be checked without trusting this page: the Wasm carries
`contractmeta!`, and the configured token and admin are public views.

```bash
stellar contract invoke --id <ID> --source-account <funded-account> --network testnet -- version
stellar contract invoke --id <ID> --source-account <funded-account> --network testnet -- get_admin
stellar contract invoke --id <ID> --source-account <funded-account> --network testnet -- get_token

# lifecycle history, straight from the ledger
stellar events --id <ID> --network testnet --start-ledger <ledger>
```

For the same checks with clear pass/fail output, point the verification script
at your `.env` (or export `KEYLEASE_CONTRACT_ID` and related values). Set
`KEYLEASE_EXPECTED_WASM_HASH` to also compare the live on-chain Wasm hash from
`stellar contract info hash` against an expected SHA-256 digest (when unset,
the Wasm hash check is skipped):

```bash
KEYLEASE_EXPECTED_WASM_HASH=5362d4cb866a0405f17d1adfe8179e63afaca8a7dc741df3c3b87ee0ab75146a \
  ./scripts/verify-deployment.sh --env-file .env
```

The script checks `version`, `get_admin`, `get_token`, the configured demo
service, and (when `KEYLEASE_EXPECTED_WASM_HASH` is set) the deployed Wasm
hash, exits non-zero on any mismatch, and supports `--dry-run`.

`version()` must match the release this page claims, `get_admin()` must be the
documented admin, and `escrow_token_set` / `service_registered` events must
appear at the recorded deployment ledger.

The deployed Wasm is reproducible from this tree — its hash matches
`stellar contract info hash`. CI also builds the release Wasm twice from clean
targets and compares hashes, failing if they differ. Obtain the expected hash
from the `Wasm hash` row in the deployment table above, from the release
`wasm-sha256.txt` (or CI `SHA256SUMS`) checksum artifact, or by hashing a local
release build:

```bash
cargo build --target wasm32v1-none --release --all
sha256sum target/wasm32v1-none/release/keylease_registry.wasm
# or: stellar contract info hash --wasm target/wasm32v1-none/release/keylease_registry.wasm
# 5362d4cb866a0405f17d1adfe8179e63afaca8a7dc741df3c3b87ee0ab75146a
```

Checking `KEYLEASE_EXPECTED_WASM_HASH` **complements, rather than replaces**,
the release checksum: `SHA256SUMS` / `wasm-sha256.txt` proves that a
downloaded or locally built `.wasm` file matches the tagged release artifact,
whereas `verify-deployment.sh` proves that the live contract instance on the
network is actually executing that exact Wasm bytecode (`version()` alone is
embedded metadata and does not prove the rest of the bytecode matches).

## Recording a deployment

1. Run `./scripts/deploy-testnet.sh`.
2. Copy the printed values into the Testnet table above, including the contract
   version.
3. Record the deployment ledger so `stellar events` can be replayed.
4. Add the release to the [Release compatibility matrix](#release-compatibility-matrix)
   with the workspace version, Wasm hash, storage schema version, event schema
   version and migration requirement.
5. Commit the change and tag the release so the addresses are tied to a
   specific revision.

### Recording a post-reset deployment

A Testnet reset (2–4 times a year, 17:00 UTC) wipes the ledger, so this table is
stale from the moment it happens and a reader can be pointed at a contract id
that no longer exists. The operator sequence is in
[Networks — After a Testnet reset](networks.md#after-a-testnet-reset); what
changes here is only the record:

| Field | After a reset |
| --- | --- |
| `KeyLeaseRegistry` | **new id** — from the script output, never from memory. |
| Contract version, Wasm hash | Whatever this build produced. Unchanged only if you deployed the same commit. |
| `Contract created`, `init`, `set_token`, `register_service` | All new ledgers and tx links. The pre-reset history is gone, so replay starts at the new `Contract created` ledger. |
| Escrow token (native SAC) | **unchanged** — derived from the passphrase, which a reset does not alter. Re-derive it to prove it: `stellar contract id asset --network testnet --asset native`. |
| Admin / provider / demo consumer | **unchanged addresses**, but the accounts themselves were wiped and must be re-funded before they can sign. |
| Demo `service_id` | Back to `1`. `ServiceCount` is instance storage and the instance is new, so ids restart rather than continue. Any consumer still holding an old id is calling a service that does not exist. |

Two things to do before merging the update:

1. **Prove the old id is dead.** `stellar contract info fetch --id <OLD> --network testnet`
   and `… -- version` must both fail; the event stream must answer empty. If
   `version()` replies, you are on the wrong RPC or the reset has not landed yet.
2. **Keep the superseded id in history, not in the table.** The old id belongs in
   the commit that replaces it (`git log -p docs/deployments.md`), not in a
   "previous deployments" section — a second live-looking address on this page is
   exactly the fake-contract-id risk [Security](security.md) warns about.
