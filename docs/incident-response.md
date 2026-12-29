# Emergency pause and resume runbook

Use this procedure when the operator or security responders have credible reason
to stop new service activity—for example a suspected provider compromise,
incorrect listing, or an incident affecting the registry. The pause is an
admin-controlled safety measure, not a rollback of existing leases.

## Authority and preparation

Only the current registry admin can pause or resume the contract. The admin
identity must authorize each transaction; if it is a multisig, collect the
required signer approvals before submitting. Keep the contract id and admin
identity in the operator's approved secret store and substitute them for the
placeholders below. Never put a secret seed in a command, shell history, or
incident ticket.

```bash
REGISTRY='<CONTRACT_ID>'
ADMIN='<ADMIN_IDENTITY>'
NETWORK='mainnet'
```

Use the configured network name for the deployment. Do not copy a mainnet
command into a testnet incident or vice versa.

## Pause and verify

1. Record the incident time, current ledger, affected services and the
   responders authorizing the pause.
2. Submit `pause` with the admin identity:

   ```bash
   stellar contract invoke --id "$REGISTRY" --source-account "$ADMIN" \
     --network "$NETWORK" --send=yes -- pause --admin "$ADMIN"
   ```

3. Read `get_pause_state` and require `paused` to be `true` before declaring
   the registry paused. `paused_at` is the ledger timestamp at which the pause
   began; `is_paused` still returns the same boolean:

   ```bash
   stellar contract invoke --id "$REGISTRY" --source-account "$ADMIN" \
     --network "$NETWORK" -- get_pause_state
   ```

4. Record the transaction hash, confirmation ledger and observed
   `get_pause_state` result, including `paused_at`. Tell providers and
   consumers to stop initiating new leases.

## What the pause does

While paused, the contract rejects service registration, service activation
changes and creation of new leases. Existing leases and listings remain stored.
The pause does not disable settlement, attested settlement, settlement
finalization, challenge submission or resolution, early-cancellation handling,
lease transfer, or revocation of an expired lease. Responders should inspect
these in-flight operations and follow the ordinary contract rules; do not assume
that pausing refunds or freezes every existing escrow.

Continue to monitor contract events and balances. Investigate the affected
provider, service, lease and settlement records using the read-only methods in
the [contract reference](contract-reference.md). Preserve transaction hashes,
ledger numbers, event data and incident evidence for review.

## Resume

Resume only after the incident owner confirms containment, affected service
configuration has been reviewed, and operators are ready to accept new leases.
The current admin must authorize `unpause`:

```bash
stellar contract invoke --id "$REGISTRY" --source-account "$ADMIN" \
  --network "$NETWORK" --send=yes -- unpause --admin "$ADMIN"
```

Read `get_pause_state` again and require `paused` to be `false` and `paused_at`
to be empty:

```bash
stellar contract invoke --id "$REGISTRY" --source-account "$ADMIN" \
  --network "$NETWORK" -- get_pause_state
```

Record the resume transaction and confirmation ledger, notify operators, and
watch new service and lease events for unexpected activity. Both pause and
resume are admin-authorized contract calls and emit corresponding events; see
the [contract reference](contract-reference.md#pause) for entry-point details.
