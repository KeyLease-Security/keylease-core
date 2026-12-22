---
name: Bug report
about: Report unexpected behaviour, a failing contract call, or a CLI/docs defect
title: "[bug] "
labels: ["bug"]
assignees: ""
---

> **Security warning:** Do **not** include Stellar secret seeds (`S...`), private
> keys, API tokens, or `.env` credentials anywhere in a public issue. To report
> a security vulnerability privately, follow `SECURITY.md` instead.

## Summary

<!-- One or two sentences describing what went wrong. -->

## Environment

- **Network:** <!-- e.g. local, testnet, mainnet -->
- **Contract ID:** <!-- C... -->
- **Contract version:** <!-- output of `version()` or `stellar contract info meta` -->
- **Ledger time / sequence:** <!-- ledger timestamp and sequence when observed -->

## Exact command or contract call

<!-- Paste the exact `stellar contract invoke` command, SDK call, or test case (secrets redacted). -->

```bash
# command or invocation here
```

## Error code and output

<!-- Exact error code (e.g. Error(Contract, #19) / AttestationRequired) or full output. -->

```text
# error output here
```

## Expected vs. actual behaviour

- **Expected:** <!-- What should have happened? -->
- **Actual:** <!-- What happened instead? -->
