# Changelog

All notable changes to `keylease-core` are documented here. This file follows
[Keep a Changelog](https://keepachangelog.com/en/1.1.0/) and the workspace
version in [`Cargo.toml`](./Cargo.toml). Per-release notes live in
[`docs/releases/`](./docs/releases/) and are attached to GitHub releases by
`.github/workflows/release.yml`.

## [Unreleased]

### Security

- Usage attestations now bind the registry contract id: the message domain is
  `keylease/usage-attestation/v2` and `ATTESTATION_MESSAGE_LEN` is 89. A
  signature for one deployment is rejected by another that shares the attestor
  key. `v1` signatures are no longer accepted (#211).
- `approve_early_cancel` returns `AttestationRequired` on attested services;
  use the new `approve_early_cancel_attested` or `approve_early_cancel_threshold`
  (#210).

### Added

- Pause timestamps: `pause` records the current ledger timestamp in the
  additive instance key `PausedAt`, `unpause` clears it, and the read-only
  `get_pause_state` view returns `PauseState { paused, paused_at }` without
  extending TTL. Repeated pauses keep the original timestamp, a pause at ledger
  timestamp zero is distinct from a missing timestamp, and legacy paused state
  without a recorded timestamp reports `None` (#214).
- `total_locked` view and an on-chain escrow counter kept in step with every
  money path (#215).
- Admin-only `set_escrow_cap` / `get_escrow_cap` with the `escrow_cap_set`
  event and the `EscrowCapExceeded` (65) and `InvalidEscrowCap` (66) errors
  (#213).

- Permanent provider-only service retirement with a view and event. Retired
  services cannot be reactivated, reconfigured or used for new leases, while
  leases created before retirement keep their existing lifecycle paths.
- Bounded `leases_for_consumer` pages, ordered by lease id and backed by an
  additive consumer index that follows transfers without changing lease layout.

- Bounded batch `finalize_settlements` entry point (up to 5 leases,
  permissionless, all-or-nothing validation before any transfer, duplicate
  ids rejected), so a keeper releases settled escrow in one transaction.

- Optional 32-byte `reference_hash` on leases via
  `create_lease_with_reference` / `create_lease_for_with_reference`, stored on
  the lease, returned by `get_lease`, and emitted in `lease_created` (event
  schema version 2). Existing entry points are unchanged and report the
  all-zero absent value; leases stored before the field decode with it.

- Revocable usage delegates, atomic refunds for up to 12 expired leases,
  and bounded views of active services and challenged settlements.

- Time-locked Wasm upgrades: `propose_upgrade`, `execute_upgrade` and
  `cancel_upgrade`, with a 24-hour on-ledger delay and a `get_pending_upgrade`
  view. The `upgrade_proposed` and `contract_upgraded` events report the Wasm
  hash and execution ledger timestamp.
- Two-step admin transfer, emergency pause controls, capped protocol fees,
  provider service indexing, bounded service and lease pages, transferable
  leases, optional signed usage attestations, and consumer settlement challenges.
- Storage schema versioning and an admin-authorized `migrate` entry point. A
  v0.2.x registry uses legacy schema `0`; migration to schema `1` writes the
  version stamp without rewriting service or lease records.
- Property test for the lease TTL policy over arbitrary expiry and ledger
  timestamps, asserting monotonicity, grace-window coverage and the documented
  maximum.
- Shared `setup_with_service` test helper that returns a funded registry with
  one active service while leaving ledger time explicit in every test.
- Checked-in ABI snapshot (`contracts/registry/abi_snapshot.json`) covering
  exported functions, event specs, and error discriminants, with a test that
  fails on drift and developer-guide instructions for legitimate updates.
- CycloneDX SBOM of the registry Wasm's crates, generated from `Cargo.lock` in
  CI and published as the `sbom-cyclonedx` workflow artifact with the workspace
  version and commit in its metadata; linked from the release notes template.
- CI reproducibility check: the Wasm build job rebuilds the release Wasm twice
  from clean targets, compares hashes, and prints the registry hash for
  comparison with `docs/deployments.md`.

### Changed

- The instant `upgrade(admin, new_wasm_hash)` entry point is replaced by the
  propose/execute/cancel flow. Existing deployments must use the new flow after
  adopting this release.
- `contract_upgraded` now includes `execute_after` in its event payload.
- The complete v0.3.0 behavior and upgrade compatibility notes are in
  [`docs/releases/v0.3.0.md`](./docs/releases/v0.3.0.md).

## [0.2.1] - 2026-10-25

### Changed

- Lease storage TTL is term-aware: the entry is extended for the remaining
  lease term, the 24-hour settlement grace window and a one-day read buffer
  instead of a fixed thirty-day horizon.

[Full notes](./docs/releases/v0.2.1.md)

## [0.2.0] - 2026-10-08

### Added

- In-place Wasm upgrades, escrow events and the Stellar Asset Contract
  integration test.

[Full notes](./docs/releases/v0.2.0.md)

## [0.1.0] - 2026-10-07

### Added

- First release: service registration, leases, settlement and consumer
  reclamation.

[Full notes](./docs/releases/v0.1.0.md)

[Unreleased]: https://github.com/KeyLease-Security/keylease-core/compare/v0.2.1...HEAD
[0.2.1]: https://github.com/KeyLease-Security/keylease-core/compare/v0.2.0...v0.2.1
[0.2.0]: https://github.com/KeyLease-Security/keylease-core/compare/v0.1.0...v0.2.0
[0.1.0]: https://github.com/KeyLease-Security/keylease-core/releases/tag/v0.1.0
