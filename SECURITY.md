# Security Policy

KeyLease escrows real value on-chain. Security reports are taken seriously and
are the fastest way to get a fix shipped.

## Reporting a vulnerability

Please **do not** open a public issue for security-sensitive reports.

Report privately through GitHub's
[private vulnerability reporting](https://github.com/KeyLease-Security/keylease-core/security/advisories/new)
for this repository, or, if that is unavailable, email `security@keylease.dev`
with a description and reproduction steps.

A good report includes:

- the affected entry point(s) (e.g. `settle_lease`) and the deployed contract id
  or commit you tested
- the invariant you believe is violated, and the preconditions required to
  violate it
- steps to reproduce, or a proof of concept
- the expected failure mode (what the contract should have done instead)

Please give us a reasonable window to ship a fix before public disclosure. We
will credit reporters in the release notes unless you ask us not to.

## Severity classification

Reports are triaged by impact on escrowed funds, settlement integrity, and
privileged controls:

| Severity | Scope and concrete examples |
| --- | --- |
| **Critical** | Direct theft, permanent loss, or stranding of escrowed deposits; double settlement or re-entrancy draining contract balance; unauthorized `upgrade`, `set_token`, or admin takeover. |
| **High** | Authorization bypass on lease or service mutations; blocking or front-running the consumer refund path (`revoke_expired_lease`); bypassing the challenge window or inflating provider payouts beyond `allocated_calls × rate_per_call`. |
| **Medium** | Incorrect `service_stats` accounting, griefing that forces unexpected storage rent or TTL eviction without direct fund theft, or edge-case DoS against a single service or lease. |
| **Low** | Non-fund-impacting event schema mismatches, minor state inconsistencies with no security boundary crossed, or hardening suggestions. |

## Response timeline and coordinated disclosure

- **Initial acknowledgment:** within 48 hours of receiving a private report.
- **Triage and severity assessment:** within 5 business days, including a
  confirmation of whether the report is in scope and its assigned severity.
- **Fix targets:** Critical within 7 days; High within 14 days; Medium within
  30 days; Low scheduled into a regular release. Timelines may adjust when an
  on-chain upgrade requires the mandatory 24-hour timelock.
- **Reporter updates:** maintainers update the reporter in the private GitHub
  advisory thread (or email thread) at triage, when a fix is ready for review,
  and before a release or advisory is published.
- **Coordinated disclosure:** reporters are asked to keep details confidential
  until a fix is released and deployed, or 90 days after the initial report,
  whichever comes first. Early disclosure may be agreed upon in writing if
  active exploitation is observed.

## Emergency pause and upgrade criteria

Maintainers trigger an emergency response when a confirmed Critical or High
vulnerability threatens active escrowed funds or settlement integrity:

- **Emergency pause:** the admin invokes `pause` to halt new leases and new
  commitments while keeping consumer refunds and existing dispute resolution
  available. See the [emergency pause design note](./docs/design/emergency-pause.md)
  and [`pause` reference](./docs/contract-reference.md#pause).
- **Emergency upgrade:** fixes to contract logic follow the time-locked
  `propose_upgrade` → `execute_upgrade` flow so consumers can inspect the new
  Wasm hash and exit before activation. See the
  [time-locked upgrade design note](./docs/design/upgrade-timelock.md),
  [`propose_upgrade` reference](./docs/contract-reference.md#propose_upgrade),
  and the [mainnet runbook](./docs/mainnet-runbook.md) for deployment and
  key-custody requirements.

## Scope

**In scope** — the `KeyLeaseRegistry` contract (`contracts/registry`):

- theft, loss, or stranding of escrowed deposits
- double settlement, re-entrancy, or a payout larger than
  `allocated_calls × rate_per_call`
- authorization bypasses: acting on a lease or service you do not own
- the consumer refund path (`revoke_expired_lease`) being blocked or front-run
- arithmetic overflow/truncation in deposit, payout, or timestamp math
- storage TTL/griefing issues that evict a live lease or service
- a way to make a settled lease settle again, or to resurrect one
- an unauthorized path to `set_token` or `upgrade`, or a way to force an upgrade
- a contract event that leaks secret material

**Out of scope**

- off-chain clients, indexers and provider middleware — this policy covers the
  Soroban contract; report client issues to the project that ships them
- `contracts/mock_token` — it is a deliberately insecure test-only token with
  unlimited mint; findings there are expected and not actionable
- issues queued in the [Stellar Core](https://github.com/stellar/stellar-core)
  or [Soroban](https://github.com/stellar/rs-soroban-env) reference
  implementations
- denial of service against the RPC provider itself
- economic design opinions (rates, grace periods) that are working as documented

## Audit status

This contract is **pre-1.0 and has not been independently audited**. It is
suitable for Testnet and for limited-value evaluation. Do not escrow mainnet
value you would be unhappy to lose until an audit is announced in the release
notes.

Mainnet transactions are prohibited until the
[maintainer-approved deployment and key-custody runbook](./docs/mainnet-runbook.md)
audit gate is satisfied and its verification record is published.

## Deployed addresses

Only trust contract ids published in [`docs/deployments.md`](./docs/deployments.md)
and this repository's release notes. Any other "KeyLease" contract id is not
ours. Every deployment is verifiable on-chain through `version()`, `get_admin()`,
`get_token()` and the contract's event stream.

## Supported versions

| Version | Supported |
| --- | --- |
| latest `main` | ✅ |
| latest tagged release | ✅ |
| older releases | ❌ (upgrade to the latest tag) |
